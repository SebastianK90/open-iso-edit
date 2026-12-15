//! Single-pass, multi-threaded checksums: one reader feeds MD5, SHA-1,
//! SHA-256 and CRC32 workers in parallel, so the total time is ~max(I/O, slowest hash).

use crate::error::PathCtx;
use crate::{Progress, Result};
use sha2::Digest;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, sync_channel};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hashes {
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    pub crc32: String,
}

impl Hashes {
    /// Which algorithm (if any) matches a pasted checksum.
    pub fn matches(&self, s: &str) -> Option<&'static str> {
        let s = s.trim().to_ascii_lowercase();
        [
            ("MD5", &self.md5),
            ("SHA-1", &self.sha1),
            ("SHA-256", &self.sha256),
            ("CRC32", &self.crc32),
        ]
        .into_iter()
        .find(|(_, h)| **h == s)
        .map(|(n, _)| n)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const CHUNK: usize = 8 << 20;

type Chunk = Arc<Vec<u8>>;

fn worker<'s, H: Send + 's>(
    s: &'s std::thread::Scope<'s, '_>,
    mut h: H,
    update: fn(&mut H, &[u8]),
    finish: fn(H) -> String,
) -> (SyncSender<Chunk>, std::thread::ScopedJoinHandle<'s, String>) {
    let (tx, rx) = sync_channel::<Chunk>(4);
    let j = s.spawn(move || {
        for c in rx {
            update(&mut h, &c);
        }
        finish(h)
    });
    (tx, j)
}

pub fn hash_file(path: &Path, pr: &Progress) -> Result<Hashes> {
    let mut f = File::open(path).at(path)?;
    pr.set_total(f.metadata()?.len());
    std::thread::scope(|s| -> Result<Hashes> {
        let (t1, md5) = worker(
            s,
            md5::Md5::new(),
            |h, d| h.update(d),
            |h| hex(&h.finalize()),
        );
        let (t2, sha1) = worker(
            s,
            sha1::Sha1::new(),
            |h, d| h.update(d),
            |h| hex(&h.finalize()),
        );
        let (t3, sha256) = worker(
            s,
            sha2::Sha256::new(),
            |h, d| h.update(d),
            |h| hex(&h.finalize()),
        );
        let (t4, crc) = worker(
            s,
            crc32fast::Hasher::new(),
            |h, d| h.update(d),
            |h| format!("{:08x}", h.finalize()),
        );
        let txs = [t1, t2, t3, t4];
        let res = (|| -> Result<()> {
            loop {
                pr.check()?;
                let mut buf = vec![0u8; CHUNK];
                let mut n = 0;
                while n < CHUNK {
                    match f.read(&mut buf[n..]).at(path)? {
                        0 => break,
                        k => n += k,
                    }
                }
                buf.truncate(n);
                pr.add(n as u64);
                let c = Arc::new(buf);
                for tx in &txs {
                    let _ = tx.send(c.clone());
                }
                if n < CHUNK {
                    return Ok(());
                }
            }
        })();
        drop(txs);
        let h = Hashes {
            md5: md5.join().unwrap(),
            sha1: sha1.join().unwrap(),
            sha256: sha256.join().unwrap(),
            crc32: crc.join().unwrap(),
        };
        res.map(|_| h)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_vectors() {
        let d = std::env::temp_dir().join("isocore-hash-test");
        std::fs::write(&d, b"abc").unwrap();
        let h = super::hash_file(&d, &Default::default()).unwrap();
        assert_eq!(h.md5, "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(h.sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            h.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(h.crc32, "352441c2");
        assert_eq!(
            h.matches(" BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD "),
            Some("SHA-256")
        );
    }
}
