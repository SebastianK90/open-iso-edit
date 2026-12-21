//! Editable in-memory model of an image: a node arena plus metadata.

use crate::boot::BootEntry;
use crate::error::{PathCtx, fmt};
use crate::{Error, Progress, Result, SECTOR, iso9660, udf};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type NodeId = usize;
pub const ROOT: NodeId = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
    Symlink,
}

/// A byte range inside the backing image. `pos == SPARSE` means "zeros".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub pos: u64,
    pub len: u64,
}
pub const SPARSE: u64 = u64::MAX;

/// Caps for loading untrusted images: a crafted directory tree (overlapping or
/// self-referencing extents) must not read or allocate without bound.
/// Also reports the entry count to `pr` and stops when it is cancelled.
pub(crate) struct Budget<'a>(u64, &'a Progress);
impl<'a> Budget<'a> {
    pub(crate) fn new(pr: &'a Progress) -> Self {
        Budget(1 << 30, pr)
    }
    /// Charge `n` bytes of directory/metadata reads; also caps the node count.
    pub(crate) fn spend(&mut self, n: u64, p: &Project) -> Result<()> {
        const MAX_NODES: usize = 2_000_000;
        self.1.check()?;
        self.1
            .done
            .store(p.nodes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        match self.0.checked_sub(n) {
            Some(left) if p.nodes.len() <= MAX_NODES => {
                self.0 = left;
                Ok(())
            }
            _ => Err(fmt(
                "directory tree is too large or self-referencing (damaged image?)",
            )),
        }
    }
}

/// Where the bytes of a file come from.
#[derive(Debug, Clone)]
pub enum Source {
    None,
    Image(Vec<Extent>),
    Local(PathBuf),
    Bytes(Arc<[u8]>),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub parent: Option<NodeId>,
    pub kind: NodeKind,
    pub size: u64,
    /// Unix seconds.
    pub mtime: i64,
    /// POSIX mode bits (Rock Ridge / UDF), if known.
    pub mode: Option<u32>,
    pub children: Vec<NodeId>,
    pub source: Source,
    pub link_target: Option<String>,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }
}

#[derive(Debug, Clone, Default)]
pub struct ImageInfo {
    pub file_size: u64,
    pub block_count: u64,
    pub system_id: String,
    pub volume_id: String,
    pub volume_set: String,
    pub publisher: String,
    pub preparer: String,
    pub application: String,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    /// Detected file systems, e.g. ["ISO 9660", "Joliet", "Rock Ridge", "UDF 2.01"].
    pub filesystems: Vec<String>,
    /// Which file system the tree was loaded from.
    pub tree_source: String,
    /// Image carries an MBR/GPT (isohybrid) that makes it bootable from USB.
    pub hybrid: bool,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub nodes: Vec<Node>,
    /// Backing image for `Source::Image` extents.
    pub image: Option<PathBuf>,
    pub info: ImageInfo,
    pub volume_label: String,
    pub boot: Vec<BootEntry>,
    /// Tree file that holds the El Torito catalog (e.g. `isolinux/boot.cat`); regenerated on write.
    pub boot_catalog: Option<NodeId>,
    pub dirty: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

impl Default for Project {
    fn default() -> Self {
        Self::new()
    }
}

impl Project {
    pub fn new() -> Self {
        let now = crate::time::now();
        Project {
            nodes: vec![Node {
                name: String::new(),
                parent: None,
                kind: NodeKind::Dir,
                size: 0,
                mtime: now,
                mode: None,
                children: vec![],
                source: Source::None,
                link_target: None,
            }],
            image: None,
            info: ImageInfo {
                tree_source: "New project".into(),
                ..Default::default()
            },
            volume_label: "NEW_DISC".into(),
            boot: vec![],
            boot_catalog: None,
            dirty: false,
        }
    }

    /// Open an ISO/UDF image. Only metadata is read; file data stays in place.
    pub fn open(path: &Path) -> Result<Project> {
        Self::open_with(path, &Progress::default())
    }

    /// Like [`Project::open`]; `pr` counts entries (the total is unknown) and can cancel.
    pub fn open_with(path: &Path, pr: &Progress) -> Result<Project> {
        let f = File::open(path).at(path)?;
        let file_size = f.metadata()?.len();
        if file_size < 17 * SECTOR {
            return Err(fmt("file is too small to be a disc image"));
        }
        let mut p = Project::new();
        p.image = Some(path.to_path_buf());
        p.info = ImageInfo {
            file_size,
            tree_source: String::new(),
            ..Default::default()
        };

        let vds = iso9660::read_descriptors(&f)?;
        let mut has_tree = false;
        let mut lba_map = HashMap::new();

        // Prefer UDF when present: on many images (e.g. Windows installers) the
        // ISO 9660 tree is only a stub. A Rock Ridge tree wins: it keeps POSIX
        // modes and symlinks that a UDF bridge leaves out.
        let rr = match &vds.pvd {
            Some(pvd) => iso9660::has_rock_ridge(&f, pvd)?,
            None => false,
        };
        if vds.udf && !rr {
            match udf::load(&f, &mut p, &mut lba_map, pr) {
                Ok(ver) => {
                    p.info.filesystems.push(format!("UDF {ver}"));
                    p.info.tree_source = format!("UDF {ver}");
                    has_tree = true;
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => {
                    // Drop the partly loaded UDF tree so the ISO 9660 fallback starts clean.
                    p.nodes.truncate(1);
                    p.nodes[ROOT].children.clear();
                    p.volume_label = Project::new().volume_label;
                    lba_map.clear();
                    p.info.filesystems.push(format!("UDF (unreadable: {e})"))
                }
            }
        }
        if vds.udf && rr {
            p.info.filesystems.push("UDF".into());
        }
        if let Some(pvd) = &vds.pvd {
            iso9660::fill_info(pvd, &mut p.info);
            p.info.filesystems.insert(0, "ISO 9660".into());
            if vds.joliet.is_some() {
                p.info.filesystems.insert(1, "Joliet".into());
            }
            if rr {
                p.info.filesystems.insert(1, "Rock Ridge".into());
            }
            if !has_tree {
                // Rock Ridge carries POSIX names; Joliet carries Unicode names.
                let (vd, mode, label) = match (&vds.joliet, rr) {
                    (_, true) => (pvd, iso9660::Names::RockRidge, "ISO 9660 + Rock Ridge"),
                    (Some(j), false) => (j, iso9660::Names::Joliet, "Joliet"),
                    (None, false) => (pvd, iso9660::Names::Plain, "ISO 9660"),
                };
                iso9660::load_tree(&f, vd, mode, &mut p, &mut lba_map, pr)?;
                p.info.tree_source = label.into();
                has_tree = true;
            }
        }
        if !has_tree {
            return Err(fmt("no ISO 9660 or UDF file system found"));
        }
        if p.info.block_count == 0 {
            p.info.block_count = file_size / SECTOR;
        }
        if p.volume_label.is_empty() || p.volume_label == "NEW_DISC" {
            p.volume_label = p.info.volume_id.clone();
        }
        if let Some(cat) = vds.boot_catalog {
            match crate::boot::read_catalog(&f, cat, &lba_map) {
                Ok(b) => {
                    if !b.is_empty() {
                        p.info.filesystems.push("El Torito".into());
                    }
                    p.boot = b;
                    p.boot_catalog = lba_map.get(&(cat as u64 * SECTOR)).copied();
                }
                Err(e) => p.info.filesystems.push(format!("El Torito (broken: {e})")),
            }
        }
        p.info.hybrid = crate::boot::has_mbr(&f)?;
        p.dirty = false;
        Ok(p)
    }

    pub fn push(&mut self, parent: NodeId, node: Node) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: Some(parent),
            ..node
        });
        self.nodes[parent].children.push(id);
        id
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub fn path(&self, mut id: NodeId) -> String {
        let mut parts = vec![];
        while let Some(p) = self.nodes[id].parent {
            parts.push(self.nodes[id].name.as_str());
            id = p;
        }
        parts.reverse();
        format!("/{}", parts.join("/"))
    }

    pub fn ancestors(&self, mut id: NodeId) -> Vec<NodeId> {
        let mut v = vec![id];
        while let Some(p) = self.nodes[id].parent {
            v.push(p);
            id = p;
        }
        v.reverse();
        v
    }

    pub fn child_named(&self, dir: NodeId, name: &str) -> Option<NodeId> {
        self.nodes[dir]
            .children
            .iter()
            .copied()
            .find(|&c| self.nodes[c].name == name)
    }

    /// Children sorted: directories first, then case-insensitive by name.
    pub fn sorted_children(&self, dir: NodeId) -> Vec<NodeId> {
        let mut v = self.nodes[dir].children.clone();
        v.sort_by_cached_key(|&c| (!self.nodes[c].is_dir(), self.nodes[c].name.to_lowercase()));
        v
    }

    pub fn stats(&self, id: NodeId) -> Stats {
        let mut s = Stats::default();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let node = &self.nodes[n];
            if node.is_dir() {
                if n != id {
                    s.dirs += 1;
                }
                stack.extend(&node.children);
            } else {
                s.files += 1;
                s.bytes += node.size;
            }
        }
        s
    }

    /// Recursively collect `id` and all descendants.
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = vec![];
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.nodes[n].children.iter().rev());
        }
        out
    }

    fn check_name(&self, dir: NodeId, name: &str, except: Option<NodeId>) -> Result<()> {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\0')
        {
            return Err(Error::Invalid(format!("invalid name: {name:?}")));
        }
        if name.len() > 255 {
            return Err(Error::Invalid("name longer than 255 bytes".into()));
        }
        if let Some(c) = self.child_named(dir, name)
            && Some(c) != except
        {
            return Err(Error::Invalid(format!("\"{name}\" already exists")));
        }
        Ok(())
    }

    pub fn new_dir(&mut self, parent: NodeId, name: &str) -> Result<NodeId> {
        self.check_name(parent, name, None)?;
        self.dirty = true;
        Ok(self.push(parent, dir_node(name, crate::time::now())))
    }

    pub fn rename(&mut self, id: NodeId, name: &str) -> Result<()> {
        let parent = self.nodes[id]
            .parent
            .ok_or_else(|| Error::Invalid("cannot rename root".into()))?;
        self.check_name(parent, name, Some(id))?;
        self.nodes[id].name = name.to_string();
        self.dirty = true;
        Ok(())
    }

    /// Detach a node from its parent. Boot entries pointing into it are dropped.
    pub fn remove(&mut self, id: NodeId) {
        let Some(parent) = self.nodes[id].parent else {
            return;
        };
        self.nodes[parent].children.retain(|&c| c != id);
        self.nodes[id].parent = None;
        let gone: std::collections::HashSet<_> = self.subtree(id).into_iter().collect();
        self.boot
            .retain(|b| !matches!(b.image, crate::boot::BootImage::Node(n) if gone.contains(&n)));
        if self.boot_catalog.is_some_and(|c| gone.contains(&c)) {
            self.boot_catalog = None;
        }
        self.dirty = true;
    }

    /// Add a local file or directory (recursively). Existing entries with the same
    /// name are replaced. Returns the new node.
    pub fn add_local(&mut self, parent: NodeId, path: &Path) -> Result<NodeId> {
        self.add_local_with(parent, path, &Progress::default())
    }

    /// Like [`Project::add_local`]; `pr` counts entries (the total is unknown) and can
    /// cancel, which leaves what was added so far.
    pub fn add_local_with(&mut self, parent: NodeId, path: &Path, pr: &Progress) -> Result<NodeId> {
        pr.check()?;
        pr.add(1);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Invalid(format!("unsupported file name: {}", path.display())))?
            .to_string();
        if let Some(old) = self.child_named(parent, &name) {
            if self.nodes[old].is_dir() && path.is_dir() {
                // Merge directories.
                for e in std::fs::read_dir(path).at(path)? {
                    self.add_local_with(old, &e?.path(), pr)?;
                }
                return Ok(old);
            }
            self.remove(old);
        }
        let md = std::fs::symlink_metadata(path).at(path)?;
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or_else(crate::time::now);
        #[cfg(unix)]
        let mode = Some(std::os::unix::fs::PermissionsExt::mode(&md.permissions()));
        #[cfg(not(unix))]
        let mode = None;
        self.dirty = true;
        if md.is_symlink() {
            let target = std::fs::read_link(path)
                .at(path)?
                .to_string_lossy()
                .into_owned();
            return Ok(self.push(
                parent,
                Node {
                    kind: NodeKind::Symlink,
                    link_target: Some(target),
                    mode,
                    ..file_node(&name, 0, mtime, Source::None)
                },
            ));
        }
        if md.is_dir() {
            let id = self.push(
                parent,
                Node {
                    mode,
                    ..dir_node(&name, mtime)
                },
            );
            let mut entries: Vec<_> = std::fs::read_dir(path)
                .at(path)?
                .collect::<Result<_, _>>()?;
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                self.add_local_with(id, &e.path(), pr)?;
            }
            return Ok(id);
        }
        Ok(self.push(
            parent,
            Node {
                mode,
                ..file_node(&name, md.len(), mtime, Source::Local(path.into()))
            },
        ))
    }

    /// Build a project from a folder: its contents become the image root.
    pub fn from_folder(dir: &Path) -> Result<Project> {
        Self::from_folder_with(dir, &Progress::default())
    }

    /// Like [`Project::from_folder`] with progress, see [`Project::add_local_with`].
    pub fn from_folder_with(dir: &Path, pr: &Progress) -> Result<Project> {
        let mut p = Project::new();
        let mut entries: Vec<_> = std::fs::read_dir(dir).at(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            p.add_local_with(ROOT, &e.path(), pr)?;
        }
        if let Some(n) = dir.file_name().and_then(|n| n.to_str()) {
            p.volume_label = n.chars().take(32).collect();
        }
        p.info.tree_source = "Folder".into();
        Ok(p)
    }
}

pub fn dir_node(name: &str, mtime: i64) -> Node {
    Node {
        name: name.into(),
        parent: None,
        kind: NodeKind::Dir,
        size: 0,
        mtime,
        mode: None,
        children: vec![],
        source: Source::None,
        link_target: None,
    }
}

pub fn file_node(name: &str, size: u64, mtime: i64, source: Source) -> Node {
    Node {
        kind: NodeKind::File,
        size,
        source,
        ..dir_node(name, mtime)
    }
}
