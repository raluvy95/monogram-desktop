use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};

pub const PREF_KEY: &str = "translation_provider";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    LibreTranslate,
    Google,
}

impl Provider {
    pub fn from_pref(value: &str) -> Self {
        match value {
            "google" => Self::Google,
            _ => Self::LibreTranslate,
        }
    }

    pub fn pref_value(self) -> &'static str {
        match self {
            Self::LibreTranslate => "libretranslate",
            Self::Google => "google",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::LibreTranslate => "LibreTranslate",
            Self::Google => "Google Translate",
        }
    }
}

pub fn translate_url(provider: Provider, text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let encoded = utf8_percent_encode(text, NON_ALPHANUMERIC).to_string();
    Some(match provider {
        Provider::LibreTranslate => {
            format!("https://libretranslate.com/?source=auto&target=en#q={encoded}")
        }
        Provider::Google => {
            format!("https://translate.google.com/?sl=auto&tl=en&text={encoded}")
        }
    })
}

pub fn launch(provider: Provider, text: &str) -> Result<(), &'static str> {
    let Some(url) = translate_url(provider, text) else {
        return Err("There is no text to translate");
    };
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|_| "Could not open the translation service")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libretranslate_url_uses_auto_source_and_english_target() {
        assert_eq!(
            translate_url(Provider::LibreTranslate, "cum sunteți fraților"),
            Some("https://libretranslate.com/?source=auto&target=en#q=cum%20sunte%C8%9Bi%20fra%C8%9Bilor".into())
        );
    }

    #[test]
    fn google_url_uses_auto_source_and_english_target() {
        assert_eq!(
            translate_url(Provider::Google, "hello world"),
            Some("https://translate.google.com/?sl=auto&tl=en&text=hello%20world".into())
        );
    }

    #[test]
    fn empty_text_has_no_translation_url() {
        assert!(translate_url(Provider::LibreTranslate, " \n ").is_none());
    }

    #[test]
    fn unknown_provider_falls_back_to_libretranslate() {
        assert_eq!(Provider::from_pref("unknown"), Provider::LibreTranslate);
        assert_eq!(Provider::LibreTranslate.pref_value(), "libretranslate");
        assert_eq!(Provider::Google.pref_value(), "google");
    }
}
