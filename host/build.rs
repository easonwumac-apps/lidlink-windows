//! Puts the icon, version and manifest (visual styles, per-monitor DPI) into lidlink.exe.

fn main() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numbers: Vec<&str> = version.split(['.', '-']).take(3).collect();
    let comma = format!("{},0", numbers.join(","));
    let escape = |p: std::path::PathBuf| p.display().to_string().replace('\\', "\\\\");
    let icon = escape(dir.join("../assets/lidlink.ico"));
    let manifest = escape(dir.join("lidlink.manifest"));
    let rc = format!(
        r#"1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {comma}
PRODUCTVERSION {comma}
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "easonwumac"
      VALUE "FileDescription", "Lidlink"
      VALUE "FileVersion", "{version}"
      VALUE "OriginalFilename", "lidlink.exe"
      VALUE "ProductName", "Lidlink"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let path = out.join("lidlink.rc");
    std::fs::write(&path, rc).unwrap();
    println!("cargo:rerun-if-changed=../assets/lidlink.ico");
    println!("cargo:rerun-if-changed=lidlink.manifest");
    embed_resource::compile_for(&path, ["lidlink"], embed_resource::NONE).manifest_required().unwrap();
}
