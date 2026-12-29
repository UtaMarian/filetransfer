//! Settings, this PC's identity, paired devices and transfer history.
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::secure::{generate_keypair, key_from_hex, to_hex};

#[derive(Clone, Serialize, Deserialize)]
pub struct Trusted {
    pub name: String,
    pub key: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub name: String,
    pub download_dir: PathBuf,
    pub private_key: String,
    pub public_key: String,
    #[serde(default)]
    pub trusted: Vec<Trusted>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub time: u64,
    pub sent: bool,
    pub peer: String,
    pub title: String,
    pub bytes: u64,
    pub result: String,
}

pub fn default_data_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("FileTransfer")
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(tmp, path)
}

impl Settings {
    pub fn load(dir: &Path, name: Option<String>, downloads: Option<PathBuf>) -> std::io::Result<Settings> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("settings.json");
        match std::fs::read(&path) {
            Ok(data) => {
                if let Ok(s) = serde_json::from_slice::<Settings>(&data) {
                    if key_from_hex(&s.private_key).is_some() && key_from_hex(&s.public_key).is_some() {
                        return Ok(s);
                    }
                }
                // Keep the damaged file for inspection instead of destroying it.
                std::fs::rename(&path, dir.join("settings.damaged.json"))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let (private, public) = generate_keypair();
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| dir.to_path_buf());
        let s = Settings {
            name: name.or_else(|| std::env::var("COMPUTERNAME").ok()).unwrap_or_else(|| "Unnamed device".into()),
            download_dir: downloads.unwrap_or_else(|| home.join("Downloads").join("FileTransfer")),
            private_key: to_hex(&private),
            public_key: to_hex(&public),
            trusted: Vec::new(),
        };
        s.save(dir)?;
        Ok(s)
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_atomic(&dir.join("settings.json"), &serde_json::to_vec_pretty(self)?)
    }
}

pub fn load_history(dir: &Path) -> Vec<HistoryEntry> {
    std::fs::read(dir.join("history.json")).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

pub fn save_history(dir: &Path, h: &[HistoryEntry]) -> std::io::Result<()> {
    write_atomic(&dir.join("history.json"), &serde_json::to_vec(h)?)
}
