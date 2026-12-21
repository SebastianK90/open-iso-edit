//! Recently opened images: one absolute path per line in the config folder, newest first.

use std::path::{Path, PathBuf};

const MAX: usize = 10;

pub fn load() -> Vec<PathBuf> {
    crate::i18n::config_file("recent")
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|s| s.lines().take(MAX).map(Into::into).collect())
        .unwrap_or_default()
}

/// Put `path` on top. Re-reads the file first, so a second window's entries are kept.
pub fn add(path: &Path) -> Vec<PathBuf> {
    let v = push(load(), path);
    save(&v);
    v
}

pub fn save(v: &[PathBuf]) {
    if let Some(f) = crate::i18n::config_file("recent") {
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let lines: Vec<_> = v.iter().filter_map(|p| p.to_str()).collect();
        let _ = std::fs::write(f, lines.join("\n"));
    }
}

fn push(mut v: Vec<PathBuf>, path: &Path) -> Vec<PathBuf> {
    let Ok(path) = std::path::absolute(path) else {
        return v;
    };
    // Names that don't survive the line-based text file are left out.
    if path.to_str().is_none_or(|s| s.contains(['\n', '\r'])) {
        return v;
    }
    v.retain(|p| *p != path);
    v.insert(0, path);
    v.truncate(MAX);
    v
}

#[test]
fn newest_first_unique_and_capped() {
    let abs = |s: &str| std::path::absolute(s).unwrap();
    let mut v = vec![];
    for i in 0..12 {
        v = push(v, Path::new(&format!("{i}.iso")));
    }
    assert_eq!(v.len(), MAX);
    v = push(v, Path::new("5.iso"));
    assert_eq!(v.len(), MAX);
    assert_eq!(v[..2], [abs("5.iso"), abs("11.iso")]);
    assert_eq!(push(v.clone(), Path::new("a\nb.iso")), v);
}
