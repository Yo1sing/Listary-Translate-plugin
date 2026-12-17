// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde_json::Value;

use crate::{entry, normalized_word};

const YOUDAO_DICTIONARY_URL: &str = "https://dict.youdao.com/jsonapi";
const YOUDAO_SUGGEST_URL: &str = "https://dict.youdao.com/suggest";
const TRANSLATION_URL: &str = "https://api.mymemory.translated.net/get";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(30);
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const CACHE_ENTRIES: usize = 64;
const MAX_SUGGESTIONS: usize = 4;
const MAX_SUGGESTION_WIDTH: usize = 50;
const MAX_PHRASE_WORDS: usize = 5;

pub struct OnlineLookup {
    agent: ureq::Agent,
    user_agent: String,
    dictionary_pause: Option<Instant>,
    translation_pause: Option<Instant>,
    cache: VecDeque<CachedEntry>,
}

struct CachedEntry {
    word: String,
    suggestions: Vec<String>,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct DictionaryResponse {
    ec: Option<Ec>,
}

#[derive(Deserialize)]
struct Ec {
    #[serde(default)]
    word: Vec<EcWord>,
}

#[derive(Deserialize)]
struct EcWord {
    #[serde(default)]
    usphone: Option<String>,
    #[serde(default)]
    ukphone: Option<String>,
    #[serde(default)]
    trs: Vec<TrGroup>,
}

#[derive(Deserialize)]
struct TrGroup {
    #[serde(default)]
    tr: Vec<TrItem>,
}

#[derive(Deserialize)]
struct TrItem {
    l: TrLabel,
}

#[derive(Deserialize)]
struct TrLabel {
    #[serde(default)]
    i: Value,
}

#[derive(Deserialize)]
struct SuggestResponse {
    #[serde(default)]
    data: Option<SuggestData>,
}

#[derive(Deserialize)]
struct SuggestData {
    #[serde(default)]
    entries: Vec<SuggestEntry>,
}

#[derive(Deserialize)]
struct SuggestEntry {
    #[serde(default)]
    explain: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranslationResponse {
    response_status: u16,
    response_data: Option<TranslationData>,
    #[serde(default)]
    quota_finished: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranslationData {
    translated_text: String,
}

impl OnlineLookup {
    pub fn new(contact: Option<&str>) -> Result<Self, String> {
        let contact = contact.map(str::trim).filter(|value| !value.is_empty());
        if contact.is_some_and(|value| {
            value.len() > 250 || !value.bytes().all(|byte| (b' '..=b'~').contains(&byte))
        }) {
            return Err("LISTARY_TRANS_CONTACT must be an ASCII URL or email".into());
        }

        let description = contact.unwrap_or("personal desktop dictionary client");
        let user_agent = format!(
            "{}/{} ({description})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION")
        );
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(true)
            .max_redirects(0)
            .max_idle_connections(2)
            .max_idle_connections_per_host(1)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build()
            .into();
        Ok(Self {
            agent,
            user_agent,
            dictionary_pause: None,
            translation_pause: None,
            cache: VecDeque::new(),
        })
    }

    pub fn lookup(&mut self, text: &str) -> Option<Vec<String>> {
        let word = normalized_word(text);
        let key = word.as_deref().unwrap_or(text);
        let now = Instant::now();
        self.cache.retain(|entry| entry.expires_at > now);
        if let Some(entry) = self.cache.iter().find(|entry| entry.word == key) {
            return Some(entry.suggestions.clone());
        }

        let mut suggestions = None;
        if self.dictionary_pause.is_none_or(|until| until <= now) {
            let result = if let Some(word) = word.as_deref() {
                self.fetch_dictionary(word)
            } else if text.chars().any(entry::is_han) {
                self.fetch_suggestion(text)
            } else if text.split_whitespace().count() <= MAX_PHRASE_WORDS {
                match self.fetch_dictionary(text) {
                    Ok(Some(result)) => Ok(Some(result)),
                    Ok(None) => self.fetch_suggestion(text),
                    Err(error) => Err(error),
                }
            } else {
                Ok(None)
            };
            match result {
                Ok(result) => suggestions = result,
                Err(error) => eprintln!("Youdao dictionary lookup failed: {error}"),
            }
        }
        if suggestions.is_none()
            && self
                .translation_pause
                .is_none_or(|until| until <= Instant::now())
        {
            match self.fetch_translation(key) {
                Ok(result) => suggestions = result,
                Err(error) => eprintln!("MyMemory translation failed: {error}"),
            }
        }
        let suggestions = suggestions?;
        if self.cache.len() == CACHE_ENTRIES {
            self.cache.pop_front();
        }
        self.cache.push_back(CachedEntry {
            word: key.to_owned(),
            suggestions: suggestions.clone(),
            expires_at: Instant::now() + CACHE_TTL,
        });
        Some(suggestions)
    }

    fn fetch_dictionary(&mut self, text: &str) -> Result<Option<Vec<String>>, String> {
        let mut response = self
            .agent
            .get(YOUDAO_DICTIONARY_URL)
            .header("User-Agent", self.user_agent.as_str())
            .query("q", text)
            .call()
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let retry_after = retry_after(response.headers());
        if status == 429 || (status == 503 && retry_after.is_some()) {
            self.dictionary_pause = Some(pause_until(retry_after));
            return Err(format!("HTTP {status}, pausing online requests"));
        }
        if !response.status().is_success() {
            return Err(format!("HTTP {status}"));
        }

        let data: DictionaryResponse = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_json()
            .map_err(|error| error.to_string())?;
        Ok(data
            .ec
            .as_ref()
            .and_then(|ec| ec.word.first())
            .and_then(dictionary_preview))
    }

    fn fetch_suggestion(&mut self, text: &str) -> Result<Option<Vec<String>>, String> {
        let pair = translation_pair(text);
        let mut response = self
            .agent
            .get(YOUDAO_SUGGEST_URL)
            .header("User-Agent", self.user_agent.as_str())
            .query("num", "5")
            .query("doctype", "json")
            .query("q", text)
            .call()
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let retry_after = retry_after(response.headers());
        if status == 429 || (status == 503 && retry_after.is_some()) {
            self.dictionary_pause = Some(pause_until(retry_after));
            return Err(format!("HTTP {status}, pausing online requests"));
        }
        if status == 404 {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!("HTTP {status}"));
        }

        let data: SuggestResponse = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_json()
            .map_err(|error| error.to_string())?;
        Ok(data
            .data
            .and_then(|data| data.entries.into_iter().next())
            .and_then(|entry| translation_preview(text, &entry.explain, pair))
            .map(|line| vec![line]))
    }

    fn fetch_translation(&mut self, text: &str) -> Result<Option<Vec<String>>, String> {
        let pair = translation_pair(text);
        let mut response = self
            .agent
            .get(TRANSLATION_URL)
            .header("User-Agent", self.user_agent.as_str())
            .query("q", text)
            .query("langpair", pair)
            .call()
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let retry_after = retry_after(response.headers());
        if status == 429 || (status == 503 && retry_after.is_some()) {
            self.translation_pause = Some(pause_until(retry_after));
        }
        if !response.status().is_success() {
            return Err(format!("MyMemory HTTP {status}"));
        }

        let data: TranslationResponse = response
            .body_mut()
            .with_config()
            .limit(512 * 1024)
            .read_json()
            .map_err(|error| error.to_string())?;
        if data.quota_finished || data.response_status == 429 {
            self.translation_pause = Some(pause_until(retry_after));
            return Err("MyMemory rate limit, pausing translation requests".into());
        }
        if data.response_status != 200 {
            return Err(format!("MyMemory API status {}", data.response_status));
        }
        Ok(data
            .response_data
            .and_then(|data| translation_preview(text, &data.translated_text, pair))
            .map(|line| vec![line]))
    }
}

fn dictionary_preview(word: &EcWord) -> Option<Vec<String>> {
    let mut lines: Vec<String> = Vec::new();
    'groups: for group in &word.trs {
        for item in &group.tr {
            for raw in definition_texts(&item.l.i) {
                let cleaned = clean_definition(raw);
                if !cleaned.chars().any(entry::is_han) {
                    continue;
                }
                for part in cleaned
                    .split(['；', ';'])
                    .map(str::trim)
                    .filter(|part| !part.is_empty() && part.chars().any(entry::is_han))
                {
                    let line = entry::shorten_width(part, MAX_SUGGESTION_WIDTH);
                    if !lines.contains(&line) {
                        lines.push(line);
                    }
                    if lines.len() == MAX_SUGGESTIONS {
                        break 'groups;
                    }
                }
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    if let Some(ipa) = pronunciation(word) {
        let budget = MAX_SUGGESTION_WIDTH.saturating_sub(entry::display_width(&ipa) + 2);
        lines[0] = format!("{ipa}  {}", entry::shorten_width(&lines[0], budget));
    }
    Some(lines)
}

fn definition_texts(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn clean_definition(text: &str) -> String {
    let decoded = text
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
        .replace("&nbsp;", " ");
    let mut cleaned = String::with_capacity(decoded.len());
    let mut in_marker = false;
    for character in decoded.chars() {
        if in_marker {
            in_marker = character != '>';
        } else if character == '<' {
            in_marker = true;
        } else {
            cleaned.push(character);
        }
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn pronunciation(word: &EcWord) -> Option<String> {
    [word.usphone.as_deref(), word.ukphone.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(|value| {
            if value.starts_with('/') || value.starts_with('[') {
                value.to_owned()
            } else {
                format!("/{value}/")
            }
        })
}

fn translation_preview(source: &str, translation: &str, pair: &str) -> Option<String> {
    let text = translation.split_whitespace().collect::<Vec<_>>().join(" ");
    let contains_target = if pair == "en|zh-CN" {
        text.chars().any(entry::is_han)
    } else {
        text.bytes().any(|byte| byte.is_ascii_alphabetic())
    };
    if !contains_target || text.eq_ignore_ascii_case(source) {
        return None;
    }
    let mut characters = text.chars();
    let mut preview: String = characters.by_ref().take(120).collect();
    if characters.next().is_some() {
        preview.push('…');
    }
    Some(preview)
}

fn translation_pair(text: &str) -> &'static str {
    if text.chars().any(entry::is_han) {
        "zh-CN|en"
    } else {
        "en|zh-CN"
    }
}

fn retry_after(headers: &ureq::http::HeaderMap) -> Option<Duration> {
    headers
        .get("retry-after")?
        .to_str()
        .ok()
        .and_then(retry_delay)
}

fn pause_until(delay: Option<Duration>) -> Instant {
    let now = Instant::now();
    delay
        .and_then(|delay| now.checked_add(delay))
        .unwrap_or(now + DEFAULT_COOLDOWN)
}

fn retry_delay(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let deadline = httpdate::parse_http_date(value).ok()?;
    Some(
        deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary(json: &str) -> Option<Vec<String>> {
        let data: DictionaryResponse = serde_json::from_str(json).expect("valid JSON");
        data.ec
            .as_ref()
            .and_then(|ec| ec.word.first())
            .and_then(dictionary_preview)
    }

    fn suggestion(json: &str, query: &str) -> Option<String> {
        let data: SuggestResponse = serde_json::from_str(json).expect("valid JSON");
        data.data
            .and_then(|data| data.entries.into_iter().next())
            .and_then(|entry| translation_preview(query, &entry.explain, translation_pair(query)))
    }

    #[test]
    fn parses_youdao_dictionary_entry() {
        let json = r#"{"ec":{"word":[{"usphone":"ˈæp(ə)l","ukphone":"ˈæp(ə)l",
            "trs":[{"tr":[{"l":{"i":["n. 苹果；苹果树；苹果公司（Apple Inc.）"]}}]}]}]}}"#;
        assert_eq!(
            dictionary(json),
            Some(vec![
                "/ˈæp(ə)l/  n. 苹果".to_owned(),
                "苹果树".to_owned(),
                "苹果公司（Apple Inc.）".to_owned(),
            ])
        );
    }

    #[test]
    fn splits_senses_into_separate_suggestion_lines() {
        let json = r#"{"ec":{"word":[{"usphone":"ˈbuːtstræp","trs":[
            {"tr":[{"l":{"i":["n. （靴筒后侧的）靴襻，拔靴带；（计）引导程序，引导装入程序，辅助程序；（统）自助法，自举法，自展"]}}]},
            {"tr":[{"l":{"i":["v. （计）启动（计算机），引导；（商）以最少资源创建或发展（企业）；<喻>依靠自身努力取得进展"]}}]}
        ]}]}}"#;
        assert_eq!(
            dictionary(json),
            Some(vec![
                "/ˈbuːtstræp/  n. （靴筒后侧的）靴襻，拔靴带".to_owned(),
                "（计）引导程序，引导装入程序，辅助程序".to_owned(),
                "（统）自助法，自举法，自展".to_owned(),
                "v. （计）启动（计算机），引导".to_owned(),
            ])
        );
    }

    #[test]
    fn keeps_pronunciation_and_shortens_oversized_first_sense() {
        let json = r#"{"ec":{"word":[{"usphone":"ˌɡʊd ˈmɔːrnɪŋ","trs":[
            {"tr":[{"l":{"i":["int. 早上好，早安：用于早晨（上午）见面时向人打招呼。"]}}]},
            {"tr":[{"l":{"i":"n. 早安，早上好：早晨见面时所说的问候语。"}}]}
        ]}]}}"#;
        let lines = dictionary(json).expect("preview");
        assert!(lines[0].starts_with("/ˌɡʊd ˈmɔːrnɪŋ/  int. 早上好"), "{:?}", lines);
        assert!(lines[0].ends_with('…'), "{:?}", lines);
        assert!(entry::display_width(&lines[0]) <= MAX_SUGGESTION_WIDTH);
        assert_eq!(
            lines[1..],
            ["n. 早安，早上好：早晨见面时所说的问候语。".to_owned()]
        );
    }

    #[test]
    fn shortens_oversized_single_sense() {
        let json = r#"{"ec":{"word":[{"trs":[{"tr":[{"l":{"i":["n. 一个非常长的释义文本没有任何分号可以断开因此只能在固定的长度位置处截断并追加省略号"]}}]}]}]}}"#;
        let lines = dictionary(json).expect("preview");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with('…'), "{:?}", lines);
        assert_eq!(entry::display_width(&lines[0]), MAX_SUGGESTION_WIDTH - 1);
    }

    #[test]
    fn skips_groups_without_chinese_senses() {
        let json = r#"{"ec":{"word":[{"usphone":"kænt","trs":[
            {"tr":[{"l":{"i":["English only"]}}]},
            {"tr":[{"l":{"i":["contr. 不能（can not）"]}}]}
        ]}]}}"#;
        assert_eq!(
            dictionary(json),
            Some(vec!["/kænt/  contr. 不能（can not）".to_owned()])
        );
    }

    #[test]
    fn missing_ec_means_word_not_found() {
        assert_eq!(dictionary("{}"), None);
        assert_eq!(dictionary(r#"{"ec":{"word":[]}}"#), None);
    }

    #[test]
    fn parses_youdao_suggest_entry() {
        let json = r#"{"result":{"msg":"success","code":200},
            "data":{"entries":[{"explain":"hello; hi","entry":"你好"}],"query":"你好"}}"#;
        assert_eq!(suggestion(json, "你好").as_deref(), Some("hello; hi"));
    }

    #[test]
    fn empty_suggest_payload_has_no_entries() {
        assert_eq!(
            suggestion(r#"{"result":{"msg":"not found","code":404},"data":{}}"#, "你好啊朋友"),
            None
        );
    }

    #[test]
    fn routes_translation_by_source_script() {
        assert_eq!(translation_pair("你好"), "zh-CN|en");
        assert_eq!(translation_pair("你好，Listary"), "zh-CN|en");
        assert_eq!(translation_pair("Good morning!"), "en|zh-CN");
    }

    #[test]
    fn translation_fallback_rejects_unchanged_words_and_accepts_target_text() {
        assert_eq!(
            translation_preview("params", "参数", "en|zh-CN").as_deref(),
            Some("参数")
        );
        assert_eq!(translation_preview("params", "PARAMS", "en|zh-CN"), None);
        assert_eq!(
            translation_preview("params", "parameters", "en|zh-CN"),
            None
        );
        assert_eq!(
            translation_preview("你好", " Hello. ", "zh-CN|en").as_deref(),
            Some("Hello.")
        );
        assert_eq!(
            translation_preview("你好，Listary", "你好，Listary", "zh-CN|en"),
            None
        );
    }
}