//! Raw image writing to removable drives (Linux).

use crate::{Error, Progress, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Device {
    pub path: PathBuf,
    pub model: String,
    pub size: u64,
    pub mounts: Vec<String>,
}

#[cfg(target_os = "linux")]
pub fn list() -> Vec<Device> {
    let rd = |p: PathBuf| {
        std::fs::read_to_string(p)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut out = vec![];
    let Ok(entries) = std::fs::read_dir("/sys/block") else {
        return out;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if ["loop", "ram", "zram", "sr", "dm-", "md", "nbd", "fd"]
            .iter()
            .any(|p| name.starts_with(p))
        {
            continue;
        }
        let sys = e.path();
        let real = std::fs::canonicalize(&sys).unwrap_or_default();
        let removable = rd(sys.join("removable")) == "1" || real.to_string_lossy().contains("/usb");
        let size = rd(sys.join("size")).parse::<u64>().unwrap_or(0) * 512;
        if !removable || size == 0 {
            continue;
        }
        let model = format!(
            "{} {}",
            rd(sys.join("device/vendor")),
            rd(sys.join("device/model"))
        )
        .trim()
        .to_string();
        let dev = format!("/dev/{name}");
        let m = mounts
            .lines()
            .filter(|l| l.split(' ').next().is_some_and(|d| d.starts_with(&dev)))
            .filter_map(|l| l.split(' ').nth(1).map(|s| s.replace("\\040", " ")))
            .collect();
        out.push(Device {
            path: dev.into(),
            model: if model.is_empty() { name } else { model },
            size,
            mounts: m,
        });
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn list() -> Vec<Device> {
    vec![]
}

pub const SUPPORTED: bool = cfg!(target_os = "linux");

/// Write `image` to the raw device, optionally verifying it afterwards.
/// Progress total is image size (×2 with verification).
#[cfg(target_os = "linux")]
pub fn write_image(image: &Path, dev: &Device, verify: bool, pr: &Progress) -> Result<()> {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    // The list may be minutes old: the stick could have been swapped or mounted since.
    let dev = &list()
        .into_iter()
        .find(|d| d.path == dev.path && d.size == dev.size && d.model == dev.model)
        .ok_or_else(|| {
            Error::Invalid(format!(
                "{} is no longer the selected drive. Refresh the list.",
                dev.path.display()
            ))
        })?;
    if !dev.mounts.is_empty() {
        return Err(Error::Invalid(format!(
            "{} is mounted at {}. Unmount it first.",
            dev.path.display(),
            dev.mounts.join(", ")
        )));
    }
    let mut src = File::open(image)?;
    let len = src.metadata()?.len();
    if len > dev.size {
        return Err(Error::Invalid(
            "image is larger than the target drive".into(),
        ));
    }
    pr.set_total(if verify { len * 2 } else { len });
    // O_EXCL on a block device: the kernel refuses (EBUSY) while any partition is
    // mounted, used as swap or held by LVM/LUKS/RAID, which /proc/mounts misses.
    let mut out = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_EXCL)
        .open(&dev.path)
        .map_err(|e| {
        if e.raw_os_error() == Some(libc::EBUSY) {
            Error::Invalid(format!(
                "{} is in use (mounted, swap, LVM or encrypted volume). Release it first.",
                dev.path.display()
            ))
        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
            Error::Invalid(format!(
                "No permission to write {}. Add your user to the `disk` group or install polkit (pkexec).",
                dev.path.display()
            ))
        } else {
            e.into()
        }
    })?;
    const CHUNK: usize = 4 << 20;
    let mut buf = vec![0u8; CHUNK];
    let mut since_sync = 0usize;
    loop {
        pr.check()?;
        let n = read_full(&mut src, &mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        pr.add(n as u64);
        since_sync += n;
        // Flush regularly so progress reflects the device, not the page cache.
        if since_sync >= 64 << 20 {
            out.sync_data()?;
            since_sync = 0;
        }
    }
    out.sync_all()?;
    if verify {
        // Drop cached pages so we really read back from the device.
        unsafe { libc::posix_fadvise(out.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        drop(out);
        let mut a = File::open(image)?;
        let mut b = File::open(&dev.path)?;
        let mut buf2 = vec![0u8; CHUNK];
        let mut left = len;
        while left > 0 {
            pr.check()?;
            let want = (left as usize).min(CHUNK);
            a.read_exact(&mut buf[..want])?;
            b.read_exact(&mut buf2[..want])?;
            if buf[..want] != buf2[..want] {
                return Err(Error::Invalid(format!(
                    "verification failed at byte {}",
                    len - left
                )));
            }
            left -= want as u64;
            pr.add(want as u64);
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn write_image(_image: &Path, _dev: &Device, _verify: bool, _pr: &Progress) -> Result<()> {
    Err(Error::Invalid(
        "writing to USB drives is only supported on Linux".into(),
    ))
}

#[cfg(target_os = "linux")]
fn read_full(f: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// First argument that turns the binary into the privileged write helper.
pub const HELPER_ARG: &str = "--write-usb";

/// Write as the current user when the device is writable, otherwise through
/// `pkexec <exe> --write-usb …`: only this small helper runs as root, never the GUI.
#[cfg(target_os = "linux")]
pub fn write_image_privileged(
    exe: &Path,
    image: &Path,
    dev: &Device,
    verify: bool,
    pr: &Progress,
) -> Result<()> {
    use std::io::BufRead;
    use std::os::unix::ffi::OsStrExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;

    let c = std::ffi::CString::new(dev.path.as_os_str().as_bytes()).unwrap_or_default();
    if unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0 {
        return write_image(image, dev, verify, pr);
    }
    let mut child = Command::new("pkexec")
        .arg(exe)
        .arg(HELPER_ARG)
        .arg(image)
        .arg(&dev.path)
        .arg(dev.size.to_string())
        .arg(if verify { "verify" } else { "noverify" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            Error::Invalid(format!(
                "No permission to write {} and pkexec could not be started ({e}). Add your user to the `disk` group.",
                dev.path.display()
            ))
        })?;
    // Closing the helper's stdin is our cancel signal (we may not signal a root process).
    let stdin = child.stdin.take();
    let out = child.stdout.take().expect("piped");
    let err = child.stderr.take().expect("piped");
    let err = std::thread::spawn(move || std::io::read_to_string(err).unwrap_or_default());
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let _stdin = stdin;
            while !pr.cancelled() && !done.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
        for line in std::io::BufReader::new(out).lines().map_while(|l| l.ok()) {
            let mut it = line.split(' ').map(|n| n.parse::<u64>().unwrap_or(0));
            if let (Some(d), Some(t)) = (it.next(), it.next()) {
                pr.set_total(t);
                pr.done.store(d, Ordering::Relaxed);
            }
        }
        done.store(true, Ordering::Relaxed); // helper exited: release the watcher
    });
    let status = child.wait()?;
    let msg = err.join().unwrap_or_default();
    match status.code() {
        Some(0) => Ok(()),
        // 2: helper saw the cancel; 126: the user dismissed the password prompt.
        Some(2) | Some(126) => Err(Error::Cancelled),
        _ if pr.cancelled() => Err(Error::Cancelled),
        _ => Err(Error::Invalid(match msg.trim().lines().last() {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => format!("writing as administrator failed ({status})"),
        })),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn write_image_privileged(
    _exe: &Path,
    image: &Path,
    dev: &Device,
    verify: bool,
    pr: &Progress,
) -> Result<()> {
    write_image(image, dev, verify, pr)
}

/// Entry point of the root helper: `<image> <device> <size> verify|noverify`.
/// Writes only to a drive that `list()` shows as removable, with the size the user picked.
/// Prints "done total" progress lines; exit 0 ok, 1 error (message on stderr), 2 cancelled.
pub fn helper_main(args: &[std::ffi::OsString]) -> i32 {
    let [image, dev, size, verify] = args else {
        eprintln!("usage: {HELPER_ARG} <image> <device> <size> verify|noverify");
        return 1;
    };
    let size: u64 = size.to_str().and_then(|s| s.parse().ok()).unwrap_or(0);
    let Some(dev) = list()
        .into_iter()
        .find(|d| d.path.as_os_str() == dev.as_os_str() && d.size == size)
    else {
        eprintln!(
            "{} is not a removable drive of the selected size.",
            PathBuf::from(dev).display()
        );
        return 1;
    };
    let pr = std::sync::Arc::new(Progress::default());
    {
        // EOF on stdin = the app cancelled or died.
        let pr = pr.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            pr.cancel();
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let p2 = pr.clone();
    let image = PathBuf::from(image);
    let verify = verify == "verify";
    std::thread::spawn(move || tx.send(write_image(&image, &dev, verify, &p2)));
    let report = || {
        use std::sync::atomic::Ordering::Relaxed;
        println!("{} {}", pr.done.load(Relaxed), pr.total.load(Relaxed));
    };
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => report(),
            Ok(r) => {
                report();
                return match r {
                    Ok(()) => 0,
                    Err(Error::Cancelled) => 2,
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                };
            }
            Err(_) => return 1,
        }
    }
}
