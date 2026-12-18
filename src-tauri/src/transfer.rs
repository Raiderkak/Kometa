//! Ядро: отправка (хэширование без копирования), приём с подтверждением,
//! пауза, докачка, повторы при обрыве, прогресс.
//!
//! Схема: отправитель кладёт в хранилище файлы и «манифест» (список файлов с хэшами).
//! Ссылка kometa://... указывает на манифест. Получатель скачивает манифест,
//! показывает окно подтверждения, и только после согласия качает сами файлы.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use futures_lite::StreamExt;
use iroh::{address_lookup::memory::MemoryLookup, endpoint::presets, protocol::Router, Endpoint, SecretKey};
use iroh_blobs::{
    api::{
        blobs::{AddPathOptions, ExportMode, ExportOptions, ImportMode},
        downloader::DownloadProgressItem,
    },
    store::fs::FsStore,
    ticket::BlobTicket,
    BlobFormat, BlobsProtocol, Hash,
};
use serde::Serialize;
use tauri::{async_runtime::JoinHandle, AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::OnceCell;

use crate::{
    storage::{self, Item, Manifest, Persist, ShareView, Status, TransferRec, Trusted},
    sys,
};

const MAX_RETRIES: u32 = 200; // при паузах до 30 с это больше полутора часов обрыва

// ================= состояние =================

pub struct Node {
    lookup: MemoryLookup,
    endpoint: Endpoint,
    store: FsStore,
    _router: Router,
}

pub struct Offer {
    ticket: String,
    manifest: Manifest,
}

pub struct AppState {
    dir: PathBuf,
    node: OnceCell<Node>,
    data: Mutex<Persist>,
    tasks: Mutex<HashMap<String, JoinHandle<()>>>,
    offers: Mutex<HashMap<String, Offer>>,
    share_awake: Mutex<Option<sys::AwakeGuard>>,
    pub startup: Mutex<Vec<String>>,
}

impl AppState {
    pub fn new(dir: PathBuf) -> Self {
        let mut data = storage::load(&dir.join("state.json"));
        // после перезапуска всё, что «бежало», считается приостановленным
        for t in data.transfers.iter_mut() {
            if t.status == Status::Running {
                t.status = Status::Paused;
            }
        }
        Self {
            dir,
            node: OnceCell::new(),
            data: Mutex::new(data),
            tasks: Mutex::new(HashMap::new()),
            offers: Mutex::new(HashMap::new()),
            share_awake: Mutex::new(None),
            startup: Mutex::new(std::env::args().skip(1).collect()),
        }
    }

    async fn node(&self) -> Result<&Node> {
        self.node
            .get_or_try_init(|| async {
                let key = load_or_create_key(&self.dir)?;
                // адреса из ссылок кладём прямо сюда, чтобы не ждать DNS-справочник
                let lookup = MemoryLookup::new();
                let endpoint = Endpoint::builder(presets::N0)
                    .secret_key(key)
                    .address_lookup(lookup.clone())
                    .bind()
                    .await?;
                let blobs_dir = self.dir.join("blobs");
                tokio::fs::create_dir_all(&blobs_dir).await?;
                let store = FsStore::load(&blobs_dir).await?;
                let blobs = BlobsProtocol::new(&store, None);
                let router = Router::builder(endpoint.clone())
                    .accept(iroh_blobs::ALPN, blobs)
                    .spawn();
                Ok::<Node, anyhow::Error>(Node {
                    lookup,
                    endpoint,
                    store,
                    _router: router,
                })
            })
            .await
    }

    fn persist(&self) {
        let d = self.data.lock().unwrap();
        storage::save(&self.dir.join("state.json"), &d);
    }

    fn with_rec<R>(&self, id: &str, f: impl FnOnce(&mut TransferRec) -> R) -> Option<R> {
        let mut d = self.data.lock().unwrap();
        d.transfers.iter_mut().find(|t| t.id == id).map(f)
    }

    fn view(&self, id: &str) -> Option<TransferView> {
        let d = self.data.lock().unwrap();
        d.transfers.iter().find(|t| t.id == id).map(to_view)
    }
}

fn load_or_create_key(dir: &Path) -> Result<SecretKey> {
    let p = dir.join("endpoint.key");
    if let Ok(b) = std::fs::read(&p) {
        if let Ok(arr) = <[u8; 32]>::try_from(b.as_slice()) {
            return Ok(SecretKey::from_bytes(&arr));
        }
    }
    let k = SecretKey::generate();
    std::fs::write(&p, k.to_bytes())?;
    Ok(k)
}

// ================= представления для интерфейса =================

#[derive(Serialize, Clone)]
pub struct TransferView {
    id: String,
    name: String,
    sender_name: String,
    status: Status,
    total: u64,
    done_bytes: u64,
    files: usize,
    files_done: usize,
    speed: f64,
    eta: Option<u64>,
    error: Option<String>,
    dest: String,
    started: u64,
    current: String,
}

fn to_view(t: &TransferRec) -> TransferView {
    let done = t.done_bytes();
    let eta = if t.status == Status::Running && t.speed > 1.0 {
        Some((t.manifest.total.saturating_sub(done) as f64 / t.speed) as u64)
    } else {
        None
    };
    TransferView {
        id: t.id.clone(),
        name: t.manifest.root.clone(),
        sender_name: t.manifest.sender_name.clone(),
        status: t.status,
        total: t.manifest.total,
        done_bytes: done,
        files: t.manifest.items.len(),
        files_done: t.done.iter().filter(|d| **d).count(),
        speed: if t.status == Status::Running { t.speed } else { 0.0 },
        eta,
        error: t.error.clone(),
        dest: t.dest_dir.clone(),
        started: t.started,
        current: t.current.clone(),
    }
}

#[derive(Serialize)]
pub struct OfferView {
    id: String,
    sender_name: String,
    sender_id: String,
    root: String,
    files: usize,
    total: u64,
    trusted: bool,
    preview: Vec<String>,
    dest_default: String,
    free: Option<u64>,
}

#[derive(Serialize, Clone)]
struct HashProgress {
    done: usize,
    total: usize,
    name: String,
    bytes_done: u64,
    bytes_total: u64,
}

fn emit_rec(app: &AppHandle, st: &AppState, id: &str) {
    if let Some(v) = st.view(id) {
        let _ = app.emit("transfer-update", v);
    }
}

fn err_str(e: anyhow::Error) -> String {
    format!("{e:#}")
}

// ================= вспомогательное =================

fn safe_segment(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let n = n.trim().trim_end_matches('.').to_string();
    if n.is_empty() {
        "_".into()
    } else {
        n
    }
}

/// Проверка пути из манифеста: никаких `..`, абсолютных путей и пустых частей.
fn clean_rel(p: &str) -> Option<String> {
    let mut out = Vec::new();
    for seg in p.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        out.push(safe_segment(seg));
    }
    if out.is_empty() {
        None
    } else {
        Some(out.join("/"))
    }
}

fn parse_link(link: &str) -> &str {
    let l = link.trim();
    l.strip_prefix("kometa://").unwrap_or(l).trim_end_matches('/')
}

fn walk(
    dir: &Path,
    rel: &str,
    out: &mut Vec<(PathBuf, String, u64)>,
    empty_dirs: &mut Vec<String>,
) -> std::io::Result<()> {
    let mut any = false;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let ft = e.file_type()?;
        let name = e.file_name().to_string_lossy().into_owned();
        let r = format!("{rel}/{name}");
        if ft.is_dir() {
            any = true;
            walk(&e.path(), &r, out, empty_dirs)?;
        } else if ft.is_file() {
            any = true;
            out.push((e.path(), r, e.metadata()?.len()));
        }
    }
    if !any {
        empty_dirs.push(rel.to_string());
    }
    Ok(())
}

/// Переименование корневой папки/файла при конфликте имён на стороне получателя.
fn remap(
    path: &str,
    dest: &Path,
    map: &mut HashMap<String, String>,
    taken: &mut Vec<String>,
) -> String {
    let (root, rest) = match path.split_once('/') {
        Some((r, rest)) => (r.to_string(), Some(rest.to_string())),
        None => (path.to_string(), None),
    };
    let new_root = map
        .entry(root.clone())
        .or_insert_with(|| unique_root(dest, &root, taken))
        .clone();
    match rest {
        Some(r) => format!("{new_root}/{r}"),
        None => new_root,
    }
}

fn unique_root(dest: &Path, root: &str, taken: &mut Vec<String>) -> String {
    let mut cand = root.to_string();
    let mut i = 1;
    while dest.join(&cand).exists() || taken.contains(&cand) {
        cand = match root.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && !root.ends_with('.') => {
                format!("{stem} ({i}).{ext}")
            }
            _ => format!("{root} ({i})"),
        };
        i += 1;
    }
    taken.push(cand.clone());
    cand
}

fn new_id() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

// ================= команды: общие =================

#[derive(Serialize)]
pub struct AppInfo {
    version: String,
    device: String,
    shell: bool,
    download_dir: String,
}

#[tauri::command]
pub fn app_info(app: AppHandle) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        device: sys::hostname(),
        shell: sys::shell_installed(),
        download_dir: app
            .path()
            .download_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

#[tauri::command]
pub fn startup_paths(state: State<'_, AppState>) -> Vec<String> {
    std::mem::take(&mut *state.startup.lock().unwrap())
}

#[tauri::command]
pub fn shell_integration(enable: bool) -> Result<bool, String> {
    if enable {
        let exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        sys::shell_install(&exe).map_err(err_str)?;
    } else {
        sys::shell_remove().map_err(err_str)?;
    }
    Ok(sys::shell_installed())
}

#[tauri::command]
pub fn reveal_path(path: String) {
    sys::reveal(&path);
}

// ================= отправка =================

#[tauri::command]
pub async fn prepare_send(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<ShareView, String> {
    prepare_inner(&app, &state, paths).await.map_err(err_str)
}

async fn prepare_inner(app: &AppHandle, st: &AppState, paths: Vec<String>) -> Result<ShareView> {
    if paths.is_empty() {
        return Err(anyhow!("Ничего не выбрано"));
    }
    let node = st.node().await?;

    // 1. собрать список файлов
    let collected = tokio::task::spawn_blocking(move || -> Result<(Vec<(PathBuf, String, u64)>, Vec<String>, Vec<String>)> {
        let mut out = Vec::new();
        let mut empty_dirs: Vec<String> = Vec::new();
        let mut roots: Vec<String> = Vec::new();
        for p in &paths {
            let abs = std::path::absolute(p)?;
            let meta = std::fs::metadata(&abs).with_context(|| format!("Не удалось открыть: {p}"))?;
            let base = abs
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let mut root = base.clone();
            let mut i = 1;
            while roots.contains(&root) {
                root = format!("{base} ({i})");
                i += 1;
            }
            roots.push(root.clone());
            if meta.is_dir() {
                walk(&abs, &root, &mut out, &mut empty_dirs)?;
            } else {
                out.push((abs, root, meta.len()));
            }
        }
        Ok((out, roots, empty_dirs))
    })
    .await??;
    let (files, roots, dirs) = collected;
    if files.is_empty() && dirs.is_empty() {
        return Err(anyhow!("В выбранном нет файлов"));
    }

    // 2. посчитать хэши, не копируя файлы (ImportMode::TryReference)
    let total_files = files.len();
    let total_bytes: u64 = files.iter().map(|f| f.2).sum();
    let conc = {
        let c = st.data.lock().unwrap().hash_threads;
        if c == 0 {
            4
        } else {
            c.min(16)
        }
    };

    // несколько файлов хэшируются одновременно, результаты приходят по порядку
    let store = &node.store;
    let mut results = futures_util::StreamExt::buffered(
        futures_util::stream::iter(files.into_iter().map(|(abs, rel, size)| async move {
            let tag = store
                .add_path_with_opts(AddPathOptions {
                    path: abs,
                    mode: ImportMode::TryReference,
                    format: BlobFormat::Raw,
                })
                .await
                .with_context(|| format!("Не удалось прочитать {rel}"))?;
            Ok::<Item, anyhow::Error>(Item {
                path: rel,
                size,
                hash: tag.hash.to_string(),
            })
        })),
        conc,
    );

    let mut items: Vec<Item> = Vec::with_capacity(total_files);
    let mut total = 0u64;
    while let Some(res) = results.next().await {
        let item = res?;
        total += item.size;
        let _ = app.emit(
            "hash-progress",
            HashProgress {
                done: items.len() + 1,
                total: total_files,
                name: item.path.clone(),
                bytes_done: total,
                bytes_total: total_bytes,
            },
        );
        items.push(item);
    }
    drop(results);

    // 3. манифест
    let root = if roots.len() == 1 {
        roots[0].clone()
    } else {
        format!("{} (+{})", roots[0], roots.len() - 1)
    };
    let manifest = Manifest {
        v: 1,
        sender_id: node.endpoint.id().to_string(),
        sender_name: sys::hostname(),
        root: root.clone(),
        total,
        items,
        dirs,
    };
    let bytes = Bytes::from(serde_json::to_vec(&manifest)?);
    let mtag = node.store.add_bytes(bytes).await?;

    let _ = tokio::time::timeout(Duration::from_secs(10), node.endpoint.online()).await;
    let ticket = BlobTicket::new(node.endpoint.addr(), mtag.hash, BlobFormat::Raw);

    let share = ShareView {
        id: mtag.hash.to_string(),
        link: format!("kometa://{ticket}"),
        name: root,
        files: manifest.items.len(),
        total,
        created: storage::now_secs(),
    };
    st.data.lock().unwrap().shares.insert(0, share.clone());
    st.persist();
    // пока ссылка активна, ПК отправителя не должен уходить в сон
    st.share_awake
        .lock()
        .unwrap()
        .get_or_insert_with(sys::AwakeGuard::new);
    Ok(share)
}

#[tauri::command]
pub fn list_shares(state: State<'_, AppState>) -> Vec<ShareView> {
    state.data.lock().unwrap().shares.clone()
}

#[tauri::command]
pub fn stop_share(state: State<'_, AppState>, id: String) {
    let empty = {
        let mut d = state.data.lock().unwrap();
        d.shares.retain(|s| s.id != id);
        d.shares.is_empty()
    };
    state.persist();
    if empty {
        *state.share_awake.lock().unwrap() = None;
    }
}

// ================= приём: предложение =================

#[tauri::command]
pub async fn fetch_offer(state: State<'_, AppState>, link: String) -> Result<OfferView, String> {
    fetch_offer_inner(&state, link).await.map_err(err_str)
}

async fn fetch_offer_inner(st: &AppState, link: String) -> Result<OfferView> {
    let ticket_str = parse_link(&link).to_string();
    let ticket: BlobTicket = ticket_str
        .parse()
        .map_err(|e| anyhow!("Неверная ссылка: {e}"))?;
    let node = st.node().await?;
    node.lookup.add_endpoint_info(ticket.addr().clone());

    let downloader = node.store.downloader(&node.endpoint);
    tokio::time::timeout(
        Duration::from_secs(60),
        downloader.download(ticket.hash(), Some(ticket.addr().id)),
    )
    .await
    .map_err(|_| anyhow!("Отправитель не отвечает за 60 секунд. Проверьте, что Kometa у него открыта и интернет есть у обоих"))??;

    let bytes = node.store.get_bytes(ticket.hash()).await?;
    let mut m: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Это не ссылка Kometa"))?;
    if m.v != 1 || (m.items.is_empty() && m.dirs.is_empty()) {
        return Err(anyhow!("Неподдерживаемая версия ссылки"));
    }
    for d in m.dirs.iter_mut() {
        *d = clean_rel(d).ok_or_else(|| anyhow!("Ссылка содержит недопустимый путь"))?;
    }
    for it in m.items.iter_mut() {
        it.path = clean_rel(&it.path).ok_or_else(|| anyhow!("Ссылка содержит недопустимый путь"))?;
        it.hash
            .parse::<Hash>()
            .map_err(|_| anyhow!("Повреждён список файлов"))?;
    }
    m.total = m.items.iter().map(|i| i.size).sum();

    let trusted = st
        .data
        .lock()
        .unwrap()
        .trusted
        .iter()
        .any(|t| t.id == m.sender_id);
    let dest_default = dirs_download().unwrap_or_default();
    let free = if dest_default.is_empty() {
        None
    } else {
        sys::free_space(Path::new(&dest_default))
    };
    let view = OfferView {
        id: ticket.hash().to_string(),
        sender_name: m.sender_name.clone(),
        sender_id: m.sender_id.clone(),
        root: m.root.clone(),
        files: m.items.len(),
        total: m.total,
        trusted,
        preview: m.items.iter().take(6).map(|i| i.path.clone()).collect(),
        dest_default,
        free,
    };
    st.offers.lock().unwrap().insert(
        view.id.clone(),
        Offer {
            ticket: ticket_str,
            manifest: m,
        },
    );
    Ok(view)
}

fn dirs_download() -> Option<String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    Some(Path::new(&home).join("Downloads").to_string_lossy().into_owned())
}

#[tauri::command]
pub fn decline_offer(state: State<'_, AppState>, id: String) {
    state.offers.lock().unwrap().remove(&id);
}

#[tauri::command]
pub async fn accept_offer(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    dest_dir: Option<String>,
    trust: bool,
) -> Result<String, String> {
    accept_inner(&app, &state, id, dest_dir, trust).map_err(err_str)
}

fn accept_inner(
    app: &AppHandle,
    st: &AppState,
    id: String,
    dest_dir: Option<String>,
    trust: bool,
) -> Result<String> {
    let offer = st
        .offers
        .lock()
        .unwrap()
        .remove(&id)
        .ok_or_else(|| anyhow!("Предложение устарело, вставьте ссылку заново"))?;
    let dest_dir = dest_dir
        .filter(|d| !d.trim().is_empty())
        .or_else(dirs_download)
        .ok_or_else(|| anyhow!("Не удалось определить папку загрузки"))?;
    let dest = Path::new(&dest_dir);
    std::fs::create_dir_all(dest).context("Не удалось создать папку назначения")?;

    if let Some(free) = sys::free_space(dest) {
        if offer.manifest.total > free {
            return Err(anyhow!(
                "Не хватает места: нужно {:.1} ГБ, свободно {:.1} ГБ",
                offer.manifest.total as f64 / 1e9,
                free as f64 / 1e9
            ));
        }
    }

    // файл сначала скачивается в хранилище приложения (обычно диск C:), потом переносится
    // в папку назначения, поэтому на диске хранилища должно поместиться хотя бы самый большой файл
    let biggest = offer.manifest.items.iter().map(|i| i.size).max().unwrap_or(0);
    if let Some(free) = sys::free_space(&st.dir) {
        if biggest > free {
            return Err(anyhow!(
                "На диске приложения (обычно C:) не хватает места для самого большого файла: нужно {:.1} ГБ, свободно {:.1} ГБ",
                biggest as f64 / 1e9,
                free as f64 / 1e9
            ));
        }
    }

    // итоговые пути: корневые имена делаем уникальными, чтобы ничего не перезаписать
    let mut taken = Vec::new();
    let mut map: HashMap<String, String> = HashMap::new();
    let dest_rels: Vec<String> = offer
        .manifest
        .items
        .iter()
        .map(|it| remap(&it.path, dest, &mut map, &mut taken))
        .collect();
    let dest_dirs: Vec<String> = offer
        .manifest
        .dirs
        .iter()
        .map(|d| remap(d, dest, &mut map, &mut taken))
        .collect();

    if trust {
        let mut d = st.data.lock().unwrap();
        if !d.trusted.iter().any(|t| t.id == offer.manifest.sender_id) {
            d.trusted.push(Trusted {
                id: offer.manifest.sender_id.clone(),
                name: offer.manifest.sender_name.clone(),
            });
        }
    }

    let tid = new_id();
    let n = offer.manifest.items.len();
    {
        let mut d = st.data.lock().unwrap();
        d.transfers.push(TransferRec {
            id: tid.clone(),
            ticket: offer.ticket,
            manifest: offer.manifest,
            dest_dir: dest_dir.clone(),
            dest_rels,
            dest_dirs,
            done: vec![false; n],
            status: Status::Running,
            error: None,
            started: storage::now_secs(),
            cur_bytes: 0,
            speed: 0.0,
            current: String::new(),
        });
    }
    st.persist();
    emit_rec(app, st, &tid);
    spawn_runner(app, &tid);
    Ok(tid)
}

// ================= загрузка =================

struct Tracker {
    last: Instant,
    last_done: u64,
    speed: f64,
}

fn spawn_runner(app: &AppHandle, id: &str) {
    let st = app.state::<AppState>();
    let app2 = app.clone();
    let id2 = id.to_string();
    let h = tauri::async_runtime::spawn(async move {
        run_transfer(app2, id2).await;
    });
    st.tasks.lock().unwrap().insert(id.to_string(), h);
}

async fn run_transfer(app: AppHandle, id: String) {
    let st = app.state::<AppState>();
    let _awake = sys::AwakeGuard::new();
    let res = run_inner(&app, &st, &id).await;
    match res {
        Ok(()) => {
            st.with_rec(&id, |r| {
                r.status = Status::Done;
                r.error = None;
                r.speed = 0.0;
                r.cur_bytes = 0;
            });
            st.persist();
            emit_rec(&app, &st, &id);
            if let Some(v) = st.view(&id) {
                let _ = app
                    .notification()
                    .builder()
                    .title("Kometa")
                    .body(format!("Получено: {}", v.name))
                    .show();
            }
        }
        Err(e) => {
            let msg = err_str(e);
            st.with_rec(&id, |r| {
                r.status = Status::Failed;
                r.error = Some(msg.clone());
                r.speed = 0.0;
            });
            st.persist();
            emit_rec(&app, &st, &id);
            let _ = app
                .notification()
                .builder()
                .title("Kometa")
                .body(format!("Ошибка передачи: {msg}"))
                .show();
        }
    }
    st.tasks.lock().unwrap().remove(&id);
}

async fn run_inner(app: &AppHandle, st: &AppState, id: &str) -> Result<()> {
    let node = st.node().await?;
    let (ticket_str, items, dest_dir, dest_rels, dest_dirs, done) = st
        .with_rec(id, |r| {
            r.status = Status::Running;
            r.error = None;
            (
                r.ticket.clone(),
                r.manifest.items.clone(),
                r.dest_dir.clone(),
                r.dest_rels.clone(),
                r.dest_dirs.clone(),
                r.done.clone(),
            )
        })
        .ok_or_else(|| anyhow!("Передача не найдена"))?;
    emit_rec(app, st, id);

    let ticket: BlobTicket = ticket_str.parse().map_err(|e| anyhow!("{e}"))?;
    let provider = ticket.addr().id;
    node.lookup.add_endpoint_info(ticket.addr().clone());

    for d in &dest_dirs {
        tokio::fs::create_dir_all(Path::new(&dest_dir).join(d)).await?;
    }

    let mut tracker = Tracker {
        last: Instant::now(),
        last_done: st.with_rec(id, |r| r.done_bytes()).unwrap_or(0),
        speed: 0.0,
    };

    for (idx, item) in items.iter().enumerate() {
        if done[idx] {
            continue;
        }
        let hash: Hash = item.hash.parse().map_err(|_| anyhow!("Повреждён хэш"))?;
        st.with_rec(id, |r| r.current = item.path.clone());
        emit_rec(app, st, id);
        let already_local = node.store.has(hash).await.unwrap_or(false);

        let mut attempt = 0u32;
        loop {
            match download_file(app, st, node, id, hash, provider, item.size, &mut tracker).await {
                Ok(()) => break,
                Err(e) => {
                    attempt += 1;
                    if attempt >= MAX_RETRIES {
                        return Err(e.context("Связь потеряна, повторы не помогли"));
                    }
                    let wait = (2u64.pow(attempt.min(5))).min(30);
                    st.with_rec(id, |r| {
                        r.error = Some(format!("Обрыв связи, повтор через {wait} с…"));
                        r.speed = 0.0;
                    });
                    emit_rec(app, st, id);
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
            }
        }
        st.with_rec(id, |r| r.error = None);

        // экспорт: если блоб скачан только что, переносим файл без копии;
        // если он уже был в хранилище (тест на одном ПК), копируем
        let target = Path::new(&dest_dir).join(&dest_rels[idx]);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let _ = tokio::fs::remove_file(&target).await;
        node.store
            .export_with_opts(ExportOptions {
                hash,
                mode: if already_local {
                    ExportMode::Copy
                } else {
                    ExportMode::TryReference
                },
                target,
            })
            .await
            .with_context(|| format!("Не удалось сохранить {}", item.path))?;

        st.with_rec(id, |r| {
            r.done[idx] = true;
            r.cur_bytes = 0;
        });
        st.persist();
        emit_rec(app, st, id);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_file(
    app: &AppHandle,
    st: &AppState,
    node: &Node,
    id: &str,
    hash: Hash,
    provider: iroh::EndpointId,
    size: u64,
    tracker: &mut Tracker,
) -> Result<()> {
    let mut cur = 0u64;
    loop {
        if node.store.has(hash).await.unwrap_or(false) {
            return Ok(());
        }
        // ограничение скорости: качаем «порциями» и выдерживаем паузы,
        // так что средняя скорость не выше лимита (точность приблизительная)
        let limit = st.data.lock().unwrap().speed_limit;
        let downloader = node.store.downloader(&node.endpoint);
        let mut stream = downloader.download(hash, Some(provider)).stream().await?;

        let win_start = Instant::now();
        let mut win_bytes = 0u64;
        let mut base: Option<u64> = None;
        let mut throttled = false;

        loop {
            let next = match tokio::time::timeout(Duration::from_secs(60), stream.next()).await {
                Ok(v) => v,
                Err(_) => return Err(anyhow!("Нет данных от отправителя 60 секунд")),
            };
            let Some(item) = next else { break };
            match item {
                DownloadProgressItem::Progress(b) => {
                    let b = b.min(size);
                    match base {
                        None => base = Some(b),
                        Some(prev) => {
                            if b > prev {
                                win_bytes += b - prev;
                                base = Some(b);
                            }
                        }
                    }
                    cur = cur.max(b);
                    st.with_rec(id, |r| r.cur_bytes = cur);
                    let el = tracker.last.elapsed();
                    if el >= Duration::from_millis(300) {
                        let done = st.with_rec(id, |r| r.done_bytes()).unwrap_or(0);
                        let inst = done.saturating_sub(tracker.last_done) as f64 / el.as_secs_f64();
                        tracker.speed = if tracker.speed == 0.0 {
                            inst
                        } else {
                            tracker.speed * 0.7 + inst * 0.3
                        };
                        tracker.last = Instant::now();
                        tracker.last_done = done;
                        st.with_rec(id, |r| r.speed = tracker.speed);
                        emit_rec(app, st, id);
                    }
                    if limit > 0 && win_bytes >= limit.max(256 * 1024) {
                        throttled = true;
                        break;
                    }
                }
                DownloadProgressItem::Error(e) => return Err(anyhow!("{e}")),
                DownloadProgressItem::DownloadError => return Err(anyhow!("Загрузка прервана")),
                _ => {}
            }
        }
        drop(stream);

        if throttled {
            let need = win_bytes as f64 / limit as f64;
            let wait = (need - win_start.elapsed().as_secs_f64()).max(0.0);
            tokio::time::sleep(Duration::from_secs_f64(wait)).await;
            continue;
        }
        if !node.store.has(hash).await.unwrap_or(false) {
            return Err(anyhow!("Файл скачан не полностью"));
        }
        return Ok(());
    }
}

// ================= управление передачами =================

#[tauri::command]
pub fn list_transfers(state: State<'_, AppState>) -> Vec<TransferView> {
    let d = state.data.lock().unwrap();
    let mut v: Vec<TransferView> = d.transfers.iter().map(to_view).collect();
    v.sort_by(|a, b| b.started.cmp(&a.started));
    v
}

fn abort_task(st: &AppState, id: &str) {
    if let Some(h) = st.tasks.lock().unwrap().remove(id) {
        h.abort();
    }
}

#[tauri::command]
pub fn pause_transfer(app: AppHandle, state: State<'_, AppState>, id: String) {
    abort_task(&state, &id);
    state.with_rec(&id, |r| {
        if r.status == Status::Running {
            r.status = Status::Paused;
            r.speed = 0.0;
            r.error = None;
        }
    });
    state.persist();
    emit_rec(&app, &state, &id);
}

#[tauri::command]
pub fn resume_transfer(app: AppHandle, state: State<'_, AppState>, id: String) {
    let ok = state
        .with_rec(&id, |r| matches!(r.status, Status::Paused | Status::Failed))
        .unwrap_or(false);
    if !ok || state.tasks.lock().unwrap().contains_key(&id) {
        return;
    }
    state.with_rec(&id, |r| {
        r.status = Status::Running;
        r.error = None;
    });
    emit_rec(&app, &state, &id);
    spawn_runner(&app, &id);
}

#[tauri::command]
pub fn cancel_transfer(app: AppHandle, state: State<'_, AppState>, id: String) {
    abort_task(&state, &id);
    state.with_rec(&id, |r| {
        if r.status != Status::Done {
            r.status = Status::Cancelled;
            r.speed = 0.0;
        }
    });
    state.persist();
    emit_rec(&app, &state, &id);
}

#[tauri::command]
pub fn clear_finished(state: State<'_, AppState>) {
    {
        let mut d = state.data.lock().unwrap();
        d.transfers
            .retain(|t| matches!(t.status, Status::Running | Status::Paused));
    }
    state.persist();
}

// ================= доверенные устройства =================

#[tauri::command]
pub fn list_trusted(state: State<'_, AppState>) -> Vec<Trusted> {
    state.data.lock().unwrap().trusted.clone()
}

#[tauri::command]
pub fn remove_trusted(state: State<'_, AppState>, id: String) {
    state.data.lock().unwrap().trusted.retain(|t| t.id != id);
    state.persist();
}

// ================= настройки =================

#[derive(Serialize)]
pub struct Settings {
    speed_limit: u64,
    hash_threads: usize,
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    let d = state.data.lock().unwrap();
    Settings {
        speed_limit: d.speed_limit,
        hash_threads: if d.hash_threads == 0 { 4 } else { d.hash_threads },
    }
}

#[tauri::command]
pub fn set_speed_limit(state: State<'_, AppState>, bytes_per_sec: u64) {
    state.data.lock().unwrap().speed_limit = bytes_per_sec;
    state.persist();
}

#[tauri::command]
pub fn set_hash_threads(state: State<'_, AppState>, n: usize) {
    state.data.lock().unwrap().hash_threads = n.clamp(1, 16);
    state.persist();
}
