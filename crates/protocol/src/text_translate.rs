//! ADR0572: translating notepad text with a saved model configuration (Desktop only).
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

/// Longest text accepted by one translation, in characters.
pub const TRANSLATE_MAX_CHARS: usize = 8_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum TranslateLanguage {
    #[serde(rename = "zh-CN")]
    SimplifiedChinese,
    #[serde(rename = "zh-TW")]
    TraditionalChinese,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "ko")]
    Korean,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "de")]
    German,
    #[serde(rename = "es")]
    Spanish,
    #[serde(rename = "pt")]
    Portuguese,
    #[serde(rename = "ru")]
    Russian,
}

impl TranslateLanguage {
    /// English name used in the model instructions.
    #[must_use]
    pub const fn english_name(self) -> &'static str {
        match self {
            Self::SimplifiedChinese => "Simplified Chinese",
            Self::TraditionalChinese => "Traditional Chinese",
            Self::English => "English",
            Self::Japanese => "Japanese",
            Self::Korean => "Korean",
            Self::French => "French",
            Self::German => "German",
            Self::Spanish => "Spanish",
            Self::Portuguese => "Portuguese",
            Self::Russian => "Russian",
        }
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextTranslateRequest {
    pub config_id: Uuid,
    pub language: TranslateLanguage,
    pub text: String,
    /// ADR0573: text selected in a terminal, whose programs hard-wrap sentences across lines.
    #[serde(default)]
    pub wrapped: bool,
}

impl fmt::Debug for TextTranslateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextTranslateRequest")
            .field("config_id", &self.config_id)
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranslateFailure {
    ConfigMissing,
    /// No direct API address, key and model can be read from the configuration.
    ConfigUnsupported,
    Busy,
    Timeout,
    Unreachable,
    /// The model service answered with an error status.
    Rejected,
    /// The answer hit the output limit; partial text is never returned.
    Truncated,
    /// The answer held no readable text.
    Unreadable,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TextTranslateResult {
    Translated {
        text: String,
    },
    Failed {
        reason: TranslateFailure,
        http_status: Option<u16>,
    },
}

impl fmt::Debug for TextTranslateResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Translated { .. } => f.write_str("Translated([REDACTED])"),
            Self::Failed {
                reason,
                http_status,
            } => f
                .debug_struct("Failed")
                .field("reason", reason)
                .field("http_status", http_status)
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_accept_listed_languages_only_and_debug_hides_text() {
        let value = |language: &str| serde_json::json!({"config_id": Uuid::new_v4(), "language": language, "text": "private draft"});
        let request: TextTranslateRequest = serde_json::from_value(value("zh-CN")).unwrap();
        assert_eq!(request.language, TranslateLanguage::SimplifiedChinese);
        assert!(!request.wrapped);
        assert!(!format!("{request:?}").contains("private"));
        assert!(serde_json::from_value::<TextTranslateRequest>(value("xx")).is_err());
        let done = TextTranslateResult::Translated {
            text: "private answer".into(),
        };
        assert!(!format!("{done:?}").contains("private"));
    }
}
