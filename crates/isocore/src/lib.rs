//! `isocore`: read, edit and write optical disc images.
//!
//! * Reading: ISO 9660 (incl. multi-extent files), Joliet, Rock Ridge, UDF 1.02–2.60, El Torito.
//! * Writing: ISO 9660 + Joliet + Rock Ridge, El Torito boot entries preserved/added.
//! * Tools: parallel extraction, single-pass multi-hash, raw write to block devices.
//!
//! All heavy operations report through a shared [`Progress`] and can be cancelled.

pub mod boot;
pub mod copy;
pub mod error;
pub mod extract;
pub mod hash;
pub mod iso9660;
pub mod project;
pub mod time;
pub mod udf;
mod udfw;
pub mod usb;
pub mod writer;

pub use error::{Error, Result};
pub use project::{Node, NodeId, NodeKind, Project, Source};

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const SECTOR: u64 = 2048;

/// Shared progress/cancellation state of a long running job.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    cancel: AtomicBool,
}

impl Progress {
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }
    pub fn set_total(&self, n: u64) {
        self.total.store(n, Ordering::Relaxed);
    }
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 {
            0.0
        } else {
            (self.done.load(Ordering::Relaxed) as f64 / t as f64).min(1.0) as f32
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub(crate) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub(crate) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub(crate) fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Human readable byte size (binary units).
pub fn human_size(n: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}
