//! Данные, которые переживают перезапуск: передачи, доверенные устройства.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Item {
    pub path: String,
    pub size: u64,
    pub hash: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub v: u32,
    pub sender_id: String,
    pub sender_name: String,
    pub root: String,
    pub total: u64,
    pub items: Vec<Item>,
    /// пустые папки
    #[serde(default)]
    pub dirs: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TransferRec {
    pub id: String,
    pub ticket: String,
    pub manifest: Manifest,
    pub dest_dir: String,
    pub dest_rels: Vec<String>,
    #[serde(default)]
    pub dest_dirs: Vec<String>,
    pub done: Vec<bool>,
    pub status: Status,
    pub error: Option<String>,
    pub started: u64,
    #[serde(skip)]
    pub cur_bytes: u64,
    #[serde(skip)]
    pub speed: f64,
    #[serde(skip)]
    pub current: String,
}

impl TransferRec {
    pub fn done_bytes(&self) -> u64 {
        let finished: u64 = self
            .manifest
            .items
            .iter()
            .zip(self.done.iter())
            .filter(|(_, d)| **d)
            .map(|(i, _)| i.size)
            .sum();
        finished + self.cur_bytes
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Trusted {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ShareView {
    pub id: String,
    pub link: String,
    pub name: String,
    pub files: usize,
    pub total: u64,
    pub created: u64,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Persist {
    #[serde(default)]
    pub shares: Vec<ShareView>,
    /// ограничение скорости, байт/с (0 = без ограничения)
    #[serde(default)]
    pub speed_limit: u64,
    /// сколько файлов хэшировать одновременно (0 = по умолчанию)
    #[serde(default)]
    pub hash_threads: usize,
    #[serde(default)]
    pub transfers: Vec<TransferRec>,
    #[serde(default)]
    pub trusted: Vec<Trusted>,
}

pub fn load(path: &Path) -> Persist {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save(path: &Path, data: &Persist) {
    if let Ok(bytes) = serde_json::to_vec(data) {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
