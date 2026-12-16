// Put the app icon and version info into the Windows .exe (Explorer, file properties, taskbar).
fn main() {
    println!("cargo:rerun-if-changed=../../packaging/open-iso-edit.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let env = |k: &str| std::env::var(k).unwrap();
    let ver = env("CARGO_PKG_VERSION");
    let nums = format!(
        "{},{},{},0",
        env("CARGO_PKG_VERSION_MAJOR"),
        env("CARGO_PKG_VERSION_MINOR"),
        env("CARGO_PKG_VERSION_PATCH")
    );
    let ico =
        std::path::Path::new(&env("CARGO_MANIFEST_DIR")).join("../../packaging/open-iso-edit.ico");
    let rc = format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {nums}
PRODUCTVERSION {nums}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "open-iso-edit"
      VALUE "FileDescription", "open-iso-edit - ISO image editor"
      VALUE "FileVersion", "{ver}"
      VALUE "InternalName", "open-iso-edit"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "open-iso-edit.exe"
      VALUE "ProductName", "open-iso-edit"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        ico = ico.display().to_string().replace('\\', "/"),
    );
    let out = std::path::Path::new(&env("OUT_DIR")).join("app.rc");
    std::fs::write(&out, rc).unwrap();
    embed_resource::compile(&out, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
