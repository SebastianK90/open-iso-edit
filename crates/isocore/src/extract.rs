//! Parallel extraction of tree nodes to a local folder.

use crate::copy::Handles;
use crate::error::PathCtx;
use crate::project::{NodeId, NodeKind, Project};
use crate::{Error, Progress, Result};
use rayon::prelude::*;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

/// Names come from untrusted images: never allow path traversal.
fn safe_name(n: &str) -> String {
    let s: String = n
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || (cfg!(windows) && ":*?\"<>|".contains(c)) {
                '_'
            } else {
                c
            }
        })
        .collect();
    match s.as_str() {
        "" | "." | ".." => "_".into(),
        _ if cfg!(windows) => windows_name(s),
        _ => s,
    }
}

/// Windows maps CON, NUL, COM1, LPT1… (with any extension) to devices and drops
/// trailing dots and spaces: prefix such names so we create an ordinary file.
fn windows_name(s: String) -> String {
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    };
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT");
    if device || s.ends_with(['.', ' ']) {
        format!("_{}", s.trim_end_matches(['.', ' ']))
    } else {
        s
    }
}

/// A symlink left at `path` (e.g. by an earlier extraction of a crafted image)
/// would redirect our write outside `dest`: replace it instead of following it.
fn unlink_symlink(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(path);
    }
}

/// Extract `ids` (files or whole directories) into `dest`. Returns bytes written.
pub fn extract(p: &Project, ids: &[NodeId], dest: &Path, pr: &Progress) -> Result<u64> {
    fs::create_dir_all(dest).at(dest)?;
    let mut files: Vec<(NodeId, PathBuf)> = vec![];
    let mut links: Vec<(String, PathBuf)> = vec![];
    let mut stack: Vec<(NodeId, PathBuf)> = ids
        .iter()
        .map(|&i| {
            (
                i,
                if p.nodes[i].parent.is_none() {
                    dest.to_path_buf()
                } else {
                    dest.join(safe_name(&p.nodes[i].name))
                },
            )
        })
        .collect();
    while let Some((id, path)) = stack.pop() {
        let n = &p.nodes[id];
        match n.kind {
            NodeKind::Dir => {
                unlink_symlink(&path);
                fs::create_dir_all(&path).at(&path)?;
                for &c in &n.children {
                    stack.push((c, path.join(safe_name(&p.nodes[c].name))));
                }
            }
            NodeKind::File => files.push((id, path)),
            NodeKind::Symlink => links.push((n.link_target.clone().unwrap_or_default(), path)),
        }
    }
    let total: u64 = files.iter().map(|(i, _)| p.nodes[*i].size).sum();
    pr.set_total(total);
    // Big files first so the tail of the job stays parallel.
    files.sort_by_key(|(i, _)| std::cmp::Reverse(p.nodes[*i].size));
    let img = p.image.as_deref();
    files.par_iter().try_for_each_init(
        || Handles::new(img),
        |h, (id, path)| -> Result<()> {
            pr.check()?;
            let n = &p.nodes[*id];
            unlink_symlink(path);
            let mut f = File::create(path).at(path)?;
            f.set_len(n.size).at(path)?;
            h.write_source(&n.source, n.size, &mut f, 0, pr)?;
            if n.mtime > 0 {
                let _ = f.set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(n.mtime as u64),
                );
            }
            #[cfg(unix)]
            if let Some(m) = n.mode {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(fs::Permissions::from_mode((m & 0o777) | 0o200));
            }
            Ok(())
        },
    )?;
    #[cfg(unix)]
    for (t, path) in links {
        let _ = fs::remove_file(&path);
        std::os::unix::fs::symlink(&t, &path).at(&path)?;
    }
    #[cfg(not(unix))]
    let _ = links;
    let _ = Error::Cancelled;
    Ok(total)
}

#[cfg(test)]
mod tests {
    #[test]
    fn traversal_blocked() {
        assert_eq!(super::safe_name(".."), "_");
        assert_eq!(super::safe_name("../etc"), ".._etc");
    }

    #[test]
    fn windows_device_names() {
        use super::windows_name as w;
        for n in ["CON", "nul.txt", "Com1", "LPT9.tar.gz", "aux .log", "COM¹"] {
            assert!(w(n.into()).starts_with('_'), "{n}");
        }
        assert_eq!(w("dots...".into()), "_dots");
        for n in ["CONFIG", "COM10", "console.txt", "LPT", "nullable", "a.b"] {
            assert_eq!(w(n.into()), n);
        }
    }

    #[cfg(unix)]
    #[test]
    fn no_write_through_symlink_and_no_setuid() {
        use crate::project::{Node, Project, ROOT, Source, file_node};
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("extract-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("victim"), b"keep").unwrap();
        std::os::unix::fs::symlink(d.join("victim"), d.join("out/f")).unwrap();
        let mut p = Project::new();
        let src = Source::Bytes(std::sync::Arc::from(&b"evil"[..]));
        let id = p.push(
            ROOT,
            Node {
                mode: Some(0o104755),
                ..file_node("f", 4, 0, src)
            },
        );
        super::extract(&p, &[id], &d.join("out"), &crate::Progress::default()).unwrap();
        assert_eq!(std::fs::read(d.join("victim")).unwrap(), b"keep");
        let m = std::fs::symlink_metadata(d.join("out/f")).unwrap();
        assert!(m.is_file());
        assert_eq!(m.permissions().mode() & 0o7777, 0o755);
    }
}
