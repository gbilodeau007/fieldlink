//! Recently opened or saved projects, kept in the IDE's data folder.

use std::path::{Path, PathBuf};

pub const MAX_RECENT: usize = 8;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Recent {
    pub projects: Vec<PathBuf>,
    #[serde(skip)]
    file: Option<PathBuf>,
}

fn same(a: &Path, b: &Path) -> bool {
    // Windows paths are not case-sensitive.
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

impl Recent {
    /// Read the list from `file`; a missing or damaged file gives an empty list.
    pub fn load(file: PathBuf) -> Self {
        let mut r: Recent = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        r.projects.truncate(MAX_RECENT);
        r.file = Some(file);
        r
    }

    /// Move `path` to the top of the list.
    pub fn add(&mut self, path: &Path) -> anyhow::Result<()> {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.projects.retain(|p| !same(p, &path));
        self.projects.insert(0, path);
        self.projects.truncate(MAX_RECENT);
        self.save()
    }

    pub fn remove(&mut self, path: &Path) -> anyhow::Result<()> {
        self.projects.retain(|p| !same(p, path));
        self.save()
    }

    pub fn clear(&mut self) -> anyhow::Result<()> {
        self.projects.clear();
        self.save()
    }

    fn save(&self) -> anyhow::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_limit_and_persistence() {
        let dir = std::env::temp_dir().join(format!("fieldlink-recent-{}", std::process::id()));
        let file = dir.join("recent.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = Recent::load(file.clone());
        assert!(r.projects.is_empty(), "missing file = empty list");
        for i in 0..10 {
            r.add(&dir.join(format!("p{i}.flproj"))).unwrap();
        }
        assert_eq!(r.projects.len(), MAX_RECENT);
        assert_eq!(r.projects[0], dir.join("p9.flproj"));
        // Re-adding moves to the top without duplicating.
        r.add(&dir.join("p5.flproj")).unwrap();
        assert_eq!(r.projects[0], dir.join("p5.flproj"));
        assert_eq!(r.projects.iter().filter(|p| p.ends_with("p5.flproj")).count(), 1);
        if cfg!(windows) {
            r.add(&dir.join("P5.FLPROJ")).unwrap();
            assert_eq!(r.projects.len(), MAX_RECENT, "same file, other case");
        }
        let back = Recent::load(file.clone());
        assert_eq!(back.projects, r.projects);
        r.remove(&back.projects[0]).unwrap();
        assert_eq!(Recent::load(file.clone()).projects.len(), MAX_RECENT - 1);
        r.clear().unwrap();
        assert!(Recent::load(file.clone()).projects.is_empty());
        std::fs::write(&file, "not json").unwrap();
        assert!(Recent::load(file).projects.is_empty(), "damaged file = empty list");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
