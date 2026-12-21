//! Read-only UDF 1.02 – 2.60 support (physical, sparable and metadata partitions).

use crate::copy::read_exact_at;
use crate::error::fmt;
use crate::project::{
    Budget, Extent, Node, NodeId, NodeKind, Project, ROOT, SPARSE, Source, dir_node, file_node,
};
use crate::{Progress, Result, SECTOR, le16, le32, le64, time};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::sync::Arc;

const BS: u64 = SECTOR;

#[derive(Clone, Copy, Debug)]
struct LongAd {
    len: u32,
    lbn: u32,
    part: u16,
}
fn long_ad(b: &[u8], o: usize) -> LongAd {
    LongAd {
        len: le32(b, o),
        lbn: le32(b, o + 4),
        part: le16(b, o + 8),
    }
}

enum PartMap {
    Physical {
        start: u64,
    },
    /// Metadata partition: block -> physical via the metadata file's extents (in blocks).
    Meta {
        runs: Vec<(u64, u64)>,
    },
}

struct Udf<'a> {
    f: &'a File,
    maps: Vec<PartMap>,
}

impl Udf<'_> {
    fn block(&self, part: u16, lbn: u32) -> Result<Vec<u8>> {
        let pos = self.resolve(part, lbn as u64)?;
        let mut b = vec![0u8; BS as usize];
        read_exact_at(self.f, &mut b, pos)?;
        Ok(b)
    }

    fn resolve(&self, part: u16, lbn: u64) -> Result<u64> {
        match self.maps.get(part as usize) {
            Some(PartMap::Physical { start }) => Ok((start + lbn) * BS),
            Some(PartMap::Meta { runs }) => {
                let mut b = lbn;
                for &(phys, len) in runs {
                    if b < len {
                        return Ok((phys + b) * BS);
                    }
                    b -= len;
                }
                Err(fmt("UDF metadata block out of range"))
            }
            None => Err(fmt(format!("UDF partition reference {part} not found"))),
        }
    }

    /// Map a byte run inside a partition to physical extents.
    fn resolve_run(&self, part: u16, lbn: u64, len: u64, out: &mut Vec<Extent>) -> Result<()> {
        match self.maps.get(part as usize) {
            Some(PartMap::Meta { .. }) => {
                // Metadata partition may be fragmented: resolve block by block, merging runs.
                let blocks = len.div_ceil(BS);
                let mut left = len;
                for i in 0..blocks {
                    let pos = self.resolve(part, lbn + i)?;
                    let l = left.min(BS);
                    match out.last_mut() {
                        Some(e) if e.pos != SPARSE && e.pos + e.len == pos => e.len += l,
                        _ => out.push(Extent { pos, len: l }),
                    }
                    left -= l;
                }
                Ok(())
            }
            _ => {
                out.push(Extent {
                    pos: self.resolve(part, lbn)?,
                    len,
                });
                Ok(())
            }
        }
    }
}

struct Fe {
    ftype: u8,
    size: u64,
    mtime: i64,
    mode: u32,
    data: FeData,
}
enum FeData {
    Extents(Vec<Extent>),
    Embedded(Vec<u8>),
}

fn timestamp(b: &[u8]) -> i64 {
    let tt = le16(b, 0);
    let mut tz = (tt & 0x0FFF) as i32;
    if tz & 0x800 != 0 {
        tz -= 0x1000;
    }
    if tz == -2047 {
        tz = 0;
    }
    let y = le16(b, 2) as i16 as i64;
    if y == 0 {
        return 0;
    }
    time::unix(
        y,
        b[4].max(1) as u32,
        b[5].max(1) as u32,
        b[6] as u32,
        b[7] as u32,
        b[8] as u32,
        0,
    ) - tz as i64 * 60
}

fn perms(p: u32) -> u32 {
    (p & 7) | ((p >> 5) & 7) << 3 | ((p >> 10) & 7) << 6
}

fn read_fe(u: &Udf, icb: LongAd) -> Result<Fe> {
    let b = u.block(icb.part, icb.lbn)?;
    let tag = le16(&b, 0);
    let (size, mtime, l_ea, l_ad, base) = match tag {
        261 => (
            le64(&b, 56),
            timestamp(&b[84..96]),
            le32(&b, 168),
            le32(&b, 172),
            176usize,
        ),
        266 => (
            le64(&b, 56),
            timestamp(&b[92..104]),
            le32(&b, 208),
            le32(&b, 212),
            216usize,
        ),
        _ => return Err(fmt(format!("UDF: expected file entry, found tag {tag}"))),
    };
    let ftype = b[16 + 11];
    let flags = le16(&b, 16 + 18);
    let mode = perms(le32(&b, 44));
    let start = base + l_ea as usize;
    let end = (start + l_ad as usize).min(b.len());
    let ads = &b[start.min(end)..end];
    // The recorded size is untrusted: never claim more bytes than the allocation holds.
    let (data, size) = match flags & 7 {
        3 => {
            let d = ads[..(size as usize).min(ads.len())].to_vec();
            let n = d.len() as u64;
            (FeData::Embedded(d), n)
        }
        t @ (0 | 1) => {
            let mut ext = vec![];
            parse_ads(u, ads, t, icb.part, &mut ext, 0)?;
            let n = size.min(ext.iter().map(|e| e.len).sum());
            (FeData::Extents(ext), n)
        }
        _ => {
            return Err(fmt(
                "UDF: extended allocation descriptors are not supported",
            ));
        }
    };
    Ok(Fe {
        ftype,
        size,
        mtime,
        mode,
        data,
    })
}

fn parse_ads(
    u: &Udf,
    ads: &[u8],
    kind: u16,
    part: u16,
    out: &mut Vec<Extent>,
    depth: u32,
) -> Result<()> {
    let step = if kind == 0 { 8 } else { 16 };
    let mut o = 0;
    while o + step <= ads.len() {
        let raw = le32(ads, o);
        let len = (raw & 0x3FFF_FFFF) as u64;
        let typ = raw >> 30;
        if len == 0 {
            break;
        }
        let (lbn, p) = if kind == 0 {
            (le32(ads, o + 4), part)
        } else {
            (le32(ads, o + 4), le16(ads, o + 8))
        };
        match typ {
            0 => u.resolve_run(p, lbn as u64, len, out)?,
            3 => {
                // The continuation is the list's last entry: follow it and stop, so a
                // crafted block cannot fan out into an exponential walk.
                if depth < 64 {
                    let b = u.block(p, lbn)?;
                    let l = (le32(&b, 20) as usize).min(b.len() - 24);
                    parse_ads(u, &b[24..24 + l], kind, part, out, depth + 1)?;
                }
                return Ok(());
            }
            _ => out.push(Extent { pos: SPARSE, len }),
        }
        o += step;
    }
    Ok(())
}

fn read_all(u: &Udf, fe: &Fe) -> Result<Vec<u8>> {
    match &fe.data {
        FeData::Embedded(d) => Ok(d.clone()),
        FeData::Extents(ext) => {
            let mut v = vec![0u8; fe.size.min(64 << 20) as usize];
            let mut o = 0usize;
            for e in ext {
                if o >= v.len() {
                    break;
                }
                let l = (e.len as usize).min(v.len() - o);
                if e.pos != SPARSE {
                    read_exact_at(u.f, &mut v[o..o + l], e.pos)?;
                }
                o += l;
            }
            Ok(v)
        }
    }
}

fn dchars(b: &[u8]) -> String {
    match b.first() {
        // Some writers put raw UTF-8 into 8-bit d-strings; prefer that reading when valid.
        Some(8) | Some(254) => match std::str::from_utf8(&b[1..]) {
            Ok(s) => s.to_string(),
            Err(_) => b[1..].iter().map(|&c| c as char).collect(),
        },
        Some(16) | Some(255) => {
            let u: Vec<u16> = b[1..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16_lossy(&u)
        }
        _ => String::new(),
    }
}

fn dstring(b: &[u8]) -> String {
    let n = *b.last().unwrap_or(&0) as usize;
    if n == 0 || n > b.len() {
        String::new()
    } else {
        dchars(&b[..n])
    }
}

fn symlink_target(d: &[u8]) -> String {
    let mut parts = vec![];
    let mut o = 0;
    while o + 4 <= d.len() {
        let (t, l) = (d[o], d[o + 1] as usize);
        let id = &d[(o + 4).min(d.len())..(o + 4 + l).min(d.len())];
        match t {
            1 | 2 => {
                parts.clear();
                parts.push(String::new());
            }
            3 => parts.push("..".into()),
            4 => parts.push(".".into()),
            5 => parts.push(dchars(id)),
            _ => {}
        }
        o += 4 + l;
    }
    if parts.len() == 1 && parts[0].is_empty() {
        "/".into()
    } else {
        parts.join("/")
    }
}

/// Load the UDF tree into `p`. Returns the UDF revision, e.g. "2.01".
pub fn load(
    f: &File,
    p: &mut Project,
    lba_map: &mut HashMap<u64, NodeId>,
    pr: &Progress,
) -> Result<String> {
    let mut b = vec![0u8; BS as usize];
    read_exact_at(f, &mut b, 256 * BS)?;
    if le16(&b, 0) != 2 {
        return Err(fmt("UDF anchor not found at sector 256"));
    }
    let (vds_len, vds_loc) = (le32(&b, 16) as u64, le32(&b, 20) as u64);

    let mut parts: HashMap<u16, u64> = HashMap::new();
    let mut lvd: Option<Vec<u8>> = None;
    for s in 0..(vds_len / BS).min(256) {
        read_exact_at(f, &mut b, (vds_loc + s) * BS)?;
        match le16(&b, 0) {
            5 => {
                parts.entry(le16(&b, 22)).or_insert(le32(&b, 188) as u64);
            }
            6 if lvd.is_none() => lvd = Some(b.clone()),
            8 => break,
            _ => {}
        }
    }
    let lvd = lvd.ok_or_else(|| fmt("UDF logical volume descriptor missing"))?;
    if le32(&lvd, 212) as u64 != BS {
        return Err(fmt("UDF block size other than 2048 is not supported"));
    }
    let revision = le16(&lvd, 216 + 24);
    let label = dstring(&lvd[84..212]);
    let fsd = long_ad(&lvd, 248);

    // Partition maps.
    let nmaps = le32(&lvd, 268) as usize;
    let mut maps = vec![];
    let mut meta_pending = vec![];
    let mut o = 440;
    for i in 0..nmaps {
        if o + 2 > lvd.len() {
            break;
        }
        let (t, l) = (lvd[o], lvd[o + 1] as usize);
        let m = &lvd[o..(o + l).min(lvd.len())];
        if t == 1 && m.len() >= 6 {
            let pn = le16(m, 4);
            maps.push(PartMap::Physical {
                start: *parts.get(&pn).ok_or_else(|| fmt("UDF partition missing"))?,
            });
        } else if t == 2 && m.len() >= 44 && m[5..].starts_with(b"*UDF Metadata Partition") {
            let pn = le16(m, 38);
            meta_pending.push((i, pn, le32(m, 40)));
            maps.push(PartMap::Physical { start: 0 }); // placeholder
        } else if t == 2 && m.len() >= 40 && m[5..].starts_with(b"*UDF Sparable Partition") {
            let pn = le16(m, 38);
            maps.push(PartMap::Physical {
                start: *parts.get(&pn).ok_or_else(|| fmt("UDF partition missing"))?,
            });
        } else {
            return Err(fmt("unsupported UDF partition type (virtual/VAT)"));
        }
        o += l.max(2);
    }
    for (idx, pn, loc) in meta_pending {
        let start = *parts.get(&pn).ok_or_else(|| fmt("UDF partition missing"))?;
        let tmp = Udf {
            f,
            maps: vec![PartMap::Physical { start }],
        };
        let fe = read_fe(
            &tmp,
            LongAd {
                len: 0,
                lbn: loc,
                part: 0,
            },
        )?;
        let FeData::Extents(ext) = fe.data else {
            return Err(fmt("UDF metadata file is embedded"));
        };
        let runs = ext
            .iter()
            .filter(|e| e.pos != SPARSE)
            .map(|e| (e.pos / BS, e.len.div_ceil(BS)))
            .collect();
        maps[idx] = PartMap::Meta { runs };
    }
    let u = Udf { f, maps };

    let fsd_b = u.block(fsd.part, fsd.lbn)?;
    if le16(&fsd_b, 0) != 256 {
        return Err(fmt("UDF file set descriptor not found"));
    }
    let root_icb = long_ad(&fsd_b, 400);

    if !label.is_empty() {
        p.volume_label = label.clone();
        p.info.volume_id = label;
    }
    let root_fe = read_fe(&u, root_icb)?;
    p.nodes[ROOT].mtime = root_fe.mtime;
    let mut stack = vec![(ROOT, root_fe)];
    let mut seen = HashSet::new();
    let mut budget = Budget::new(pr);
    while let Some((dir, fe)) = stack.pop() {
        budget.spend(fe.size.min(64 << 20), p)?;
        let data = read_all(&u, &fe)?;
        let mut o = 0;
        while o + 38 <= data.len() {
            if le16(&data, o) != 257 {
                break;
            }
            let chars = data[o + 18];
            let l_fi = data[o + 19] as usize;
            let icb = long_ad(&data, o + 20);
            let l_iu = le16(&data, o + 36) as usize;
            let n0 = o + 38 + l_iu;
            let name = dchars(&data[n0.min(data.len())..(n0 + l_fi).min(data.len())]);
            o += (38 + l_iu + l_fi + 3) & !3;
            if chars & 0x0C != 0 || name.is_empty() {
                continue; // parent or deleted
            }
            budget.spend(BS, p)?;
            let Ok(child) = read_fe(&u, icb) else {
                continue;
            };
            match child.ftype {
                4 => {
                    if seen.insert((icb.part, icb.lbn)) {
                        let id = p.push(
                            dir,
                            Node {
                                mode: Some(0o40000 | child.mode),
                                ..dir_node(&name, child.mtime)
                            },
                        );
                        stack.push((id, child));
                    }
                }
                12 => {
                    budget.spend(child.size.min(64 << 20), p)?;
                    let t = symlink_target(&read_all(&u, &child)?);
                    p.push(
                        dir,
                        Node {
                            kind: NodeKind::Symlink,
                            link_target: Some(t),
                            mode: Some(0o120000 | child.mode),
                            ..file_node(&name, 0, child.mtime, Source::None)
                        },
                    );
                }
                _ => {
                    let src = match child.data {
                        FeData::Embedded(d) => Source::Bytes(Arc::from(d)),
                        FeData::Extents(e) => Source::Image(e),
                    };
                    let first = match &src {
                        Source::Image(e) => e.first().map(|x| x.pos),
                        _ => None,
                    };
                    let id = p.push(
                        dir,
                        Node {
                            mode: Some(0o100000 | child.mode),
                            ..file_node(&name, child.size, child.mtime, src)
                        },
                    );
                    if let Some(pos) = first {
                        lba_map.entry(pos).or_insert(id);
                    }
                }
            }
        }
    }
    let _ = fsd.len;
    Ok(format!("{:x}.{:02x}", revision >> 8, revision & 0xff))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, img: &[u8]) -> File {
        let p = std::env::temp_dir().join(format!("udf-{name}-{}", std::process::id()));
        std::fs::write(&p, img).unwrap();
        File::open(&p).unwrap()
    }
    fn put32(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn short_partition_map_is_an_error_not_a_panic() {
        let mut img = vec![0u8; 258 * BS as usize];
        let (a, l) = (256 * BS as usize, 257 * BS as usize);
        img[a] = 2; // anchor
        put32(&mut img, a + 16, BS as u32);
        put32(&mut img, a + 20, 257);
        img[l] = 6; // logical volume descriptor
        put32(&mut img, l + 212, BS as u32);
        put32(&mut img, l + 268, 1);
        img[l + 440] = 1; // type 1 map, but only 2 bytes long
        img[l + 441] = 2;
        let f = file("map", &img);
        assert!(
            load(
                &f,
                &mut Project::new(),
                &mut HashMap::new(),
                &Progress::default()
            )
            .is_err()
        );
    }

    #[test]
    fn continuation_fan_out_terminates() {
        // One block full of "continue at block 0" entries: must not branch exponentially.
        let mut b = vec![0u8; BS as usize];
        put32(&mut b, 20, BS as u32 - 24);
        for o in (24..BS as usize - 8).step_by(8) {
            put32(&mut b, o, 3 << 30 | BS as u32);
        }
        let f = file("ads", &b);
        let u = Udf {
            f: &f,
            maps: vec![PartMap::Physical { start: 0 }],
        };
        let mut out = vec![];
        parse_ads(&u, &b[24..], 0, 0, &mut out, 0).unwrap();
        assert!(out.is_empty());
    }
}
