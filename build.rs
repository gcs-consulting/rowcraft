//! On Windows builds, embed the app icon and version details into rowcraft.exe.
//! Other platforms need nothing from this script.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=installer/windows/rowcraft.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        println!("cargo:warning=icon not embedded: only the MinGW (windows-gnu) build embeds it");
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    std::fs::copy(manifest.join("installer/windows/rowcraft.ico"), out.join("rowcraft.ico")).expect("copy icon");

    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut parts: Vec<u32> = version.split(['.', '-']).take(3).map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(3, 0);
    let (a, b, c) = (parts[0], parts[1], parts[2]);
    let rc = format!(
        r#"1 ICON "rowcraft.ico"
1 VERSIONINFO
FILEVERSION {a},{b},{c},0
PRODUCTVERSION {a},{b},{c},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Rowcraft"
      VALUE "FileDescription", "Rowcraft database IDE"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "rowcraft"
      VALUE "OriginalFilename", "rowcraft.exe"
      VALUE "ProductName", "Rowcraft"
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
    std::fs::write(out.join("rowcraft.rc"), rc).expect("write rc");

    // windres hands file names to the preprocessor unquoted, so run it inside
    // OUT_DIR with plain relative names (the project path may contain spaces).
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| {
        if cfg!(windows) { "windres".into() } else { "x86_64-w64-mingw32-windres".into() }
    });
    let status = Command::new(&windres)
        .current_dir(&out)
        .args(["rowcraft.rc", "-O", "coff", "-o", "rowcraft-res.o"])
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", out.join("rowcraft-res.o").display()),
        Ok(s) => println!("cargo:warning=icon not embedded: {windres} failed ({s})"),
        Err(e) => println!("cargo:warning=icon not embedded: {windres} not found ({e})"),
    }
}
