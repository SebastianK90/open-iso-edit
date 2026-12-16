//! Low level positional I/O. Ranged copies go through `std::io::copy` on
//! `Take<&File>` → `File`, which on Linux becomes `copy_file_range(2)`
//! (in-kernel copy, reflinks on btrfs/XFS) with a fallback to `sendfile`/read+write.

use crate::project::{Extent, SPARSE, Source};
use crate::{Error, Progress, Result};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

const CHUNK: u64 = 16 << 20;

#[cfg(unix)]
pub fn read_exact_at(f: &File, buf: &mut [u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
}
#[cfg(windows)]
pub fn read_exact_at(f: &File, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match f.seek_read(buf, off)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                buf = &mut buf[n..];
                off += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub fn write_all_at(f: &File, buf: &[u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}
#[cfg(windows)]
pub fn write_all_at(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

/// Copy `len` bytes from `src@src_off` to `dst@dst_off`. Returns bytes copied
/// (less than `len` only if the source ended early).
pub fn copy_range(
    src: &File,
    src_off: u64,
    dst: &mut File,
    dst_off: u64,
    len: u64,
    pr: &Progress,
) -> Result<u64> {
    // std's copy on Windows moves 8 KiB at a time; large positional chunks are much faster.
    #[cfg(windows)]
    {
        let mut buf = vec![0u8; len.min(4 << 20) as usize];
        let mut done = 0;
        while done < len {
            pr.check()?;
            let n = buf.len().min((len - done) as usize);
            if let Err(e) = read_exact_at(src, &mut buf[..n], src_off + done) {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(e.into());
            }
            write_all_at(dst, &buf[..n], dst_off + done)?;
            pr.add(n as u64);
            done += n as u64;
        }
        return Ok(done);
    }
    #[allow(unreachable_code)]
    let mut s = src;
    s.seek(SeekFrom::Start(src_off))?;
    dst.seek(SeekFrom::Start(dst_off))?;
    let mut left = len;
    while left > 0 {
        pr.check()?;
        let want = left.min(CHUNK);
        let n = io::copy(&mut s.take(want), dst)?;
        pr.add(n);
        left -= n;
        if n < want {
            break;
        }
    }
    Ok(len - left)
}

/// Per-thread handle cache for the backing image.
pub struct Handles {
    image_path: Option<std::path::PathBuf>,
    image: Option<File>,
}

impl Handles {
    pub fn new(image_path: Option<&std::path::Path>) -> Self {
        Handles {
            image_path: image_path.map(Into::into),
            image: None,
        }
    }
    fn image(&mut self) -> Result<&File> {
        if self.image.is_none() {
            let p = self
                .image_path
                .as_ref()
                .ok_or_else(|| Error::Invalid("no backing image".into()))?;
            self.image = Some(File::open(p)?);
        }
        Ok(self.image.as_ref().unwrap())
    }

    /// Write the bytes of `src` (`size` bytes) to `dst` at `at`. `dst` must
    /// already be zero-filled/extended (sparse regions are skipped).
    pub fn write_source(
        &mut self,
        src: &Source,
        size: u64,
        dst: &mut File,
        at: u64,
        pr: &Progress,
    ) -> Result<()> {
        match src {
            Source::None => {}
            Source::Bytes(b) => {
                let n = (b.len() as u64).min(size) as usize;
                write_all_at(dst, &b[..n], at)?;
                pr.add(n as u64);
            }
            Source::Image(extents) => {
                let img = self.image()?;
                let mut o = 0;
                for &Extent { pos, len } in extents {
                    let len = len.min(size - o);
                    if pos != SPARSE {
                        let n = copy_range(img, pos, dst, at + o, len, pr)?;
                        if n < len {
                            return Err(Error::Format("image is truncated".into()));
                        }
                    } else {
                        pr.add(len);
                    }
                    o += len;
                    if o >= size {
                        break;
                    }
                }
            }
            Source::Local(p) => {
                let f = File::open(p).map_err(|e| Error::IoPath {
                    path: p.clone(),
                    source: e,
                })?;
                // A file that shrank since it was added leaves zeros; one that grew is cut.
                let n = copy_range(&f, 0, dst, at, size, pr)?;
                pr.add(size - n);
            }
        }
        Ok(())
    }
}

/// Read a whole (small) source into memory.
pub fn read_source(h: &mut Handles, src: &Source, size: u64) -> Result<Vec<u8>> {
    let mut v = vec![0u8; size as usize];
    match src {
        Source::None => {}
        Source::Bytes(b) => {
            v[..b.len().min(size as usize)].copy_from_slice(&b[..b.len().min(size as usize)])
        }
        Source::Local(p) => {
            let mut f = File::open(p)?;
            let mut n = 0;
            while n < v.len() {
                match f.read(&mut v[n..])? {
                    0 => break,
                    k => n += k,
                }
            }
        }
        Source::Image(ext) => {
            let img = h.image()?;
            let mut o = 0usize;
            for e in ext {
                let l = (e.len as usize).min(v.len() - o);
                if e.pos != SPARSE {
                    read_exact_at(img, &mut v[o..o + l], e.pos)?;
                }
                o += l;
            }
        }
    }
    Ok(v)
}

pub fn write_zeros(w: &mut impl Write, mut n: u64) -> io::Result<()> {
    static Z: [u8; 65536] = [0; 65536];
    while n > 0 {
        let k = n.min(Z.len() as u64) as usize;
        w.write_all(&Z[..k])?;
        n -= k as u64;
    }
    Ok(())
}
