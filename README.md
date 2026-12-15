<p align="center">
  <img src="docs/screenshots/welcome.png" width="760" alt="open-iso-edit welcome screen">
</p>

# open-iso-edit

A fast, modern, open-source editor for CD/DVD/BD disc images, written in Rust.
Open an ISO, browse it, add or remove files, extract, verify checksums, rebuild it
(bootable images stay bootable) and write it to a USB stick. Runs on Linux, Windows and macOS.

**Deutsch:** Schneller, moderner Open-Source-Editor für Abbilder (ISO/UDF), geschrieben in Rust.
ISO öffnen, durchsuchen, Dateien hinzufügen/entfernen, extrahieren, Prüfsummen prüfen,
neu bauen (bootfähige Abbilder bleiben bootfähig) und auf einen USB-Stick schreiben.
Die Oberfläche gibt es auf Deutsch und Englisch (oben rechts umschaltbar).

![Main window](docs/screenshots/main-en.png)

## Features

| | |
|---|---|
| **Open** | ISO 9660 (incl. files > 4 GB), Joliet, Rock Ridge (long names, permissions, symlinks), UDF 1.02 – 2.60 (e.g. Windows installer ISOs), El Torito boot catalog |
| **Edit** | Add files/folders (button or drag & drop), new folder, rename, delete, change volume label, set/remove BIOS and UEFI boot images |
| **Create** | New ISO from a folder or from scratch; writes ISO 9660 + Joliet + Rock Ridge, multi-extent files > 4 GB, boot info table patching (isolinux/GRUB) |
| **Extract** | Selection, folders or the whole image; parallel, keeps timestamps, permissions and symlinks |
| **Verify** | MD5, SHA-1, SHA-256 and CRC32 in a single pass; paste a published checksum to compare |
| **USB** | Write an image raw to a removable drive with optional read-back verification (Linux) |
| **UI** | Dark theme, folder tree, sortable file list, recursive search, progress with throughput and ETA, cancel anytime, English / Deutsch |

Keyboard: `Ctrl+O` open · `Ctrl+N` new · `Ctrl+S` save ISO · `Ctrl+E` extract · `Del` delete · `F2` rename · `Backspace` up · `Ctrl+A` select all.

## Performance

* Only metadata is read when opening; file data is never loaded into memory.
* Writing and extracting copy data with positional I/O through `copy_file_range(2)` on Linux
  (in-kernel copies, reflinks on btrfs/XFS) and run in parallel across files (rayon).
* Checksums read the file once and feed four hash threads at the same time.
* Release builds use fat LTO, one codegen unit and `panic = "abort"`.
* The UI is drawn by a small built-in CPU renderer (no GPU driver needed, works in VMs and over RDP).
  Together with subset fonts this keeps the Windows `.exe` at about 3.6 MB.

Measured on a 4-core VM, 2.8 GB folder with 2,001 files, warm page cache (seconds, lower is better):

| Task | open-iso-edit | xorriso 1.5.6 | genisoimage | 7-Zip |
|---|---:|---:|---:|---:|
| Build ISO (Rock Ridge + Joliet) | **1.6** | 3.6 | 2.6 | – |
| Extract whole image | **0.9** | 2.9 | – | 1.4 |
| MD5 + SHA-1 + SHA-256 + CRC32 | **7.4** | – | – | 12.5 (coreutils + 7z, one after another) |

## Download

Prebuilt binaries are on the [Releases](https://github.com/SebastianK90/open-iso-edit/releases) page:

* **Windows:** `open-iso-edit-windows-x64.exe`, a single file with no install step.
* **Linux:** `open-iso-edit-x86_64.AppImage`. Run `chmod +x open-iso-edit-*.AppImage` and start it.
  It works on Ubuntu 22.04 or newer, Arch/CachyOS, Fedora and other distros with glibc 2.35+.
  If FUSE is missing, run it with `--appimage-extract-and-run`.

## Build

Requires Rust 1.88+ (`rustup` recommended).

```bash
git clone https://github.com/SebastianK90/open-iso-edit
cd open-iso-edit
cargo build --release
./target/release/open-iso-edit            # GUI
./target/release/open-iso-edit some.iso   # open an image directly
```

Linux: file dialogs use the XDG desktop portal (present on GNOME, KDE and most desktops).
Writing to USB needs permission to write the block device, e.g. run with `pkexec` or add your
user to the `disk` group.

### Command line

The `oie` binary exposes the same engine for scripts:

```bash
cargo build --release -p isocore
oie info  image.iso                # volume info, file systems, boot entries
oie ls    image.iso                # list all files
oie extract image.iso out/         # extract everything
oie build folder/ out.iso "LABEL" [bios=isolinux/isolinux.bin] [efi=efi.img]
oie rebuild in.iso out.iso
oie hash  image.iso
```

## Project layout

```
crates/isocore   engine: readers (ISO 9660/Joliet/RR, UDF), writer, El Torito, extract, hash, USB
crates/app       egui desktop app (theme, i18n, UI, CPU renderer in soft.rs)
```

Tests: `cargo test --workspace` (round trips, boot entries, and interop with `xorriso` when installed).
Images built by open-iso-edit boot isolinux in QEMU just like images made with xorriso.

## Limitations

* Saving always writes ISO 9660 + Joliet + Rock Ridge; UDF is read-only for now.
* A hybrid MBR/GPT (isohybrid) is not recreated when rebuilding; to put an unmodified distro ISO on a USB stick, write the original image.
* UDF images with a virtual allocation table (packet-written CD-R/DVD-R) are not supported.
* BIN/CUE, NRG, MDF and other proprietary formats are not supported.

## Screenshots

| | |
|---|---|
| ![German UI with context menu](docs/screenshots/main-de.png) | ![Checksums](docs/screenshots/checksums.png) |

## License

MIT, see [LICENSE](LICENSE).
