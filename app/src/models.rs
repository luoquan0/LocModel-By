//! Local GGUF discovery, public model downloads and optional llama.cpp installation.
//! Network transfers and conversion run only after an explicit UI action.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::blocking::Client;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
mod kv;

const USER_AGENT: &str = concat!("LocModel-Studio/", env!("CARGO_PKG_VERSION"));
const SCAN_LIMIT: usize = 50_000;
const MAX_SCAN_DEPTH: usize = 12;

fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn is_model_path(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("gguf")
            || extension.eq_ignore_ascii_case("gguf_file")
            || extension.eq_ignore_ascii_case("strata")
    })
}
pub fn is_strata(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("strata"))
}
fn sidecar(p: &Path) -> bool {
    let s = p
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    s.starts_with("mtp-")
        || s.contains("-mtp-")
        || s.ends_with("-mtp")
        || s.contains("mmproj")
        || s.ends_with("-vision")
        || s.contains("-ple-")
}
pub fn find_mtp(p: &Path) -> Option<String> {
    if !is_model_path(p) || is_strata(p) {
        return None;
    }
    let name = p.file_stem()?.to_string_lossy().to_lowercase();
    let mut choices = fs::read_dir(p.parent()?)
        .ok()?
        .flatten()
        .map(|f| f.path())
        .filter(|f| {
            let s = f
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            let Some(target) = s.strip_prefix("mtp-") else {
                return false;
            };
            !target.is_empty()
                && (name == target
                    || name.starts_with(&format!("{target}-"))
                    || target.starts_with(&format!("{name}-")))
                && f.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("gguf"))
                && read_gguf_header(f).is_ok()
        });
    let first = choices.next()?;
    choices
        .next()
        .is_none()
        .then(|| first.to_string_lossy().into_owned())
}
#[cfg(windows)]
fn recycle(path: &Path) -> Result<(), String> {
    use windows::{
        core::HSTRING,
        Win32::{System::Com::*, UI::Shell::*},
    };
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !is_model_path(path) || !meta.is_file() || is_link_or_reparse(&meta) {
        return Err("只能回收本地模型文件。".into());
    }
    let text = path
        .to_str()
        .ok_or("无法读取文件路径")?
        .trim_start_matches(r"\\?\");
    if text.as_bytes().get(1) != Some(&b':') || !text.as_bytes()[0].is_ascii_alphabetic() {
        return Err("仅支持有回收站的本地磁盘。".into());
    }
    let native = HSTRING::from(text);
    let root = HSTRING::from(&text[..3]);
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> windows::core::Result<bool> {
            let mut query = SHQUERYRBINFO::default();
            query.cbSize = std::mem::size_of_val(&query) as u32;
            SHQueryRecycleBinW(&root, &mut query)?;
            let item: IShellItem = SHCreateItemFromParsingName(&native, None)?;
            let operation: IFileOperation =
                CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            operation.SetOperationFlags(
                FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NOERRORUI | FOFX_EARLYFAILURE,
            )?;
            operation.DeleteItem(&item, None)?;
            operation.PerformOperations()?;
            Ok(!operation.GetAnyOperationsAborted()?.as_bool())
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        if !result.map_err(|e| format!("无法使用系统回收站，{e}"))? || path.exists() {
            return Err("已取消或无法回收此文件。".into());
        }
    }
    Ok(())
}
#[cfg(not(windows))]
fn recycle(_: &Path) -> Result<(), String> {
    Err("系统回收站仅适用于 Windows。".into())
}

#[derive(Clone, Debug)]
struct GgufHeader {
    version: u32,
    tensors: u64,
    metadata: u64,
}

fn read_gguf_header(path: &Path) -> Result<GgufHeader, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut bytes = [0_u8; 24];
    file.read_exact(&mut bytes)
        .map_err(|_| "文件不足 24 字节，GGUF 文件头不完整".to_owned())?;
    if &bytes[..4] != b"GGUF" {
        return Err("文件头不是 GGUF；可能下载了网页或错误信息".to_owned());
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if !(2..=3).contains(&version) {
        return Err(format!(
            "暂不支持此 GGUF 版本/字节序（{}），需要 GGUF v2 或 v3 小端文件",
            version
        ));
    }
    let tensors = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let metadata = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    // Every tensor has at least a name length, dimensions, type and offset.
    // This is a header sanity check, not a full tensor/weight validation.
    if tensors == 0 || tensors > len.saturating_sub(24) / 24 || metadata > len / 12 {
        return Err("GGUF 文件头中的张量/元数据数量与文件大小不符".to_owned());
    }
    Ok(GgufHeader {
        version,
        tensors,
        metadata,
    })
}

#[derive(Clone)]
struct LocalModel {
    kv: Option<kv::Layout>,
    path: PathBuf,
    bytes: u64,
    header: Result<Option<GgufHeader>, String>,
}

struct ScanResult {
    models: Vec<LocalModel>,
    warnings: Vec<String>,
}

fn scan_models(roots: &[PathBuf], imports: &[PathBuf]) -> ScanResult {
    let mut result = ScanResult {
        models: Vec::new(),
        warnings: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().cloned().map(|p| (p, 0)).collect();
    stack.extend(imports.iter().cloned().map(|p| (p, 0)));
    let mut inspected = 0;
    while let Some((path, depth)) = stack.pop() {
        if inspected >= SCAN_LIMIT {
            result.warnings.push(format!(
                "扫描已达到 {} 个路径上限；请缩小扫描目录",
                SCAN_LIMIT
            ));
            break;
        }
        inspected += 1;
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                result.warnings.push(format!("{}：{}", path.display(), e));
                continue;
            }
        };
        if is_link_or_reparse(&meta) {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canonical.clone()) {
            continue;
        }
        if meta.is_dir() {
            if depth >= MAX_SCAN_DEPTH {
                result
                    .warnings
                    .push(format!("达到目录深度上限：{}", path.display()));
                continue;
            }
            match fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries.take(SCAN_LIMIT.saturating_sub(inspected + stack.len())) {
                        if let Ok(entry) = entry {
                            stack.push((entry.path(), depth + 1));
                        }
                    }
                }
                Err(e) => result.warnings.push(format!("{}：{}", path.display(), e)),
            }
        } else if meta.is_file() && is_model_path(&path) && !sidecar(&path) {
            result.models.push(LocalModel {
                kv: if is_strata(&path) {
                    None
                } else {
                    kv::read(&path)
                },
                bytes: meta.len(),
                header: if is_strata(&path) {
                    if meta.len() > 0 {
                        Ok(None)
                    } else {
                        Err("空的 Strata 文件".into())
                    }
                } else {
                    read_gguf_header(&path).map(Some)
                },
                path: canonical,
            });
        }
    }
    result.models.sort_by(|a, b| a.path.cmp(&b.path));
    result.warnings.truncate(30);
    result
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum DownloadKind {
    Model,
    File,
    Engine { release: String },
    EngineDependency { engine: PathBuf },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
enum DownloadState {
    Queued,
    Running,
    Paused,
    Cancelled,
    Installing,
    Verifying,
    Done,
    Failed,
}

impl DownloadState {
    fn text(&self) -> &'static str {
        match self {
            Self::Queued => "等待",
            Self::Running => "下载中",
            Self::Paused => "已暂停",
            Self::Cancelled => "已取消（保留断点）",
            Self::Installing => "安装中",
            Self::Verifying => "校验 SHA256",
            Self::Done => "完成",
            Self::Failed => "失败",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DownloadRecord {
    id: u64,
    url: String,
    path: PathBuf,
    kind: DownloadKind,
    state: DownloadState,
    bytes: u64,
    total: Option<u64>,
    error: Option<String>,
    installed_engine: Option<PathBuf>,
    #[serde(default)]
    file_complete: bool,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(skip)]
    rate: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct HubState {
    roots: Vec<PathBuf>,
    imports: Vec<PathBuf>,
    download_dir: PathBuf,
    hf_base: String,
    downloads: Vec<DownloadRecord>,
    python: String,
    converter_script: String,
    conversion_input: String,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            imports: Vec::new(),
            download_dir: PathBuf::new(),
            hf_base: "https://huggingface.co".into(),
            downloads: Vec::new(),
            python: "python".into(),
            converter_script: String::new(),
            conversion_input: String::new(),
        }
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(".bak");
    PathBuf::from(value)
}

fn read_saved_state<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    [path.to_owned(), backup_path(path)]
        .into_iter()
        .find_map(|candidate| {
            fs::read(candidate)
                .ok()
                .and_then(|value| serde_json::from_slice(&value).ok())
        })
}

fn atomic_save(path: &Path, value: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("设置路径无效")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{}.tmp", now_id()));
    let temporary = PathBuf::from(name);
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        file.write_all(value)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        let backup = backup_path(path);
        if path.exists() {
            if backup.exists() {
                fs::remove_file(&backup).map_err(|e| e.to_string())?;
            }
            fs::rename(path, &backup).map_err(|e| e.to_string())?;
        }
        if let Err(error) = fs::rename(&temporary, path) {
            if !path.exists() && backup.exists() {
                let _ = fs::rename(&backup, path);
            }
            return Err(error.to_string());
        }
        Ok(())
    })();
    if temporary.exists() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[derive(Clone, Deserialize)]
struct HfModel {
    id: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    likes: u64,
}

#[derive(Clone)]
struct HfFile {
    name: String,
    size: Option<u64>,
    sha256: Option<String>,
}

#[derive(Clone)]
struct RepoFiles {
    repo: String,
    revision: String,
    files: Vec<HfFile>,
}

#[derive(Clone, Deserialize)]
struct ReleaseAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Clone, Deserialize)]
struct LlamaRelease {
    tag_name: String,
    html_url: String,
    assets: Vec<ReleaseAsset>,
    #[serde(default)]
    prerelease: bool,
    #[serde(skip)]
    stable_reference: Option<String>,
}

#[derive(Clone, Default)]
struct GpuInfo {
    name: String,
    total_bytes: Option<u64>,
    free_bytes: Option<u64>,
    driver: String,
    source: String,
}

#[derive(Clone, Default)]
struct HardwareInfo {
    cpu: String,
    cores: usize,
    ram_total: u64,
    ram_available: u64,
    gpus: Vec<GpuInfo>,
    notes: Vec<String>,
}

enum DownloadEvent {
    Progress {
        bytes: u64,
        total: Option<u64>,
        rate: f64,
    },
    FileComplete,
    Installing,
    Verifying,
    Finished {
        engine: Option<PathBuf>,
    },
    Paused,
    Cancelled,
    Failed(String),
}

enum Event {
    Scan(ScanResult),
    Search(Result<Vec<HfModel>, String>),
    Repo(Result<RepoFiles, String>),
    Release(Result<LlamaRelease, String>),
    Releases(Result<Vec<LlamaRelease>, String>),
    Hardware(HardwareInfo),
    Download(u64, DownloadEvent),
    ConversionLog(String),
    ConversionDone(Result<PathBuf, String>),
}

pub struct ModelHub {
    data_dir: PathBuf,
    state: HubState,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    models: Vec<LocalModel>,
    scan_warnings: Vec<String>,
    scanning: bool,
    notice: String,
    hf_query: String,
    hf_token: String,
    search_results: Vec<HfModel>,
    search_busy: bool,
    repo_busy: bool,
    repo_files: Option<RepoFiles>,
    release: Option<LlamaRelease>,
    release_busy: bool,
    release_choices: Vec<LlamaRelease>,
    release_tag_input: String,
    engine_filter: usize,
    manual_url: String,
    controls: HashMap<u64, Arc<AtomicU8>>,
    hardware: Option<HardwareInfo>,
    hardware_busy: bool,
    selected_model: Option<String>,
    recycle_target: Option<PathBuf>,
    pub recycled: Option<PathBuf>,
    pub protected_model: Option<PathBuf>,
    selected_engine: Option<String>,
    conversion_type: usize,
    conversion_running: bool,
    conversion_control: Option<Arc<AtomicU8>>,
    conversion_log: Vec<String>,
    conversion_output: Option<PathBuf>,
    recommended_model: usize,
}

impl ModelHub {
    pub fn new(data_dir: PathBuf) -> Self {
        let state_path = data_dir.join("model-hub.json");
        let mut state: HubState = read_saved_state(&state_path).unwrap_or_default();
        let default_dir = data_dir.join("models");
        let _ = fs::create_dir_all(&default_dir);
        if state.download_dir.as_os_str().is_empty() {
            state.download_dir = default_dir.clone();
        }
        if state.roots.is_empty() {
            state.roots.push(default_dir);
        }
        for job in &mut state.downloads {
            if matches!(
                job.state,
                DownloadState::Running
                    | DownloadState::Installing
                    | DownloadState::Queued
                    | DownloadState::Verifying
            ) {
                job.state = DownloadState::Paused;
            }
        }
        let (tx, rx) = mpsc::channel();
        let mut hub = Self {
            data_dir,
            state,
            tx,
            rx,
            models: Vec::new(),
            scan_warnings: Vec::new(),
            scanning: false,
            notice: String::new(),
            hf_query: String::new(),
            hf_token: String::new(),
            search_results: Vec::new(),
            search_busy: false,
            repo_busy: false,
            repo_files: None,
            release: None,
            release_busy: false,
            release_choices: Vec::new(),
            release_tag_input: String::new(),
            engine_filter: 0,
            manual_url: String::new(),
            controls: HashMap::new(),
            hardware: None,
            hardware_busy: false,
            selected_model: None,
            recycle_target: None,
            recycled: None,
            protected_model: None,
            selected_engine: None,
            conversion_type: 0,
            conversion_running: false,
            conversion_control: None,
            conversion_log: Vec::new(),
            conversion_output: None,
            recommended_model: 0,
        };
        hub.start_scan();
        hub.refresh_hardware();
        hub
    }

    pub fn take_selected_model(&mut self) -> Option<String> {
        self.selected_model.take()
    }
    pub fn take_engine_path(&mut self) -> Option<String> {
        self.selected_engine.take()
    }
    pub fn is_busy(&self) -> bool {
        self.conversion_running || !self.controls.is_empty()
    }
    pub fn model_count(&self) -> usize {
        self.models.iter().filter(|m| m.header.is_ok()).count()
    }
    pub fn model_paths(&self) -> impl Iterator<Item = &Path> {
        self.models
            .iter()
            .filter(|m| m.header.is_ok())
            .map(|m| m.path.as_path())
    }
    pub fn download_count(&self) -> usize {
        self.controls.len()
    }
    pub fn cancel_all(&mut self) {
        for control in self.controls.values() {
            control.store(1, Ordering::Relaxed);
        }
        if let Some(control) = &self.conversion_control {
            control.store(2, Ordering::Relaxed);
        }
    }

    pub fn hardware_summary(&self) -> String {
        self.hardware
            .as_ref()
            .map(|h| {
                let gpu = h.gpus.iter().max_by_key(|g| g.total_bytes.unwrap_or(0));
                let graphics = gpu
                    .map(|g| match g.total_bytes {
                        Some(memory) => format!("{} · 显存 {}", g.name, human_bytes(memory)),
                        None => g.name.clone(),
                    })
                    .unwrap_or_else(|| "未检测到可用显卡".into());
                format!(
                    "{} · {} 线程\n内存 {} · 可用 {}\n{}",
                    h.cpu,
                    h.cores,
                    human_bytes(h.ram_total),
                    human_bytes(h.ram_available),
                    graphics
                )
            })
            .unwrap_or_else(|| "正在检测硬件".to_owned())
    }

    pub fn kv_estimate(&self, config: &crate::engine::EngineConfig) -> Option<String> {
        let model = self
            .models
            .iter()
            .find(|m| m.path == Path::new(&config.model))?;
        let layout = model.kv.as_ref()?;
        let bytes = layout.bytes(config.ctx_size, &config.cache_type)?;
        let mut msg = format!(
            "KV 缓存约 {} · {} 层注意力 · {} 个 token。未计入工作区和视觉模块。",
            human_bytes(bytes),
            layout.layers,
            config.ctx_size
        );
        if layout
            .context
            .is_some_and(|n| u64::from(config.ctx_size) > n)
        {
            msg.push_str(" 当前窗口超过模型声明的训练长度。");
        }
        if let Some(gpu) = self
            .hardware
            .as_ref()
            .and_then(|h| h.gpus.iter().filter_map(|g| g.free_bytes).max())
        {
            if bytes > gpu {
                msg.push_str(" 单卡可用显存小于缓存估算，可缩短上下文或调整缓存量化。");
            }
        }
        Some(msg)
    }
    pub fn recommend_model(&self, bytes: u64) -> String {
        let Some(h) = &self.hardware else {
            return "硬件检测尚未完成".into();
        };
        let estimate = bytes as f64 * 1.2;
        let available_gpu = h
            .gpus
            .iter()
            .filter_map(|g| g.free_bytes.or(g.total_bytes.map(|v| v * 85 / 100)))
            .max();
        if available_gpu.is_some_and(|v| estimate < v as f64) {
            "估算：当前可用显存可能容纳模型；可尝试全部层卸载到 GPU。长上下文和视觉模块会额外占用显存。".into()
        } else if estimate < h.ram_available as f64 {
            "估算：可用内存可能容纳模型；可尝试 CPU 或部分 GPU 卸载。具体层数应按引擎实际日志调整。"
                .into()
        } else {
            "估算：当前可用内存/显存可能不足，建议减小模型或量化等级。此估算未计入完整 KV 缓存和运行工作区。".into()
        }
    }

    fn persist(&mut self) {
        if let Err(e) = serde_json::to_vec_pretty(&self.state)
            .map_err(|e| e.to_string())
            .and_then(|value| atomic_save(&self.data_dir.join("model-hub.json"), &value))
        {
            self.notice = format!("保存模型管理设置失败：{}", e);
        }
    }

    pub fn poll(&mut self) {
        let mut dirty = false;
        let mut rescan = false;
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Scan(result) => {
                    self.scanning = false;
                    self.models = result.models;
                    self.scan_warnings = result.warnings;
                }
                Event::Search(result) => {
                    self.search_busy = false;
                    match result {
                        Ok(v) => self.search_results = v,
                        Err(e) => self.notice = e,
                    }
                }
                Event::Repo(result) => {
                    self.repo_busy = false;
                    match result {
                        Ok(v) => self.repo_files = Some(v),
                        Err(e) => self.notice = e,
                    }
                }
                Event::Release(result) => {
                    self.release_busy = false;
                    match result {
                        Ok(v) => self.release = Some(v),
                        Err(e) => self.notice = e,
                    }
                }
                Event::Releases(result) => {
                    self.release_busy = false;
                    match result {
                        Ok(releases) => self.release_choices = releases,
                        Err(e) => self.notice = e,
                    }
                }
                Event::Hardware(info) => {
                    self.hardware = Some(info);
                    self.hardware_busy = false;
                }
                Event::Download(id, event) => {
                    if let Some(job) = self.state.downloads.iter_mut().find(|j| j.id == id) {
                        match event {
                            DownloadEvent::Progress { bytes, total, rate } => {
                                job.bytes = bytes;
                                job.total = total;
                                job.rate = rate;
                            }
                            DownloadEvent::FileComplete => {
                                job.file_complete = true;
                                dirty = true;
                            }
                            DownloadEvent::Installing => {
                                job.state = DownloadState::Installing;
                                dirty = true;
                            }
                            DownloadEvent::Verifying => {
                                job.state = DownloadState::Verifying;
                            }
                            DownloadEvent::Finished { engine } => {
                                job.state = DownloadState::Done;
                                job.error = None;
                                job.installed_engine = engine.clone();
                                if let Some(path) = engine {
                                    self.selected_engine =
                                        Some(path.to_string_lossy().into_owned());
                                }
                                if matches!(job.kind, DownloadKind::Model) {
                                    rescan = true;
                                }
                                self.controls.remove(&id);
                                dirty = true;
                            }
                            DownloadEvent::Paused => {
                                job.state = DownloadState::Paused;
                                self.controls.remove(&id);
                                dirty = true;
                            }
                            DownloadEvent::Cancelled => {
                                job.state = DownloadState::Cancelled;
                                self.controls.remove(&id);
                                dirty = true;
                            }
                            DownloadEvent::Failed(e) => {
                                job.state = DownloadState::Failed;
                                job.error = Some(e);
                                self.controls.remove(&id);
                                dirty = true;
                            }
                        }
                    }
                }
                Event::ConversionLog(line) => {
                    self.conversion_log.push(line);
                    if self.conversion_log.len() > 600 {
                        self.conversion_log.drain(..100);
                    }
                }
                Event::ConversionDone(result) => {
                    self.conversion_running = false;
                    self.conversion_control = None;
                    match result {
                        Ok(path) => {
                            self.conversion_log
                                .push(format!("转换完成：{}", path.display()));
                            if !self.state.imports.contains(&path) {
                                self.state.imports.push(path.clone());
                            }
                            self.conversion_output = Some(path);
                            dirty = true;
                            rescan = true;
                        }
                        Err(e) => self.conversion_log.push(format!("转换未完成：{}", e)),
                    }
                }
            }
        }
        if dirty {
            self.persist();
        }
        if rescan {
            self.start_scan();
        }
    }

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let roots = self.state.roots.clone();
        let imports = self.state.imports.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Event::Scan(scan_models(&roots, &imports)));
        });
    }

    fn refresh_hardware(&mut self) {
        if self.hardware_busy {
            return;
        }
        self.hardware_busy = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Event::Hardware(detect_hardware()));
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, section: &str) {
        self.poll();
        if self.scanning
            || self.search_busy
            || self.repo_busy
            || self.release_busy
            || self.hardware_busy
            || self.conversion_running
            || !self.controls.is_empty()
        {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        if !self.notice.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::from_rgb(190, 90, 40), &self.notice);
                if ui.small_button("收起").clicked() {
                    self.notice.clear();
                }
            });
        }
        match section {
            "downloads" => self.ui_downloads(ui),
            "hardware" => self.ui_hardware(ui),
            _ => self.ui_models(ui),
        }
    }

    fn ui_models(&mut self, ui: &mut egui::Ui) {
        ui.heading("本地模型");
        ui.label("扫描 GGUF 和 Strata 专用包。视觉投影与 MTP 文件在推理引擎中配置。");
        ui.horizontal_wrapped(|ui| {
            if ui.button("导入模型").clicked() {
                if let Some(paths) = rfd::FileDialog::new()
                    .add_filter("本地模型", &["gguf", "gguf_file", "strata"])
                    .pick_files()
                {
                    for path in paths {
                        if !self.state.imports.contains(&path) {
                            self.state.imports.push(path);
                        }
                    }
                    self.persist();
                    self.start_scan();
                }
            }
            if ui.button("添加扫描目录").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    if !self.state.roots.contains(&path) {
                        self.state.roots.push(path);
                    }
                    self.persist();
                    self.start_scan();
                }
            }
            if ui
                .add_enabled(!self.scanning, egui::Button::new("重新扫描"))
                .clicked()
            {
                self.start_scan();
            }
            if self.scanning {
                ui.spinner();
            }
        });
        ui.collapsing("扫描目录", |ui| {
            let mut remove = None;
            for (i, path) in self.state.roots.iter().enumerate() {
                ui.horizontal_wrapped(|ui| { ui.monospace(path.to_string_lossy()); if ui.small_button("移除目录").clicked() { remove = Some(i); } });
            }
            if let Some(i) = remove { self.state.roots.remove(i); self.persist(); self.start_scan(); }
            ui.small("导入操作保留原文件位置，不复制、不删除模型；跳过符号链接，最多扫描 50,000 个路径、12 层目录。");
        });
        for warning in &self.scan_warnings {
            ui.small(warning);
        }
        ui.separator();
        ui.label(format!("已发现 {} 个模型文件", self.models.len()));
        if let Some(path) = self.recycle_target.clone() {
            ui.group(|ui| {
                ui.strong("将原文件移到 Windows 回收站？");
                ui.label(path.to_string_lossy());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("取消").clicked() {
                        self.recycle_target = None;
                    }
                    if ui.button("确认移到回收站").clicked() {
                        self.recycle_target = None;
                        let key = destination_key(&path);
                        if self
                            .protected_model
                            .as_ref()
                            .is_some_and(|p| destination_key(p) == key)
                        {
                            self.notice = "请先停止正在使用此模型的引擎。".into();
                        } else if let Err(e) = recycle(&path) {
                            self.notice = e;
                        } else {
                            self.state.imports.retain(|p| destination_key(p) != key);
                            self.recycled = Some(path);
                            self.notice = "已移入回收站。还原文件后可重新扫描。".into();
                            self.persist();
                            self.start_scan();
                        }
                    }
                });
            });
        }
        let mut selected = None;
        for model in &self.models {
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(model.path.file_name().unwrap_or_default().to_string_lossy());
                    ui.label(human_bytes(model.bytes));
                    if ui
                        .add_enabled(model.header.is_ok(), egui::Button::new("使用此模型"))
                        .clicked()
                    {
                        selected = Some(model.path.to_string_lossy().into_owned());
                    }
                    if ui.small_button("移到回收站").clicked() {
                        self.recycle_target = Some(model.path.clone());
                    }
                });
                ui.small(model.path.to_string_lossy());
                match &model.header {
                    Ok(None) => {
                        ui.small("Strata 专用模型 · 启动时由引擎检查兼容性");
                    }
                    Ok(Some(h)) => {
                        ui.small(format!(
                            "GGUF v{} · {} 个张量 · {} 项元数据 · 文件头有效（尚未验证全部权重）",
                            h.version, h.tensors, h.metadata
                        ));
                    }
                    Err(e) => {
                        ui.colored_label(egui::Color32::from_rgb(190, 70, 60), e);
                    }
                }
            });
        }
        if let Some(path) = selected {
            self.selected_model = Some(path);
        }
        ui.add_space(12.0);
        ui.collapsing("将 Hugging Face / safetensors 模型转换为 GGUF", |ui| {
            self.ui_conversion(ui)
        });
    }

    fn acceleration_downloads(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Strata 专用模型 · Qwen4").clicked() {
                self.hf_query = "strata-engine/Qwen4-35B-A3B-Strata".into();
                self.open_repo(self.hf_query.clone());
            }
            if ui.button("打开下载目录").clicked() {
                if let Err(e) = crate::storage::open_path(&self.state.download_dir) {
                    self.notice = e;
                }
            }
        });
        ui.collapsing("加速引擎与视频引擎  ·  Windows x64",|ui|{
            ui.small("下载后校验 SHA-256。请解压到独立目录，再选择可执行文件。Strata 需对应显卡运行库，Magnitude 需 ICN。");
            for (label,project,tag,file,sha) in [
                ("Strata 控制台  ·  61 MiB","Niko1221/Strata","v0.2.30","strata-control-0.1.79-windows-x86_64.zip","4030f65db047f78a5eb07c308122b5744243692dd8a9a1df17ef3735d90ea4a5"),
                ("Magnitude CLI  ·  91 MiB","magnitudedev/magnitude","%40magnitudedev/cli%400.3.28","magnitude-cli-only-windows-x64-msvc.tar.gz","457ef3cc580790d1c4d352dff9ffe36c45698d7a7c5cdfc500d13596b9da0c9b"),
                ("Magnitude ICN  ·  170 MiB","magnitudedev/magnitude","%40magnitudedev/cli%400.3.28","magnitude-icn-base-windows-x64-msvc.tar.gz","3d9d362dbf65a6e41bde194276d8ccef53387916c1f6ceba062f3bfee43604ed"),
                ("绘图 sd-cli · Vulkan","leejet/stable-diffusion.cpp","master-1236-da52b0f","sd-master-da52b0f-bin-win-vulkan-x64.zip","9bc3a8b4e4b062d88472936126322059b8e6182545c841d5231fffe9d4ba4984"),
                ("H3 Vulkan  ·  13 MiB","nihui/h3-ncnn-vulkan","20261210","h3-ncnn-vulkan-20261210-windows.zip","b07a631c081cdbe6197ca2a40c89b196e73b0e5aa0e322e7305a524b6bbaa2ff")
            ]{
                ui.horizontal_wrapped(|ui|{
                    if ui.button(format!("下载 {label}")).clicked(){
                        self.enqueue(format!("https://github.com/{project}/releases/download/{tag}/{file}"),self.state.download_dir.join(file),DownloadKind::File,String::new(),Some(sha.into()));
                    }
                    ui.hyperlink_to("上游安装说明与运行库",format!("https://github.com/{project}/releases/tag/{tag}"));
                });
            }
        });
    }
    fn ui_downloads(&mut self, ui: &mut egui::Ui) {
        ui.heading("模型与引擎下载");
        self.acceleration_downloads(ui);
        ui.horizontal_wrapped(|ui| {
            ui.label("模型保存目录：");
            ui.monospace(self.state.download_dir.to_string_lossy());
            if ui.button("更改").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_directory(&self.state.download_dir)
                    .pick_folder()
                {
                    self.state.download_dir = path.clone();
                    if !self.state.roots.contains(&path) {
                        self.state.roots.push(path);
                    }
                    self.persist();
                }
            }
        });
        ui.collapsing("Hugging Face 镜像与访问令牌", |ui| {
            ui.label("API / 下载基址（默认官方站点，可填写你信任的镜像）：");
            if ui.text_edit_singleline(&mut self.state.hf_base).lost_focus() { self.persist(); }
            ui.horizontal(|ui| { ui.label("访问令牌："); ui.add(egui::TextEdit::singleline(&mut self.hf_token).password(true)); });
            ui.small("令牌仅保存在本次运行的内存中，并仅发给上面配置的站点。受限模型需先在模型站点获得访问权。");
        });
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.hf_query)
                    .hint_text("搜索 GGUF 模型，例如 Qwen 或输入作者/仓库"),
            );
            if ui
                .add_enabled(!self.search_busy, egui::Button::new("搜索模型"))
                .clicked()
                || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                self.start_search();
            }
            if ui
                .add_enabled(
                    !self.repo_busy && self.hf_query.contains('/'),
                    egui::Button::new("打开仓库"),
                )
                .clicked()
            {
                self.open_repo(self.hf_query.trim().to_owned());
            }
        });
        if self.search_busy || self.repo_busy {
            ui.spinner();
        }
        let mut open = None;
        egui::ScrollArea::vertical()
            .id_salt("hf-results")
            .max_height(220.0)
            .show(ui, |ui| {
                for model in &self.search_results {
                    ui.horizontal_wrapped(|ui| {
                        if ui.link(&model.id).clicked() {
                            open = Some(model.id.clone());
                        }
                        ui.small(format!("下载 {} · 喜欢 {}", model.downloads, model.likes));
                    });
                }
            });
        if let Some(repo) = open {
            self.open_repo(repo);
        }
        let mut downloads = Vec::new();
        if let Some(repo) = &self.repo_files {
            ui.group(|ui| {
                ui.strong(&repo.repo);
                ui.small("分片模型需下载同目录中的全部分片，再选择第一个分片加载。下载前请核对模型许可与剩余磁盘空间。");
                if repo.files.is_empty() { ui.label("此仓库没有可下载的模型文件。"); }
                egui::ScrollArea::vertical().id_salt("hf-files").max_height(320.0).show(ui, |ui| {
                    for file in &repo.files {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(&file.name); ui.small(file.size.map(human_bytes).unwrap_or_else(|| "大小未公开".into()));
                            if ui.button("下载").clicked() { downloads.push((repo.clone(), file.clone())); }
                        });
                    }
                });
            });
        }
        for (repo, file) in downloads {
            match hf_url(
                &self.state.hf_base,
                &[&repo.repo, "resolve", &repo.revision, &file.name],
            ) {
                Ok(url) => match safe_relative_path(&file.name) {
                    Ok(relative) => {
                        let path = self
                            .state
                            .download_dir
                            .join(safe_name(&repo.repo))
                            .join(relative);
                        self.enqueue(
                            url.to_string(),
                            path,
                            if is_model_path(Path::new(&file.name)) {
                                DownloadKind::Model
                            } else {
                                DownloadKind::File
                            },
                            self.hf_token.clone(),
                            file.sha256,
                        );
                    }
                    Err(e) => self.notice = e,
                },
                Err(e) => self.notice = e,
            }
        }
        ui.separator();
        ui.collapsing("通过文件直链下载", |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.manual_url)
                    .hint_text("https://.../model.gguf")
                    .desired_width(f32::INFINITY),
            );
            if ui.button("选择保存位置并下载").clicked() {
                match checked_url(self.manual_url.trim()) {
                    Ok(url) => {
                        let suggested = url
                            .path_segments()
                            .and_then(|s| s.last())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("model.gguf");
                        if let Some(path) = rfd::FileDialog::new()
                            .set_directory(&self.state.download_dir)
                            .set_file_name(safe_name(suggested))
                            .save_file()
                        {
                            if is_model_path(Path::new(url.path())) && !is_model_path(&path) {
                                self.notice = "模型文件保存名称需要 .gguf 或 .gguf_file 扩展名，便于校验和扫描".into(); return;
                            }
                            let kind = if is_model_path(&path) {
                                DownloadKind::Model
                            } else {
                                DownloadKind::File
                            };
                            self.enqueue(url.to_string(), path, kind, String::new(), None);
                        }
                    }
                    Err(e) => self.notice = e,
                }
            }
        });
        ui.collapsing("下载官方 llama.cpp 推理引擎", |ui| {
            self.ui_engine_download(ui)
        });
        ui.separator();
        self.ui_download_jobs(ui);
    }

    fn start_search(&mut self) {
        if self.search_busy {
            return;
        }
        let query = self.hf_query.trim().to_owned();
        if query.is_empty() {
            self.notice = "请输入模型名称或仓库名称".into();
            return;
        }
        self.search_busy = true;
        let base = self.state.hf_base.clone();
        let token = self.hf_token.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let mut url = hf_url(&base, &["api/models"])?;
                url.query_pairs_mut().extend_pairs(&[
                    ("search", query.as_str()),
                    ("filter", "gguf"),
                    ("limit", "30"),
                    ("sort", "downloads"),
                    ("direction", "-1"),
                ]);
                let response = authorized_get(&api_client()?, url, &token)
                    .send()
                    .map_err(|e| e.to_string())?;
                checked_response(response)?
                    .json::<Vec<HfModel>>()
                    .map_err(|e| format!("模型列表解析失败：{}", e))
            })();
            let _ = tx.send(Event::Search(result));
        });
    }

    fn open_repo(&mut self, repo: String) {
        if self.repo_busy {
            return;
        }
        if repo.split('/').count() != 2
            || repo
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
        {
            self.notice = "仓库格式应为 作者/仓库名".into();
            return;
        }
        self.repo_busy = true;
        let base = self.state.hf_base.clone();
        let token = self.hf_token.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let mut url = hf_url(&base, &["api/models", &repo])?;
                url.query_pairs_mut().append_pair("blobs", "true");
                let value = checked_response(
                    authorized_get(&api_client()?, url, &token)
                        .send()
                        .map_err(|e| e.to_string())?,
                )?
                .json::<serde_json::Value>()
                .map_err(|e| e.to_string())?;
                let revision = value
                    .get("sha")
                    .and_then(|v| v.as_str())
                    .unwrap_or("main")
                    .to_owned();
                let files = value
                    .get("siblings")
                    .and_then(|v| v.as_array())
                    .ok_or("仓库响应没有文件列表")?
                    .iter()
                    .filter_map(|v| {
                        let name = v.get("rfilename")?.as_str()?;
                        if !(is_model_path(Path::new(name))
                            || (repo.starts_with("strata-engine/")
                                && (name.starts_with("tokenizer/")
                                    || name.ends_with(".safetensors"))))
                        {
                            return None;
                        }
                        let size = v
                            .get("size")
                            .and_then(|v| v.as_u64())
                            .or_else(|| v.pointer("/lfs/size").and_then(|v| v.as_u64()));
                        Some(HfFile {
                            name: name.to_owned(),
                            size,
                            sha256: v
                                .pointer("/lfs/sha256")
                                .and_then(|v| v.as_str())
                                .map(str::to_owned),
                        })
                    })
                    .collect();
                Ok(RepoFiles {
                    repo,
                    revision,
                    files,
                })
            })();
            let _ = tx.send(Event::Repo(result));
        });
    }

    fn ui_engine_download(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "从 ggml-org/llama.cpp 官方发布页读取推荐版本的安装包。下载后解压到本应用数据目录。",
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!self.release_busy, egui::Button::new("查询官方最新发布"))
                .clicked()
            {
                self.release_busy = true;
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Event::Release(query_llama_release()));
                });
            }
            if self.release_busy {
                ui.spinner();
            }
            egui::ComboBox::from_id_salt("engine-filter")
                .selected_text(
                    ["所有 Windows ZIP", "CPU", "CUDA / NVIDIA", "Vulkan"][self.engine_filter],
                )
                .show_ui(ui, |ui| {
                    for (i, text) in ["所有 Windows ZIP", "CPU", "CUDA / NVIDIA", "Vulkan"]
                        .iter()
                        .enumerate()
                    {
                        ui.selectable_value(&mut self.engine_filter, i, *text);
                    }
                });
        });
        ui.small("NVIDIA CUDA 版本可能还需要对应 cudart 依赖包；请按官方发布说明选择。CPU 包无需 NVIDIA 显卡。");
        ui.collapsing("选择其他引擎版本", |ui| {
            ui.small("若特定模型需要旧版或新版引擎，可选择官方构建号。各版本独立解压保存，原引擎不会被覆盖。");
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(!self.release_busy, egui::Button::new("查询最近 20 个版本")).clicked() {
                    self.release_busy = true; let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let result = (|| {
                            checked_response(api_client()?.get("https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=20")
                                .send().map_err(|e| e.to_string())?)?.json::<Vec<LlamaRelease>>().map_err(|e| e.to_string())
                        })(); let _ = tx.send(Event::Releases(result));
                    });
                }
                ui.add(egui::TextEdit::singleline(&mut self.release_tag_input).hint_text("官方版本标签，例如 b12774").desired_width(200.0));
                if ui.add_enabled(!self.release_busy, egui::Button::new("查询该版本")).clicked() {
                    let tag = self.release_tag_input.trim().to_owned();
                    if tag.is_empty() || tag.len() > 64 || !tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
                        self.notice = "版本标签只能包含字母、数字、点、短横线、下划线".into();
                    } else {
                        self.release_busy = true; let tx = self.tx.clone();
                        std::thread::spawn(move || {
                            let result = (|| {
                                checked_response(api_client()?.get(format!("https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/{}", tag))
                                    .send().map_err(|e| e.to_string())?)?.json::<LlamaRelease>().map_err(|e| e.to_string())
                            })(); let _ = tx.send(Event::Release(result));
                        });
                    }
                }
            });
            let mut selected_release = None;
            egui::ComboBox::from_id_salt("llama-release-selection").selected_text(self.release.as_ref().map(|r| r.tag_name.as_str()).unwrap_or("选择已查询版本"))
                .show_ui(ui, |ui| {
                    for release in &self.release_choices {
                        if ui.selectable_label(self.release.as_ref().is_some_and(|r| r.tag_name == release.tag_name), format!("{}{}", release.tag_name, if release.prerelease { "（预发布）" } else { "" })).clicked() {
                            selected_release = Some(release.clone());
                        }
                    }
                });
            if let Some(release) = selected_release { self.release = Some(release); }
        });
        let mut selected = None;
        if let Some(release) = &self.release {
            ui.hyperlink_to(format!("官方发布 {}", release.tag_name), &release.html_url);
            if let Some(reference) = &release.stable_reference {
                ui.small(format!(
                    "最新正式版 {} 指定的构建：{}",
                    reference, release.tag_name
                ));
            } else if release.prerelease {
                ui.small("这是官方预发布构建。");
            }
            for asset in &release.assets {
                let name = asset.name.to_lowercase();
                if !name.ends_with(".zip") || !(name.contains("win") || name.contains("cudart")) {
                    continue;
                }
                if self.engine_filter == 1 && !(name.contains("cpu") || name.contains("avx")) {
                    continue;
                }
                if self.engine_filter == 2 && !(name.contains("cuda") || name.contains("cudart")) {
                    continue;
                }
                if self.engine_filter == 3 && !name.contains("vulkan") {
                    continue;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(&asset.name);
                    ui.small(human_bytes(asset.size));
                    if ui.button("下载并解压").clicked() {
                        selected = Some((release.tag_name.clone(), asset.clone()));
                    }
                });
            }
        }
        if let Some((release, asset)) = selected {
            let path = release_archive_path(&self.data_dir, &release, &asset.name);
            let kind = if asset.name.to_lowercase().contains("cudart") {
                let Some(engine) = rfd::FileDialog::new()
                    .set_title("选择要安装 CUDA 依赖的 llama-server.exe")
                    .add_filter("引擎", &["exe"])
                    .pick_file()
                else {
                    return;
                };
                if !engine
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("llama-server.exe"))
                {
                    self.notice = "请选择已有的 llama-server.exe，依赖库会安装到它旁边".into();
                    return;
                }
                DownloadKind::EngineDependency { engine }
            } else {
                DownloadKind::Engine { release }
            };
            self.enqueue(
                asset.browser_download_url,
                path,
                kind,
                String::new(),
                asset.digest,
            );
        }
    }

    fn enqueue(
        &mut self,
        url: String,
        path: PathBuf,
        kind: DownloadKind,
        token: String,
        expected_sha256: Option<String>,
    ) {
        let expected_sha256 = match expected_sha256
            .map(|value| normalize_sha256(&value))
            .transpose()
        {
            Ok(value) => value,
            Err(e) => {
                self.notice = e;
                return;
            }
        };
        if let Err(e) = checked_url(&url) {
            self.notice = e;
            return;
        }
        if path.exists() {
            self.notice = format!(
                "目标文件已存在，未覆盖：{}。请使用现有文件或另选文件名。",
                path.display()
            );
            return;
        }
        if active_download_conflict(&self.state.downloads, &self.controls, &path, None) {
            self.notice = "相同路径已有下载正在进行".into();
            return;
        }
        if let Some(index) = self.state.downloads.iter().position(|j| {
            destination_key(&j.path) == destination_key(&path) && j.url == url && !j.file_complete
        }) {
            if expected_sha256.is_some() {
                self.state.downloads[index].expected_sha256 = expected_sha256;
            }
            self.launch_job(index, token);
            return;
        }
        let mut id = now_id();
        while self.state.downloads.iter().any(|j| j.id == id) {
            id += 1;
        }
        if matches!(kind, DownloadKind::Model) && !self.state.imports.contains(&path) {
            self.state.imports.push(path.clone());
        }
        self.state.downloads.push(DownloadRecord {
            id,
            url,
            path,
            kind,
            state: DownloadState::Queued,
            bytes: 0,
            total: None,
            error: None,
            installed_engine: None,
            file_complete: false,
            expected_sha256,
            rate: 0.0,
        });
        self.launch_job(self.state.downloads.len() - 1, token);
    }

    fn launch_job(&mut self, index: usize, token: String) {
        if active_download_conflict(
            &self.state.downloads,
            &self.controls,
            &self.state.downloads[index].path,
            Some(self.state.downloads[index].id),
        ) {
            self.notice = "同一个实际保存路径已有任务正在运行；请先暂停该任务".into();
            return;
        }
        if self.controls.len() >= 3 {
            self.notice = "同时最多下载 3 个文件，请等待当前任务或暂停后再试".into();
            return;
        }
        let job = &mut self.state.downloads[index];
        if self.controls.contains_key(&job.id) {
            return;
        }
        job.state = DownloadState::Running;
        job.error = None;
        job.rate = 0.0;
        let job = job.clone();
        let tx = self.tx.clone();
        let data_dir = self.data_dir.clone();
        let control = Arc::new(AtomicU8::new(0));
        self.controls.insert(job.id, control.clone());
        self.persist();
        std::thread::spawn(move || download_worker(job, token, data_dir, control, tx));
    }

    fn ui_download_jobs(&mut self, ui: &mut egui::Ui) {
        ui.strong("下载任务");
        if self.state.downloads.is_empty() {
            ui.label("还没有下载任务。");
        }
        let mut resume = None;
        let mut forget = None;
        let mut delete_partial = None;
        let mut selected_model = None;
        let mut selected_engine = None;
        for (index, job) in self.state.downloads.iter().enumerate().rev() {
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(job.path.file_name().unwrap_or_default().to_string_lossy());
                    ui.label(job.state.text());
                    if let Some(control) = self.controls.get(&job.id) {
                        if job.state == DownloadState::Running && ui.small_button("暂停").clicked()
                        {
                            control.store(1, Ordering::Relaxed);
                        }
                        if ui.small_button("取消").clicked() {
                            control.store(2, Ordering::Relaxed);
                        }
                    } else {
                        if job.state != DownloadState::Done
                            && ui
                                .small_button(if job.file_complete {
                                    "重试安装"
                                } else {
                                    "继续 / 重试"
                                })
                                .clicked()
                        {
                            resume = Some(index);
                        }
                        if job.state != DownloadState::Done
                            && !job.file_complete
                            && ui.small_button("删除断点文件").clicked()
                        {
                            delete_partial = Some(index);
                        }
                        if ui.small_button("移除记录").clicked() {
                            forget = Some(index);
                        }
                    }
                    if job.state == DownloadState::Done {
                        if matches!(job.kind, DownloadKind::Model)
                            && !sidecar(&job.path)
                            && job.path.is_file()
                            && ui.small_button("使用模型").clicked()
                        {
                            selected_model = Some(job.path.to_string_lossy().into_owned());
                        }
                        if let Some(engine) = &job.installed_engine {
                            if ui.small_button("使用引擎").clicked() {
                                selected_engine = Some(engine.to_string_lossy().into_owned());
                            }
                        }
                    }
                });
                ui.small(job.path.to_string_lossy());
                if job.expected_sha256.is_some() {
                    ui.small(if job.file_complete {
                        "SHA256 校验已通过"
                    } else {
                        "完成后核验仓库提供的 SHA256"
                    });
                }
                if let Some(total) = job.total {
                    let progress = if total > 0 {
                        (job.bytes as f32 / total as f32).min(1.0)
                    } else {
                        0.0
                    };
                    ui.add(egui::ProgressBar::new(progress).text(format!(
                        "{} / {} · {}/s",
                        human_bytes(job.bytes),
                        human_bytes(total),
                        human_bytes(job.rate.max(0.0) as u64)
                    )));
                } else {
                    ui.small(format!(
                        "已下载 {} · {}/s",
                        human_bytes(job.bytes),
                        human_bytes(job.rate.max(0.0) as u64)
                    ));
                }
                if let Some(error) = &job.error {
                    ui.colored_label(egui::Color32::from_rgb(190, 70, 60), error);
                }
            });
        }
        if let Some(index) = resume {
            // A token is only attached to downloads on the configured HF origin.
            let same_origin = checked_url(&self.state.downloads[index].url)
                .ok()
                .zip(checked_url(&self.state.hf_base).ok())
                .is_some_and(|(a, b)| a.origin() == b.origin());
            self.launch_job(
                index,
                if same_origin {
                    self.hf_token.clone()
                } else {
                    String::new()
                },
            );
        }
        if let Some(index) = delete_partial {
            match remove_partial(&self.state.downloads[index]) {
                Ok(()) => {
                    self.state.downloads[index].bytes = 0;
                    self.state.downloads[index].total = None;
                    self.state.downloads[index].error = None;
                    self.persist();
                }
                Err(e) => self.notice = e,
            }
        }
        if let Some(index) = forget {
            self.state.downloads.remove(index);
            self.persist();
        }
        if selected_model.is_some() {
            self.selected_model = selected_model;
        }
        if selected_engine.is_some() {
            self.selected_engine = selected_engine;
        }
        ui.small("暂停和取消保留 .part 断点；继续时校验地址与 ETag / Last-Modified。完成文件不会被覆盖。关闭应用会中止传输并保留断点。");
    }

    fn ui_hardware(&mut self, ui: &mut egui::Ui) {
        ui.heading("硬件与模型适配");
        if ui
            .add_enabled(!self.hardware_busy, egui::Button::new("刷新硬件与可用内存"))
            .clicked()
        {
            self.refresh_hardware();
        }
        if self.hardware_busy {
            ui.spinner();
        }
        if let Some(info) = &self.hardware {
            ui.group(|ui| {
                ui.strong(&info.cpu);
                ui.label(format!("{} 个逻辑处理器", info.cores));
                ui.label(format!(
                    "内存总量 {} · 当前可用 {}",
                    human_bytes(info.ram_total),
                    human_bytes(info.ram_available)
                ));
                if info.gpus.is_empty() {
                    ui.label("未取得显卡信息；这不代表电脑一定没有 GPU。");
                }
                for gpu in &info.gpus {
                    ui.separator();
                    ui.strong(&gpu.name);
                    ui.label(format!(
                        "显存总量 {} · 当前可用 {}",
                        gpu.total_bytes
                            .map(human_bytes)
                            .unwrap_or_else(|| "未知".into()),
                        gpu.free_bytes
                            .map(human_bytes)
                            .unwrap_or_else(|| "未知".into())
                    ));
                    if !gpu.driver.is_empty() {
                        ui.small(format!("驱动 {} · 来源 {}", gpu.driver, gpu.source));
                    }
                }
                for note in &info.notes {
                    ui.small(note);
                }
            });
            ui.add_space(8.0);
            ui.strong("模型适配估算");
            ui.small("使用模型文件大小 × 1.2 与可用显存/内存比较；不代表可加载保证或速度测试。上下文长度、KV 缓存、视觉模块和引擎工作区会改变实际需求。");
            if !self.models.is_empty() {
                self.recommended_model = self.recommended_model.min(self.models.len() - 1);
                egui::ComboBox::from_id_salt("compat-model")
                    .selected_text(
                        self.models[self.recommended_model]
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                    )
                    .show_ui(ui, |ui| {
                        for (i, model) in self.models.iter().enumerate() {
                            ui.selectable_value(
                                &mut self.recommended_model,
                                i,
                                model.path.file_name().unwrap_or_default().to_string_lossy(),
                            );
                        }
                    });
                ui.label(self.recommend_model(self.models[self.recommended_model].bytes));
            } else {
                ui.label("先导入 GGUF 文件，便可按文件大小进行估算。");
            }
        }
    }

    fn ui_conversion(&mut self, ui: &mut egui::Ui) {
        ui.label("使用你本机的 llama.cpp 官方 convert_hf_to_gguf.py。模型目录需包含 config.json、tokenizer 与完整权重，Python 环境需已安装该版本转换脚本的依赖。");
        ui.small("本功能不会下载或执行网上的脚本；只有点击开始转换才运行你选择的本地脚本。");
        ui.horizontal(|ui| {
            ui.label("Python：");
            ui.text_edit_singleline(&mut self.state.python);
            if ui.button("选择 Python").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_file() {
                    self.state.python = path.to_string_lossy().into_owned();
                    self.persist();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("转换脚本：");
            ui.text_edit_singleline(&mut self.state.converter_script);
            if ui.button("选择 .py").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Python", &["py"])
                    .pick_file()
                {
                    self.state.converter_script = path.to_string_lossy().into_owned();
                    self.persist();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("模型目录：");
            ui.text_edit_singleline(&mut self.state.conversion_input);
            if ui.button("选择模型目录").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    self.state.conversion_input = path.to_string_lossy().into_owned();
                    self.persist();
                }
            }
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("conversion-type")
                .selected_text(["f16", "bf16", "f32", "q8_0", "auto"][self.conversion_type])
                .show_ui(ui, |ui| {
                    for (i, text) in ["f16", "bf16", "f32", "q8_0", "auto"].iter().enumerate() {
                        ui.selectable_value(&mut self.conversion_type, i, *text);
                    }
                });
            if ui
                .add_enabled(
                    !self.conversion_running,
                    egui::Button::new("选择输出并开始转换"),
                )
                .clicked()
            {
                if let Some(output) = rfd::FileDialog::new()
                    .add_filter("GGUF", &["gguf"])
                    .set_directory(&self.state.download_dir)
                    .set_file_name("converted.gguf")
                    .save_file()
                {
                    self.start_conversion(output);
                }
            }
            if self.conversion_running {
                ui.spinner();
                if ui.button("取消转换").clicked() {
                    if let Some(c) = &self.conversion_control {
                        c.store(2, Ordering::Relaxed);
                    }
                }
            }
            if let Some(output) = &self.conversion_output {
                if ui.button("使用转换结果").clicked() {
                    self.selected_model = Some(output.to_string_lossy().into_owned());
                }
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("converter-log")
            .max_height(240.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.conversion_log {
                    ui.monospace(line);
                }
            });
    }

    fn start_conversion(&mut self, output: PathBuf) {
        if self.conversion_running {
            return;
        }
        let script = PathBuf::from(self.state.converter_script.trim());
        let input = PathBuf::from(self.state.conversion_input.trim());
        if !script.is_file() || !input.is_dir() || !input.join("config.json").is_file() {
            self.notice = "请选择本地转换脚本和包含 config.json 的完整模型目录".into();
            return;
        }
        if output.exists() {
            self.notice = "输出文件已存在，请选择新文件名；不会覆盖已有模型".into();
            return;
        }
        self.persist();
        self.conversion_log.clear();
        self.conversion_output = None;
        self.conversion_running = true;
        let python = self.state.python.trim().to_owned();
        let outtype = ["f16", "bf16", "f32", "q8_0", "auto"][self.conversion_type].to_owned();
        let tx = self.tx.clone();
        let control = Arc::new(AtomicU8::new(0));
        self.conversion_control = Some(control.clone());
        std::thread::spawn(move || {
            let result = convert_model(&python, &script, &input, &output, &outtype, &control, &tx);
            let _ = tx.send(Event::ConversionDone(result));
        });
    }
}

fn release_archive_path(data_dir: &Path, release: &str, asset: &str) -> PathBuf {
    data_dir
        .join("downloads")
        .join(safe_name(release))
        .join(safe_name(asset))
}

fn resolved_destination(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    loop {
        if let Ok(mut resolved) = fs::canonicalize(ancestor) {
            for component in suffix.into_iter().rev() {
                resolved.push(component);
            }
            return resolved;
        }
        let (Some(name), Some(parent)) = (ancestor.file_name(), ancestor.parent()) else {
            return absolute;
        };
        suffix.push(name.to_os_string());
        ancestor = parent;
    }
}

fn destination_key(path: &Path) -> String {
    let resolved = resolved_destination(path).to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        resolved.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

fn active_download_conflict(
    records: &[DownloadRecord],
    controls: &HashMap<u64, Arc<AtomicU8>>,
    target: &Path,
    ignore_id: Option<u64>,
) -> bool {
    let key = destination_key(target);
    records.iter().any(|record| {
        Some(record.id) != ignore_id
            && controls.contains_key(&record.id)
            && destination_key(&record.path) == key
    })
}

impl Drop for ModelHub {
    fn drop(&mut self) {
        for control in self.controls.values() {
            control.store(1, Ordering::Relaxed);
        }
        if let Some(control) = &self.conversion_control {
            control.store(2, Ordering::Relaxed);
        }
        self.persist();
    }
}

fn api_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|e| e.to_string())
}

fn query_llama_release() -> Result<LlamaRelease, String> {
    let client = api_client()?;
    let mut release = checked_response(
        client
            .get("https://api.github.com/repos/ggml-org/llama.cpp/releases/latest")
            .send()
            .map_err(|e| e.to_string())?,
    )?
    .json::<LlamaRelease>()
    .map_err(|e| e.to_string())?;
    if release.assets.iter().any(|a| {
        a.name.contains("win") && a.name.ends_with(".zip") && !a.name.starts_with("cudart")
    }) {
        return Ok(release);
    }
    // Since the official 1.x releases, the stable release can be a small
    // nightly-tag.txt pointer to the selected binary build instead of assets.
    if let Some(pointer) = release.assets.iter().find(|a| a.name == "nightly-tag.txt") {
        let mut tag = String::new();
        checked_response(
            client
                .get(&pointer.browser_download_url)
                .send()
                .map_err(|e| e.to_string())?,
        )?
        .take(256)
        .read_to_string(&mut tag)
        .map_err(|e| e.to_string())?;
        let tag = tag.trim();
        if tag.is_empty()
            || tag.len() > 64
            || !tag
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err("官方版本指针格式无法识别，请打开官方发布页检查".into());
        }
        let reference = release.tag_name.clone();
        release = checked_response(
            client
                .get(format!(
                    "https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/{}",
                    tag
                ))
                .send()
                .map_err(|e| e.to_string())?,
        )?
        .json::<LlamaRelease>()
        .map_err(|e| e.to_string())?;
        release.stable_reference = Some(reference);
        return Ok(release);
    }
    let releases = checked_response(
        client
            .get("https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=20")
            .send()
            .map_err(|e| e.to_string())?,
    )?
    .json::<Vec<LlamaRelease>>()
    .map_err(|e| e.to_string())?;
    releases
        .into_iter()
        .find(|r| {
            r.assets.iter().any(|a| {
                a.name.contains("win") && a.name.ends_with(".zip") && !a.name.starts_with("cudart")
            })
        })
        .ok_or_else(|| "近期官方发布中未找到 Windows ZIP；请打开官方发布页查看支持的平台".into())
}

fn checked_url(input: &str) -> Result<reqwest::Url, String> {
    let url =
        reqwest::Url::parse(input).map_err(|_| "请输入有效的 HTTP / HTTPS 地址".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("仅支持无内嵌用户名/密码的 HTTP / HTTPS 地址".to_owned());
    }
    Ok(url)
}

fn hf_url(base: &str, chunks: &[&str]) -> Result<reqwest::Url, String> {
    let mut url = checked_url(base.trim())?;
    url.set_query(None);
    url.set_fragment(None);
    {
        let mut segments = url.path_segments_mut().map_err(|_| "镜像基址不支持路径")?;
        segments.pop_if_empty();
        for chunk in chunks {
            for part in chunk.split('/') {
                if !part.is_empty() {
                    segments.push(part);
                }
            }
        }
    }
    Ok(url)
}

fn authorized_get(
    client: &Client,
    url: reqwest::Url,
    token: &str,
) -> reqwest::blocking::RequestBuilder {
    let request = client.get(url);
    if token.trim().is_empty() {
        request
    } else {
        request.bearer_auth(token.trim())
    }
}

fn checked_response(
    response: reqwest::blocking::Response,
) -> Result<reqwest::blocking::Response, String> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let detail = match status.as_u16() {
            401 | 403 => "需要访问权限、令牌，或已达到 API 限流",
            404 => "地址或仓库不存在",
            429 => "请求过于频繁，请稍后重试",
            _ => "服务器未接受请求",
        };
        Err(format!("HTTP {}：{}", status.as_u16(), detail))
    }
}

#[derive(Serialize, Deserialize)]
struct PartialMeta {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

fn partial_paths(path: &Path) -> (PathBuf, PathBuf) {
    let mut part = path.as_os_str().to_os_string();
    part.push(".part");
    let mut meta = path.as_os_str().to_os_string();
    meta.push(".part.meta.json");
    (PathBuf::from(part), PathBuf::from(meta))
}

fn remove_partial(job: &DownloadRecord) -> Result<(), String> {
    let (part, meta) = partial_paths(&job.path);
    if part.exists() || meta.exists() {
        let saved: PartialMeta = read_saved_state(&meta).ok_or("无法确认断点归属，未删除")?;
        if saved.url != job.url {
            return Err("断点不属于此下载任务，未删除".into());
        }
        for path in [&part, &meta, &backup_path(&meta)] {
            if path.exists() {
                fs::remove_file(path).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn download_worker(
    job: DownloadRecord,
    token: String,
    data_dir: PathBuf,
    control: Arc<AtomicU8>,
    tx: mpsc::Sender<Event>,
) {
    let send = |event| {
        let _ = tx.send(Event::Download(job.id, event));
    };
    let result = (|| {
        if !job.file_complete {
            match transfer_file(&job, &token, &control, &tx)? {
                TransferOutcome::Paused => {
                    send(DownloadEvent::Paused);
                    return Ok(());
                }
                TransferOutcome::Cancelled => {
                    send(DownloadEvent::Cancelled);
                    return Ok(());
                }
                TransferOutcome::Complete => send(DownloadEvent::FileComplete),
            }
        } else if let Some(expected) = &job.expected_sha256 {
            send(DownloadEvent::Verifying);
            if !verify_sha256(&job.path, expected, &control)? {
                send(if control.load(Ordering::Relaxed) == 1 {
                    DownloadEvent::Paused
                } else {
                    DownloadEvent::Cancelled
                });
                return Ok(());
            }
        }
        let engine = match &job.kind {
            DownloadKind::Engine { release } => {
                send(DownloadEvent::Installing);
                Some(install_engine(
                    &job.path,
                    &data_dir.join("engines"),
                    release,
                    job.id,
                    &control,
                )?)
            }
            DownloadKind::EngineDependency { engine } => {
                send(DownloadEvent::Installing);
                install_dependencies(
                    &job.path,
                    engine,
                    &data_dir.join("engines"),
                    job.id,
                    &control,
                )?;
                Some(engine.clone())
            }
            _ => None,
        };
        send(DownloadEvent::Finished { engine });
        Ok::<(), String>(())
    })();
    if let Err(e) = result {
        send(DownloadEvent::Failed(e));
    }
}

enum TransferOutcome {
    Complete,
    Paused,
    Cancelled,
}

fn transfer_file(
    job: &DownloadRecord,
    token: &str,
    control: &AtomicU8,
    tx: &mpsc::Sender<Event>,
) -> Result<TransferOutcome, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(transfer_file_async(job, token, control, tx))
}

async fn transfer_file_async(
    job: &DownloadRecord,
    token: &str,
    control: &AtomicU8,
    tx: &mpsc::Sender<Event>,
) -> Result<TransferOutcome, String> {
    match control.load(Ordering::Relaxed) {
        1 => return Ok(TransferOutcome::Paused),
        2 => return Ok(TransferOutcome::Cancelled),
        _ => {}
    }
    if job.path.exists() {
        return Err("目标文件已存在，拒绝覆盖".into());
    }
    let parent = job.path.parent().ok_or("下载路径没有父目录")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let (part, meta_path) = partial_paths(&job.path);
    for path in [&part, &meta_path] {
        if fs::symlink_metadata(path).is_ok_and(|m| is_link_or_reparse(&m)) {
            return Err("断点路径是符号链接，拒绝写入".into());
        }
    }
    let mut offset = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let previous: Option<PartialMeta> = read_saved_state(&meta_path);
    if offset > 0 && previous.as_ref().is_none_or(|m| m.url != job.url) {
        return Err(
            "已有断点的来源与此任务不符或元数据缺失。请另选文件名，不会覆盖该断点。".into(),
        );
    }
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let request_for_url = || -> Result<reqwest::RequestBuilder, String> {
        let request = client.get(checked_url(&job.url)?);
        Ok(if token.trim().is_empty() {
            request
        } else {
            request.bearer_auth(token.trim())
        })
    };
    let mut request = request_for_url()?;
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={}-", offset));
        if let Some(validator) = previous.as_ref().and_then(|m| {
            m.etag
                .as_ref()
                .filter(|e| !e.starts_with("W/"))
                .or(m.last_modified.as_ref())
        }) {
            request = request.header(IF_RANGE, validator);
        } else {
            // Without a validator, an identical URL could refer to changed contents.
            offset = 0;
            request = request_for_url()?;
        }
    }
    let pending = request.send();
    tokio::pin!(pending);
    let mut response = loop {
        tokio::select! {
            result = &mut pending => break result.map_err(|e| format!("连接下载服务器失败：{}", e.without_url()))?,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                match control.load(Ordering::Relaxed) {
                    1 => return Ok(TransferOutcome::Paused),
                    2 => return Ok(TransferOutcome::Cancelled),
                    _ => {}
                }
            }
        }
    };
    let status = response.status().as_u16();
    if status == 416 {
        // A pause during checksum verification leaves a fully transferred part.
        // A trusted full-file digest lets us finish safely without redownloading.
        if offset > 0 {
            if let Some(expected) = &job.expected_sha256 {
                let _ = tx.send(Event::Download(job.id, DownloadEvent::Verifying));
                if !verify_sha256(&part, expected, control)? {
                    return Ok(if control.load(Ordering::Relaxed) == 1 {
                        TransferOutcome::Paused
                    } else {
                        TransferOutcome::Cancelled
                    });
                }
                if matches!(job.kind, DownloadKind::Model) && !is_strata(&job.path) {
                    read_gguf_header(&part)?;
                }
                publish_file(&part, &job.path)?;
                let _ = fs::remove_file(backup_path(&meta_path));
                let _ = fs::remove_file(&meta_path);
                let _ = tx.send(Event::Download(
                    job.id,
                    DownloadEvent::Progress {
                        bytes: offset,
                        total: Some(offset),
                        rate: 0.0,
                    },
                ));
                return Ok(TransferOutcome::Complete);
            }
        }
        return Err("服务器拒绝当前断点（文件可能变化）。请删除此任务的断点后重新下载。".into());
    }
    if status != 200 && status != 206 {
        return Err(format!(
            "下载失败 HTTP {}；受限模型可能需要访问令牌",
            status
        ));
    }
    let total = if status == 206 {
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .ok_or("206 响应缺少 Content-Range，无法安全续传")?;
        let (start, _end, total) = parse_content_range(range)?;
        if start != offset {
            return Err(format!(
                "服务器返回的断点 {} 与请求的 {} 不一致",
                start, offset
            ));
        }
        total
    } else {
        offset = 0; // A full response means the server ignored Range or If-Range changed.
        response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
    };
    let metadata = PartialMeta {
        url: job.url.clone(),
        etag: response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
        last_modified: response
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
    };
    if status == 206 && offset > 0 {
        if let (Some(old), Some(new)) = (
            previous.as_ref().and_then(|p| p.etag.as_ref()),
            metadata.etag.as_ref(),
        ) {
            if old != new {
                return Err(
                    "服务器文件的 ETag 已变化，未拼接不同版本；请删除断点后重新下载".into(),
                );
            }
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(offset > 0)
        .truncate(offset == 0)
        .open(&part)
        .map_err(|e| e.to_string())?;
    // Truncate/open precedes the metadata write so a crash cannot pair an old
    // partial body with the new validator.
    atomic_save(
        &meta_path,
        &serde_json::to_vec(&metadata).map_err(|e| e.to_string())?,
    )?;
    let mut bytes = offset;
    let mut last = Instant::now();
    let mut last_bytes = bytes;
    loop {
        match control.load(Ordering::Relaxed) {
            1 => {
                file.flush().map_err(|e| e.to_string())?;
                return Ok(TransferOutcome::Paused);
            }
            2 => {
                file.flush().map_err(|e| e.to_string())?;
                return Ok(TransferOutcome::Cancelled);
            }
            _ => {}
        }
        let pending_chunk = response.chunk();
        tokio::pin!(pending_chunk);
        let chunk = loop {
            tokio::select! {
                result = &mut pending_chunk => break result.map_err(|e| format!("网络读取中断，已保留断点：{}", e.without_url()))?,
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    match control.load(Ordering::Relaxed) {
                        1 => { file.flush().map_err(|e| e.to_string())?; return Ok(TransferOutcome::Paused); }
                        2 => { file.flush().map_err(|e| e.to_string())?; return Ok(TransferOutcome::Cancelled); }
                        _ => {}
                    }
                }
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        file.write_all(&chunk)
            .map_err(|e| format!("写入失败（请检查磁盘空间），已保留断点：{}", e))?;
        bytes += chunk.len() as u64;
        if total.is_some_and(|t| bytes > t) {
            return Err("下载内容超过服务器声明长度，已停止".into());
        }
        if last.elapsed() >= Duration::from_millis(250) {
            let rate = (bytes - last_bytes) as f64 / last.elapsed().as_secs_f64();
            let _ = tx.send(Event::Download(
                job.id,
                DownloadEvent::Progress { bytes, total, rate },
            ));
            last = Instant::now();
            last_bytes = bytes;
        }
    }
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    if total.is_some_and(|t| bytes != t) {
        return Err(format!(
            "文件未下载完整：已接收 {} 字节，服务器声明 {:?} 字节",
            bytes, total
        ));
    }
    if matches!(job.kind, DownloadKind::Model) && !is_strata(&job.path) {
        read_gguf_header(&part)?;
    }
    if let Some(expected) = &job.expected_sha256 {
        let _ = tx.send(Event::Download(job.id, DownloadEvent::Verifying));
        if !verify_sha256(&part, expected, control)? {
            return Ok(if control.load(Ordering::Relaxed) == 1 {
                TransferOutcome::Paused
            } else {
                TransferOutcome::Cancelled
            });
        }
    }
    publish_file(&part, &job.path)?;
    let _ = fs::remove_file(backup_path(&meta_path));
    let _ = fs::remove_file(meta_path);
    let _ = tx.send(Event::Download(
        job.id,
        DownloadEvent::Progress {
            bytes,
            total: Some(bytes),
            rate: 0.0,
        },
    ));
    Ok(TransferOutcome::Complete)
}

fn parse_content_range(value: &str) -> Result<(u64, u64, Option<u64>), String> {
    let (range, total) = value
        .strip_prefix("bytes ")
        .ok_or("Content-Range 单位无效")?
        .split_once('/')
        .ok_or("Content-Range 格式无效")?;
    let (start, end) = range.split_once('-').ok_or("Content-Range 范围无效")?;
    let start: u64 = start.parse().map_err(|_| "Content-Range 起点无效")?;
    let end: u64 = end.parse().map_err(|_| "Content-Range 终点无效")?;
    let total = if total == "*" {
        None
    } else {
        Some(
            total
                .parse::<u64>()
                .map_err(|_| "Content-Range 总长度无效")?,
        )
    };
    if end < start || total.is_some_and(|n| end >= n) {
        return Err("Content-Range 数值矛盾".into());
    }
    Ok((start, end, total))
}

fn normalize_sha256(value: &str) -> Result<String, String> {
    let value = value.strip_prefix("sha256:").unwrap_or(value).trim();
    if value.len() != 64 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("仓库提供的 SHA256 摘要格式无效，未开始下载".into());
    }
    Ok(value.to_ascii_lowercase())
}

fn verify_sha256(path: &Path, expected: &str, control: &AtomicU8) -> Result<bool, String> {
    let expected = normalize_sha256(expected)?;
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    let mut bytes = vec![0_u8; 1024 * 1024];
    loop {
        if control.load(Ordering::Relaxed) != 0 {
            return Ok(false);
        }
        let count = file.read(&mut bytes).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        digest.update(&bytes[..count]);
    }
    let actual = format!("{:x}", digest.finalize());
    if actual != expected {
        return Err(format!(
            "SHA256 校验失败：期望 {}，实际 {}。未发布文件，请删除断点后重试。",
            expected, actual
        ));
    }
    Ok(true)
}

fn publish_file(source: &Path, target: &Path) -> Result<(), String> {
    // A hard link creates the final name atomically and never replaces a file.
    // FAT/external filesystems can fall back to a create_new copy.
    match fs::hard_link(source, target) {
        Ok(()) => {
            fs::remove_file(source).map_err(|e| e.to_string())?;
            Ok(())
        }
        Err(_) => {
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)
                .map_err(|e| format!("无法保存完成文件（不会覆盖已有文件）：{}", e))?;
            let result = File::open(source)
                .and_then(|mut input| std::io::copy(&mut input, &mut out))
                .and_then(|_| out.sync_all());
            drop(out);
            if let Err(e) = result {
                let _ = fs::remove_file(target);
                return Err(e.to_string());
            }
            fs::remove_file(source).map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

fn safe_relative_path(name: &str) -> Result<PathBuf, String> {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized
            .split('/')
            .any(|p| p == ".." || p.contains(':') || p.ends_with(' ') || p.ends_with('.'))
    {
        return Err(format!("压缩包/文件路径不安全：{}", name));
    }
    let path = PathBuf::from(normalized);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        || path.as_os_str().is_empty()
    {
        return Err(format!("不支持的相对路径：{}", name));
    }
    Ok(path)
}

fn install_dependencies(
    archive: &Path,
    engine: &Path,
    engines_dir: &Path,
    id: u64,
    control: &AtomicU8,
) -> Result<(), String> {
    if !engine.is_file() {
        return Err("所选 llama-server.exe 不存在".into());
    }
    let destination = engine.parent().ok_or("引擎目录无效")?;
    fs::create_dir_all(engines_dir).map_err(|e| e.to_string())?;
    let staging = engines_dir.join(format!(".dependencies-{}-{}", id, now_id()));
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let result = (|| {
        extract_zip(
            File::open(archive).map_err(|e| e.to_string())?,
            &staging,
            control,
        )?;
        let mut stack = vec![staging.clone()];
        let mut files = Vec::new();
        let mut names = HashSet::new();
        while let Some(directory) = stack.pop() {
            for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                    stack.push(path);
                } else if path
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("dll"))
                {
                    let name = entry.file_name();
                    if !names.insert(name.to_string_lossy().to_lowercase()) {
                        return Err("依赖包包含重复的 DLL 文件名，未安装".into());
                    }
                    let target = destination.join(name);
                    if target.exists() {
                        if !files_equal(&path, &target)? {
                            return Err(format!(
                                "目标已有不同版本的 {}，未覆盖。请选择新的引擎目录。",
                                target.display()
                            ));
                        }
                    } else {
                        files.push((path, target));
                    }
                }
            }
        }
        if names.is_empty() {
            return Err("依赖包内没有 DLL 文件".into());
        }
        let mut created = Vec::new();
        for (source, target) in files {
            let action = if control.load(Ordering::Relaxed) != 0 {
                Err("依赖安装已取消".into())
            } else {
                publish_file(&source, &target)
            };
            if let Err(e) = action {
                for own_file in created {
                    let _ = fs::remove_file(own_file);
                }
                return Err(e);
            }
            created.push(target);
        }
        Ok(())
    })();
    if let (Ok(root), Ok(actual)) = (fs::canonicalize(engines_dir), fs::canonicalize(&staging)) {
        if actual.parent() == Some(root.as_path()) {
            let _ = fs::remove_dir_all(actual);
        }
    }
    result
}

fn files_equal(a: &Path, b: &Path) -> Result<bool, String> {
    let mut a = File::open(a).map_err(|e| e.to_string())?;
    let mut b = File::open(b).map_err(|e| e.to_string())?;
    if a.metadata().map_err(|e| e.to_string())?.len()
        != b.metadata().map_err(|e| e.to_string())?.len()
    {
        return Ok(false);
    }
    let mut one = [0_u8; 64 * 1024];
    let mut two = [0_u8; 64 * 1024];
    loop {
        let count = a.read(&mut one).map_err(|e| e.to_string())?;
        if count == 0 {
            return Ok(true);
        }
        b.read_exact(&mut two[..count]).map_err(|e| e.to_string())?;
        if one[..count] != two[..count] {
            return Ok(false);
        }
    }
}

fn install_engine(
    archive: &Path,
    engines_dir: &Path,
    release: &str,
    id: u64,
    control: &AtomicU8,
) -> Result<PathBuf, String> {
    fs::create_dir_all(engines_dir).map_err(|e| e.to_string())?;
    let destination = engines_dir.join(format!(
        "{}-{}-{}",
        safe_name(release),
        safe_name(&archive.file_stem().unwrap_or_default().to_string_lossy()),
        id
    ));
    if destination.exists() {
        return find_llama_server(&destination).ok_or_else(|| {
            format!(
                "安装目录已存在但未找到 llama-server：{}",
                destination.display()
            )
        });
    }
    let staging = engines_dir.join(format!(".install-{}-{}", id, now_id()));
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let result = (|| {
        let file = File::open(archive).map_err(|e| e.to_string())?;
        extract_zip(file, &staging, control)?;
        let executable = find_llama_server(&staging).ok_or("压缩包内没有 llama-server；此包可能只包含 CUDA 依赖。请下载包含 llama-server 的主程序包，并将依赖放在其旁边。")?;
        let relative = executable
            .strip_prefix(&staging)
            .map_err(|e| e.to_string())?
            .to_owned();
        fs::rename(&staging, &destination).map_err(|e| e.to_string())?;
        Ok(destination.join(relative))
    })();
    if result.is_err() && staging.exists() {
        // Delete only the staging directory this invocation successfully created.
        if let (Ok(root), Ok(actual)) = (fs::canonicalize(engines_dir), fs::canonicalize(&staging))
        {
            if actual.parent() == Some(root.as_path()) {
                let _ = fs::remove_dir_all(actual);
            }
        }
    }
    result
}

fn extract_zip<R: Read + Seek>(
    reader: R,
    directory: &Path,
    control: &AtomicU8,
) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| format!("ZIP 无效：{}", e))?;
    if archive.len() > 20_000 {
        return Err("压缩包文件数量超过安装上限".into());
    }
    let mut expanded = 0_u64;
    for i in 0..archive.len() {
        if control.load(Ordering::Relaxed) != 0 {
            return Err("安装已取消，已保留下载的 ZIP 文件".into());
        }
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.enclosed_name().is_none() {
            return Err(format!("压缩包包含越界路径：{}", entry.name()));
        }
        let relative = safe_relative_path(entry.name())?;
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err("压缩包包含符号链接，拒绝安装".into());
        }
        expanded = expanded.checked_add(entry.size()).ok_or("ZIP 大小溢出")?;
        if expanded > 16 * 1024 * 1024 * 1024 {
            return Err("压缩包解压后超过 16 GiB 安装上限".into());
        }
        let target = directory.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&target)
                .map_err(|e| e.to_string())?;
            let mut buffer = vec![0_u8; 256 * 1024];
            loop {
                if control.load(Ordering::Relaxed) != 0 {
                    return Err("安装已取消，保留 ZIP 文件".into());
                }
                let read = entry
                    .read(&mut buffer)
                    .map_err(|e| format!("解压失败：{}", e))?;
                if read == 0 {
                    break;
                }
                out.write_all(&buffer[..read]).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn find_llama_server(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![(root.to_owned(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_file() && entry.file_name().eq_ignore_ascii_case("llama-server.exe") {
                return Some(path);
            }
            if kind.is_dir() && depth < 8 {
                stack.push((path, depth + 1));
            }
        }
    }
    None
}

fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn capture_command(program: &str, arguments: &[&str], timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = hidden(&mut command).spawn().map_err(|e| e.to_string())?;
    let out = child.stdout.take().ok_or("没有进程输出")?;
    let err = child.stderr.take().ok_or("没有错误输出")?;
    let stdout = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = out.take(2 * 1024 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = err.take(128 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break Some(status),
            None if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(60)),
        }
    };
    let out = String::from_utf8_lossy(&stdout.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).into_owned();
    match status {
        Some(s) if s.success() => Ok(out),
        Some(_) => Err(err),
        None => Err("硬件查询超时".into()),
    }
}

fn detect_hardware() -> HardwareInfo {
    let mut system = sysinfo::System::new_all();
    system.refresh_memory();
    system.refresh_cpu_all();
    let mut info = HardwareInfo {
        cpu: system
            .cpus()
            .first()
            .map(|c| c.brand().to_owned())
            .unwrap_or_else(|| "CPU 信息不可用".into()),
        cores: system.cpus().len(),
        ram_total: system.total_memory(),
        ram_available: system.available_memory(),
        ..Default::default()
    };
    if let Ok(output) = capture_command(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total,memory.free,driver_version",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_secs(8),
    ) {
        for line in output.lines() {
            let columns: Vec<_> = line.split(',').map(str::trim).collect();
            if columns.len() != 4 {
                continue;
            }
            info.gpus.push(GpuInfo {
                name: columns[0].into(),
                total_bytes: columns[1].parse::<u64>().ok().map(|n| n * 1024 * 1024),
                free_bytes: columns[2].parse::<u64>().ok().map(|n| n * 1024 * 1024),
                driver: columns[3].into(),
                source: "nvidia-smi".into(),
            });
        }
    }
    #[cfg(windows)]
    {
        let script = "[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new(); @(Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion) | ConvertTo-Json -Compress";
        match capture_command(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", script],
            Duration::from_secs(15),
        ) {
            Ok(output) => {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(
                    output.trim_start_matches('\u{feff}').trim(),
                ) {
                    let rows = value.as_array().cloned().unwrap_or_else(|| vec![value]);
                    for row in rows {
                        let Some(name) = row.get("Name").and_then(|n| n.as_str()) else {
                            continue;
                        };
                        if info.gpus.iter().any(|g| {
                            g.name == name || (name.contains("NVIDIA") && g.name.contains("NVIDIA"))
                        }) {
                            continue;
                        }
                        info.gpus.push(GpuInfo {
                            name: name.into(),
                            driver: row
                                .get("DriverVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .into(),
                            source: "Windows CIM".into(),
                            ..Default::default()
                        });
                    }
                }
            }
            Err(_) => info
                .notes
                .push("Windows 显卡查询不可用；可以检查驱动后重试。".into()),
        }
        info.notes.push("CIM 的 AdapterRAM 对大显存/共享内存不可靠，因此只有 nvidia-smi 成功时才显示显存容量；未知值不会按 0 处理。".into());
    }
    info
}

fn convert_model(
    python: &str,
    script: &Path,
    input: &Path,
    output: &Path,
    outtype: &str,
    control: &AtomicU8,
    tx: &mpsc::Sender<Event>,
) -> Result<PathBuf, String> {
    let parent = output.parent().ok_or("输出目录无效")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temporary = parent.join(format!(".converting-{}.gguf", now_id()));
    if temporary.exists() || output.exists() {
        return Err("输出或临时文件已存在，未覆盖".into());
    }
    let mut command = Command::new(python);
    command
        .arg("-u")
        .arg(script)
        .arg(input)
        .arg("--outfile")
        .arg(&temporary)
        .arg("--outtype")
        .arg(outtype)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = hidden(&mut command)
        .spawn()
        .map_err(|e| format!("无法启动 Python：{}", e))?;
    let _ = tx.send(Event::ConversionLog(format!(
        "运行本地脚本 {} · 输出格式 {}",
        script.display(),
        outtype
    )));
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(Event::ConversionLog(line));
            }
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(Event::ConversionLog(line));
            }
        }));
    }
    let status = loop {
        if control.load(Ordering::Relaxed) != 0 {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break Some(status),
            None => std::thread::sleep(Duration::from_millis(120)),
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    let Some(status) = status else {
        let _ = fs::remove_file(&temporary);
        return Err("用户取消了转换，临时输出已清理".into());
    };
    if !status.success() {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Python 退出码 {:?}；请检查上方日志和脚本依赖",
            status.code()
        ));
    }
    read_gguf_header(&temporary).map_err(|e| {
        format!(
            "转换结果验证失败：{}（临时文件 {}）",
            e,
            temporary.display()
        )
    })?;
    publish_file(&temporary, output)?;
    Ok(output.to_owned())
}

fn safe_name(value: &str) -> String {
    let name: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_matches('.');
    if name.is_empty() {
        "download".into()
    } else {
        name.to_owned()
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut number = bytes as f64;
    let mut unit = 0;
    while number >= 1024.0 && unit < UNITS.len() - 1 {
        number /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.2} {}", number, UNITS[unit])
    }
}

fn now_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "locmodel-model-tests-{}-{}",
                std::process::id(),
                now_id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn gguf_bytes() -> Vec<u8> {
        let mut bytes = Vec::from(&b"GGUF"[..]);
        bytes.extend(3_u32.to_le_bytes());
        bytes.extend(1_u64.to_le_bytes());
        bytes.extend(0_u64.to_le_bytes());
        bytes.resize(64, 0);
        bytes
    }
    fn job(path: PathBuf, url: String) -> DownloadRecord {
        DownloadRecord {
            id: 1,
            path,
            url,
            kind: DownloadKind::File,
            state: DownloadState::Running,
            bytes: 0,
            total: None,
            error: None,
            installed_engine: None,
            file_complete: false,
            expected_sha256: None,
            rate: 0.0,
        }
    }

    #[test]
    fn gguf_rejects_truncated_headers_and_impossible_counts() {
        let dir = TempDir::new();
        let path = dir.0.join("test.gguf");
        fs::write(&path, b"GGUF").unwrap();
        assert!(read_gguf_header(&path).is_err());
        fs::write(&path, gguf_bytes()).unwrap();
        assert_eq!(read_gguf_header(&path).unwrap().tensors, 1);
        let mut invalid = gguf_bytes();
        invalid[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&path, invalid).unwrap();
        assert!(read_gguf_header(&path).is_err());
        fs::write(&path, b"<!DOCTYPE html><html>not a model</html>").unwrap();
        assert!(read_gguf_header(&path).is_err());
    }

    #[test]
    fn content_range_rejects_mismatched_or_impossible_bounds() {
        assert_eq!(
            parse_content_range("bytes 5-9/10").unwrap(),
            (5, 9, Some(10))
        );
        assert!(parse_content_range("bytes 5-10/10").is_err());
        assert!(parse_content_range("bytes 8-5/10").is_err());
        assert!(parse_content_range("items 1-5/10").is_err());
    }

    #[test]
    fn resumable_download_sends_range_and_validator_then_appends() {
        let dir = TempDir::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let job = job(dir.0.join("out.bin"), url.clone());
        let (part, metadata) = partial_paths(&job.path);
        fs::write(&part, b"hello").unwrap();
        fs::write(
            metadata,
            serde_json::to_vec(&PartialMeta {
                url,
                etag: Some("\"v1\"".into()),
                last_modified: None,
            })
            .unwrap(),
        )
        .unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                request.extend(line.as_bytes());
                if line == "\r\n" {
                    break;
                }
            }
            let request = String::from_utf8(request).unwrap().to_lowercase();
            assert!(request.contains("range: bytes=5-"));
            assert!(request.contains("if-range: \"v1\""));
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 5-10/11\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n world").unwrap();
        });
        let (tx, _) = mpsc::channel();
        assert!(matches!(
            transfer_file(&job, "", &AtomicU8::new(0), &tx).unwrap(),
            TransferOutcome::Complete
        ));
        server.join().unwrap();
        assert_eq!(fs::read(&job.path).unwrap(), b"hello world");
        assert!(!part.exists());
    }

    #[test]
    fn full_response_to_range_restarts_instead_of_appending() {
        let dir = TempDir::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let job = job(dir.0.join("out.bin"), url.clone());
        let (part, metadata) = partial_paths(&job.path);
        fs::write(part, b"old").unwrap();
        fs::write(
            metadata,
            serde_json::to_vec(&PartialMeta {
                url,
                etag: Some("\"old\"".into()),
                last_modified: None,
            })
            .unwrap(),
        )
        .unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"new\"\r\nConnection: close\r\n\r\nnew").unwrap();
        });
        let (tx, _) = mpsc::channel();
        transfer_file(&job, "", &AtomicU8::new(0), &tx).unwrap();
        server.join().unwrap();
        assert_eq!(fs::read(job.path).unwrap(), b"new");
    }

    #[test]
    fn publication_never_overwrites_existing_files() {
        let dir = TempDir::new();
        let source = dir.0.join("part");
        let target = dir.0.join("final");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"existing").unwrap();
        assert!(publish_file(&source, &target).is_err());
        assert_eq!(fs::read(target).unwrap(), b"existing");
    }

    #[test]
    fn active_download_conflicts_resolve_relative_paths() {
        let dir = TempDir::new();
        let target = dir.0.join("future").join("model.gguf");
        let record = job(target.clone(), "https://example.test/model".into());
        let alias = dir.0.join(".").join("future").join("model.gguf");
        let mut active = HashMap::new();
        active.insert(record.id, Arc::new(AtomicU8::new(0)));
        assert!(active_download_conflict(
            &[record.clone()],
            &active,
            &alias,
            None
        ));
        assert!(!active_download_conflict(
            &[record.clone()],
            &active,
            &alias,
            Some(record.id)
        ));
        active.clear();
        assert!(!active_download_conflict(&[record], &active, &target, None));
    }

    #[cfg(windows)]
    #[test]
    fn windows_case_alias_cannot_start_a_second_writer() {
        let dir = TempDir::new();
        let target = dir.0.join("NEW-MODELS").join("MODEL.GGUF");
        let alias = dir.0.join("new-models").join("model.gguf");
        let record = job(target, "https://example.test/first".into());
        let mut active = HashMap::new();
        active.insert(record.id, Arc::new(AtomicU8::new(0)));
        assert!(active_download_conflict(&[record], &active, &alias, None));
    }

    #[test]
    fn identical_cudart_names_are_cached_separately_per_release() {
        let dir = TempDir::new();
        let name = "cudart-llama-bin-win-cuda-12.4-x64.zip";
        let old = release_archive_path(&dir.0, "b12774", name);
        let new = release_archive_path(&dir.0, "b12927", name);
        assert_ne!(destination_key(&old), destination_key(&new));
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, b"old runtime").unwrap();
        assert!(!new.exists());
        assert_eq!(fs::read(old).unwrap(), b"old runtime");
    }

    #[test]
    fn download_pause_interrupts_a_stalled_server() {
        let dir = TempDir::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let job = job(
            dir.0.join("stalled.bin"),
            format!("http://{}/file", listener.local_addr().unwrap()),
        );
        let (accepted, connected) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10000\r\nETag: \"v1\"\r\n\r\nfirst")
                .unwrap();
            let _ = accepted.send(());
            std::thread::sleep(Duration::from_millis(900));
        });
        let control = Arc::new(AtomicU8::new(0));
        let worker_control = control.clone();
        let (tx, _) = mpsc::channel();
        let target = job.path.clone();
        let worker = std::thread::spawn(move || transfer_file(&job, "", &worker_control, &tx));
        connected.recv_timeout(Duration::from_secs(3)).unwrap();
        let started = Instant::now();
        control.store(1, Ordering::Relaxed);
        assert!(matches!(
            worker.join().unwrap().unwrap(),
            TransferOutcome::Paused
        ));
        assert!(started.elapsed() < Duration::from_millis(700));
        assert!(!target.exists());
        server.join().unwrap();
    }

    #[test]
    fn state_recovers_from_interrupted_replacement() {
        let dir = TempDir::new();
        let path = dir.0.join("hub.json");
        atomic_save(&path, br#"{"roots":[]}"#).unwrap();
        atomic_save(&path, br#"{"roots":[],"python":"python3"}"#).unwrap();
        assert_eq!(
            read_saved_state::<HubState>(&path).unwrap().python,
            "python3"
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(
            read_saved_state::<HubState>(&path).unwrap().python,
            "python"
        );
    }

    #[test]
    fn sha256_verifies_contents_and_rejects_corruption() {
        let dir = TempDir::new();
        let path = dir.0.join("checksum.bin");
        fs::write(&path, b"abc").unwrap();
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(&path, hash, &AtomicU8::new(0)).unwrap());
        assert_eq!(normalize_sha256(&format!("sha256:{}", hash)).unwrap(), hash);
        fs::write(&path, b"abcd").unwrap();
        assert!(verify_sha256(&path, hash, &AtomicU8::new(0)).is_err());
        assert!(!verify_sha256(&path, hash, &AtomicU8::new(1)).unwrap());
        assert!(normalize_sha256("invalid").is_err());
    }

    #[test]
    fn scan_accepts_gguf_file_and_deduplicates_imports() {
        let dir = TempDir::new();
        let path = dir.0.join("tiny.gguf_file");
        fs::write(&path, gguf_bytes()).unwrap();
        let result = scan_models(&[dir.0.clone()], &[path]);
        assert_eq!(result.models.len(), 1);
        assert!(result.models[0].header.is_ok());
    }
    #[test]
    fn scan_separates_packs_and_pairs_only_unique_mtp() {
        let dir = TempDir::new();
        let p = dir.0.join("Qwen4-35B-Q4.gguf");
        for name in [
            "Qwen4-35B-Q4.gguf",
            "mtp-Qwen4-35B.gguf",
            "mmproj-f16.gguf",
            "Compact.strata",
            "Qwen4-MTP.strata",
            "Qwen4-Vision.strata",
        ] {
            fs::write(dir.0.join(name), gguf_bytes()).unwrap();
        }
        assert_eq!(scan_models(&[dir.0.clone()], &[]).models.len(), 2);
        assert!(find_mtp(&p).unwrap().ends_with("mtp-Qwen4-35B.gguf"));
        fs::write(dir.0.join("mtp-Qwen4-35B-Q4.gguf"), gguf_bytes()).unwrap();
        assert!(find_mtp(&p).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn scan_skips_windows_junctions() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        fs::write(outside.0.join("outside.gguf"), gguf_bytes()).unwrap();
        let junction = dir.0.join("junction");
        let status = Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside.0)
            .output()
            .unwrap();
        assert!(status.status.success());
        let result = scan_models(&[dir.0.clone()], &[]);
        // Remove only the junction, preserving the separate outside test dir.
        fs::remove_dir(&junction).unwrap();
        assert!(result.models.is_empty());
    }

    #[test]
    fn zip_extraction_rejects_parent_paths_and_windows_prefixes() {
        use zip::write::SimpleFileOptions;
        for name in ["../escaped.exe", "C:/escaped.exe", "..\\escaped.exe"] {
            let dir = TempDir::new();
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"bad").unwrap();
            let zip = writer.finish().unwrap();
            assert!(extract_zip(zip, &dir.0, &AtomicU8::new(0)).is_err());
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        }
    }

    #[test]
    fn zip_extraction_retains_nested_engine_files() {
        use zip::write::SimpleFileOptions;
        let dir = TempDir::new();
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("bin/llama-server.exe", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"test").unwrap();
        let zip = writer.finish().unwrap();
        extract_zip(zip, &dir.0, &AtomicU8::new(0)).unwrap();
        assert_eq!(
            find_llama_server(&dir.0).unwrap(),
            dir.0.join("bin/llama-server.exe")
        );
    }
}
