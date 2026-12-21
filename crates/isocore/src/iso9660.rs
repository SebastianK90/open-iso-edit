//! ISO 9660 / Joliet / Rock Ridge reader.

use crate::copy::read_exact_at;
use crate::error::fmt;
use crate::project::{
    Budget, Extent, ImageInfo, Node, NodeId, NodeKind, Project, ROOT, Source, dir_node, file_node,
};
use crate::{Progress, Result, SECTOR, le16, le32, time};
use std::collections::{HashMap, HashSet};
use std::fs::File;

pub struct Vd {
    pub raw: Vec<u8>,
}

impl Vd {
    fn root(&self) -> (u64, u64) {
        (
            le32(&self.raw, 156 + 2) as u64,
            le32(&self.raw, 156 + 10) as u64,
        )
    }
}

#[derive(Default)]
pub struct Descriptors {
    pub pvd: Option<Vd>,
    pub joliet: Option<Vd>,
    pub boot_catalog: Option<u32>,
    pub udf: bool,
}

pub fn read_descriptors(f: &File) -> Result<Descriptors> {
    let mut d = Descriptors::default();
    let mut buf = vec![0u8; SECTOR as usize];
    let mut seen_any = false;
    for s in 16..80u64 {
        if read_exact_at(f, &mut buf, s * SECTOR).is_err() {
            break;
        }
        let id = &buf[1..6];
        match id {
            b"CD001" => {
                seen_any = true;
                match buf[0] {
                    0 if buf[7..].starts_with(b"EL TORITO SPECIFICATION") => {
                        d.boot_catalog = Some(le32(&buf, 71))
                    }
                    1 if d.pvd.is_none() => d.pvd = Some(Vd { raw: buf.clone() }),
                    2 if buf[88] == 0x25
                        && buf[89] == 0x2F
                        && matches!(buf[90], 0x40 | 0x43 | 0x45) =>
                    {
                        d.joliet = Some(Vd { raw: buf.clone() })
                    }
                    _ => {}
                }
            }
            b"BEA01" | b"BOOT2" | b"CDW02" => seen_any = true,
            b"NSR02" | b"NSR03" => {
                seen_any = true;
                d.udf = true;
            }
            b"TEA01" => break,
            _ if seen_any => break,
            _ => {}
        }
    }
    if !seen_any {
        return Err(fmt("no volume descriptors at sector 16"));
    }
    Ok(d)
}

fn trim(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .trim_end_matches([' ', '\0'])
        .to_string()
}

/// 17-byte "YYYYMMDDHHMMSScc" + tz.
fn dec_date(b: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(&b[..16]).ok()?;
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
    let y = n(0..4)?;
    if y == 0 {
        return None;
    }
    Some(time::unix(
        y as i64,
        n(4..6)?,
        n(6..8)?,
        n(8..10)?,
        n(10..12)?,
        n(12..14)?,
        b[16] as i8 as i32,
    ))
}

/// 7-byte directory record date.
pub(crate) fn rec_date(b: &[u8]) -> i64 {
    if b[1] == 0 {
        return 0;
    }
    time::unix(
        1900 + b[0] as i64,
        b[1] as u32,
        b[2].max(1) as u32,
        b[3] as u32,
        b[4] as u32,
        b[5] as u32,
        b[6] as i8 as i32,
    )
}

pub fn fill_info(pvd: &Vd, info: &mut ImageInfo) {
    let r = &pvd.raw;
    info.system_id = trim(&r[8..40]);
    info.volume_id = trim(&r[40..72]);
    info.block_count = le32(r, 80) as u64;
    info.volume_set = trim(&r[190..318]);
    info.publisher = trim(&r[318..446]);
    info.preparer = trim(&r[446..574]);
    info.application = trim(&r[574..702]);
    info.created = dec_date(&r[813..830]);
    info.modified = dec_date(&r[830..847]);
}

struct Rec<'a> {
    lba: u32,
    len: u32,
    flags: u8,
    date: i64,
    name: &'a [u8],
    su: &'a [u8],
}

/// Iterate directory records in a directory extent (records never cross sectors).
fn records(data: &[u8]) -> Vec<Rec<'_>> {
    let mut v = vec![];
    let mut o = 0usize;
    while o < data.len() {
        let l = data[o] as usize;
        if l == 0 {
            o = (o / SECTOR as usize + 1) * SECTOR as usize;
            continue;
        }
        if l < 34 || o + l > data.len() {
            break;
        }
        let r = &data[o..o + l];
        let nl = r[32] as usize;
        if 33 + nl > l {
            break;
        }
        let su_start = 33 + nl + nl.is_multiple_of(2) as usize;
        v.push(Rec {
            lba: le32(r, 2),
            len: le32(r, 10),
            flags: r[25],
            date: rec_date(&r[18..25]),
            name: &r[33..33 + nl],
            su: if su_start <= l { &r[su_start..] } else { &[] },
        });
        o += l;
    }
    v
}

pub fn has_rock_ridge(f: &File, pvd: &Vd) -> Result<bool> {
    let (lba, _) = pvd.root();
    let mut buf = vec![0u8; SECTOR as usize];
    read_exact_at(f, &mut buf, lba * SECTOR)?;
    Ok(records(&buf).first().is_some_and(|r| {
        r.su.len() >= 7 && &r.su[..2] == b"SP" && r.su[4] == 0xBE && r.su[5] == 0xEF
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Names {
    Plain,
    Joliet,
    RockRidge,
}

#[derive(Default)]
struct RrInfo {
    name: Option<String>,
    mode: Option<u32>,
    mtime: Option<i64>,
    link: Option<String>,
    child_link: Option<u32>,
    relocated: bool,
}

fn parse_susp(
    f: &File,
    su: &[u8],
    out: &mut RrInfo,
    depth: u32,
    budget: &mut Budget,
    p: &Project,
) -> Result<()> {
    let mut nm: Vec<u8> = vec![];
    let mut sl: Vec<String> = vec![];
    let mut sl_cur = String::new();
    let mut ce = None;
    let mut o = 0;
    while o + 4 <= su.len() {
        let sig = &su[o..o + 2];
        let len = su[o + 2] as usize;
        if len < 4 || o + len > su.len() {
            break;
        }
        let e = &su[o..o + len];
        match sig {
            b"NM" if len >= 5 => {
                if e[4] & 0x6 == 0 {
                    nm.extend_from_slice(&e[5..]);
                }
            }
            b"PX" if len >= 12 => out.mode = Some(le32(e, 4)),
            b"TF" if len >= 5 => {
                let fl = e[4];
                let long = fl & 0x80 != 0;
                let sz = if long { 17 } else { 7 };
                let mut p = 5;
                for bit in 0..7 {
                    if fl & (1 << bit) != 0 {
                        if p + sz > len {
                            break;
                        }
                        if bit == 1 {
                            out.mtime = if long {
                                dec_date(&e[p..p + 17])
                            } else {
                                Some(rec_date(&e[p..p + 7]))
                            };
                        }
                        p += sz;
                    }
                }
            }
            b"SL" if len >= 5 => {
                let mut p = 5;
                while p + 2 <= len {
                    let cf = e[p];
                    let cl = e[p + 1] as usize;
                    let c = &e[(p + 2).min(len)..(p + 2 + cl).min(len)];
                    if cf & 0x2 != 0 {
                        sl_cur.push('.');
                    } else if cf & 0x4 != 0 {
                        sl_cur.push_str("..");
                    } else if cf & 0x8 != 0 {
                        sl_cur.clear();
                        sl.clear();
                        sl.push(String::new()); // leading "/"
                    } else {
                        sl_cur.push_str(&String::from_utf8_lossy(c));
                    }
                    if cf & 0x1 == 0 {
                        sl.push(std::mem::take(&mut sl_cur));
                    }
                    p += 2 + cl;
                }
            }
            b"CL" if len >= 12 => out.child_link = Some(le32(e, 4)),
            b"RE" => out.relocated = true,
            b"CE" if len >= 28 => {
                ce = Some((le32(e, 4) as u64, le32(e, 12) as u64, le32(e, 20) as usize))
            }
            b"ST" => break,
            _ => {}
        }
        o += len;
    }
    if !nm.is_empty() {
        let part = String::from_utf8_lossy(&nm);
        out.name = Some(match out.name.take() {
            Some(prev) => prev + &part,
            None => part.into_owned(),
        });
    }
    if !sl.is_empty() {
        let joined = if sl.len() > 1 && sl[0].is_empty() {
            format!("/{}", sl[1..].join("/"))
        } else {
            sl.join("/")
        };
        out.link = Some(match &out.link {
            Some(prev) => format!("{prev}/{joined}"),
            None => joined,
        });
    }
    if let Some((blk, off, len)) = ce
        && depth < 16
        && len > 0
        && len <= 64 * 1024
    {
        budget.spend(len as u64, p)?;
        let mut buf = vec![0u8; len];
        read_exact_at(f, &mut buf, blk * SECTOR + off)?;
        parse_susp(f, &buf, out, depth + 1, budget, p)?;
    }
    Ok(())
}

fn decode_name(raw: &[u8], joliet: bool) -> String {
    let mut s = if joliet {
        let u: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    if let Some(i) = s.rfind(';')
        && s[i + 1..].chars().all(|c| c.is_ascii_digit())
    {
        s.truncate(i);
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

#[allow(clippy::too_many_arguments)]
fn push_file(
    p: &mut Project,
    dir: NodeId,
    name: &str,
    extents: Vec<Extent>,
    total: u64,
    date: i64,
    info: RrInfo,
    lba_map: &mut HashMap<u64, NodeId>,
) {
    let first = extents.first().map(|e| e.pos);
    let node = if let Some(t) = info.link {
        Node {
            kind: NodeKind::Symlink,
            link_target: Some(t),
            mode: info.mode,
            ..file_node(name, 0, date, Source::None)
        }
    } else {
        Node {
            mode: info.mode,
            ..file_node(name, total, date, Source::Image(extents))
        }
    };
    let id = p.push(dir, node);
    if let Some(pos) = first {
        lba_map.entry(pos).or_insert(id);
    }
}

pub fn load_tree(
    f: &File,
    vd: &Vd,
    names: Names,
    p: &mut Project,
    lba_map: &mut HashMap<u64, NodeId>,
    pr: &Progress,
) -> Result<()> {
    let (root_lba, root_len) = vd.root();
    let mut stack = vec![(ROOT, root_lba, root_len)];
    let mut seen = HashSet::new();
    let mut budget = Budget::new(pr);
    let joliet = names == Names::Joliet;
    let rr = names == Names::RockRidge;
    while let Some((dir, lba, len)) = stack.pop() {
        if !seen.insert(lba) || len > 256 << 20 {
            continue;
        }
        budget.spend(len, p)?;
        let mut data = vec![0u8; len as usize];
        read_exact_at(f, &mut data, lba * SECTOR)?;
        let recs = records(&data);
        // Pending multi-extent file: (name, extents, total, date, rr)
        let mut pending: Option<(String, Vec<Extent>, u64, i64, RrInfo)> = None;
        for r in recs.iter().skip(2) {
            if r.name.len() == 1 && r.name[0] <= 1 {
                continue;
            }
            budget.spend(0, p)?;
            let mut info = RrInfo::default();
            if rr {
                parse_susp(f, r.su, &mut info, 0, &mut budget, p)?;
                if info.relocated {
                    continue;
                }
            }
            let name = info
                .name
                .take()
                .unwrap_or_else(|| decode_name(r.name, joliet));
            let ext = Extent {
                pos: r.lba as u64 * SECTOR,
                len: r.len as u64,
            };
            let is_dir = r.flags & 2 != 0 || info.child_link.is_some();
            if is_dir {
                let (clba, clen) = match info.child_link {
                    Some(cl) => {
                        let mut s = vec![0u8; SECTOR as usize];
                        read_exact_at(f, &mut s, cl as u64 * SECTOR)?;
                        (cl as u64, le32(&s, 10) as u64)
                    }
                    None => (r.lba as u64, r.len as u64),
                };
                let id = p.push(
                    dir,
                    Node {
                        mode: info.mode,
                        ..dir_node(&name, info.mtime.unwrap_or(r.date))
                    },
                );
                stack.push((id, clba, clen));
                continue;
            }
            let (mut extents, mut total, date, info) = match pending.take() {
                Some((n, e, t, d, i)) if n == name => (e, t, d, i),
                other => {
                    // A multi-extent chain cut short: keep what it had instead of dropping it.
                    if let Some((n, e, t, d, i)) = other {
                        push_file(p, dir, &n, e, t, d, i, lba_map);
                    }
                    (vec![], 0, info.mtime.unwrap_or(r.date), info)
                }
            };
            if ext.len > 0 {
                extents.push(ext);
            }
            total += ext.len;
            if r.flags & 0x80 != 0 {
                pending = Some((name, extents, total, date, info));
                continue;
            }
            push_file(p, dir, &name, extents, total, date, info, lba_map);
        }
        if let Some((n, e, t, d, i)) = pending {
            push_file(p, dir, &n, e, t, d, i, lba_map);
        }
    }
    let _ = le16; // keep helper import used on all cfgs
    Ok(())
}
