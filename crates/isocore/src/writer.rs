//! ISO 9660 (level 3) + Joliet + Rock Ridge (RRIP 1.12) + UDF 1.02 bridge writer.
//!
//! Layout is computed up front, then metadata is written in one go and file
//! data is copied in parallel with positional writes (in-kernel copies where possible).

use crate::boot::{self, BootImage};
use crate::copy::{Handles, read_source, write_all_at};
use crate::error::PathCtx;
use crate::project::{NodeId, NodeKind, Project, ROOT, Source};
use crate::{Error, Progress, Result, SECTOR, time, udfw};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

const SS: usize = SECTOR as usize;
/// Largest extent that is a multiple of the sector size and fits in 32 bits.
const MAX_EXTENT: u64 = 0xFFFF_F800;

#[derive(Debug, Clone, Copy)]
pub struct WriteOptions {
    pub joliet: bool,
    pub rock_ridge: bool,
}
impl Default for WriteOptions {
    fn default() -> Self {
        WriteOptions {
            joliet: true,
            rock_ridge: true,
        }
    }
}

fn both16(v: u16) -> [u8; 4] {
    let (l, b) = (v.to_le_bytes(), v.to_be_bytes());
    [l[0], l[1], b[0], b[1]]
}
fn both32(v: u32) -> [u8; 8] {
    let (l, b) = (v.to_le_bytes(), v.to_be_bytes());
    [l[0], l[1], l[2], l[3], b[0], b[1], b[2], b[3]]
}
fn date7(ts: i64) -> [u8; 7] {
    let (y, m, d, h, mi, s) = time::civil(ts.clamp(-2208988800, 5992041599));
    [
        (y - 1900).clamp(0, 255) as u8,
        m as u8,
        d as u8,
        h as u8,
        mi as u8,
        s as u8,
        0,
    ]
}
fn dec17(ts: i64) -> [u8; 17] {
    let (y, m, d, h, mi, s) = time::civil(ts.clamp(0, 253402300799));
    let mut o = [0u8; 17];
    o[..16].copy_from_slice(format!("{y:04}{m:02}{d:02}{h:02}{mi:02}{s:02}00").as_bytes());
    o
}
const NO_DATE: [u8; 17] = *b"0000000000000000\0";

fn iso_chars(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .take(max)
        .collect()
}

/// ISO 9660 level-2 style identifier ("NAME.EXT;1" for files, "NAME" for dirs).
fn iso_id(name: &str, dir: bool, n: usize) -> Vec<u8> {
    let sfx = if n == 0 {
        String::new()
    } else {
        format!("~{n}")
    };
    if dir {
        let mut b = iso_chars(name, 31 - sfx.len());
        if b.is_empty() {
            b.push('_');
        }
        return (b + &sfx).into_bytes();
    }
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, iso_chars(e, 10)),
        _ => (name, String::new()),
    };
    let mut b = iso_chars(base, 30 - 1 - ext.len() - sfx.len());
    if b.is_empty() {
        b.push('_');
    }
    format!("{b}{sfx}.{ext};1").into_bytes()
}

/// First `id(k)` not in `used`, starting at the suffix where this name's base last stopped.
fn unique(
    used: &mut HashSet<Vec<u8>>,
    next: &mut HashMap<Vec<u8>, usize>,
    id: impl Fn(usize) -> Vec<u8>,
) -> Vec<u8> {
    let base = id(0);
    let mut k = next.get(&base).copied().unwrap_or(0);
    loop {
        let cand = id(k);
        k += 1;
        if used.insert(cand.clone()) {
            next.insert(base, k);
            return cand;
        }
    }
}

fn joliet_id(name: &str, n: usize) -> Vec<u8> {
    let sfx: Vec<u16> = if n == 0 {
        vec![]
    } else {
        format!("~{n}").encode_utf16().collect()
    };
    let mut u: Vec<u16> = name
        .chars()
        .map(|c| match c {
            '*' | '/' | ':' | ';' | '?' | '\\' => '_' as u16,
            c if (c as u32) < 0x20 || (c as u32) > 0xFFFF => '_' as u16,
            c => c as u16,
        })
        .collect();
    u.truncate(64 - sfx.len());
    u.extend(sfx);
    u.iter().flat_map(|c| c.to_be_bytes()).collect()
}

fn joliet_str(s: &str, bytes: usize) -> Vec<u8> {
    let mut v: Vec<u8> = s
        .encode_utf16()
        .take(bytes / 2)
        .flat_map(|c| c.to_be_bytes())
        .collect();
    while v.len() + 1 < bytes {
        v.extend([0x00, 0x20]);
    }
    v.resize(bytes, 0);
    v
}

fn pad(dst: &mut [u8], s: &str) {
    dst.fill(b' ');
    let b = s.as_bytes();
    let n = b.len().min(dst.len());
    dst[..n].copy_from_slice(&b[..n]);
}

// ---- Rock Ridge ----------------------------------------------------------

fn rr_px(mode: u32, nlink: u32, ino: u32) -> Vec<u8> {
    let mut e = vec![b'P', b'X', 44, 1];
    e.extend(both32(mode));
    e.extend(both32(nlink));
    e.extend(both32(0));
    e.extend(both32(0));
    e.extend(both32(ino));
    e
}
fn rr_tf(ts: i64) -> Vec<u8> {
    let mut e = vec![b'T', b'F', 26, 1, 0x0E];
    for _ in 0..3 {
        e.extend(date7(ts));
    }
    e
}
fn rr_nm(name: &str) -> Vec<Vec<u8>> {
    let b = name.as_bytes();
    let chunks: Vec<&[u8]> = b.chunks(250).collect();
    chunks
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut e = vec![
                b'N',
                b'M',
                (5 + c.len()) as u8,
                1,
                (i + 1 < chunks.len()) as u8,
            ];
            e.extend_from_slice(c);
            e
        })
        .collect()
}
fn rr_sl(target: &str) -> Vec<Vec<u8>> {
    // Component records: (flags, content)
    let mut comps: Vec<(u8, &[u8])> = vec![];
    if target.starts_with('/') {
        comps.push((0x08, &[]));
    }
    for part in target.split('/').filter(|p| !p.is_empty()) {
        match part {
            "." => comps.push((0x02, &[])),
            ".." => comps.push((0x04, &[])),
            p => {
                let ch: Vec<&[u8]> = p.as_bytes().chunks(240).collect();
                for (i, c) in ch.iter().enumerate() {
                    comps.push(((i + 1 < ch.len()) as u8, c));
                }
            }
        }
    }
    let mut out: Vec<Vec<u8>> = vec![];
    let mut cur = vec![b'S', b'L', 0, 1, 0];
    for (f, c) in comps {
        if cur.len() + 2 + c.len() > 250 {
            cur[4] = 1;
            out.push(std::mem::replace(&mut cur, vec![b'S', b'L', 0, 1, 0]));
        }
        cur.push(f);
        cur.push(c.len() as u8);
        cur.extend_from_slice(c);
    }
    out.push(cur);
    for e in &mut out {
        e[2] = e.len() as u8;
    }
    out
}
fn rr_ce(lba: u32, off: u32, len: u32) -> Vec<u8> {
    let mut e = vec![b'C', b'E', 28, 1];
    e.extend(both32(lba));
    e.extend(both32(off));
    e.extend(both32(len));
    e
}
fn rr_er() -> Vec<u8> {
    let id = b"RRIP_1991A";
    let des =
        b"THE ROCK RIDGE INTERCHANGE PROTOCOL PROVIDES SUPPORT FOR POSIX FILE SYSTEM SEMANTICS";
    let src = b"PLEASE CONTACT DISC PUBLISHER FOR SPECIFICATION SOURCE.  SEE PUBLISHER IDENTIFIER IN PRIMARY VOLUME DESCRIPTOR FOR CONTACT INFORMATION.";
    let mut e = vec![
        b'E',
        b'R',
        0,
        1,
        id.len() as u8,
        des.len() as u8,
        src.len() as u8,
        1,
    ];
    e.extend_from_slice(id);
    e.extend_from_slice(des);
    e.extend_from_slice(src);
    e[2] = e.len() as u8;
    e
}

// ---- Layout -------------------------------------------------------------

#[derive(Default, Clone)]
struct Meta {
    iso_id: Vec<u8>,
    jol_id: Vec<u8>,
    /// Rock Ridge entries kept in the record, and spilled into a continuation area.
    su_inline: Vec<u8>,
    su_over: Vec<u8>,
    ce: (u32, u32),
    lba: u32,
    nlink: u32,
}

fn rec_len(id_len: usize, su: usize) -> usize {
    33 + id_len + id_len.is_multiple_of(2) as usize + su
}

fn n_extents(size: u64) -> u64 {
    size.div_ceil(MAX_EXTENT).max(1)
}

/// Byte size of a directory extent given record lengths (records never straddle sectors).
fn packed_size(lens: impl Iterator<Item = usize>) -> u64 {
    let mut off = 0usize;
    for l in lens {
        if off % SS + l > SS {
            off = off.div_ceil(SS) * SS;
        }
        off += l;
    }
    off.div_ceil(SS).max(1) as u64 * SECTOR
}

struct Layout {
    meta: Vec<Meta>,
    iso_kids: Vec<Vec<NodeId>>,
    jol_kids: Vec<Vec<NodeId>>,
    iso_order: Vec<NodeId>,
    jol_order: Vec<NodeId>,
    iso_dir: Vec<(u32, u64)>, // per node: (lba, size)
    jol_dir: Vec<(u32, u64)>,
    root_su: Vec<u8>,
}

fn bfs(kids: &[Vec<NodeId>], p: &Project) -> Vec<NodeId> {
    let mut order = vec![ROOT];
    let mut i = 0;
    while i < order.len() {
        let d = order[i];
        order.extend(kids[d].iter().copied().filter(|&c| p.nodes[c].is_dir()));
        i += 1;
    }
    order
}

fn build_dir(out: &mut Vec<u8>, recs: &[Vec<u8>]) {
    let start = out.len();
    for r in recs {
        let off = out.len() - start;
        if off % SS + r.len() > SS {
            out.resize(start + off.div_ceil(SS) * SS, 0);
        }
        out.extend_from_slice(r);
    }
    let len = (out.len() - start).div_ceil(SS).max(1) * SS;
    out.resize(start + len, 0);
}

fn rec(id: &[u8], lba: u32, len: u32, flags: u8, ts: i64, su: &[u8]) -> Vec<u8> {
    let l = rec_len(id.len(), su.len());
    let mut r = Vec::with_capacity(l);
    r.push(l as u8);
    r.push(0);
    r.extend(both32(lba));
    r.extend(both32(len));
    r.extend(date7(ts));
    r.push(flags);
    r.extend([0, 0]);
    r.extend(both16(1));
    r.push(id.len() as u8);
    r.extend_from_slice(id);
    if id.len().is_multiple_of(2) {
        r.push(0);
    }
    r.extend_from_slice(su);
    r
}

/// Write `p` as an ISO image to `out`. Writes to `out.part` and renames on success.
pub fn write_iso(p: &Project, out: &Path, opts: WriteOptions, pr: &Progress) -> Result<u64> {
    let tmp = PathBuf::from(format!("{}.part", out.display()));
    let r = write_inner(p, &tmp, opts, pr);
    match r {
        Ok(n) => {
            std::fs::rename(&tmp, out).at(out)?;
            Ok(n)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn write_inner(p: &Project, out: &Path, opts: WriteOptions, pr: &Progress) -> Result<u64> {
    let n = p.nodes.len();
    let mut meta = vec![Meta::default(); n];
    let mut iso_kids = vec![vec![]; n];
    let mut jol_kids = vec![vec![]; n];

    // 1) identifiers per directory, sorted children
    let mut stack = vec![ROOT];
    let mut dirs = 0usize;
    while let Some(d) = stack.pop() {
        dirs += 1;
        let kids = p.nodes[d].children.clone();
        let mut used_iso = HashSet::new();
        let mut used_jol = HashSet::new();
        // Next suffix to try per plain identifier: keeps many colliding names linear, not O(n²).
        let mut next_iso: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut next_jol: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut subdirs = 0;
        for &c in &kids {
            let node = &p.nodes[c];
            let dir = node.is_dir();
            subdirs += dir as u32;
            let iso = unique(&mut used_iso, &mut next_iso, |k| iso_id(&node.name, dir, k));
            let jol = unique(&mut used_jol, &mut next_jol, |k| joliet_id(&node.name, k));
            meta[c].iso_id = iso;
            meta[c].jol_id = jol;
            if dir {
                stack.push(c);
            }
        }
        meta[d].nlink = 2 + subdirs;
        let mut ik = kids.clone();
        ik.sort_by(|a, b| meta[*a].iso_id.cmp(&meta[*b].iso_id));
        let mut jk: Vec<_> = kids
            .into_iter()
            .filter(|&c| p.nodes[c].kind != NodeKind::Symlink)
            .collect();
        jk.sort_by(|a, b| meta[*a].jol_id.cmp(&meta[*b].jol_id));
        iso_kids[d] = ik;
        jol_kids[d] = jk;
    }
    if dirs > 65535 {
        return Err(Error::Invalid(
            "more than 65535 directories are not supported by ISO 9660".into(),
        ));
    }

    // 2) Rock Ridge entries and continuation areas.
    let iso_order = bfs(&iso_kids, p);
    let jol_order = bfs(&jol_kids, p);
    let er = rr_er();
    let mut ce_bytes: Vec<u8> = vec![];
    if opts.rock_ridge {
        ce_bytes.extend(&er);
        for &d in &iso_order {
            for &c in &iso_kids[d] {
                let node = &p.nodes[c];
                let default_mode = match node.kind {
                    NodeKind::Dir => 0o40755,
                    NodeKind::File => 0o100644,
                    NodeKind::Symlink => 0o120777,
                };
                let mode = match node.mode {
                    Some(m) if m & 0o170000 != 0 => m,
                    Some(m) => (default_mode & 0o170000) | (m & 0o7777),
                    None => default_mode,
                };
                let mut entries = vec![
                    rr_px(
                        mode,
                        if node.is_dir() { meta[c].nlink } else { 1 },
                        c as u32,
                    ),
                    rr_tf(node.mtime),
                ];
                entries.extend(rr_nm(&node.name));
                if let Some(t) = &node.link_target {
                    entries.extend(rr_sl(t));
                }
                let base = rec_len(meta[c].iso_id.len(), 0);
                let total: usize = entries.iter().map(Vec::len).sum();
                let (mut inl, mut over) = (vec![], vec![]);
                if base + total <= 255 {
                    entries.into_iter().for_each(|e| inl.extend(e));
                } else {
                    let budget = 255 - base - 28;
                    let mut spilled = false;
                    for e in entries {
                        if !spilled && inl.len() + e.len() <= budget {
                            inl.extend(e);
                        } else {
                            spilled = true;
                            // One continuation sector; drop whole entries beyond it, never half of one.
                            if over.len() + e.len() <= SS {
                                over.extend(e);
                            }
                        }
                    }
                    let off = ce_bytes.len();
                    let start = if off % SS + over.len() > SS {
                        off.div_ceil(SS) * SS
                    } else {
                        off
                    };
                    ce_bytes.resize(start, 0);
                    ce_bytes.extend(&over);
                    meta[c].ce = ((start / SS) as u32, (start % SS) as u32);
                }
                meta[c].su_inline = inl;
                meta[c].su_over = over;
            }
        }
    }
    let ce_sectors = ce_bytes.len().div_ceil(SS) as u64;

    let mut root_su = vec![];
    if opts.rock_ridge {
        root_su.extend([b'S', b'P', 7, 1, 0xBE, 0xEF, 0]);
        root_su.extend(rr_ce(0, 0, er.len() as u32)); // patched after layout
        root_su.extend(rr_px(0o40755, meta[ROOT].nlink, 0));
        root_su.extend(rr_tf(p.nodes[ROOT].mtime));
    }

    // 3) directory and path table sizes
    let dir_size = |kids: &[NodeId], iso: bool, dot_su: usize| -> u64 {
        let lens = [rec_len(1, dot_su), rec_len(1, 0)]
            .into_iter()
            .chain(kids.iter().flat_map(|&c| {
                let m = &meta[c];
                let node = &p.nodes[c];
                let (id, su) = if iso {
                    (
                        m.iso_id.len(),
                        m.su_inline.len() + if m.su_over.is_empty() { 0 } else { 28 },
                    )
                } else {
                    (m.jol_id.len(), 0)
                };
                let cnt = if node.kind == NodeKind::File {
                    n_extents(node.size)
                } else {
                    1
                };
                std::iter::repeat_n(rec_len(id, su), cnt as usize)
            }));
        packed_size(lens)
    };
    let pt_size = |order: &[NodeId], iso: bool| -> u64 {
        order
            .iter()
            .map(|&d| {
                let l = if d == ROOT {
                    1
                } else if iso {
                    meta[d].iso_id.len()
                } else {
                    meta[d].jol_id.len()
                };
                8 + l + l % 2
            })
            .sum::<usize>() as u64
    };
    let iso_pt = pt_size(&iso_order, true);
    let jol_pt = if opts.joliet {
        pt_size(&jol_order, false)
    } else {
        0
    };

    let has_boot = !p.boot.is_empty();
    // ISO descriptors, then the UDF recognition sequence; data starts after the UDF volume area.
    let vrs = 16 + 1 + has_boot as usize + opts.joliet as usize + 1;
    // UDF file set and file entries first: some readers expect the file set at partition block 0.
    let udf = udfw::plan(p, 0);
    let mut lba = udfw::PART_START + udf.blocks;
    let catalog_lba = lba;
    lba += has_boot as u64;
    let ce_lba = lba;
    lba += ce_sectors;
    let iso_pt_secs = iso_pt.div_ceil(SECTOR);
    let iso_l = lba;
    let iso_m = iso_l + iso_pt_secs;
    lba = iso_m + iso_pt_secs;
    let jol_pt_secs = jol_pt.div_ceil(SECTOR);
    let jol_l = lba;
    let jol_m = jol_l + jol_pt_secs;
    if opts.joliet {
        lba = jol_m + jol_pt_secs;
    }
    let mut iso_dir = vec![(0u32, 0u64); n];
    for &d in &iso_order {
        let sz = dir_size(
            &iso_kids[d],
            true,
            if d == ROOT { root_su.len() } else { 0 },
        );
        iso_dir[d] = (lba as u32, sz);
        lba += sz / SECTOR;
    }
    let mut jol_dir = vec![(0u32, 0u64); n];
    if opts.joliet {
        for &d in &jol_order {
            let sz = dir_size(&jol_kids[d], false, 0);
            jol_dir[d] = (lba as u32, sz);
            lba += sz / SECTOR;
        }
    }
    let data_start = lba;

    // 4) file data
    let mut files: Vec<NodeId> = vec![];
    for &d in &iso_order {
        for &c in &iso_kids[d] {
            if p.nodes[c].kind == NodeKind::File {
                files.push(c);
            }
        }
    }
    let catalog_node = p.boot_catalog.filter(|_| has_boot);
    if let Some(c) = catalog_node {
        files.retain(|&f| f != c);
        meta[c].lba = catalog_lba as u32;
    }
    for &f in &files {
        let sz = p.nodes[f].size;
        if sz > 0 {
            meta[f].lba = lba as u32;
            lba += sz.div_ceil(SECTOR);
        }
        if lba > u32::MAX as u64 {
            return Err(Error::Invalid("image would exceed 8 TiB".into()));
        }
    }
    let mut boot_lbas = vec![];
    let mut blobs = vec![];
    for b in &p.boot {
        match &b.image {
            BootImage::Node(nid) => boot_lbas.push(meta[*nid].lba),
            BootImage::Blob(d) => {
                boot_lbas.push(lba as u32);
                blobs.push((lba, d.clone()));
                lba += (d.len() as u64).div_ceil(SECTOR);
            }
        }
    }
    let last = lba; // second UDF anchor
    let total_sectors = lba + 1;
    let total_bytes = total_sectors * SECTOR;
    pr.set_total(total_bytes);
    pr.check()?;

    let ce_abs = |c: (u32, u32)| (ce_lba as u32 + c.0, c.1);
    let lay = Layout {
        meta,
        iso_kids,
        jol_kids,
        iso_order,
        jol_order,
        iso_dir,
        jol_dir,
        root_su,
    };
    let _ = (&lay.jol_kids, &lay.jol_order);

    // 5) metadata
    let mut m = vec![0u8; (data_start * SECTOR) as usize];
    let now = time::now();
    let label_iso = iso_chars(&p.volume_label, 32);
    let root_rec = |dir: &[(u32, u64)]| {
        rec(
            &[0],
            dir[ROOT].0,
            dir[ROOT].1 as u32,
            2,
            p.nodes[ROOT].mtime,
            &[],
        )
    };
    {
        // PVD
        let v = &mut m[16 * SS..17 * SS];
        v[0] = 1;
        v[1..6].copy_from_slice(b"CD001");
        v[6] = 1;
        pad(&mut v[8..40], "LINUX");
        pad(&mut v[40..72], &label_iso);
        v[80..88].copy_from_slice(&both32(total_sectors as u32));
        v[120..124].copy_from_slice(&both16(1));
        v[124..128].copy_from_slice(&both16(1));
        v[128..132].copy_from_slice(&both16(SECTOR as u16));
        v[132..140].copy_from_slice(&both32(iso_pt as u32));
        v[140..144].copy_from_slice(&(iso_l as u32).to_le_bytes());
        v[148..152].copy_from_slice(&(iso_m as u32).to_be_bytes());
        v[156..190].copy_from_slice(&root_rec(&lay.iso_dir));
        pad(&mut v[190..318], "");
        pad(&mut v[318..446], "");
        pad(&mut v[446..574], "");
        pad(&mut v[574..702], "OPEN-ISO-EDIT");
        pad(&mut v[702..813], "");
        v[813..830].copy_from_slice(&dec17(now));
        v[830..847].copy_from_slice(&dec17(now));
        v[847..864].copy_from_slice(&NO_DATE);
        v[864..881].copy_from_slice(&NO_DATE);
        v[881] = 1;
        pad(&mut v[883..1395], "");
    }
    let mut vd = 17;
    if has_boot {
        let v = &mut m[vd * SS..(vd + 1) * SS];
        v[1..6].copy_from_slice(b"CD001");
        v[6] = 1;
        v[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
        v[71..75].copy_from_slice(&(catalog_lba as u32).to_le_bytes());
        vd += 1;
    }
    if opts.joliet {
        let pvd = m[16 * SS..17 * SS].to_vec();
        let v = &mut m[vd * SS..(vd + 1) * SS];
        v.copy_from_slice(&pvd);
        v[0] = 2;
        v[8..40].copy_from_slice(&joliet_str("LINUX", 32));
        v[40..72].copy_from_slice(&joliet_str(&p.volume_label, 32));
        v[88..91].copy_from_slice(b"%/E");
        v[132..140].copy_from_slice(&both32(jol_pt as u32));
        v[140..144].copy_from_slice(&(jol_l as u32).to_le_bytes());
        v[148..152].copy_from_slice(&(jol_m as u32).to_be_bytes());
        v[156..190].copy_from_slice(&root_rec(&lay.jol_dir));
        v[190..318].copy_from_slice(&joliet_str("", 128));
        v[318..446].copy_from_slice(&joliet_str("", 128));
        v[446..574].copy_from_slice(&joliet_str("", 128));
        v[574..702].copy_from_slice(&joliet_str("OPEN-ISO-EDIT", 128));
        v[702..813].fill(0);
        vd += 1;
    }
    {
        let v = &mut m[vd * SS..(vd + 1) * SS];
        v[0] = 255;
        v[1..6].copy_from_slice(b"CD001");
        v[6] = 1;
    }
    if has_boot {
        let c = boot::catalog(&p.boot, &boot_lbas);
        m[catalog_lba as usize * SS..][..SS].copy_from_slice(&c);
    }
    m[ce_lba as usize * SS..][..ce_bytes.len()].copy_from_slice(&ce_bytes);

    // path tables
    let write_pt = |m: &mut Vec<u8>,
                    order: &[NodeId],
                    dirs: &[(u32, u64)],
                    iso: bool,
                    l_lba: u64,
                    m_lba: u64| {
        let mut num = vec![0u16; n];
        let (mut lt, mut mt) = (vec![], vec![]);
        for (i, &d) in order.iter().enumerate() {
            num[d] = (i + 1) as u16;
            let id: &[u8] = if d == ROOT {
                &[0]
            } else if iso {
                &lay.meta[d].iso_id
            } else {
                &lay.meta[d].jol_id
            };
            let parent = p.nodes[d].parent.map_or(1, |pp| num[pp]);
            for (t, be) in [(&mut lt, false), (&mut mt, true)] {
                t.push(id.len() as u8);
                t.push(0);
                t.extend(if be {
                    dirs[d].0.to_be_bytes()
                } else {
                    dirs[d].0.to_le_bytes()
                });
                t.extend(if be {
                    parent.to_be_bytes()
                } else {
                    parent.to_le_bytes()
                });
                t.extend_from_slice(id);
                if id.len() % 2 == 1 {
                    t.push(0);
                }
            }
        }
        m[l_lba as usize * SS..][..lt.len()].copy_from_slice(&lt);
        m[m_lba as usize * SS..][..mt.len()].copy_from_slice(&mt);
    };
    write_pt(&mut m, &lay.iso_order, &lay.iso_dir, true, iso_l, iso_m);
    if opts.joliet {
        write_pt(&mut m, &lay.jol_order, &lay.jol_dir, false, jol_l, jol_m);
    }

    // directory extents
    let child_recs = |c: NodeId, iso: bool| -> Vec<Vec<u8>> {
        let node = &p.nodes[c];
        let mm = &lay.meta[c];
        let id = if iso { &mm.iso_id } else { &mm.jol_id };
        let mut su = if iso { mm.su_inline.clone() } else { vec![] };
        if iso && !mm.su_over.is_empty() {
            let (b, o) = ce_abs(mm.ce);
            su.extend(rr_ce(b, o, mm.su_over.len() as u32));
        }
        match node.kind {
            NodeKind::Dir => {
                let (l, s) = if iso { lay.iso_dir[c] } else { lay.jol_dir[c] };
                vec![rec(id, l, s as u32, 2, node.mtime, &su)]
            }
            NodeKind::Symlink => vec![rec(id, 0, 0, 0, node.mtime, &su)],
            NodeKind::File if Some(c) == catalog_node => {
                vec![rec(id, mm.lba, SECTOR as u32, 0, node.mtime, &su)]
            }
            NodeKind::File => {
                let cnt = n_extents(node.size);
                (0..cnt)
                    .map(|i| {
                        let off = i * MAX_EXTENT;
                        let len = (node.size - off).min(MAX_EXTENT);
                        let flags = if i + 1 < cnt { 0x80 } else { 0 };
                        let l = if node.size == 0 {
                            0
                        } else {
                            mm.lba + (off / SECTOR) as u32
                        };
                        rec(id, l, len as u32, flags, node.mtime, &su)
                    })
                    .collect()
            }
        }
    };
    let mut dir_data = Vec::new();
    let emit = |dir_data: &mut Vec<u8>,
                order: &[NodeId],
                kids: &[Vec<NodeId>],
                dirs: &[(u32, u64)],
                iso: bool| {
        for &d in order {
            let parent = p.nodes[d].parent.unwrap_or(ROOT);
            let dot_su = if iso && d == ROOT {
                let mut s = lay.root_su.clone();
                if !s.is_empty() {
                    let ce = rr_ce(ce_lba as u32, 0, er.len() as u32);
                    s[7..35].copy_from_slice(&ce);
                }
                s
            } else {
                vec![]
            };
            let mut recs = vec![
                rec(
                    &[0],
                    dirs[d].0,
                    dirs[d].1 as u32,
                    2,
                    p.nodes[d].mtime,
                    &dot_su,
                ),
                rec(
                    &[1],
                    dirs[parent].0,
                    dirs[parent].1 as u32,
                    2,
                    p.nodes[parent].mtime,
                    &[],
                ),
            ];
            for &c in &kids[d] {
                recs.extend(child_recs(c, iso));
            }
            let start = dir_data.len();
            build_dir(dir_data, &recs);
            debug_assert_eq!((dir_data.len() - start) as u64, dirs[d].1);
        }
    };
    emit(
        &mut dir_data,
        &lay.iso_order,
        &lay.iso_kids,
        &lay.iso_dir,
        true,
    );
    if opts.joliet {
        emit(
            &mut dir_data,
            &lay.jol_order,
            &lay.jol_kids,
            &lay.jol_dir,
            false,
        );
    }
    let first_dir = lay.iso_dir[ROOT].0 as usize * SS;
    m[first_dir..first_dir + dir_data.len()].copy_from_slice(&dir_data);
    let anchor = udfw::write(p, &udf, &mut m, vrs, 0, last, now, |id| {
        let size = if Some(id) == catalog_node {
            SECTOR
        } else {
            p.nodes[id].size
        };
        (lay.meta[id].lba, size)
    });

    // 6) write everything
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(out)
        .at(out)?;
    f.set_len(total_bytes).at(out)?;
    write_all_at(&f, &m, 0).at(out)?;
    pr.add(m.len() as u64);
    drop(m);

    let patch: HashSet<NodeId> = p
        .boot
        .iter()
        .filter(|b| b.boot_info_table)
        .filter_map(|b| match b.image {
            BootImage::Node(n) => Some(n),
            _ => None,
        })
        .collect();
    let img = p.image.as_deref();
    // NTFS zero-fills everything below an out-of-order write that lands past the
    // valid data length, which stalls parallel writers for minutes on big images.
    // On Windows the files therefore go out one after another, in sector order.
    let threads = if cfg!(windows) { 1 } else { 0 };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|e| Error::Invalid(e.to_string()))?;
    pool.install(|| {
        files.par_iter().try_for_each_init(
            || (OpenOptions::new().write(true).open(out), Handles::new(img)),
            |(dst, h), &fid| -> Result<()> {
                let dst = dst
                    .as_mut()
                    .map_err(|e| Error::Io(std::io::Error::new(e.kind(), e.to_string())))?;
                let node = &p.nodes[fid];
                let at = lay.meta[fid].lba as u64 * SECTOR;
                if patch.contains(&fid) {
                    let mut data = read_source(h, &node.source, node.size)?;
                    // Only loaders that reserve the table (zeros, or a table from an earlier
                    // write) get one: patching e.g. etfsboot.com would overwrite its code.
                    if data
                        .get(8..64)
                        .is_some_and(|t| t.iter().all(|&b| b == 0) || t[..4] == 16u32.to_le_bytes())
                    {
                        boot::patch_boot_info_table(&mut data, lay.meta[fid].lba);
                    }
                    write_all_at(dst, &data, at)?;
                    pr.add(node.size);
                } else {
                    h.write_source(&node.source, node.size, dst, at, pr)?;
                }
                pr.add(node.size.div_ceil(SECTOR) * SECTOR - node.size);
                Ok(())
            },
        )
    })?;
    for (l, d) in blobs {
        write_all_at(&f, &d, l * SECTOR)?;
        pr.add((d.len() as u64).div_ceil(SECTOR) * SECTOR);
    }
    write_all_at(&f, &anchor, last * SECTOR)?;
    pr.add(SECTOR);
    let _ = Source::None;
    Ok(total_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids() {
        assert_eq!(iso_id("readme.txt", false, 0), b"README.TXT;1");
        assert_eq!(iso_id("Makefile", false, 0), b"MAKEFILE.;1");
        assert_eq!(iso_id("my dir", true, 2), b"MY_DIR~2");
        assert!(iso_id(&"x".repeat(100), false, 0).len() <= 32);
        assert_eq!(joliet_id(&"ä".repeat(100), 0).len(), 128);
    }
}
