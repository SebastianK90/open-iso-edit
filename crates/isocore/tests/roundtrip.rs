//! Build → open → extract round trips, plus interop with xorriso when installed.

use isocore::boot::{BootEntry, BootImage};
use isocore::project::ROOT;
use isocore::{Progress, Project, extract, writer};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("isocore-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn fixture(root: &Path) {
    let w = |p: &str, data: &[u8]| {
        let p = root.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    };
    w("hello.txt", b"hello world\n");
    w("empty", b"");
    w("deep/a/b/c/d/e/f/g/h/i/deep.txt", b"deep");
    w(&format!("{}.txt", "L".repeat(220)), b"long name");
    w("Ünïcödé/日本語.txt", b"unicode");
    w("README", b"upper");
    w("readme", b"lower");
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 + i / 13) as u8).collect();
    w("big.bin", &big);
    for i in 0..150 {
        w(&format!("many/file_{i}.dat"), format!("{i}").as_bytes());
    }
    fs::create_dir_all(root.join("emptydir")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../hello.txt", root.join("many/link")).unwrap();
}

/// Compare two directory trees byte by byte (symlinks by target).
fn same_tree(a: &Path, b: &Path) {
    let mut ea: Vec<_> = fs::read_dir(a)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let mut eb: Vec<_> = fs::read_dir(b)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    ea.sort();
    eb.sort();
    assert_eq!(ea, eb, "entries differ in {}", a.display());
    for n in ea {
        let (pa, pb) = (a.join(&n), b.join(&n));
        let ma = fs::symlink_metadata(&pa).unwrap();
        if ma.is_symlink() {
            assert_eq!(fs::read_link(&pa).unwrap(), fs::read_link(&pb).unwrap());
        } else if ma.is_dir() {
            same_tree(&pa, &pb);
        } else {
            assert!(
                fs::read(&pa).unwrap() == fs::read(&pb).unwrap(),
                "content differs: {}",
                pa.display()
            );
        }
    }
}

#[test]
fn build_open_extract() {
    let d = tmp("rt");
    fixture(&d.join("src"));
    let mut p = Project::from_folder(&d.join("src")).unwrap();
    p.volume_label = "Round Trip".into();
    let iso = d.join("out.iso");
    writer::write_iso(&p, &iso, Default::default(), &Progress::default()).unwrap();

    let q = Project::open(&iso).unwrap();
    assert_eq!(q.info.volume_id, "ROUND_TRIP");
    assert!(q.info.filesystems.iter().any(|f| f == "Rock Ridge"));
    assert!(q.info.filesystems.iter().any(|f| f == "Joliet"));
    assert_eq!(p.stats(ROOT).files, q.stats(ROOT).files);
    extract::extract(&q, &[ROOT], &d.join("x"), &Progress::default()).unwrap();
    same_tree(&d.join("src"), &d.join("x"));

    // Edit: remove a folder, add one, rename, rebuild from the image itself.
    let mut q = q;
    let many = q.child_named(ROOT, "many").unwrap();
    q.remove(many);
    q.rename(q.child_named(ROOT, "hello.txt").unwrap(), "hallo.txt")
        .unwrap();
    fs::create_dir_all(d.join("add/new")).unwrap();
    fs::write(d.join("add/new/x.txt"), b"added").unwrap();
    q.add_local(ROOT, &d.join("add/new")).unwrap();
    writer::write_iso(&q, &iso, Default::default(), &Progress::default()).unwrap(); // in place
    let r = Project::open(&iso).unwrap();
    assert!(r.child_named(ROOT, "many").is_none());
    assert!(r.child_named(ROOT, "hallo.txt").is_some());
    let x = r
        .child_named(r.child_named(ROOT, "new").unwrap(), "x.txt")
        .unwrap();
    let _ = x;
    extract::extract(&r, &[ROOT], &d.join("y"), &Progress::default()).unwrap();
    assert_eq!(fs::read(d.join("y/hallo.txt")).unwrap(), b"hello world\n");
    assert_eq!(fs::read(d.join("y/new/x.txt")).unwrap(), b"added");
    same_tree(&d.join("src/deep"), &d.join("y/deep"));
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn boot_entries_survive_rebuild() {
    let d = tmp("boot");
    let src = d.join("src");
    fs::create_dir_all(src.join("boot")).unwrap();
    let mut img = vec![0u8; 8192];
    img.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
    img[8..64].fill(0); // isolinux/GRUB reserve the boot info table as zeros
    fs::write(src.join("boot/loader.bin"), &img).unwrap();
    fs::write(src.join("efi.img"), vec![1u8; 4096]).unwrap();
    let mut p = Project::from_folder(&src).unwrap();
    let bios = p
        .child_named(p.child_named(ROOT, "boot").unwrap(), "loader.bin")
        .unwrap();
    let efi = p.child_named(ROOT, "efi.img").unwrap();
    p.boot = vec![BootEntry::bios(bios), BootEntry::efi(efi, 4096)];
    let iso = d.join("boot.iso");
    writer::write_iso(&p, &iso, Default::default(), &Progress::default()).unwrap();

    let q = Project::open(&iso).unwrap();
    assert_eq!(q.boot.len(), 2);
    assert!(
        q.boot[0].boot_info_table,
        "boot info table must be patched and detected"
    );
    assert!(matches!(q.boot[0].image, BootImage::Node(n) if q.path(n) == "/boot/loader.bin"));
    assert!(matches!(q.boot[1].image, BootImage::Node(n) if q.path(n) == "/efi.img"));
    let iso2 = d.join("boot2.iso");
    writer::write_iso(&q, &iso2, Default::default(), &Progress::default()).unwrap();
    let r = Project::open(&iso2).unwrap();
    assert_eq!(r.boot.len(), 2);
    assert!(r.boot[0].boot_info_table);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn loader_without_info_table_is_not_patched() {
    // Loaders like etfsboot.com have code at bytes 8..64: patching would break them.
    let d = tmp("nobit");
    let src = d.join("src");
    fs::create_dir_all(&src).unwrap();
    let img: Vec<u8> = (0..4096u32).map(|i| (i % 251 + 1) as u8).collect();
    fs::write(src.join("loader.bin"), &img).unwrap();
    let mut p = Project::from_folder(&src).unwrap();
    p.boot = vec![BootEntry::bios(p.child_named(ROOT, "loader.bin").unwrap())];
    let iso = d.join("nobit.iso");
    writer::write_iso(&p, &iso, Default::default(), &Progress::default()).unwrap();
    let q = Project::open(&iso).unwrap();
    let out = d.join("out");
    extract::extract(&q, &[ROOT], &out, &Progress::default()).unwrap();
    assert_eq!(fs::read(out.join("loader.bin")).unwrap(), img);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn xorriso_interop() {
    if Command::new("xorriso").arg("-version").output().is_err() {
        eprintln!("xorriso not installed, skipping");
        return;
    }
    let d = tmp("xo");
    fixture(&d.join("src"));
    // Their image → our reader
    let theirs = d.join("theirs.iso");
    let ok = Command::new("xorriso")
        .args(["-as", "mkisofs", "-quiet", "-R", "-J", "-o"])
        .arg(&theirs)
        .arg(d.join("src"))
        .status()
        .unwrap();
    assert!(ok.success());
    let p = Project::open(&theirs).unwrap();
    extract::extract(&p, &[ROOT], &d.join("a"), &Progress::default()).unwrap();
    same_tree(&d.join("src"), &d.join("a"));
    // Our image → their reader
    let ours = d.join("ours.iso");
    writer::write_iso(
        &Project::from_folder(&d.join("src")).unwrap(),
        &ours,
        Default::default(),
        &Progress::default(),
    )
    .unwrap();
    let out = Command::new("xorriso")
        .args(["-osirrox", "on", "-indev"])
        .arg(&ours)
        .args(["-extract", "/"])
        .arg(d.join("b"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    same_tree(&d.join("src"), &d.join("b"));
    fs::remove_dir_all(&d).unwrap();
}

/// Without Rock Ridge the UDF bridge is the tree that gets loaded: it must match the source.
#[test]
fn udf_bridge() {
    let d = tmp("udf");
    let src = d.join("src");
    for (p, data) in [
        ("efi/microsoft/boot/bcd", vec![7u8; 32768]),
        ("Ünïcödé/日本語.txt", b"unicode".to_vec()),
        ("empty", vec![]),
        (
            "big.bin",
            (0..3_000_000u32).map(|i| (i * 7) as u8).collect(),
        ),
    ] {
        let p = src.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    let p = Project::from_folder(&src).unwrap();
    let iso = d.join("out.iso");
    let opts = writer::WriteOptions {
        rock_ridge: false,
        ..Default::default()
    };
    writer::write_iso(&p, &iso, opts, &Progress::default()).unwrap();
    let q = Project::open(&iso).unwrap();
    assert_eq!(q.info.tree_source, "UDF 1.02");
    extract::extract(&q, &[ROOT], &d.join("x"), &Progress::default()).unwrap();
    same_tree(&src, &d.join("x"));
    if Command::new("udfinfo").arg("--help").output().is_ok() {
        let out = Command::new("udfinfo").arg(&iso).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn many_similar_names_write_fast() {
    // Names that collapse to one ISO 9660 identifier used to cost O(n²) suffix probes.
    let d = tmp("similar");
    let mut p = Project::new();
    for i in 0..20_000 {
        let name = format!("a_very_long_common_file_name_prefix_{i:05}.txt");
        p.push(
            ROOT,
            isocore::project::file_node(&name, 0, 0, isocore::Source::None),
        );
    }
    let t = std::time::Instant::now();
    writer::write_iso(
        &p,
        &d.join("s.iso"),
        Default::default(),
        &Progress::default(),
    )
    .unwrap();
    assert!(t.elapsed().as_secs() < 5, "took {:?}", t.elapsed());
    let q = Project::open(&d.join("s.iso")).unwrap();
    assert_eq!(q.nodes[ROOT].children.len(), 20_000);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn cancel_open_and_add() {
    let d = tmp("cancel");
    fixture(&d.join("src"));
    let mut p = Project::from_folder(&d.join("src")).unwrap();
    writer::write_iso(
        &p,
        &d.join("c.iso"),
        Default::default(),
        &Progress::default(),
    )
    .unwrap();

    let pr = Progress::default();
    Project::open_with(&d.join("c.iso"), &pr).unwrap();
    assert!(pr.done.load(std::sync::atomic::Ordering::Relaxed) > 150);

    pr.cancel();
    let cancelled = |r| matches!(r, Err(isocore::Error::Cancelled));
    assert!(cancelled(
        Project::open_with(&d.join("c.iso"), &pr).map(|_| ())
    ));
    assert!(cancelled(
        Project::from_folder_with(&d.join("src"), &pr).map(|_| ())
    ));
    assert!(cancelled(
        p.add_local_with(ROOT, &d.join("src"), &pr).map(|_| ())
    ));
    fs::remove_dir_all(&d).unwrap();
}

/// Boot images that no file in the tree points at (common on Windows install discs) are kept
/// byte for byte when an edited image is saved.
#[test]
fn hidden_boot_images_survive_rebuild() {
    let d = tmp("hidden");
    let bios: Vec<u8> = (0..2048u32).map(|i| (i % 251 + 1) as u8).collect();
    // The catalog only says "1 sector" for the UEFI image; its real size is in the FAT header.
    let mut fat: Vec<u8> = (0..8192u32).map(|i| (i % 241) as u8).collect();
    fat[11..13].copy_from_slice(&512u16.to_le_bytes());
    fat[19..21].copy_from_slice(&16u16.to_le_bytes());
    fat[510..512].copy_from_slice(&[0x55, 0xAA]);
    let blob = |b: &[u8]| BootImage::Blob(b.to_vec().into());
    let mut p = Project::new();
    p.boot = vec![
        BootEntry {
            image: blob(&bios),
            ..BootEntry::bios(ROOT)
        },
        BootEntry {
            image: blob(&fat),
            ..BootEntry::efi(ROOT, 512)
        },
    ];
    let iso = d.join("a.iso");
    writer::write_iso(&p, &iso, Default::default(), &Progress::default()).unwrap();
    for _ in 0..2 {
        let mut q = Project::open(&iso).unwrap();
        let got: Vec<&[u8]> = q
            .boot
            .iter()
            .map(|b| match &b.image {
                BootImage::Blob(b) => &b[..],
                BootImage::Node(n) => panic!("unexpected file {}", q.path(*n)),
            })
            .collect();
        assert!(got == [&bios[..], &fat[..]], "boot images changed");
        q.new_dir(ROOT, &format!("dir{}", q.nodes.len())).unwrap();
        writer::write_iso(&q, &iso, Default::default(), &Progress::default()).unwrap();
    }
    fs::remove_dir_all(&d).unwrap();
}

/// Cancelling or failing while saving over an image must leave that image untouched.
#[test]
fn failed_save_keeps_the_old_image() {
    let d = tmp("failed-save");
    fixture(&d.join("src"));
    let iso = d.join("a.iso");
    let p = Project::from_folder(&d.join("src")).unwrap();
    writer::write_iso(&p, &iso, Default::default(), &Progress::default()).unwrap();
    let before = fs::read(&iso).unwrap();

    let mut q = Project::open(&iso).unwrap();
    let pr = Progress::default();
    pr.cancel();
    let r = writer::write_iso(&q, &iso, Default::default(), &pr);
    assert!(matches!(r, Err(isocore::Error::Cancelled)), "{r:?}");

    // A file that was added and then deleted from the disk before saving.
    fs::write(d.join("gone.bin"), vec![1u8; 5000]).unwrap();
    q.add_local(ROOT, &d.join("gone.bin")).unwrap();
    fs::remove_file(d.join("gone.bin")).unwrap();
    let r = writer::write_iso(&q, &iso, Default::default(), &Progress::default());
    assert!(r.is_err());

    assert!(fs::read(&iso).unwrap() == before, "the old image changed");
    assert!(!d.join("a.iso.part").exists(), "temporary file left behind");
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn edit_rules() {
    let d = tmp("edit-rules");
    let w = |p: &str, data: &str| {
        let p = d.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    };
    w("one/dir/a.txt", "old");
    w("one/dir/keep.txt", "keep");
    w("two/dir/a.txt", "newer");
    w("two/dir/sub/b.txt", "b");
    let mut p = Project::from_folder(&d.join("one")).unwrap();
    let dir = p.child_named(ROOT, "dir").unwrap();
    let a = p.child_named(dir, "a.txt").unwrap();

    // Names that are not valid or already taken are refused and change nothing.
    let long = "x".repeat(256);
    for bad in ["", ".", "..", "a/b", "a\0b", "keep.txt", &long] {
        assert!(p.rename(a, bad).is_err(), "{bad:?}");
        assert!(p.new_dir(dir, bad).is_err(), "{bad:?}");
    }
    assert!(p.rename(ROOT, "x").is_err());
    p.rename(a, "a.txt").unwrap(); // its own name is fine
    assert_eq!(p.stats(ROOT).files, 2);

    // Adding a folder that exists merges it: same names are replaced, the rest stays.
    p.add_local(ROOT, &d.join("two/dir")).unwrap();
    let paths = |p: &Project| {
        let mut v: Vec<_> = p.subtree(ROOT).iter().map(|&i| p.path(i)).collect();
        v.sort();
        v
    };
    assert_eq!(
        paths(&p),
        [
            "/",
            "/dir",
            "/dir/a.txt",
            "/dir/keep.txt",
            "/dir/sub",
            "/dir/sub/b.txt"
        ]
    );
    assert_eq!(p.nodes[p.child_named(dir, "a.txt").unwrap()].size, 5);

    // Removing a folder drops the boot entry and catalog inside it, and only those.
    let keep = p.child_named(dir, "keep.txt").unwrap();
    let other = p.new_dir(ROOT, "other").unwrap();
    p.boot = vec![BootEntry::bios(keep), BootEntry::efi(other, 0)];
    p.boot_catalog = Some(keep);
    p.remove(dir);
    assert!(matches!(p.boot[..], [BootEntry { image: BootImage::Node(n), .. }] if n == other));
    assert_eq!(p.boot_catalog, None);
    assert_eq!(paths(&p), ["/", "/other"]);
    fs::remove_dir_all(&d).unwrap();
}
