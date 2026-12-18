// SPDX-License-Identifier: MIT

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod autostart;
mod config;
mod entry;
mod online;
#[cfg(windows)]
mod tray;

use std::env;
use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use tiny_http::{Header, Method, Request, Response, Server};

const DEFAULT_PORT: u16 = 8765;
const DEBOUNCE: Duration = Duration::from_millis(300);
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_TARGET_BYTES: usize = 2048;
const MAX_QUERY_BYTES: usize = 500;
const USAGE: &str = concat!(
    "Usage: ",
    env!("CARGO_PKG_NAME"),
    " [--port PORT] [--demo]\n\
    --port PORT   Listen on 127.0.0.1 at PORT (default: 8765)\n\
    --demo        Serve fixed apple and 你好 examples without network access\n\
    config.toml   Required file next to the executable: dictionary_url, suggest_url,\n\
    \x20             translation_url (https only)\n\
    LISTARY_TRANS_CONTACT  Public project URL or email for the upstream User-Agent"
);

fn main() -> ExitCode {
    #[cfg(windows)]
    tray::set_ui_dpi_awareness();

    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            #[cfg(windows)]
            tray::report_error(&error);
            #[cfg(not(windows))]
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut port = DEFAULT_PORT;
    let mut demo = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                #[cfg(windows)]
                tray::attach_help_console();
                println!("{USAGE}");
                return Ok(());
            }
            "--port" => {
                port = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .filter(|value| *value != 0)
                    .ok_or("--port requires a number from 1 to 65535")?;
            }
            "--demo" => demo = true,
            _ => return Err(format!("Unknown argument {arg}\n{USAGE}")),
        }
    }

    let address = format!("127.0.0.1:{port}");
    let server =
        Server::http(&address).map_err(|error| format!("Cannot listen on {address}: {error}"))?;
    let base_url = format!("http://{address}/suggest?q={{query}}");
    eprintln!("Listary suggestion URL: {base_url}");
    if demo {
        eprintln!("Demo mode: apple and 你好 have fixed results.");
        run_service(server, |text| {
            if text.eq_ignore_ascii_case("apple") {
                Some(vec!["/ˈæp(ə)l/  名词 苹果（水果）".to_owned()])
            } else {
                (text == "你好").then(|| vec!["Hello".to_owned()])
            }
        })
    } else {
        let contact = env::var("LISTARY_TRANS_CONTACT").ok();
        let config = config::Config::load()?;
        let mut online = online::OnlineLookup::new(contact.as_deref(), config)?;
        run_service(server, move |query| online.lookup(query))
    }
    .map_err(|error| format!("Suggestion server failed: {error}"))
}

fn run_service(
    server: Server,
    lookup: impl FnMut(&str) -> Option<Vec<String>> + Send + 'static,
) -> io::Result<()> {
    #[cfg(windows)]
    {
        let port = server
            .server_addr()
            .to_ip()
            .ok_or_else(|| io::Error::other("expected a TCP listener"))?
            .port();
        tray::run(port, move || serve(&server, lookup))
    }

    #[cfg(not(windows))]
    {
        serve(&server, lookup)
    }
}

struct Query {
    request: Request,
    original: String,
    text: String,
    id: u64,
    ready_at: Option<Instant>,
}

fn serve(
    server: &Server,
    mut lookup: impl FnMut(&str) -> Option<Vec<String>> + Send + 'static,
) -> io::Result<()> {
    let (job_tx, job_rx) = mpsc::sync_channel::<(u64, String)>(1);
    let (result_tx, result_rx) = mpsc::channel();
    thread::Builder::new()
        .name("lookup".into())
        .spawn(move || {
            while let Ok((id, text)) = job_rx.recv() {
                if result_tx.send((id, lookup(&text))).is_err() {
                    break;
                }
            }
        })?;

    let mut current: Option<Query> = None;
    let mut next_id = 0;
    let mut busy = false;
    loop {
        let request = if busy {
            server.recv_timeout(WORKER_POLL_INTERVAL)?
        } else if let Some(ready_at) = current.as_ref().and_then(|query| query.ready_at) {
            server.recv_timeout(ready_at.saturating_duration_since(Instant::now()))?
        } else {
            Some(server.recv()?)
        };

        if let Some(request) = request {
            accept_request(request, &mut current, &mut next_id);
        }

        match result_rx.try_recv() {
            Ok((id, result)) => {
                busy = false;
                if current.as_ref().is_some_and(|query| query.id == id) {
                    let query = current.take().expect("matching request");
                    respond(query.request, &query.original, result.as_deref());
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                return Err(io::Error::other("lookup worker stopped"));
            }
        }

        if !busy
            && let Some(query) = current.as_mut()
            && query
                .ready_at
                .is_some_and(|ready_at| ready_at <= Instant::now())
        {
            job_tx
                .send((query.id, std::mem::take(&mut query.text)))
                .map_err(|_| io::Error::other("lookup worker stopped"))?;
            query.ready_at = None;
            busy = true;
        }
    }
}

fn accept_request(request: Request, current: &mut Option<Query>, next_id: &mut u64) {
    let url = request.url();
    if url.len() > MAX_TARGET_BYTES {
        let _ = request.respond(Response::empty(414));
        return;
    }
    let (path, params) = url.split_once('?').unwrap_or((url, ""));
    if path != "/suggest" {
        let _ = request.respond(Response::empty(404));
        return;
    }
    if request.method() != &Method::Get {
        let _ = request.respond(Response::empty(405).with_header(header("Allow", "GET")));
        return;
    }

    let original = form_urlencoded::parse(params.as_bytes())
        .find(|(key, _)| key == "q")
        .map_or_else(String::new, |(_, value)| value.into_owned());
    if let Some(previous) = current.take() {
        respond(previous.request, &previous.original, None);
    }
    if let Some(text) = supported_text(&original) {
        let text = text.to_owned();
        *next_id = next_id.wrapping_add(1);
        *current = Some(Query {
            request,
            original,
            text,
            id: *next_id,
            ready_at: Some(Instant::now() + DEBOUNCE),
        });
    } else {
        respond(request, &original, None);
    }
}

fn supported_text(query: &str) -> Option<&str> {
    let text = query.trim();
    (text.len() <= MAX_QUERY_BYTES
        && !text.chars().any(char::is_control)
        && text
            .chars()
            .any(|character| character.is_ascii_alphabetic() || entry::is_han(character)))
    .then_some(text)
}

fn normalized_word(query: &str) -> Option<String> {
    let word = query.trim();
    if word.is_empty()
        || word.len() > 64
        || !word
            .split(['-', '\''])
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphabetic()))
    {
        return None;
    }
    Some(word.to_ascii_lowercase())
}

fn respond(request: Request, original: &str, result: Option<&[String]>) {
    // The original query is already the first OpenSearch item; each suggestion
    // is one short sense so Listary can show several complete lines.
    let suggestions: &[String] = result.unwrap_or_default();
    let body = serde_json::to_vec(&(original, suggestions)).expect("strings serialize");
    let response = Response::from_data(body)
        .with_header(header("Content-Type", "application/json; charset=utf-8"))
        .with_header(header("Cache-Control", "no-store"));
    let _ = request.respond(response);
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).expect("valid static HTTP header")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_only_single_english_words() {
        assert_eq!(normalized_word(" APPLE ").as_deref(), Some("apple"));
        assert_eq!(normalized_word("Make-Up").as_deref(), Some("make-up"));
        assert_eq!(normalized_word("Can't").as_deref(), Some("can't"));
        for invalid in ["", " ", "two words", "apple/pear", "æ", "-word", "a--b"] {
            assert_eq!(normalized_word(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn accepts_short_chinese_and_english_text() {
        assert_eq!(supported_text(" 你好 "), Some("你好"));
        assert_eq!(supported_text("good morning!"), Some("good morning!"));
        assert_eq!(supported_text(&"你".repeat(167)), None);
        assert_eq!(supported_text(" \t "), None);
        assert_eq!(supported_text("!?"), None);
    }
}
