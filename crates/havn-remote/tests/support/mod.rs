//! What both tests need: a folder of their own, and lists to compare.

use std::path::{Path, PathBuf};

use havn_engine::remote::Files;

/// A folder of its own for one test, removed when the test ends.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Self {
        let name = format!("havn-remote-{}", uuid::Uuid::new_v4().simple());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What is in `folder`, by name.
pub async fn names(files: &dyn Files, folder: &str) -> Vec<(String, u64)> {
    let mut found: Vec<_> = files
        .list(folder)
        .await
        .unwrap()
        .into_iter()
        .map(|stored| (stored.name, stored.size))
        .collect();
    found.sort();
    found
}
