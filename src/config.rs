// SPDX-License-Identifier: MIT

use std::path::Path;

use serde::Deserialize;

pub const CONFIG_FILE_NAME: &str = "config.toml";

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub dictionary_url: String,
    pub suggest_url: String,
    pub translation_url: String,
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let path = std::env::current_exe()
            .map_err(|error| format!("Cannot locate executable: {error}"))?
            .parent()
            .ok_or("Executable has no parent directory")?
            .join(CONFIG_FILE_NAME);
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "{} not found; copy config.example.toml next to the executable as {CONFIG_FILE_NAME}",
                    path.display()
                )
            } else {
                format!("Cannot read {}: {error}", path.display())
            }
        })?;
        Self::from_toml(&text).map_err(|error| format!("Invalid {}: {error}", path.display()))
    }

    fn from_toml(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("dictionary_url", &self.dictionary_url),
            ("suggest_url", &self.suggest_url),
            ("translation_url", &self.translation_url),
        ] {
            if !value.starts_with("https://") {
                return Err(format!(
                    "{name} must be an https:// URL, got {value:?}"
                ));
            }
            if value.chars().any(|character| character.is_whitespace() || character.is_control())
            {
                return Err(format!(
                    "{name} must not contain whitespace or control characters"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
        dictionary_url = "https://dict.example.com/jsonapi"
        suggest_url = "https://dict.example.com/suggest"
        translation_url = "https://translate.example.com/get"
    "#;

    #[test]
    fn parses_a_complete_config() {
        let config = Config::from_toml(VALID).expect("valid config");
        assert_eq!(config.dictionary_url, "https://dict.example.com/jsonapi");
        assert_eq!(config.suggest_url, "https://dict.example.com/suggest");
        assert_eq!(config.translation_url, "https://translate.example.com/get");
    }

    #[test]
    fn rejects_missing_fields() {
        assert!(Config::from_toml("").is_err());
        assert!(
            Config::from_toml(r#"dictionary_url = "https://dict.example.com/jsonapi""#).is_err()
        );
    }

    #[test]
    fn rejects_plain_http_and_whitespace_urls() {
        let http = VALID.replace("https://dict.example.com/jsonapi", "http://dict.example.com/jsonapi");
        assert!(Config::from_toml(&http).is_err());
        let spaced = VALID.replace("https://dict.example.com/jsonapi", "https://dict.example.com/a b");
        assert!(Config::from_toml(&spaced).is_err());
        assert!(Config::from_toml("not toml").is_err());
    }
}