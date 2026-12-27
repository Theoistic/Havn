//! What a server that joined proves who it is with, kept in the agent's
//! folder.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use havn_engine::replace_file;
use serde::{Deserialize, Serialize};

const FILE: &str = "server.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    /// Where the Havn is that this server joined.
    pub address: String,
    /// What this server is called there.
    pub name: String,
    pub credential: String,
}

impl Identity {
    fn file(folder: &Path) -> PathBuf {
        folder.join(FILE)
    }

    /// Makes `folder`, and makes sure that a file can be written there.
    pub fn check_folder(folder: &Path) -> anyhow::Result<()> {
        let trial = folder.join("trial");
        fs::create_dir_all(folder)
            .and_then(|()| replace_file(&trial, b"", true))
            .and_then(|()| fs::remove_file(&trial))
            .with_context(|| {
                format!(
                    "cannot write in the agent's folder {}, so this server did not join",
                    folder.display()
                )
            })
    }

    pub fn read(folder: &Path) -> anyhow::Result<Self> {
        let path = Self::file(folder);
        let bytes = fs::read(&path).with_context(|| {
            format!(
                "cannot read {}. A server joins with `havn join`, and its agent gets the same --data-dir",
                path.display()
            )
        })?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is damaged. Join again with `havn join`", path.display()))
    }

    /// Keeps it for this user of the system alone.
    pub fn write(&self, folder: &Path) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        Ok(replace_file(&Self::file(folder), &bytes, true)?)
    }
}
