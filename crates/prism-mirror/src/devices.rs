//! Phones paired for mirroring (`$XDG_DATA_HOME/prism/adb/devices.json`, owner-only): the
//! GUID that Wireless debugging announces, the model, and where it was last seen.

use serde::{Deserialize, Serialize};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Paired {
    pub guid: String,
    #[serde(default)]
    pub model: String,
    /// Last address that worked ("ip:port"; the port changes when debugging restarts).
    #[serde(default)]
    pub last_addr: String,
}

fn path() -> PathBuf {
    prism_adb::key::data_dir().join("devices.json")
}

pub fn load() -> Vec<Paired> {
    std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save(list: &[Paired]) -> Result<(), String> {
    use std::io::Write;
    let p = path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    f.write_all(serde_json::to_string_pretty(list).unwrap_or_default().as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

pub fn remember(entry: Paired) {
    let mut list = load();
    if let Some(e) = list.iter_mut().find(|e| e.guid == entry.guid) {
        if !entry.model.is_empty() {
            e.model = entry.model;
        }
        if !entry.last_addr.is_empty() {
            e.last_addr = entry.last_addr;
        }
    } else {
        list.push(entry);
    }
    if let Err(e) = save(&list) {
        eprintln!("[prism-mirror] saving paired phones: {e}");
    }
}

pub fn forget(guid: &str) {
    let mut list = load();
    list.retain(|e| e.guid != guid);
    let _ = save(&list);
}
