//! GSDML library: imported files are copied into a per-user folder and loaded
//! at start-up. A sample file for the built-in simulated device is embedded.

use fieldlink_core::gsd::GsdFile;
use std::path::{Path, PathBuf};

pub const SAMPLE_NAME: &str = "GSDML-V2.35-FieldLink-SimDevice-20261217.xml";
const SAMPLE_XML: &str = include_str!("../../../samples/GSDML-V2.35-FieldLink-SimDevice-20261217.xml");

/// Per-user data folder of the IDE (`%APPDATA%\FieldLink`, `~/.local/share/FieldLink`).
pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")).unwrap_or_else(|| PathBuf::from("."))
    });
    base.join("FieldLink")
}

pub fn library_dir() -> PathBuf {
    data_dir().join("gsd")
}

/// Load the embedded sample plus every `*.xml` in the library folder.
pub fn load_all(errors: &mut Vec<String>) -> Vec<GsdFile> {
    let mut out = Vec::new();
    match GsdFile::parse(SAMPLE_XML, SAMPLE_NAME) {
        Ok(g) => out.push(g),
        Err(e) => errors.push(format!("built-in sample: {e}")),
    }
    if let Ok(rd) = std::fs::read_dir(library_dir()) {
        let mut paths: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("xml")).unwrap_or(false))
            .collect();
        paths.sort();
        for p in paths {
            match GsdFile::load(&p) {
                Ok(g) if g.file_name != SAMPLE_NAME => out.push(g),
                Ok(_) => {}
                Err(e) => errors.push(format!("{}: {e}", p.display())),
            }
        }
    }
    out
}

/// Parse a GSDML file and copy it into the library folder.
pub fn import(path: &Path) -> Result<GsdFile, String> {
    let g = GsdFile::load(path).map_err(|e| e.to_string())?;
    let dir = library_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dst = dir.join(&g.file_name);
    if dst != path {
        std::fs::copy(path, &dst).map_err(|e| format!("copy to {}: {e}", dst.display()))?;
    }
    Ok(g)
}
