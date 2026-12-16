//! El Torito boot catalog: read, rebuild, boot-info-table patching.

use crate::copy::read_exact_at;
use crate::error::fmt;
use crate::project::NodeId;
use crate::{Result, SECTOR, le16, le32};
use std::collections::HashMap;
use std::fs::File;
use std::sync::Arc;

pub const PLATFORM_BIOS: u8 = 0;
pub const PLATFORM_EFI: u8 = 0xEF;

#[derive(Debug, Clone)]
pub enum BootImage {
    /// A file in the tree (kept in sync on rebuild).
    Node(NodeId),
    /// Hidden image data not visible in the tree.
    Blob(Arc<[u8]>),
}

#[derive(Debug, Clone)]
pub struct BootEntry {
    pub platform: u8,
    /// 0 = no emulation, 1/2/3 = 1.2/1.44/2.88 MB floppy, 4 = hard disk.
    pub media: u8,
    pub load_segment: u16,
    pub system_type: u8,
    /// Virtual 512-byte sectors loaded by the BIOS.
    pub sector_count: u16,
    pub image: BootImage,
    /// Patch a boot info table (isolinux/GRUB style) at offset 8 on rebuild.
    pub boot_info_table: bool,
}

impl BootEntry {
    pub fn platform_name(&self) -> &'static str {
        match self.platform {
            PLATFORM_BIOS => "BIOS",
            PLATFORM_EFI => "UEFI",
            1 => "PowerPC",
            2 => "Mac",
            _ => "Other",
        }
    }
    pub fn media_name(&self) -> &'static str {
        match self.media {
            0 => "No emulation",
            1 => "1.2 MB floppy",
            2 => "1.44 MB floppy",
            3 => "2.88 MB floppy",
            4 => "Hard disk",
            _ => "Unknown",
        }
    }
    pub fn bios(node: NodeId) -> Self {
        BootEntry {
            platform: PLATFORM_BIOS,
            media: 0,
            load_segment: 0,
            system_type: 0,
            sector_count: 4,
            image: BootImage::Node(node),
            boot_info_table: true,
        }
    }
    pub fn efi(node: NodeId, size: u64) -> Self {
        let count = size.div_ceil(512).min(0xFFFF) as u16;
        BootEntry {
            platform: PLATFORM_EFI,
            media: 0,
            load_segment: 0,
            system_type: 0,
            sector_count: count,
            image: BootImage::Node(node),
            boot_info_table: false,
        }
    }
}

/// Does sector 0 hold an MBR with at least one partition (isohybrid)?
pub fn has_mbr(f: &File) -> Result<bool> {
    let mut b = [0u8; 512];
    read_exact_at(f, &mut b, 0)?;
    Ok(b[510] == 0x55 && b[511] == 0xAA && (0..4).any(|i| b[446 + 16 * i + 4] != 0))
}

fn blob_size(f: &File, media: u8, count: u16, rba: u64) -> Result<u64> {
    Ok(match media {
        1 => 1200 * 1024,
        2 => 1440 * 1024,
        3 => 2880 * 1024,
        4 => {
            let mut m = [0u8; 512];
            read_exact_at(f, &mut m, rba * SECTOR)?;
            (le32(&m, 446 + 8) as u64 + le32(&m, 446 + 12) as u64) * 512
        }
        _ => {
            // EFI images are FAT file systems; their real size is in the BPB.
            let mut m = [0u8; 512];
            read_exact_at(f, &mut m, rba * SECTOR)?;
            let fat = m[510] == 0x55 && m[511] == 0xAA && le16(&m, 11) == 512;
            let fat_size = if le16(&m, 19) != 0 {
                le16(&m, 19) as u64
            } else {
                le32(&m, 32) as u64
            } * 512;
            if fat && fat_size > count as u64 * 512 {
                fat_size
            } else {
                count.max(1) as u64 * 512
            }
        }
    }
    .min(256 << 20))
}

pub fn read_catalog(f: &File, lba: u32, lba_map: &HashMap<u64, NodeId>) -> Result<Vec<BootEntry>> {
    let mut c = vec![0u8; SECTOR as usize];
    read_exact_at(f, &mut c, lba as u64 * SECTOR)?;
    if c[0] != 1 || c[30] != 0x55 || c[31] != 0xAA {
        return Err(fmt("invalid validation entry"));
    }
    let mut raw = vec![(c[1], 32usize)];
    let mut o = 64;
    while o + 32 <= c.len() {
        let h = c[o];
        if h != 0x90 && h != 0x91 {
            break;
        }
        let (plat, n) = (c[o + 1], le16(&c, o + 2) as usize);
        o += 32;
        let mut k = 0;
        while k < n && o + 32 <= c.len() {
            if c[o] != 0x44 {
                raw.push((plat, o));
                k += 1;
            }
            o += 32;
        }
        if h == 0x91 {
            break;
        }
    }
    let mut out = vec![];
    // Entries may all point at the same huge region: cap the hidden images we keep in RAM.
    let mut blob_budget: u64 = 512 << 20;
    for (platform, o) in raw {
        let e = &c[o..o + 32];
        if e[0] != 0x88 {
            continue;
        }
        let media = e[1] & 0x0F;
        let count = le16(e, 6);
        let rba = le32(e, 8) as u64;
        let (image, bit) = match lba_map.get(&(rba * SECTOR)) {
            Some(&n) => {
                let mut h = [0u8; 16];
                read_exact_at(f, &mut h, rba * SECTOR)?;
                (
                    BootImage::Node(n),
                    le32(&h, 8) == 16 && le32(&h, 12) as u64 == rba,
                )
            }
            None => {
                let size = blob_size(f, media, count, rba)?;
                blob_budget = blob_budget
                    .checked_sub(size)
                    .ok_or_else(|| fmt("boot images too large"))?;
                let mut d = vec![0u8; size as usize];
                read_exact_at(f, &mut d, rba * SECTOR)?;
                (BootImage::Blob(Arc::from(d)), false)
            }
        };
        out.push(BootEntry {
            platform,
            media,
            load_segment: le16(e, 2),
            system_type: e[4],
            sector_count: count,
            image,
            boot_info_table: bit,
        });
    }
    Ok(out)
}

/// Build the 2048-byte catalog. `lbas[i]` is the image sector of `entries[i]`.
pub fn catalog(entries: &[BootEntry], lbas: &[u32]) -> Vec<u8> {
    let mut c = vec![0u8; SECTOR as usize];
    c[0] = 1;
    c[1] = entries[0].platform;
    c[4..17].copy_from_slice(b"OPEN-ISO-EDIT");
    c[30] = 0x55;
    c[31] = 0xAA;
    let sum = (0..16).fold(0u16, |a, i| a.wrapping_add(le16(&c, i * 2)));
    c[28..30].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
    let put = |c: &mut [u8], o: usize, e: &BootEntry, lba: u32| {
        c[o] = 0x88;
        c[o + 1] = e.media;
        c[o + 2..o + 4].copy_from_slice(&e.load_segment.to_le_bytes());
        c[o + 4] = e.system_type;
        c[o + 6..o + 8].copy_from_slice(&e.sector_count.to_le_bytes());
        c[o + 8..o + 12].copy_from_slice(&lba.to_le_bytes());
    };
    put(&mut c, 32, &entries[0], lbas[0]);
    let mut o = 64;
    for (i, e) in entries.iter().enumerate().skip(1) {
        if o + 64 > c.len() {
            break;
        }
        c[o] = if i + 1 == entries.len() { 0x91 } else { 0x90 };
        c[o + 1] = e.platform;
        c[o + 2] = 1;
        put(&mut c, o + 32, e, lbas[i]);
        o += 64;
    }
    c
}

/// Fill the boot info table (bytes 8..64) of a no-emulation boot image.
pub fn patch_boot_info_table(img: &mut [u8], file_lba: u32) {
    if img.len() < 64 {
        return;
    }
    let sum = img[64..].chunks(4).fold(0u32, |a, w| {
        let mut b = [0u8; 4];
        b[..w.len()].copy_from_slice(w);
        a.wrapping_add(u32::from_le_bytes(b))
    });
    img[8..12].copy_from_slice(&16u32.to_le_bytes());
    img[12..16].copy_from_slice(&file_lba.to_le_bytes());
    let len = img.len() as u32;
    img[16..20].copy_from_slice(&len.to_le_bytes());
    img[20..24].copy_from_slice(&sum.to_le_bytes());
    img[24..64].fill(0);
}
