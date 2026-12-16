//! UDF 1.02 bridge writer: a second directory tree over the same file data.
//!
//! Windows installers need it: their boot manager and setup read the UDF tree,
//! and only UDF carries single files above 4 GiB to Windows (install.wim).

use crate::project::{NodeId, NodeKind, Project, ROOT};
use crate::{SECTOR, time};

const BS: usize = SECTOR as usize;
/// First sector of the UDF partition. Everything below holds the volume structures.
pub const PART_START: u64 = 271;
const MAX_AD: u64 = 0x3FFF_F800;

fn crc(d: &[u8]) -> u16 {
    let mut c = 0u16;
    for &x in d {
        c ^= (x as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            };
        }
    }
    c
}

/// Fill in the 16-byte descriptor tag of `b` (the whole descriptor).
fn tag(b: &mut [u8], id: u16, loc: u32) {
    b[0..2].copy_from_slice(&id.to_le_bytes());
    b[2..4].copy_from_slice(&2u16.to_le_bytes());
    let c = crc(&b[16..]);
    b[8..10].copy_from_slice(&c.to_le_bytes());
    let n = (b.len() - 16) as u16;
    b[10..12].copy_from_slice(&n.to_le_bytes());
    b[12..16].copy_from_slice(&loc.to_le_bytes());
    b[4] = 0;
    b[4] = b[..16].iter().fold(0u8, |a, &x| a.wrapping_add(x));
}

/// OSTA compressed unicode: compression id 8 (Latin-1) or 16 (UTF-16BE).
fn ocu(s: &str, max: usize) -> Vec<u8> {
    if s.chars().all(|c| (c as u32) < 256) {
        let mut v = vec![8];
        v.extend(s.chars().take(max - 1).map(|c| c as u8));
        v
    } else {
        let mut v = vec![16];
        // shortcut: may cut a surrogate pair in names over 127 UTF-16 units.
        for u in s.encode_utf16().take((max - 1) / 2) {
            v.extend(u.to_be_bytes());
        }
        v
    }
}

fn dstring(b: &mut [u8], s: &str) {
    if s.is_empty() {
        return;
    }
    let n = b.len();
    let e = ocu(s, n - 1);
    b[..e.len()].copy_from_slice(&e);
    b[n - 1] = e.len() as u8;
}

fn charspec(b: &mut [u8]) {
    b[1..24].copy_from_slice(b"OSTA Compressed Unicode");
}

fn regid(b: &mut [u8], id: &str, udf_suffix: bool) {
    b[1..1 + id.len()].copy_from_slice(id.as_bytes());
    if udf_suffix {
        b[24..26].copy_from_slice(&0x0102u16.to_le_bytes());
    }
}

fn ts(b: &mut [u8], t: i64) {
    let (y, m, d, h, mi, s) = time::civil(t.clamp(0, 253402300799));
    b[0..2].copy_from_slice(&0x1000u16.to_le_bytes());
    b[2..4].copy_from_slice(&(y as u16).to_le_bytes());
    b[4..10].copy_from_slice(&[m as u8, d as u8, h as u8, mi as u8, s as u8, 0]);
}

fn long_ad(b: &mut [u8], len: u32, lbn: u32) {
    b[0..4].copy_from_slice(&len.to_le_bytes());
    b[4..8].copy_from_slice(&lbn.to_le_bytes());
}

fn kids(p: &Project, d: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    p.nodes[d]
        .children
        .iter()
        .copied()
        .filter(|&c| p.nodes[c].kind != NodeKind::Symlink)
}

fn fid_len(name_len: usize) -> usize {
    (38 + name_len).div_ceil(4) * 4
}

/// Block numbers (partition relative) of every File Entry and directory body.
pub struct Plan {
    fe: Vec<u32>,
    dir: Vec<(u32, u64)>,
    order: Vec<NodeId>,
    names: Vec<Vec<u8>>,
    pub blocks: u64,
}

/// Lay out FSD, File Entries and directory bodies starting at partition block `first`.
pub fn plan(p: &Project, first: u32) -> Plan {
    let n = p.nodes.len();
    let mut names = vec![vec![]; n];
    let mut order = vec![ROOT];
    let mut i = 0;
    while i < order.len() {
        let d = order[i];
        i += 1;
        for c in kids(p, d) {
            names[c] = ocu(&p.nodes[c].name, 255);
            order.push(c);
        }
    }
    let mut lbn = first + 2; // FSD + terminator
    let mut fe = vec![u32::MAX; n];
    for &id in &order {
        fe[id] = lbn;
        lbn += 1;
    }
    let mut dir = vec![(0, 0); n];
    for &d in &order {
        if p.nodes[d].is_dir() {
            let len = fid_len(0) + kids(p, d).map(|c| fid_len(names[c].len())).sum::<usize>();
            dir[d] = (lbn, len as u64);
            lbn += len.div_ceil(BS) as u32;
        }
    }
    Plan {
        fe,
        dir,
        order,
        names,
        blocks: (lbn - first) as u64,
    }
}

fn file_entry(
    p: &Project,
    id: NodeId,
    lbn: u32,
    uid: u64,
    nlink: u16,
    size: u64,
    data: Option<u32>,
) -> Vec<u8> {
    let node = &p.nodes[id];
    let mut b = vec![0u8; 176];
    // ICB tag: strategy 4, one entry, file type, short allocation descriptors.
    b[20..22].copy_from_slice(&4u16.to_le_bytes());
    b[24..26].copy_from_slice(&1u16.to_le_bytes());
    b[27] = if node.is_dir() { 4 } else { 5 };
    b[36..44].fill(0xFF); // uid, gid: not set
    let m = node
        .mode
        .unwrap_or(if node.is_dir() { 0o755 } else { 0o644 });
    let perm = (m & 7) | ((m >> 3) & 7) << 5 | ((m >> 6) & 7) << 10;
    b[44..48].copy_from_slice(&perm.to_le_bytes());
    b[48..50].copy_from_slice(&nlink.to_le_bytes());
    b[56..64].copy_from_slice(&size.to_le_bytes());
    b[64..72].copy_from_slice(&size.div_ceil(SECTOR).to_le_bytes());
    for o in [72, 84, 96] {
        ts(&mut b[o..o + 12], node.mtime);
    }
    b[108..112].copy_from_slice(&1u32.to_le_bytes());
    regid(&mut b[128..160], "*open-iso-edit", false);
    b[160..168].copy_from_slice(&uid.to_le_bytes());
    if let Some(start) = data {
        let mut off = 0;
        while off < size {
            let len = (size - off).min(MAX_AD);
            b.extend((len as u32).to_le_bytes());
            b.extend((start + (off / SECTOR) as u32).to_le_bytes());
            off += len;
        }
    }
    let l_ad = (b.len() - 176) as u32;
    b[172..176].copy_from_slice(&l_ad.to_le_bytes());
    tag(&mut b, 261, lbn);
    b
}

/// Write the UDF tree into `m` (image bytes from sector 0). `file_lba` gives the
/// absolute sector and size of a file's data. Returns the anchor for the last sector.
#[allow(clippy::too_many_arguments)]
pub fn write(
    p: &Project,
    pl: &Plan,
    m: &mut [u8],
    vrs: usize,
    first: u32,
    last: u64,
    now: i64,
    file: impl Fn(NodeId) -> (u32, u64),
) -> Vec<u8> {
    let s = PART_START;
    let label = &p.volume_label;
    let put =
        |m: &mut [u8], lba: u64, d: &[u8]| m[lba as usize * BS..][..d.len()].copy_from_slice(d);

    // Volume recognition sequence right after the ISO 9660 terminator.
    for (i, id) in [b"BEA01", b"NSR02", b"TEA01"].iter().enumerate() {
        let v = &mut m[(vrs + i) * BS..][..7];
        v[1..6].copy_from_slice(*id);
        v[6] = 1;
    }

    // Volume descriptor sequence, main copy and reserve copy.
    let mut files = 0u32;
    let mut dirs = 0u32;
    for &id in &pl.order {
        if p.nodes[id].is_dir() {
            dirs += 1
        } else {
            files += 1
        }
    }
    let part_len = (last - s) as u32;
    let vds = |base: u32| -> Vec<Vec<u8>> {
        let mut pvd = vec![0u8; 512];
        dstring(&mut pvd[24..56], label);
        pvd[56..58].copy_from_slice(&1u16.to_le_bytes());
        pvd[58..60].copy_from_slice(&1u16.to_le_bytes());
        pvd[60..62].copy_from_slice(&2u16.to_le_bytes());
        pvd[62..64].copy_from_slice(&2u16.to_le_bytes());
        pvd[64..68].copy_from_slice(&1u32.to_le_bytes());
        pvd[68..72].copy_from_slice(&1u32.to_le_bytes());
        dstring(&mut pvd[72..200], &format!("{now:016X}{label}"));
        charspec(&mut pvd[200..264]);
        charspec(&mut pvd[264..328]);
        ts(&mut pvd[376..388], now);
        regid(&mut pvd[388..420], "*open-iso-edit", false);
        tag(&mut pvd, 1, base);

        let mut iuvd = vec![0u8; 512];
        iuvd[16..20].copy_from_slice(&1u32.to_le_bytes());
        regid(&mut iuvd[20..52], "*UDF LV Info", true);
        charspec(&mut iuvd[52..116]);
        dstring(&mut iuvd[116..244], label);
        regid(&mut iuvd[352..384], "*open-iso-edit", false);
        tag(&mut iuvd, 4, base + 1);

        let mut pd = vec![0u8; 512];
        pd[16..20].copy_from_slice(&2u32.to_le_bytes());
        pd[20..22].copy_from_slice(&1u16.to_le_bytes());
        regid(&mut pd[24..56], "+NSR02", false);
        pd[184..188].copy_from_slice(&1u32.to_le_bytes()); // read only
        pd[188..192].copy_from_slice(&(s as u32).to_le_bytes());
        pd[192..196].copy_from_slice(&part_len.to_le_bytes());
        regid(&mut pd[196..228], "*open-iso-edit", false);
        tag(&mut pd, 5, base + 2);

        let mut lvd = vec![0u8; 446];
        lvd[16..20].copy_from_slice(&3u32.to_le_bytes());
        charspec(&mut lvd[20..84]);
        dstring(&mut lvd[84..212], label);
        lvd[212..216].copy_from_slice(&(BS as u32).to_le_bytes());
        regid(&mut lvd[216..248], "*OSTA UDF Compliant", true);
        long_ad(&mut lvd[248..264], BS as u32, first);
        lvd[264..268].copy_from_slice(&6u32.to_le_bytes());
        lvd[268..272].copy_from_slice(&1u32.to_le_bytes());
        regid(&mut lvd[272..304], "*open-iso-edit", false);
        long_ad(&mut lvd[432..440], 2 * BS as u32, 269);
        lvd[440..446].copy_from_slice(&[1, 6, 1, 0, 0, 0]);
        tag(&mut lvd, 6, base + 3);

        let mut usd = vec![0u8; 24];
        usd[16..20].copy_from_slice(&4u32.to_le_bytes());
        tag(&mut usd, 7, base + 4);

        let mut td = vec![0u8; 512];
        tag(&mut td, 8, base + 5);
        vec![pvd, iuvd, pd, lvd, usd, td]
    };
    for base in [257u32, 263] {
        for (i, d) in vds(base).iter().enumerate() {
            put(m, base as u64 + i as u64, d);
        }
    }
    let mut avdp = vec![0u8; 512];
    long_ad(&mut avdp[16..24], 6 * BS as u32, 257);
    long_ad(&mut avdp[24..32], 6 * BS as u32, 263);
    let anchor = |loc: u32| {
        let mut a = avdp.clone();
        tag(&mut a, 2, loc);
        a
    };
    put(m, 256, &anchor(256));

    // Logical volume integrity descriptor (closed) + terminator.
    let mut lvid = vec![0u8; 134];
    ts(&mut lvid[16..28], now);
    lvid[28..32].copy_from_slice(&1u32.to_le_bytes());
    lvid[40..48].copy_from_slice(&(16 + pl.order.len() as u64).to_le_bytes());
    lvid[72..76].copy_from_slice(&1u32.to_le_bytes());
    lvid[76..80].copy_from_slice(&46u32.to_le_bytes());
    lvid[84..88].copy_from_slice(&part_len.to_le_bytes());
    regid(&mut lvid[88..120], "*open-iso-edit", false);
    lvid[120..124].copy_from_slice(&files.to_le_bytes());
    lvid[124..128].copy_from_slice(&dirs.to_le_bytes());
    for o in [128, 130, 132] {
        lvid[o..o + 2].copy_from_slice(&0x0102u16.to_le_bytes());
    }
    tag(&mut lvid, 9, 269);
    put(m, 269, &lvid);
    let mut td = vec![0u8; 512];
    tag(&mut td, 8, 270);
    put(m, 270, &td);

    // File set descriptor + terminator (partition relative).
    let mut fsd = vec![0u8; 512];
    ts(&mut fsd[16..28], now);
    fsd[28..30].copy_from_slice(&3u16.to_le_bytes());
    fsd[30..32].copy_from_slice(&3u16.to_le_bytes());
    fsd[32..36].copy_from_slice(&1u32.to_le_bytes());
    fsd[36..40].copy_from_slice(&1u32.to_le_bytes());
    charspec(&mut fsd[48..112]);
    dstring(&mut fsd[112..240], label);
    charspec(&mut fsd[240..304]);
    dstring(&mut fsd[304..336], label);
    long_ad(&mut fsd[400..416], BS as u32, pl.fe[ROOT]);
    regid(&mut fsd[416..448], "*OSTA UDF Compliant", true);
    tag(&mut fsd, 256, first);
    put(m, s + first as u64, &fsd);
    let mut td = vec![0u8; 512];
    tag(&mut td, 8, first + 1);
    put(m, s + first as u64 + 1, &td);

    // File entries and directory bodies.
    for (uid, &id) in pl.order.iter().enumerate() {
        let uid = if id == ROOT { 0 } else { 16 + uid as u64 };
        let node = &p.nodes[id];
        let lbn = pl.fe[id];
        let fe = if node.is_dir() {
            let subdirs = kids(p, id).filter(|&c| p.nodes[c].is_dir()).count();
            let (dl, len) = pl.dir[id];
            let mut body = vec![];
            let fid = |body: &mut Vec<u8>, ch: u8, target: NodeId, name: &[u8]| {
                let mut f = vec![0u8; fid_len(name.len())];
                f[16..18].copy_from_slice(&1u16.to_le_bytes());
                f[18] = ch;
                f[19] = name.len() as u8;
                long_ad(&mut f[20..36], BS as u32, pl.fe[target]);
                f[38..38 + name.len()].copy_from_slice(name);
                tag(&mut f, 257, dl + (body.len() / BS) as u32);
                body.extend(f);
            };
            fid(&mut body, 0x0A, node.parent.unwrap_or(ROOT), &[]);
            for c in kids(p, id) {
                let ch = if p.nodes[c].is_dir() { 2 } else { 0 };
                fid(&mut body, ch, c, &pl.names[c]);
            }
            debug_assert_eq!(body.len() as u64, len);
            put(m, s + dl as u64, &body);
            file_entry(p, id, lbn, uid, 1 + subdirs as u16, len, Some(dl))
        } else {
            let (lba, size) = file(id);
            let data = (size > 0).then(|| (lba as u64 - s) as u32);
            file_entry(p, id, lbn, uid, 1, size, data)
        };
        put(m, s + lbn as u64, &fe);
    }
    anchor(last as u32)
}
