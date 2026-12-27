//! English / German / Turkish UI strings. Strings live inline at the call site:
//! `tr!(lang, "Open", "Öffnen", "Aç")` keeps all languages next to each other.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    De,
    Tr,
}

impl Lang {
    pub fn detect() -> Lang {
        let v = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
            .unwrap_or_default();
        if v.to_ascii_lowercase().starts_with("de") {
            Lang::De
        } else if v.to_ascii_lowercase().starts_with("tr") {
            Lang::Tr
        } else {
            Lang::En
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::De => "de",
            Lang::Tr => "tr",
        }
    }
    pub fn from_code(s: &str) -> Option<Lang> {
        match s {
            "en" => Some(Lang::En),
            "de" => Some(Lang::De),
            "tr" => Some(Lang::Tr),
            _ => None,
        }
    }
    /// Saved choice, else the system language.
    pub fn load() -> Lang {
        config_file("lang")
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|s| Lang::from_code(s.trim()))
            .unwrap_or_else(Lang::detect)
    }
    pub fn save(self) {
        if let Some(f) = config_file("lang") {
            let _ = std::fs::create_dir_all(f.parent().unwrap());
            let _ = std::fs::write(f, self.code());
        }
    }
    pub fn pick<'a>(self, en: &'a str, de: &'a str, tr: &'a str) -> &'a str {
        match self {
            Lang::En => en,
            Lang::De => de,
            Lang::Tr => tr,
        }
    }
}

#[macro_export]
macro_rules! tr {
    ($l:expr, $en:literal, $de:literal, $tr:literal) => {
        $l.pick($en, $de, $tr)
    };
}

/// `%APPDATA%\open-iso-edit\<name>` or `$XDG_CONFIG_HOME/open-iso-edit/<name>`.
pub fn config_file(name: &str) -> Option<std::path::PathBuf> {
    let base = if cfg!(test) {
        // Tests must not touch the settings of whoever runs them.
        Some(std::env::temp_dir().join(format!("open-iso-edit-cfg-{}", std::process::id())))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(Into::into)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(Into::into)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
            })
    };
    base.map(|b: std::path::PathBuf| b.join("open-iso-edit").join(name))
}
