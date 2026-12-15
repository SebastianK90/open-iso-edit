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
        _ => s,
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
                let _ = f.set_permissions(fs::Permissions::from_mode((m & 0o7777) | 0o200));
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
}
