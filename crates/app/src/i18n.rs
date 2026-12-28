//! The UI languages. The texts themselves are in `strings.rs`.

/// The order of the languages in the menu and in every row of `strings.rs`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Cs,
    De,
    Es,
    It,
    Tr,
    Ja,
}

impl Lang {
    pub const ALL: [Lang; 7] = [
        Lang::En,
        Lang::Cs,
        Lang::De,
        Lang::Es,
        Lang::It,
        Lang::Tr,
        Lang::Ja,
    ];

    pub fn detect() -> Lang {
        let v = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let found = Lang::ALL.into_iter().find(|l| v.starts_with(l.code()));
        found.unwrap_or(Lang::En)
    }
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Cs => "cs",
            Lang::De => "de",
            Lang::Es => "es",
            Lang::It => "it",
            Lang::Tr => "tr",
            Lang::Ja => "ja",
        }
    }
    /// The language's name in that language, for the menu.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Cs => "Čeština",
            Lang::De => "Deutsch",
            Lang::Es => "Español",
            Lang::It => "Italiano",
            Lang::Tr => "Türkçe",
            Lang::Ja => "日本語",
        }
    }
    pub fn from_code(s: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.code() == s)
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
}

/// All translations of an English text. Unknown texts do not compile.
#[macro_export]
macro_rules! row {
    ($en:literal) => {{
        const ROW: &$crate::strings::Row = $crate::strings::row($en);
        ROW
    }};
}

/// `tr!(lang, "Open")`, or `tr!(lang, "{} files", 3)` for a text with a value in it.
#[macro_export]
macro_rules! tr {
    ($l:expr, $en:literal) => {
        $crate::row!($en)[$l as usize]
    };
    ($l:expr, $en:literal, $value:expr) => {
        $crate::row!($en)[$l as usize].replace("{}", &$value.to_string())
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
