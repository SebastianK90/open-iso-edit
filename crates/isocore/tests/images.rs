//! Tests against images made by other tools (xorriso, genisoimage, mkudffs, grub-mkrescue),
//! deliberately damaged images, and booting saved images in QEMU (BIOS and UEFI).
//!
//! Missing tools skip a test, unless `ISOCORE_REQUIRE_TOOLS=1` (set in CI) turns that into
//! a failure. The test with a file over 4 GiB writes ~8 GB and only runs with `ISOCORE_BIG=1`.
#![cfg(unix)]

use isocore::project::{Extent, ROOT, SPARSE};
use isocore::{Progress, Project, Source, extract, writer};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("isocore-img-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// Is `tool` installed? Panics instead of skipping when CI asks for all tools.
fn have(tool: &str) -> bool {
    let ok = Command::new(tool).arg("--version").output().is_ok();
    if !ok {
        assert!(
            std::env::var_os("ISOCORE_REQUIRE_TOOLS").is_none(),
            "{tool} is required but not installed"
        );
        eprintln!("{tool} not installed, skipping");
    }
    ok
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

/// A small tree with the usual trouble makers: unicode, deep paths, empty files, a symlink.
fn fixture(root: &Path) {
    write(root, "hello.txt", b"hello world\n");
    write(root, "empty", b"");
    write(root, "Ünïcödé/日本語.txt", b"unicode");
    write(root, "deep/a/b/c/d/e/f/g/h/deep.txt", b"deep");
    let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 13) as u8).collect();
    write(root, "data/big.bin", &big);
    for i in 0..40 {
        write(root, &format!("data/f{i}.txt"), format!("{i}").as_bytes());
    }
    write(root, "boot/loader.bin", &loader());
    fs::create_dir_all(root.join("emptydir")).unwrap();
    std::os::unix::fs::symlink("../hello.txt", root.join("data/link")).unwrap();
}

/// A fake no-emulation boot loader that reserves the boot info table (bytes 8..64).
fn loader() -> Vec<u8> {
    let mut b: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    b[8..64].fill(0);
    b
}

/// Clear the boot info table that El Torito writers patch into the extracted loader.
fn unpatch_loader(dir: &Path) {
    let p = dir.join("boot/loader.bin");
    let mut b = fs::read(&p).unwrap();
    b[8..64].fill(0);
    fs::write(p, b).unwrap();
}

/// Compare two trees: names, contents, symlink targets.
fn same_tree(a: &Path, b: &Path) {
    let names = |d: &Path| {
        let mut v: Vec<_> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        v.sort();
        v
    };
    let ea = names(a);
    assert_eq!(ea, names(b), "entries differ in {}", a.display());
    for n in ea {
        let (pa, pb) = (a.join(&n), b.join(&n));
        let m = fs::symlink_metadata(&pa).unwrap();
        if m.is_symlink() {
            assert_eq!(fs::read_link(&pa).unwrap(), fs::read_link(&pb).unwrap());
        } else if m.is_dir() {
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

fn xorriso_iso(src: &Path, out: &Path, args: &[&str]) {
    run(Command::new("xorriso")
        .args(["-as", "mkisofs", "-quiet", "-input-charset", "UTF-8"])
        .args(args)
        .arg("-o")
        .arg(out)
        .arg(src));
}

/// Paths (files and dirs) that `isoinfo` lists for an image, for one name space.
fn isoinfo_paths(iso: &Path, names: &str) -> Vec<String> {
    let out = run(Command::new("isoinfo").args(["-f", names, "-i"]).arg(iso));
    let mut v: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    v.sort();
    v
}

fn src_paths(root: &Path) -> Vec<String> {
    fn walk(root: &Path, d: &Path, v: &mut Vec<String>) {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            v.push(format!("/{}", p.strip_prefix(root).unwrap().display()));
            if p.is_dir() && !p.is_symlink() {
                walk(root, &p, v);
            }
        }
    }
    let mut v = vec![];
    walk(root, root, &mut v);
    v.sort();
    v
}

// ---------------------------------------------------------------------------------------
// 1. Images made by other tools

#[test]
fn opens_images_from_other_tools() {
    if !have("xorriso") {
        return;
    }
    let d = tmp("other");
    let src = d.join("src");
    fixture(&src);
    let x = |name: &str| d.join(name);

    // Rock Ridge and Joliet trees hold the exact names: compare the whole tree.
    for (name, args, tree) in [
        ("rr.iso", &["-R"][..], "ISO 9660 + Rock Ridge"),
        ("rr-joliet.iso", &["-R", "-J"][..], "ISO 9660 + Rock Ridge"),
        (
            "eltorito.iso",
            &[
                "-R",
                "-J",
                "-b",
                "boot/loader.bin",
                "-no-emul-boot",
                "-boot-info-table",
            ][..],
            "ISO 9660 + Rock Ridge",
        ),
        (
            "joliet.iso",
            &["--norock", "-J", "-joliet-long"][..],
            "Joliet",
        ),
    ] {
        xorriso_iso(&src, &x(name), args);
        let p = Project::open(&x(name)).unwrap();
        assert_eq!(p.info.tree_source, tree, "{name}");
        let out = d.join(format!("x-{name}"));
        extract::extract(&p, &[ROOT], &out, &Progress::default()).unwrap();
        if name == "eltorito.iso" {
            fs::remove_file(out.join("boot.catalog")).unwrap();
            unpatch_loader(&out);
        }
        if name == "joliet.iso" {
            // Joliet has no symlinks: xorriso leaves the link out.
            fs::remove_file(src.join("data/link")).unwrap();
            same_tree(&src, &out);
            std::os::unix::fs::symlink("../hello.txt", src.join("data/link")).unwrap();
        } else {
            same_tree(&src, &out);
        }
    }
    let p = Project::open(&x("eltorito.iso")).unwrap();
    assert_eq!(p.boot.len(), 1);
    assert!(p.boot[0].boot_info_table);

    // Plain ISO 9660 (8.3 names): same number of files and the same bytes.
    xorriso_iso(&src, &x("plain.iso"), &["--norock"]);
    let p = Project::open(&x("plain.iso")).unwrap();
    assert_eq!(p.info.tree_source, "ISO 9660");
    let q = Project::from_folder(&src).unwrap();
    let (a, b) = (p.stats(ROOT), q.stats(ROOT));
    assert_eq!(
        (a.files, a.bytes),
        (b.files - 1, b.bytes),
        "symlink is not a file there"
    );

    // genisoimage writes its own UDF 1.02 bridge.
    if have("genisoimage") {
        run(Command::new("genisoimage")
            .args(["-quiet", "-input-charset", "utf-8", "-udf", "-J", "-o"])
            .arg(x("udf.iso"))
            .arg(&src));
        let p = Project::open(&x("udf.iso")).unwrap();
        assert!(p.info.tree_source.starts_with("UDF"), "{:?}", p.info);
        let out = d.join("x-udf");
        extract::extract(&p, &[ROOT], &out, &Progress::default()).unwrap();
        for f in ["hello.txt", "Ünïcödé/日本語.txt", "data/big.bin", "empty"] {
            assert_eq!(
                fs::read(out.join(f)).unwrap_or_else(|e| panic!("{f}: {e}")),
                fs::read(src.join(f)).unwrap()
            );
        }
    }

    // mkudffs: pure UDF, no ISO 9660 at all.
    if have("mkudffs") {
        for rev in ["0x0102", "0x0150", "0x0201"] {
            let img = x(&format!("udf-{rev}.img"));
            fs::File::create(&img).unwrap().set_len(2 << 20).unwrap();
            run(Command::new("mkudffs")
                .args(["-b", "2048", "-r", rev, "--label", "MKUDF"])
                .arg(&img));
            let p = Project::open(&img).unwrap();
            assert!(p.info.tree_source.starts_with("UDF"), "{rev}: {:?}", p.info);
            assert!(p.info.filesystems.iter().all(|f| f != "ISO 9660"));
        }
    }
    fs::remove_dir_all(&d).unwrap();
}

/// genisoimage moves folders nested deeper than eight levels to `rr_moved` and leaves links:
/// they must show up at their real place again.
#[test]
fn relocated_deep_folders() {
    if !have("genisoimage") {
        return;
    }
    let d = tmp("deep");
    let src = d.join("src");
    write(&src, "1/2/3/4/5/6/7/8/9/10/deep.txt", b"deep");
    write(&src, "1/2/3/4/5/6/7/8/side.txt", b"side");
    let iso = d.join("deep.iso");
    run(Command::new("genisoimage")
        .args(["-quiet", "-R", "-o"])
        .arg(&iso)
        .arg(&src));
    let p = Project::open(&iso).unwrap();
    extract::extract(&p, &[ROOT], &d.join("x"), &Progress::default()).unwrap();
    // The emptied helper folder itself is part of the image.
    let _ = fs::remove_dir(d.join("x/rr_moved"));
    same_tree(&src, &d.join("x"));
    fs::remove_dir_all(&d).unwrap();
}

/// Absolute, dotted and very long symlink targets survive our writer, read back by us and xorriso.
#[test]
fn symlink_targets_survive() {
    let d = tmp("links");
    let src = d.join("src");
    fs::create_dir_all(&src).unwrap();
    let long = format!("{}/{}/end", "a".repeat(200), "b".repeat(255));
    for (name, target) in [
        ("absolute", "/usr/share/doc"),
        ("root", "/"),
        ("dot", "."),
        ("dotted", "./x/../y"),
        ("long", &long),
    ] {
        std::os::unix::fs::symlink(target, src.join(name)).unwrap();
    }
    let p = Project::from_folder(&src).unwrap();
    let iso = d.join("links.iso");
    writer::write_iso(&p, &iso, Default::default(), &Progress::default()).unwrap();
    let q = Project::open(&iso).unwrap();
    extract::extract(&q, &[ROOT], &d.join("x"), &Progress::default()).unwrap();
    same_tree(&src, &d.join("x"));
    if have("xorriso") {
        run(Command::new("xorriso")
            .args(["-osirrox", "on", "-indev"])
            .arg(&iso)
            .args(["-extract", "/"])
            .arg(d.join("y")));
        same_tree(&src, &d.join("y"));
    }
    fs::remove_dir_all(&d).unwrap();
}

// ---------------------------------------------------------------------------------------
// 2. Damaged images

/// Byte offset of `needle` in `hay` (exactly one hit expected).
fn find_once(hay: &[u8], needle: &[u8]) -> usize {
    let hits: Vec<usize> = hay
        .windows(needle.len())
        .enumerate()
        .filter(|(_, w)| *w == needle)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(hits.len(), 1, "{:?}", String::from_utf8_lossy(needle));
    hits[0]
}

/// Sectors holding a UDF (extended) file entry of the given ICB file type (4 dir, 5 file).
fn udf_entries(img: &[u8], ftype: u8) -> Vec<usize> {
    (0..img.len() / 2048)
        .map(|s| s * 2048)
        .filter(|&o| matches!(u16::from_le_bytes([img[o], img[o + 1]]), 261 | 266))
        .filter(|&o| img[o + 27] == ftype)
        .collect()
}

fn ours(d: &Path, files: &[(&str, &[u8])], opts: writer::WriteOptions) -> PathBuf {
    let src = d.join("src");
    for (p, data) in files {
        write(&src, p, data);
    }
    let iso = d.join("ours.iso");
    writer::write_iso(
        &Project::from_folder(&src).unwrap(),
        &iso,
        opts,
        &Progress::default(),
    )
    .unwrap();
    iso
}

const NO_RR: writer::WriteOptions = writer::WriteOptions {
    joliet: true,
    rock_ridge: false,
};

#[test]
fn udf_file_claiming_a_huge_size_is_capped() {
    let d = tmp("udfsize");
    let iso = ours(&d, &[("a.bin", &[7u8; 5000])], NO_RR);
    let mut img = fs::read(&iso).unwrap();
    let fe = udf_entries(&img, 5);
    assert_eq!(fe.len(), 1);
    img[fe[0] + 56..fe[0] + 64].copy_from_slice(&(1u64 << 40).to_le_bytes());
    fs::write(&iso, &img).unwrap();

    let p = Project::open(&iso).unwrap();
    assert!(p.info.tree_source.starts_with("UDF"));
    let a = p.child_named(ROOT, "a.bin").unwrap();
    assert!(p.nodes[a].size <= 6144, "size {}", p.nodes[a].size);
    extract::extract(&p, &[ROOT], &d.join("x"), &Progress::default()).unwrap();
    assert_eq!(fs::read(d.join("x/a.bin")).unwrap()[..5000], [7u8; 5000]);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn udf_failing_half_way_falls_back_cleanly() {
    let d = tmp("udfhalf");
    let iso = ours(
        &d,
        &[("d1/x.txt", b"x"), ("d2/y.txt", b"y"), ("z.txt", b"z")],
        NO_RR,
    );
    let mut img = fs::read(&iso).unwrap();
    // Point a subdirectory's data far outside the partition: the root is already loaded
    // when reading it fails. The root is the directory with the most entries.
    let size = |o: usize| u64::from_le_bytes(img[o + 56..o + 64].try_into().unwrap());
    let dirs = udf_entries(&img, 4);
    assert_eq!(dirs.len(), 3);
    let sub = *dirs.iter().min_by_key(|&&o| size(o)).unwrap();
    assert_eq!(
        u16::from_le_bytes([img[sub], img[sub + 1]]),
        261,
        "short_ad layout below"
    );
    let ad = sub + 176 + u32::from_le_bytes(img[sub + 168..sub + 172].try_into().unwrap()) as usize;
    img[ad + 4..ad + 8].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());
    fs::write(&iso, &img).unwrap();

    let p = Project::open(&iso).unwrap();
    assert_eq!(p.info.tree_source, "Joliet");
    assert!(
        p.info
            .filesystems
            .iter()
            .any(|f| f.starts_with("UDF (unreadable"))
    );
    let mut names: Vec<_> = p.nodes[ROOT]
        .children
        .iter()
        .map(|&c| p.nodes[c].name.as_str())
        .collect();
    names.sort();
    assert_eq!(names, ["d1", "d2", "z.txt"]);
    // No node is left over from the discarded UDF tree.
    assert!(p.nodes.iter().skip(1).all(|n| n.parent.is_some()));
    assert_eq!(p.nodes.len(), 6);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn multi_extent_chain_cut_short_keeps_the_file() {
    let d = tmp("chain");
    let iso = ours(
        &d,
        &[("A.BIN", &[1u8; 3000]), ("B.BIN", &[2u8; 100])],
        writer::WriteOptions {
            joliet: false,
            rock_ridge: false,
        },
    );
    let mut img = fs::read(&iso).unwrap();
    // Mark both records as "more extents follow" although none do.
    for name in [&b"A.BIN;1"[..], b"B.BIN;1"] {
        let at = find_once(&img, name) - 33; // name starts at byte 33 of the record
        img[at + 25] |= 0x80;
    }
    fs::write(&iso, &img).unwrap();

    let p = Project::open(&iso).unwrap();
    for (n, size) in [("A.BIN", 3000), ("B.BIN", 100)] {
        let id = p
            .child_named(ROOT, n)
            .unwrap_or_else(|| panic!("{n} dropped"));
        assert_eq!(p.nodes[id].size, size);
    }
    fs::remove_dir_all(&d).unwrap();
}

/// Small xorshift PRNG: deterministic, so a failure names a reproducible case.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Flip random bytes in the metadata of valid images: opening and reading must never panic.
#[test]
fn damaged_images_never_panic() {
    let d = tmp("mutate");
    let mut seeds = vec![
        ours(
            &d.join("a"),
            &[("x/y/z.txt", b"z"), ("big", &[3u8; 70000])],
            Default::default(),
        ),
        ours(
            &d.join("b"),
            &[("x/y/z.txt", b"z"), ("big", &[3u8; 70000])],
            NO_RR,
        ),
    ];
    if Command::new("xorriso").arg("-version").output().is_ok() {
        let src = d.join("xsrc");
        fixture(&src);
        let iso = d.join("x.iso");
        xorriso_iso(
            &src,
            &iso,
            &["-R", "-J", "-b", "boot/loader.bin", "-no-emul-boot"],
        );
        seeds.push(iso);
    }
    let path = d.join("m.iso");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for seed in &seeds {
        let orig = fs::read(seed).unwrap();
        // Descriptors, path tables, directories and UDF metadata live before the file data.
        let meta = orig.len().min(80 * 2048);
        for case in 0..1500 {
            let mut img = orig.clone();
            for _ in 0..1 + rng.next() % 4 {
                let at = 16 * 2048 + (rng.next() as usize) % (meta - 16 * 2048);
                img[at] = match rng.next() % 3 {
                    0 => img[at] ^ (1 << (rng.next() % 8)),
                    1 => 0xFF,
                    _ => rng.next() as u8,
                };
            }
            fs::write(&path, &img).unwrap();
            let r = std::panic::catch_unwind(|| {
                if let Ok(p) = Project::open(&path) {
                    let mut h = isocore::copy::Handles::new(p.image.as_deref());
                    for n in &p.nodes {
                        let _ = isocore::time::format(n.mtime);
                        if n.size <= 1 << 20 {
                            let _ = isocore::copy::read_source(&mut h, &n.source, n.size);
                        }
                    }
                }
            });
            if r.is_err() {
                let keep = d.with_extension(format!("crash-{case}.iso"));
                fs::copy(&path, &keep).unwrap();
                panic!(
                    "{}: case {case} panicked, kept {}",
                    seed.display(),
                    keep.display()
                );
            }
        }
    }
    fs::remove_dir_all(&d).unwrap();
}

// ---------------------------------------------------------------------------------------
// 3. Round trips checked by other tools, and booting

/// Open an image made by xorriso, edit it, save it, and let xorriso and isoinfo check it.
#[test]
fn edit_and_save_checked_by_other_tools() {
    if !have("xorriso") || !have("isoinfo") {
        return;
    }
    let d = tmp("edit");
    let src = d.join("src");
    fixture(&src);
    let iso = d.join("in.iso");
    xorriso_iso(
        &src,
        &iso,
        &[
            "-R",
            "-J",
            "-joliet-long",
            "-b",
            "boot/loader.bin",
            "-no-emul-boot",
            "-boot-info-table",
        ],
    );

    let mut p = Project::open(&iso).unwrap();
    p.remove(p.child_named(ROOT, "deep").unwrap());
    p.rename(p.child_named(ROOT, "hello.txt").unwrap(), "hallo.txt")
        .unwrap();
    write(&d.join("add"), "neu/x.txt", b"added");
    p.add_local(ROOT, &d.join("add/neu")).unwrap();
    let out = d.join("out.iso");
    writer::write_iso(&p, &out, Default::default(), &Progress::default()).unwrap();

    // What the tree should look like now.
    fs::remove_dir_all(src.join("deep")).unwrap();
    fs::rename(src.join("hello.txt"), src.join("hallo.txt")).unwrap();
    write(&src, "neu/x.txt", b"added");

    // xorriso reads the Rock Ridge tree.
    run(Command::new("xorriso")
        .args(["-osirrox", "on", "-indev"])
        .arg(&out)
        .args(["-extract", "/"])
        .arg(d.join("x")));
    fs::remove_file(d.join("x/boot.catalog")).unwrap(); // regenerated catalog stays in the tree
    unpatch_loader(&d.join("x"));
    same_tree(&src, &d.join("x"));
    // isoinfo lists the same paths in both the Rock Ridge and the Joliet tree.
    write(&src, "boot.catalog", b"");
    let want = src_paths(&src);
    assert_eq!(isoinfo_paths(&out, "-R"), want);
    let no_link: Vec<_> = want
        .iter()
        .filter(|p| *p != "/data/link")
        .cloned()
        .collect();
    // isoinfo has no UTF-8 output for Joliet: compare the ASCII names and the count.
    let joliet = isoinfo_paths(&out, "-J");
    assert_eq!(joliet.len(), no_link.len());
    let ascii = |v: &[String]| {
        v.iter()
            .filter(|p| p.is_ascii())
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(ascii(&joliet), ascii(&no_link));
    // The boot entry survived and points at the loader with a fresh boot info table.
    let rep = run(Command::new("xorriso")
        .args(["-indev"])
        .arg(&out)
        .args(["-report_el_torito", "plain"]));
    let rep = String::from_utf8_lossy(&rep.stdout);
    assert!(
        rep.contains("El Torito boot img :   1  BIOS  y   none"),
        "{rep}"
    );
    assert!(rep.contains("/boot/loader.bin"), "{rep}");
    let q = Project::open(&out).unwrap();
    let ldr = q
        .child_named(q.child_named(ROOT, "boot").unwrap(), "loader.bin")
        .unwrap();
    let Source::Image(ext) = &q.nodes[ldr].source else {
        panic!()
    };
    let raw = &fs::read(&out).unwrap()[ext[0].pos as usize..][..64];
    assert_eq!(&raw[8..12], &16u32.to_le_bytes(), "PVD LBA");
    assert_eq!(
        &raw[12..16],
        &((ext[0].pos / 2048) as u32).to_le_bytes(),
        "loader LBA"
    );
    fs::remove_dir_all(&d).unwrap();
}

/// Boot an image in QEMU and return what it printed on the serial port.
fn qemu(iso: &Path, uefi: bool) -> String {
    let mut c = Command::new("timeout");
    c.args(["120", "qemu-system-x86_64", "-m", "256", "-display", "none"])
        .args(["-serial", "stdio", "-no-reboot", "-boot", "d", "-cdrom"])
        .arg(iso);
    if uefi {
        c.args(["-bios", "/usr/share/ovmf/OVMF.fd"]);
    }
    String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
}

/// A GRUB rescue image (BIOS and UEFI loaders) still boots after we edit and save it, and
/// GRUB sees the file we added.
#[test]
fn edited_grub_image_boots_bios_and_uefi() {
    if !have("grub-mkrescue") || !have("qemu-system-x86_64") || !have("mformat") {
        return;
    }
    let uefi = Path::new("/usr/share/ovmf/OVMF.fd").exists();
    assert!(
        uefi || std::env::var_os("ISOCORE_REQUIRE_TOOLS").is_none(),
        "OVMF is required but not installed"
    );
    let d = tmp("grub");
    write(
        &d.join("src"),
        "boot/grub/grub.cfg",
        b"serial --unit=0 --speed=115200\nterminal_input serial\nterminal_output serial\n\
          echo OIE_BOOT_OK\nif [ -f /added.txt ]; then echo OIE_ADDED_SEEN; fi\nhalt\n",
    );
    let iso = d.join("rescue.iso");
    run(Command::new("grub-mkrescue")
        .arg("-o")
        .arg(&iso)
        .arg(d.join("src")));
    // The harness works on the original image.
    assert!(qemu(&iso, false).contains("OIE_BOOT_OK"));

    let mut p = Project::open(&iso).unwrap();
    assert!(p.boot.iter().any(|b| b.platform_name() == "BIOS"));
    assert!(p.boot.iter().any(|b| b.platform_name() == "UEFI"));
    fs::write(d.join("added.txt"), b"hi").unwrap();
    p.add_local(ROOT, &d.join("added.txt")).unwrap();
    let out = d.join("edited.iso");
    writer::write_iso(&p, &out, Default::default(), &Progress::default()).unwrap();

    for (fw, on) in [("BIOS", false), ("UEFI", true)] {
        if on && !uefi {
            continue;
        }
        let log = qemu(&out, on);
        assert!(
            log.contains("OIE_BOOT_OK"),
            "{fw} did not reach GRUB:\n{log}"
        );
        assert!(
            log.contains("OIE_ADDED_SEEN"),
            "{fw}: GRUB misses the added file:\n{log}"
        );
    }
    fs::remove_dir_all(&d).unwrap();
}

/// A file over 4 GiB needs several ISO 9660 extents. Read one from xorriso, save it ourselves,
/// and let xorriso read ours. Writes ~8.6 GB, so it only runs with `ISOCORE_BIG=1`.
#[test]
fn file_over_4_gib() {
    if std::env::var_os("ISOCORE_BIG").is_none() || !have("xorriso") {
        eprintln!("set ISOCORE_BIG=1 to run");
        return;
    }
    const SIZE: u64 = (4 << 30) + (1 << 20) + 123;
    let d = tmp("big");
    let src = d.join("src");
    fs::create_dir_all(&src).unwrap();
    let f = fs::File::create(src.join("huge.bin")).unwrap();
    f.set_len(SIZE).unwrap(); // sparse
    use std::os::unix::fs::FileExt;
    f.write_all_at(b"HEAD", 0).unwrap();
    f.write_all_at(b"TAIL", SIZE - 4).unwrap();
    drop(f);
    let theirs = d.join("theirs.iso");
    xorriso_iso(&src, &theirs, &["-R", "-J", "-iso-level", "3"]);
    fs::remove_dir_all(&src).unwrap();

    let check = |iso: &Path| {
        let p = Project::open(iso).unwrap();
        let id = p.child_named(ROOT, "huge.bin").unwrap();
        assert_eq!(p.nodes[id].size, SIZE);
        let Source::Image(ext) = &p.nodes[id].source else {
            panic!()
        };
        assert!(ext.len() >= 2, "{ext:?}");
        assert_eq!(ext.iter().map(|e| e.len).sum::<u64>(), SIZE);
        // Read the first and last 4 bytes through the extents.
        let f = fs::File::open(iso).unwrap();
        let at = |off: u64| {
            let mut o = 0;
            for &Extent { pos, len } in ext {
                if off < o + len {
                    assert_ne!(pos, SPARSE);
                    let mut b = [0u8; 4];
                    isocore::copy::read_exact_at(&f, &mut b, pos + off - o).unwrap();
                    return b;
                }
                o += len;
            }
            panic!("offset {off} outside the file")
        };
        assert_eq!(&at(0), b"HEAD");
        assert_eq!(&at(SIZE - 4), b"TAIL");
    };
    check(&theirs);

    let ours = d.join("ours.iso");
    let p = Project::open(&theirs).unwrap();
    writer::write_iso(&p, &ours, Default::default(), &Progress::default()).unwrap();
    fs::remove_file(&theirs).unwrap();
    check(&ours);
    let out = run(Command::new("isoinfo").args(["-l", "-R", "-i"]).arg(&ours));
    let ls = String::from_utf8_lossy(&out.stdout);
    let total: u64 = ls
        .lines()
        .filter(|l| l.trim_end().ends_with("huge.bin"))
        .map(|l| l.split_whitespace().nth(4).unwrap().parse::<u64>().unwrap())
        .sum();
    assert_eq!(total, SIZE, "{ls}");
    fs::remove_dir_all(&d).unwrap();
}
