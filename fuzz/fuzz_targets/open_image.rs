//! Open arbitrary bytes as a disc image (ISO 9660 / Joliet / Rock Ridge / UDF / El Torito).
//! Run: `cargo +nightly fuzz run open_image` (seed corpus: see fuzz/seeds.sh).
#![no_main]

use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;
use std::sync::LazyLock;

static PATH: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::temp_dir().join(format!("fuzz-image-{}", std::process::id())));

fuzz_target!(|data: &[u8]| {
    std::fs::write(&*PATH, data).unwrap();
    if let Ok(p) = isocore::Project::open(&PATH) {
        // Touch every node like the UI does.
        for n in &p.nodes {
            let _ = (n.name.len(), n.size, isocore::time::format(n.mtime));
        }
    }
});
