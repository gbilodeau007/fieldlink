//! Windows: build the app icon (.ico) and link it into the exe as a resource,
//! so Explorer, the taskbar and shortcuts show it. Needs `windres` (MSYS2 /
//! MinGW binutils); without it the exe is built without an icon and a warning.
//! The same resource carries the version info shown in the file's Properties >
//! Details, taken from Cargo.toml.
//!
//! Other targets (Linux): write the icon as PNG files for the desktop entry.

#[path = "src/icon_art.rs"]
mod icon_art;

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon_art.rs");
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        // Linux: PNG icons for the desktop entry (picked up by the packaging script).
        for size in [16, 24, 32, 48, 64, 128, 256] {
            std::fs::write(out.join(format!("fieldlink-{size}.png")), icon_art::png(size)).expect("write icon");
        }
        return;
    }
    let ico = out.join("fieldlink.ico");
    std::fs::write(&ico, icon_art::ico(&[16, 20, 24, 32, 40, 48, 64, 256])).expect("write icon");

    let rc = out.join("fieldlink.rc");
    // The resource compiler wants forward slashes in the quoted path.
    let ico_path = ico.display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("1 ICON \"{ico_path}\"\n\n{}", version_info())).expect("write rc");

    let obj = out.join("fieldlink-res.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".into());
    let status = Command::new(&windres)
        .arg("--input")
        .arg(&rc)
        .arg("--output-format=coff")
        .arg("--output")
        .arg(&obj)
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        Ok(s) => println!("cargo:warning=windres failed ({s}); the exe has no icon or version info"),
        Err(e) => println!("cargo:warning=windres not found ({e}); the exe has no icon or version info"),
    }
}

/// VERSIONINFO resource from the package metadata.
fn version_info() -> String {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    // Text for a quoted .rc string: quotes doubled, no line breaks.
    let q = |s: String| s.replace('"', "\"\"").replace(['\r', '\n'], " ");
    let num = |k: &str| env(k).parse::<u16>().unwrap_or(0);
    let (major, minor, patch) = (num("CARGO_PKG_VERSION_MAJOR"), num("CARGO_PKG_VERSION_MINOR"), num("CARGO_PKG_VERSION_PATCH"));
    let version = q(env("CARGO_PKG_VERSION"));
    let description = q(env("CARGO_PKG_DESCRIPTION"));
    let license = q(env("CARGO_PKG_LICENSE"));
    // Debug builds are flagged as such in the file's details.
    let flags = if env("PROFILE") == "release" { "0x0L" } else { "0x1L" };
    format!(
        r#"1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS {flags}
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "FieldLink IDE"
      VALUE "FileVersion", "{version}"
      VALUE "ProductName", "FieldLink"
      VALUE "ProductVersion", "{version}"
      VALUE "InternalName", "fieldlink"
      VALUE "OriginalFilename", "fieldlink.exe"
      VALUE "Comments", "{description}"
      VALUE "LegalCopyright", "License: {license}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}
