//! Tiny CLI over isocore, used for scripting and interop tests.
//!   oie info <iso> | ls <iso> | extract <iso> <dir> | build <dir> <out.iso> [label]
//!   rebuild <in.iso> <out.iso> | hash <file>
use isocore::{Progress, Project, project::ROOT, writer};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().collect();
    let pr = Progress::default();
    let t = std::time::Instant::now();
    match a.get(1).map(String::as_str) {
        Some("info") => {
            let p = Project::open(Path::new(&a[2]))?;
            println!("{:#?}", p.info);
            for b in &p.boot {
                println!(
                    "boot: {} {} count={} bit={} {:?}",
                    b.platform_name(),
                    b.media_name(),
                    b.sector_count,
                    b.boot_info_table,
                    matches!(b.image, isocore::boot::BootImage::Node(_))
                );
            }
            let s = p.stats(ROOT);
            println!("files={} dirs={} bytes={}", s.files, s.dirs, s.bytes);
        }
        Some("ls") => {
            let p = Project::open(Path::new(&a[2]))?;
            for id in p.subtree(ROOT).into_iter().skip(1) {
                let n = p.node(id);
                println!(
                    "{:>12} {}{}",
                    n.size,
                    p.path(id),
                    n.link_target
                        .as_ref()
                        .map(|t| format!(" -> {t}"))
                        .unwrap_or_default()
                );
            }
        }
        Some("extract") => {
            let p = Project::open(Path::new(&a[2]))?;
            let n = isocore::extract::extract(&p, &[ROOT], Path::new(&a[3]), &pr)?;
            eprintln!(
                "extracted {} in {:.2?}",
                isocore::human_size(n),
                t.elapsed()
            );
        }
        Some("build") => {
            let mut p = Project::from_folder(Path::new(&a[2]))?;
            if let Some(l) = a.get(4) {
                p.volume_label = l.clone();
            }
            // Optional: bios=<path in image>  efi=<path in image>
            for arg in a.iter().skip(5) {
                let (k, v) = arg.split_once('=').expect("key=value");
                let mut id = ROOT;
                for part in v.split('/').filter(|s| !s.is_empty()) {
                    id = p.child_named(id, part).expect("boot file not found");
                }
                let e = if k == "bios" {
                    isocore::boot::BootEntry::bios(id)
                } else {
                    isocore::boot::BootEntry::efi(id, p.node(id).size)
                };
                p.boot.push(e);
            }
            let n = writer::write_iso(&p, Path::new(&a[3]), Default::default(), &pr)?;
            eprintln!("wrote {} in {:.2?}", isocore::human_size(n), t.elapsed());
        }
        Some("rebuild") => {
            let p = Project::open(Path::new(&a[2]))?;
            let n = writer::write_iso(&p, Path::new(&a[3]), Default::default(), &pr)?;
            eprintln!("wrote {} in {:.2?}", isocore::human_size(n), t.elapsed());
        }
        Some("hash") => {
            let h = isocore::hash::hash_file(Path::new(&a[2]), &pr)?;
            println!("{h:#?}");
            eprintln!("hashed in {:.2?}", t.elapsed());
        }
        _ => eprintln!("usage: oie info|ls|extract|build|rebuild|hash ..."),
    }
    Ok(())
}
