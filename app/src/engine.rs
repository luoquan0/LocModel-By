//! Real llama.cpp lifecycle and cancellable streaming HTTP clients.
//! No simulated tokens or inferred token counts are used here.
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
mod accelerator;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    #[default]
    Llama,
    Strata,
    Magnitude,
}
impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Llama => "llama.cpp",
            Self::Strata => "Strata",
            Self::Magnitude => "Magnitude",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    pub backend: Backend,
    pub executable: String,
    pub model: String,
    pub mmproj: String,
    pub ctx_size: u32,
    pub gpu_layers: i32,
    pub threads: u32,
    pub split_mode: String,
    pub tensor_split: String,
    pub main_gpu: u32,
    pub cpu_moe: u32,
    pub host: String,
    pub port: u16,
    pub flash_attn: bool,
    pub no_mmap: bool,
    pub cache_type: String,
    pub draft_model: String,
    pub speculation: bool,
    pub mtp: bool,
    pub reserve_mib: u32,
    pub extra_args: Vec<String>,
    pub auto_restart: bool,
    pub startup_timeout_secs: u64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            backend: Backend::Llama,
            executable: String::new(),
            model: String::new(),
            mmproj: String::new(),
            ctx_size: 8192,
            gpu_layers: -1,
            threads: thread::available_parallelism()
                .map(|x| x.get() as u32)
                .unwrap_or(4),
            split_mode: "layer".into(),
            tensor_split: String::new(),
            main_gpu: 0,
            cpu_moe: 0,
            host: "127.0.0.1".into(),
            port: 8080,
            flash_attn: true,
            no_mmap: false,
            cache_type: "f16".into(),
            draft_model: String::new(),
            speculation: false,
            mtp: false,
            reserve_mib: 1024,
            extra_args: Vec::new(),
            auto_restart: true,
            startup_timeout_secs: 1200,
        }
    }
}

impl EngineConfig {
    /// The address used by this application's client, even when LAN access is on.
    pub fn base_url(&self) -> String {
        if self.backend == Backend::Magnitude {
            return "http://127.0.0.1:10100/inference".into();
        }
        let host = match self.host.trim() {
            "0.0.0.0" | "localhost" => "127.0.0.1",
            "::" => "[::1]",
            h if h.contains(':') => {
                return format!("http://[{}]:{}", h.trim_matches(['[', ']']), self.port)
            }
            h => h,
        };
        format!("http://{}:{}", host, self.port)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !Path::new(self.executable.trim()).is_file() {
            return Err(format!(
                "请选择有效的 {} 可执行文件，或前往下载中心。",
                self.backend.name()
            ));
        }
        if self.backend != Backend::Llama {
            if self.host != "127.0.0.1" || self.port == 0 {
                return Err("加速引擎仅支持本机地址和有效端口".into());
            }
            match self.backend {
                Backend::Strata
                    if !Path::new(&self.model).exists() || self.model.trim().is_empty() =>
                {
                    return Err("请选择 Strata 模型包文件或分片目录。".into())
                }
                Backend::Magnitude
                    if self.model.trim().is_empty()
                        || self.model.starts_with('-')
                        || self.port != 10100 =>
                {
                    return Err("请输入 Magnitude 已导入的模型 ID，默认端口为 10100。".into())
                }
                _ => return Ok(()),
            }
        }
        check_gguf(&self.model, "模型")?;
        if !self.mmproj.trim().is_empty() {
            check_gguf(&self.mmproj, "视觉投影模型")?;
        }
        if self.speculation {
            check_gguf(&self.draft_model, "草稿模型")?;
            if self.draft_model == self.model {
                return Err("草稿模型不能与主模型相同。".into());
            }
        }
        if self.port == 0 {
            return Err("端口必须在 1–65535 范围内。".into());
        }
        if !(512..=1_048_576).contains(&self.ctx_size) {
            return Err("上下文长度须为 512–1048576。".into());
        }
        if self.threads == 0 {
            return Err("CPU 线程数必须大于 0。".into());
        }
        if !["none", "layer", "row", "tensor"].contains(&self.split_mode.as_str()) {
            return Err("显卡拆分模式无效。".into());
        }
        if ![
            "f32", "f16", "bf16", "f8_e4m3", "q8_0", "q4_0", "q4_1", "iq4_nl", "q5_0", "q5_1",
        ]
        .contains(&self.cache_type.as_str())
        {
            return Err("KV 缓存类型无效。".into());
        }
        if !self.tensor_split.trim().is_empty() {
            let values: Result<Vec<f32>, _> = self
                .tensor_split
                .split(',')
                .map(|x| x.trim().parse::<f32>())
                .collect();
            match values {
                Ok(v)
                    if v.iter().all(|x| x.is_finite() && *x >= 0.0)
                        && v.iter().any(|x| *x > 0.0) =>
                {
                    ()
                }
                _ => {
                    return Err(
                        "显卡比例须为逗号分隔的非负数字，且至少一项大于 0，例如 1,1。".into(),
                    )
                }
            }
        }
        self.bind_address()?;
        // These flags would make health checks and the selected model misleading.
        for arg in &self.extra_args {
            let key = arg.split('=').next().unwrap_or("");
            if [
                "--host",
                "--port",
                "-m",
                "--model",
                "--model-url",
                "-mu",
                "--hf-repo",
                "-hf",
                "-hfr",
                "--models-dir",
                "--models-preset",
                "--daemon",
                "--api-key",
                "--api-key-file",
            ]
            .contains(&key)
            {
                return Err(format!("额外参数不能覆盖 {}，请使用对应的配置项。", key));
            }
        }
        Ok(())
    }

    fn bind_address(&self) -> Result<SocketAddr, String> {
        let host = if self.host.trim() == "localhost" {
            "127.0.0.1"
        } else {
            self.host.trim().trim_matches(['[', ']'])
        };
        host.parse::<IpAddr>()
            .map(|ip| SocketAddr::new(ip, self.port))
            .map_err(|_| "监听地址须为 IP 地址或 localhost。".into())
    }

    pub fn arguments(&self) -> Vec<String> {
        if self.backend == Backend::Magnitude {
            return vec!["serve".into()];
        }
        if self.backend == Backend::Strata {
            return vec![
                "launch".into(),
                "--model-path".into(),
                self.model.clone(),
                "--no-tui".into(),
                "--yes".into(),
                "--access".into(),
                "local".into(),
                "--port".into(),
                self.port.to_string(),
                "--context".into(),
                self.ctx_size.to_string(),
                "--drafting".into(),
                if self.speculation { "mtp" } else { "off" }.into(),
                "--no-api-key".into(),
            ];
        }
        let mut args = vec![
            "--model".into(),
            self.model.clone(),
            "--host".into(),
            self.host.clone(),
            "--port".into(),
            self.port.to_string(),
            "--ctx-size".into(),
            self.ctx_size.to_string(),
            "--n-gpu-layers".into(),
            if self.gpu_layers < 0 {
                "auto".into()
            } else {
                self.gpu_layers.to_string()
            },
            "--threads".into(),
            self.threads.to_string(),
            "--split-mode".into(),
            self.split_mode.clone(),
            "--main-gpu".into(),
            self.main_gpu.to_string(),
            "--flash-attn".into(),
            if self.flash_attn {
                "on".into()
            } else {
                "off".into()
            },
            "--cache-type-k".into(),
            self.cache_type.clone(),
            "--cache-type-v".into(),
            self.cache_type.clone(),
            "--jinja".into(),
        ];
        if !self.mmproj.trim().is_empty() {
            args.extend(["--mmproj".into(), self.mmproj.clone()]);
        }
        if !self.tensor_split.trim().is_empty() {
            args.extend(["--tensor-split".into(), self.tensor_split.clone()]);
        }
        if self.cpu_moe > 0 {
            args.extend(["--n-cpu-moe".into(), self.cpu_moe.to_string()]);
        }
        if self.no_mmap {
            args.extend(["--load-mode".into(), "none".into()]);
        }
        if self.reserve_mib != 1024 {
            args.extend(["--fit-target".into(), self.reserve_mib.to_string()]);
        }
        if self.speculation {
            args.extend([
                "--model-draft".into(),
                self.draft_model.clone(),
                "--spec-type".into(),
                if self.mtp {
                    "draft-mtp"
                } else {
                    "draft-simple"
                }
                .into(),
            ]);
        }
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

fn check_gguf(path: &str, label: &str) -> Result<(), String> {
    let mut f =
        std::fs::File::open(path.trim()).map_err(|e| format!("无法打开{}：{}", label, e))?;
    let mut magic = [0; 4];
    f.read_exact(&mut magic)
        .map_err(|e| format!("{}文件不完整：{}", label, e))?;
    if &magic != b"GGUF" {
        return Err(format!("{}不是有效的 GGUF 文件。", label));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineState {
    Stopped,
    Starting,
    Ready,
    Failed(String),
}

enum EngineEvent {
    ModelId(String),
    State(EngineState),
    Log(String),
    Loaded(u128),
}

pub struct EngineManager {
    pub model_id: String,
    pub config: EngineConfig,
    pub state: EngineState,
    pub logs: Vec<String>,
    pub load_ms: Option<u128>,
    rx: Option<Receiver<EngineEvent>>,
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Default for EngineManager {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineManager {
    pub fn new() -> Self {
        Self {
            model_id: "local-model".into(),
            config: EngineConfig::default(),
            state: EngineState::Stopped,
            logs: Vec::new(),
            load_ms: None,
            rx: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }
    pub fn is_ready(&self) -> bool {
        self.state == EngineState::Ready
    }
    pub fn base_url(&self) -> String {
        self.config.base_url()
    }
    pub fn start(&mut self, config: EngineConfig) -> Result<(), String> {
        self.poll();
        if matches!(self.state, EngineState::Starting | EngineState::Ready) {
            return Err("引擎正在运行，请先停止再更换模型或参数。".into());
        }
        config.validate()?;
        // Bind first: never mistake another process's /health response for our model.
        let reservation = TcpListener::bind(config.bind_address()?)
            .map_err(|e| format!("端口 {} 不可用，请更换端口：{}", config.port, e))?;
        self.stop();
        self.config = config.clone();
        self.model_id = "local-model".into();
        self.load_ms = None;
        self.state = EngineState::Starting;
        self.stop_flag = Arc::new(AtomicBool::new(false));
        let cancel = self.stop_flag.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.worker = Some(thread::spawn(move || {
            drop(reservation);
            engine_worker(config, cancel, tx);
        }));
        Ok(())
    }
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.poll();
        self.rx = None;
        self.state = EngineState::Stopped;
    }
    pub fn poll(&mut self) {
        if let Some(rx) = &self.rx {
            // Bound UI work per frame even if an engine is very noisy.
            for ev in rx.try_iter().take(500) {
                match ev {
                    EngineEvent::ModelId(id) => self.model_id = id,
                    EngineEvent::State(state) => {
                        if state == EngineState::Starting {
                            self.load_ms = None;
                        }
                        self.state = state;
                    }
                    EngineEvent::Log(line) => self.logs.push(line),
                    EngineEvent::Loaded(ms) => self.load_ms = Some(ms),
                }
            }
        }
        if self.logs.len() > 1500 {
            self.logs.drain(..self.logs.len() - 1500);
        }
    }
}

impl Drop for EngineManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn quiet(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
}

fn reader_log<R: Read + Send + 'static>(reader: R, tx: Sender<EngineEvent>) {
    thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if tx
                .send(EngineEvent::Log(line.chars().take(4000).collect()))
                .is_err()
            {
                break;
            }
        }
    });
}

fn engine_worker(config: EngineConfig, stop: Arc<AtomicBool>, tx: Sender<EngineEvent>) {
    if config.backend != Backend::Llama {
        if let Err(e) = accelerator::run(config, stop, &tx) {
            let _ = tx.send(EngineEvent::Log(e.clone()));
            let _ = tx.send(EngineEvent::State(EngineState::Failed(e)));
        }
        return;
    }
    let http = match reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(400))
        .timeout(Duration::from_millis(750))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(EngineEvent::State(EngineState::Failed(e.to_string())));
            return;
        }
    };
    let mut attempts = 0;
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let _ = tx.send(EngineEvent::State(EngineState::Starting));
        let _ = tx.send(EngineEvent::Log(format!("启动模型：{}", config.model)));
        let started = Instant::now();
        let mut cmd = Command::new(&config.executable);
        cmd.args(config.arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        quiet(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(EngineEvent::State(EngineState::Failed(
                    accelerator::launch_error(e),
                )));
                return;
            }
        };
        if let Some(stdout) = child.stdout.take() {
            reader_log(stdout, tx.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            reader_log(stderr, tx.clone());
        }
        let mut ready = false;
        let mut check_at = Instant::now();
        let failure = loop {
            if stop.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = tx.send(EngineEvent::State(EngineState::Stopped));
                return;
            }
            match child.try_wait() {
                Ok(Some(status)) => break format!("引擎已退出（{}），请查看日志。", status),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break format!("无法读取引擎状态：{}", e);
                }
                Ok(None) => (),
            }
            if !ready && check_at.elapsed() >= Duration::from_millis(350) {
                check_at = Instant::now();
                if let Ok(response) = http.get(format!("{}/health", config.base_url())).send() {
                    if response.status().is_success() {
                        if let Ok(value) = response.json::<Value>() {
                            if value["status"] == "ok" && matches!(child.try_wait(), Ok(None)) {
                                ready = true;
                                let _ = tx.send(EngineEvent::Loaded(started.elapsed().as_millis()));
                                let _ = tx.send(EngineEvent::State(EngineState::Ready));
                                let _ = tx.send(EngineEvent::Log(
                                    "模型已就绪，加载时间来自进程启动至健康检查成功。".into(),
                                ));
                            }
                        }
                    }
                }
            }
            if !ready
                && started.elapsed() > Duration::from_secs(config.startup_timeout_secs.max(10))
            {
                let _ = child.kill();
                let _ = child.wait();
                break "模型加载超时；引擎已停止，请检查显存、模型和日志。".into();
            }
            thread::sleep(Duration::from_millis(100));
        };
        let _ = tx.send(EngineEvent::Log(failure.clone()));
        // Only restart crashes after a successful boot, never repeatedly retry invalid flags/models.
        if config.auto_restart && ready && attempts < 2 && !stop.load(Ordering::SeqCst) {
            attempts += 1;
            let _ = tx.send(EngineEvent::Log(format!("尝试自动恢复 {}/2。", attempts)));
            for _ in 0..10 {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        } else {
            let _ = tx.send(EngineEvent::State(EngineState::Failed(failure)));
            return;
        }
    }
    let _ = tx.send(EngineEvent::State(EngineState::Stopped));
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// "chat", "responses", or "anthropic".
    pub protocol: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub tools: Vec<Value>,
    pub enable_thinking: bool,
    pub effort: String,
    #[serde(skip)]
    pub search: Option<(usize, String)>,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8080".into(),
            api_key: String::new(),
            model: "local-model".into(),
            protocol: "chat".into(),
            temperature: 0.7,
            max_tokens: 2048,
            tools: Vec::new(),
            enable_thinking: true,
            effort: String::new(),
            search: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatUsage {
    pub warning: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub elapsed_ms: Option<u128>,
    pub ttft_ms: Option<u128>,
    pub tokens_per_second: Option<f64>,
}

#[derive(Clone, Debug)]
pub enum ChatEvent {
    Sources(Vec<crate::search::Source>),
    Delta(String),
    Reasoning(String),
    Usage(ChatUsage),
    ToolCall(Value),
    Done,
    Error(String),
}

pub struct ChatTask {
    pub rx: Receiver<ChatEvent>,
    pub cancel: Arc<AtomicBool>,
}
impl ChatTask {
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}
impl Drop for ChatTask {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn_chat(config: ChatConfig, messages: Vec<Value>) -> ChatTask {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(ChatEvent::Error(e.to_string()));
                return;
            }
        };
        rt.block_on(async {
            let work = stream_chat(config, messages, tx.clone());
            tokio::pin!(work);
            loop {
                if flag.load(Ordering::SeqCst) {
                    let _ = tx.send(ChatEvent::Error("已停止生成。".into()));
                    break;
                }
                tokio::select! {
                    result = &mut work => {
                        if let Err(e) = result { let _ = tx.send(ChatEvent::Error(e)); }
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(60)) => {}
                }
            }
        });
    });
    ChatTask { rx, cancel }
}

fn endpoint(base: &str, route: &str) -> Result<String, String> {
    let mut url = reqwest::Url::parse(base.trim())
        .map_err(|_| "服务地址无效，请填写 http:// 或 https:// 地址。".to_string())?;
    if !["http", "https"].contains(&url.scheme()) || url.host_str().is_none() {
        return Err("仅支持 HTTP/HTTPS 服务地址。".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("请把访问密钥填写在 API Key 中，而不是地址中。".into());
    }
    let path = url.path().trim_end_matches('/');
    let path = if path.ends_with(route) {
        path.to_string()
    } else if path.ends_with("/v1") {
        format!("{}{}", path, route)
    } else {
        format!("{}/v1{}", path, route)
    };
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.into())
}

fn message_text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.into();
    }
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn request_body(config: &ChatConfig, messages: Vec<Value>) -> Result<(String, Value), String> {
    if config.max_tokens == 0 {
        return Err("最大输出 token 数必须大于 0。".into());
    }
    let effort = if !config.enable_thinking {
        Some("none")
    } else {
        match config.effort.as_str() {
            "low" | "medium" | "high" => Some(config.effort.as_str()),
            _ => None,
        }
    };
    match config.protocol.as_str() {
        "chat" | "openai" | "chat_completions" => {
            let mut body = json!({"model":config.model,"messages":messages,"stream":true,
                "stream_options":{"include_usage":true},"temperature":config.temperature,"max_tokens":config.max_tokens});
            if !config.tools.is_empty() {
                body["tools"] = json!(config.tools);
                body["tool_choice"] = json!("auto");
            }
            let local = reqwest::Url::parse(&config.base_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .map(|h| ["localhost", "127.0.0.1", "[::1]", "::1"].contains(&h.as_str()))
                .unwrap_or(false);
            if local {
                if let Some(level) = effort {
                    body["chat_template_kwargs"] =
                        json!({"enable_thinking":config.enable_thinking});
                    if config.enable_thinking {
                        body["chat_template_kwargs"]["reasoning_effort"] = json!(level);
                    }
                }
                body["cache_prompt"] = json!(true);
            }
            if let Some(level) = effort.filter(|v| !local || *v != "none") {
                body["reasoning_effort"] = json!(level);
            }
            Ok((endpoint(&config.base_url, "/chat/completions")?, body))
        }
        "responses" => {
            let mut input = Vec::new();
            for m in messages {
                if m["role"] == "tool" {
                    input.push(json!({"type":"function_call_output","call_id":m["tool_call_id"],"output":message_text(&m["content"])}));
                    continue;
                }
                if let Some(calls) = m["tool_calls"].as_array() {
                    for c in calls {
                        input.push(json!({"type":"function_call","call_id":c["id"],"name":c["function"]["name"],"arguments":c["function"]["arguments"]}));
                    }
                }
                if !m["content"].is_null() {
                    let mut content = m["content"].clone();
                    if let Some(parts) = content.as_array_mut() {
                        for p in parts {
                            if p["type"] == "text" {
                                p["type"] = json!("input_text");
                            }
                            if p["type"] == "image_url" {
                                *p =
                                    json!({"type":"input_image","image_url":p["image_url"]["url"]});
                            }
                        }
                    }
                    input.push(json!({"role":m["role"],"content":content}));
                }
            }
            let mut body = json!({"model":config.model,"input":input,"stream":true,"max_output_tokens":config.max_tokens});
            if let Some(level) = effort {
                body["reasoning"] = json!({"effort":level});
            }
            if !config.tools.is_empty() {
                body["tools"] = Value::Array(
                    config
                        .tools
                        .iter()
                        .map(|t| {
                            let mut f = t["function"].clone();
                            f["type"] = json!("function");
                            f
                        })
                        .collect(),
                );
            }
            Ok((endpoint(&config.base_url, "/responses")?, body))
        }
        "anthropic" => {
            let mut system = Vec::new();
            let mut input = Vec::new();
            for m in messages {
                if m["role"] == "system" || m["role"] == "developer" {
                    system.push(message_text(&m["content"]));
                    continue;
                }
                if m["role"] == "tool" {
                    input.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":m["tool_call_id"],"content":message_text(&m["content"])}]}));
                    continue;
                }
                let mut blocks = Vec::new();
                if let Some(parts) = m["content"].as_array() {
                    for p in parts {
                        if p["type"] == "text" {
                            blocks.push(p.clone());
                        }
                        if p["type"] == "image_url" {
                            let uri = p["image_url"]["url"].as_str().unwrap_or("");
                            if let Some((mime, data)) = uri
                                .strip_prefix("data:")
                                .and_then(|s| s.split_once(";base64,"))
                            {
                                blocks.push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}));
                            } else {
                                blocks.push(
                                    json!({"type":"image","source":{"type":"url","url":uri}}),
                                );
                            }
                        }
                    }
                } else {
                    let s = message_text(&m["content"]);
                    if !s.is_empty() {
                        blocks.push(json!({"type":"text","text":s}));
                    }
                }
                if let Some(calls) = m["tool_calls"].as_array() {
                    for c in calls {
                        let args = serde_json::from_str::<Value>(
                            c["function"]["arguments"].as_str().unwrap_or("{}"),
                        )
                        .map_err(|e| format!("工具参数 JSON 无效：{}", e))?;
                        blocks.push(json!({"type":"tool_use","id":c["id"],"name":c["function"]["name"],"input":args}));
                    }
                }
                if !blocks.is_empty() {
                    input.push(json!({"role":m["role"],"content":blocks}));
                }
            }
            let mut body = json!({"model":config.model,"messages":input,"system":system.join("\n\n"),"stream":true,
                "max_tokens":config.max_tokens,"temperature":config.temperature});
            if let Some(level) = effort {
                if level == "none" {
                    body["thinking"] = json!({"type":"disabled"});
                } else {
                    body["thinking"] = json!({"type":"adaptive"});
                    body["output_config"] = json!({"effort":level});
                    body.as_object_mut().unwrap().remove("temperature");
                }
            }
            if !config.tools.is_empty() {
                body["tools"] = Value::Array(config.tools.iter().map(|t| json!({
                "name":t["function"]["name"],"description":t["function"]["description"],"input_schema":t["function"]["parameters"]})).collect());
            }
            Ok((endpoint(&config.base_url, "/messages")?, body))
        }
        p => Err(format!("不支持的接口协议：{}", p)),
    }
}

async fn stream_chat(
    config: ChatConfig,
    mut messages: Vec<Value>,
    tx: Sender<ChatEvent>,
) -> Result<(), String> {
    if let Some((index, query)) = &config.search {
        let hits = crate::search::lookup(*index, query).await?;
        let context = crate::search::context(&hits);
        let _ = tx.send(ChatEvent::Sources(hits));
        if let Some(m) = messages.last_mut() {
            if let Some(parts) = m["content"].as_array_mut() {
                parts.push(json!({"type":"text","text":context}));
            } else if let Some(text) = m["content"].as_str() {
                m["content"] = json!(format!("{text}\n\n{context}"));
            }
        }
    }
    let (url, body) = request_body(&config, messages)?;
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(1800));
    // A system HTTP proxy must not intercept requests to the local model.
    let local = reqwest::Url::parse(&url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .map(|h| {
            h == "localhost"
                || h.trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .map(|ip| ip.is_loopback())
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    if local {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let mut request = client
        .post(url)
        .header("Accept", "text/event-stream")
        .json(&body);
    if !config.api_key.is_empty() {
        request = if config.protocol == "anthropic" {
            request.header("x-api-key", &config.api_key)
        } else {
            request.bearer_auth(&config.api_key)
        };
    }
    if config.protocol == "anthropic" {
        request = request.header("anthropic-version", "2023-06-01");
    }
    let started = Instant::now();
    let response = request
        .send()
        .await
        .map_err(|e| format!("连接模型服务失败：{}", e.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        let mut bytes = response.bytes_stream();
        let mut text = Vec::new();
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(|e| e.without_url().to_string())?;
            text.extend_from_slice(&chunk[..chunk.len().min(4096usize.saturating_sub(text.len()))]);
            if text.len() >= 4096 {
                break;
            }
        }
        return Err(format!(
            "模型服务返回 HTTP {}：{}",
            status.as_u16(),
            String::from_utf8_lossy(&text)
        ));
    }
    let is_sse = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(true);
    let mut chunks = response.bytes_stream();
    let mut parser = SseDecoder::default();
    let mut state = StreamState::new(started);
    let mut total = 0usize;
    let mut json_bytes = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|e| format!("生成连接中断：{}", e.without_url()))?;
        total += chunk.len();
        if total > 32 * 1024 * 1024 {
            return Err("生成响应超过 32 MiB，请缩短输出或上下文。".into());
        }
        if is_sse {
            for data in parser.push(&chunk)? {
                if data == "[DONE]" {
                    state.terminal = true;
                    break;
                }
                state.consume(&data, &tx)?;
            }
            if state.terminal {
                break;
            }
        } else {
            json_bytes.extend_from_slice(&chunk);
        }
    }
    if !is_sse {
        state.consume_full(
            &serde_json::from_slice::<Value>(&json_bytes)
                .map_err(|e| format!("响应不是有效 JSON：{}", e))?,
            &tx,
        )?;
    } else {
        for data in parser.finish()? {
            if data == "[DONE]" {
                state.terminal = true;
            } else {
                state.consume(&data, &tx)?;
            }
        }
        if !state.terminal {
            return Err("连接提前结束，服务端未发送完成事件；已保留收到的内容。".into());
        }
    }
    state.finish(&tx);
    Ok(())
}

#[derive(Default)]
struct SseDecoder {
    buffer: Vec<u8>,
    data: Vec<String>,
}
impl SseDecoder {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, String> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() > 4 * 1024 * 1024 {
            return Err("单个流式事件过大。".into());
        }
        let mut events = Vec::new();
        while let Some(pos) = self.buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=pos).collect();
            let line = std::str::from_utf8(&line)
                .map_err(|_| "流式响应包含无效 UTF-8。".to_string())?
                .trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(self.data.join("\n"));
                    self.data.clear();
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data
                    .push(data.strip_prefix(' ').unwrap_or(data).to_string());
            }
        }
        Ok(events)
    }
    fn finish(&mut self) -> Result<Vec<String>, String> {
        self.push(b"\n\n")
    }
}

struct StreamState {
    started: Instant,
    usage: ChatUsage,
    terminal: bool,
    calls: BTreeMap<u64, Value>,
}
impl StreamState {
    fn new(started: Instant) -> Self {
        Self {
            started,
            usage: ChatUsage::default(),
            terminal: false,
            calls: BTreeMap::new(),
        }
    }
    fn emit(&mut self, text: &str, reasoning: bool, tx: &Sender<ChatEvent>) {
        if text.is_empty() {
            return;
        }
        self.usage
            .ttft_ms
            .get_or_insert_with(|| self.started.elapsed().as_millis());
        let _ = tx.send(if reasoning {
            ChatEvent::Reasoning(text.into())
        } else {
            ChatEvent::Delta(text.into())
        });
    }
    fn usage(&mut self, value: &Value) {
        let u = &value["usage"];
        if let Some(n) = u["prompt_tokens"]
            .as_u64()
            .or_else(|| u["input_tokens"].as_u64())
        {
            // Anthropic reports cache reads/writes outside input_tokens.
            self.usage.prompt_tokens = n
                + u["cache_read_input_tokens"].as_u64().unwrap_or(0)
                + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        }
        if let Some(n) = u["completion_tokens"]
            .as_u64()
            .or_else(|| u["output_tokens"].as_u64())
        {
            self.usage.completion_tokens = n;
        }
        if let Some(n) = u["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or_else(|| u["input_tokens_details"]["cached_tokens"].as_u64())
            .or_else(|| u["cache_read_input_tokens"].as_u64())
        {
            self.usage.cached_tokens = n;
        }
        let t = &value["timings"];
        if let Some(n) = t["predicted_per_second"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
        {
            self.usage.tokens_per_second = Some(n);
        }
        if let Some(n) = t["cache_n"].as_u64() {
            self.usage.cached_tokens = n;
        }
        if let Some(n) = t["predicted_n"].as_u64() {
            self.usage.completion_tokens = n;
        }
        if let Some(n) = t["prompt_n"].as_u64() {
            self.usage.prompt_tokens = n + self.usage.cached_tokens;
        }
    }
    fn check_stop(&mut self, reason: &Value) {
        let msg = match reason.as_str() {
            Some("length" | "max_tokens" | "max_output_tokens") => {
                "达到输出上限，已保留当前回答。可发送“继续”或在偏好设置中调大最大输出。"
            }
            Some("model_context_window_exceeded" | "context_length_exceeded") => {
                "超出模型上下文。请压缩历史或增大上下文后重试。"
            }
            Some("content_filter" | "refusal") => "服务端限制了这次回答，请查看服务返回的内容。",
            _ => return,
        };
        self.usage.warning = msg.into();
    }
    fn consume(&mut self, data: &str, tx: &Sender<ChatEvent>) -> Result<(), String> {
        let v: Value =
            serde_json::from_str(data).map_err(|e| format!("流式事件 JSON 无效：{}", e))?;
        if !v["error"].is_null() {
            return Err(v["error"]["message"]
                .as_str()
                .unwrap_or("模型服务返回错误。")
                .to_string());
        }
        self.usage(&v);
        if let Some(choices) = v["choices"].as_array() {
            for choice in choices.iter().take(1) {
                let d = &choice["delta"];
                if let Some(s) = d["content"].as_str() {
                    self.emit(s, false, tx);
                }
                if let Some(s) = d["reasoning_content"]
                    .as_str()
                    .or_else(|| d["reasoning"].as_str())
                {
                    self.emit(s, true, tx);
                }
                if let Some(calls) = d["tool_calls"].as_array() {
                    for call in calls {
                        let idx = call["index"].as_u64().unwrap_or(0);
                        let item = self.calls.entry(idx).or_insert_with(|| json!({"id":"","type":"function","function":{"name":"","arguments":""}}));
                        if let Some(id) = call["id"].as_str() {
                            item["id"] = json!(id);
                        }
                        for key in ["name", "arguments"] {
                            if let Some(s) = call["function"][key].as_str() {
                                let old = item["function"][key].as_str().unwrap_or("");
                                item["function"][key] = json!(format!("{}{}", old, s));
                            }
                        }
                    }
                }
                // Usage can follow finish_reason, so wait for [DONE] or clean EOF.
                self.check_stop(&choice["finish_reason"]);
            }
        }
        match v["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => {
                if let Some(s) = v["delta"].as_str() {
                    self.emit(s, false, tx);
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(s) = v["delta"].as_str() {
                    self.emit(s, true, tx);
                }
            }
            "response.output_item.added" => {
                if v["item"]["type"] == "function_call" {
                    self.calls.insert(v["output_index"].as_u64().unwrap_or(0), json!({"id":v["item"]["call_id"],"type":"function","function":{"name":v["item"]["name"],"arguments":""}}));
                }
            }
            "response.function_call_arguments.delta" => {
                let i = v["output_index"].as_u64().unwrap_or(0);
                if let Some(call) = self.calls.get_mut(&i) {
                    let old = call["function"]["arguments"].as_str().unwrap_or("");
                    call["function"]["arguments"] =
                        json!(format!("{}{}", old, v["delta"].as_str().unwrap_or("")));
                }
            }
            "response.output_item.done" => {
                if v["item"]["type"] == "function_call" {
                    self.calls.insert(v["output_index"].as_u64().unwrap_or(0), json!({"id":v["item"]["call_id"],"type":"function","function":{"name":v["item"]["name"],"arguments":v["item"]["arguments"]}}));
                }
            }
            "response.completed" => {
                self.usage(&v["response"]);
                self.terminal = true;
            }
            "response.incomplete"
                if v["response"]["incomplete_details"]["reason"] == "max_output_tokens" =>
            {
                self.usage(&v["response"]);
                self.check_stop(&v["response"]["incomplete_details"]["reason"]);
                self.terminal = true;
            }
            "response.failed" | "response.incomplete" => {
                return Err(format!(
                    "响应未完成：{}",
                    v["response"]["error"]
                        .as_object()
                        .map(|_| v["response"]["error"].to_string())
                        .unwrap_or_else(|| v["response"]["incomplete_details"].to_string())
                ))
            }
            "message_start" => self.usage(&v["message"]),
            "content_block_start" => {
                if v["content_block"]["type"] == "tool_use" {
                    self.calls.insert(v["index"].as_u64().unwrap_or(0), json!({"id":v["content_block"]["id"],"type":"function","function":{"name":v["content_block"]["name"],"arguments":""}}));
                }
            }
            "content_block_delta" => match v["delta"]["type"].as_str().unwrap_or("") {
                "text_delta" => {
                    if let Some(s) = v["delta"]["text"].as_str() {
                        self.emit(s, false, tx);
                    }
                }
                "thinking_delta" => {
                    if let Some(s) = v["delta"]["thinking"].as_str() {
                        self.emit(s, true, tx);
                    }
                }
                "input_json_delta" => {
                    if let Some(call) = self.calls.get_mut(&v["index"].as_u64().unwrap_or(0)) {
                        call["function"]["arguments"] = json!(format!(
                            "{}{}",
                            call["function"]["arguments"].as_str().unwrap_or(""),
                            v["delta"]["partial_json"].as_str().unwrap_or("")
                        ));
                    }
                }
                _ => (),
            },
            "message_delta" => self.check_stop(&v["delta"]["stop_reason"]),
            "message_stop" => self.terminal = true,
            _ => (),
        }
        Ok(())
    }
    fn consume_full(&mut self, v: &Value, tx: &Sender<ChatEvent>) -> Result<(), String> {
        if !v["error"].is_null() {
            return Err(v["error"].to_string());
        }
        self.usage(v);
        self.check_stop(&v["stop_reason"]);
        self.check_stop(&v["incomplete_details"]["reason"]);
        if let Some(c) = v["choices"].as_array().and_then(|c| c.first()) {
            self.check_stop(&c["finish_reason"]);
            let m = &c["message"];
            self.emit(m["content"].as_str().unwrap_or(""), false, tx);
            self.emit(m["reasoning_content"].as_str().unwrap_or(""), true, tx);
            if let Some(calls) = m["tool_calls"].as_array() {
                for (i, c) in calls.iter().enumerate() {
                    self.calls.insert(i as u64, c.clone());
                }
            }
        } else if let Some(output) = v["output"].as_array() {
            for (i, item) in output.iter().enumerate() {
                if item["type"] == "function_call" {
                    self.calls.insert(i as u64, json!({"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":item["arguments"]}}));
                }
                if let Some(parts) = item["content"].as_array() {
                    for p in parts {
                        self.emit(p["text"].as_str().unwrap_or(""), false, tx);
                    }
                }
            }
        } else if let Some(parts) = v["content"].as_array() {
            for (i, p) in parts.iter().enumerate() {
                if p["type"] == "tool_use" {
                    self.calls.insert(i as u64, json!({"id":p["id"],"type":"function","function":{"name":p["name"],"arguments":p["input"].to_string()}}));
                }
                self.emit(p["text"].as_str().unwrap_or(""), false, tx);
            }
        } else {
            return Err("服务端返回了无法识别的生成响应。".into());
        }
        self.terminal = true;
        Ok(())
    }
    fn finish(mut self, tx: &Sender<ChatEvent>) {
        self.usage.elapsed_ms = Some(self.started.elapsed().as_millis());
        // Rate is only set from the provider's actual timings, never from characters/chunks.
        if !self.usage.warning.is_empty() {
            self.calls.clear();
        }
        let _ = tx.send(ChatEvent::Usage(self.usage));
        for (_, mut call) in self.calls {
            if call["function"]["arguments"] == "" {
                call["function"]["arguments"] = json!("{}");
            }
            let _ = tx.send(ChatEvent::ToolCall(call));
        }
        let _ = tx.send(ChatEvent::Done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reasoning_controls_match_provider_and_default_is_unset() {
        let mut c = ChatConfig::default();
        let (_, body) = request_body(&c, vec![]).unwrap();
        assert!(body["reasoning_effort"].is_null() && body["chat_template_kwargs"].is_null());
        c.effort = "high".into();
        assert_eq!(
            request_body(&c, vec![]).unwrap().1["chat_template_kwargs"]["reasoning_effort"],
            "high"
        );
        c.protocol = "responses".into();
        assert_eq!(
            request_body(&c, vec![]).unwrap().1["reasoning"]["effort"],
            "high"
        );
        c.protocol = "anthropic".into();
        let b = request_body(&c, vec![]).unwrap().1;
        assert_eq!(b["thinking"]["type"], "adaptive");
        assert!(b["temperature"].is_null());
        c.enable_thinking = false;
        assert_eq!(
            request_body(&c, vec![]).unwrap().1["thinking"]["type"],
            "disabled"
        );
    }
    #[test]
    fn truncated_tool_arguments_are_never_executed() {
        let (tx, rx) = mpsc::channel();
        let mut s = StreamState::new(Instant::now());
        s.consume(r#"{"choices":[{"finish_reason":"length","delta":{"content":"部分内容","tool_calls":[{"index":0,"function":{"name":"write_file","arguments":"{"}}]}}]}"#,&tx).unwrap();
        s.consume(r#"{"usage":{"completion_tokens":24}}"#, &tx)
            .unwrap();
        s.finish(&tx);
        let events = rx.try_iter().collect::<Vec<_>>();
        assert!(events
            .iter()
            .any(|e| matches!(e,ChatEvent::Delta(s) if s=="部分内容")));
        assert!(events.iter().any(|e|matches!(e,ChatEvent::Usage(u) if u.completion_tokens==24 && u.warning.contains("输出上限"))));
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::ToolCall(_))));
    }
    #[test]
    fn acceleration_commands_match_service_lifecycles() {
        let mut c = EngineConfig {
            backend: Backend::Magnitude,
            port: 10100,
            model: "custom-id".into(),
            ..Default::default()
        };
        assert_eq!(c.arguments(), ["serve"]);
        assert_eq!(
            endpoint(&c.base_url(), "/chat/completions").unwrap(),
            "http://127.0.0.1:10100/inference/v1/chat/completions"
        );
        c.backend = Backend::Strata;
        c.model = r"C:\my folder\model.strata".into();
        let args = c.arguments();
        assert!(args.windows(2).any(|w| w == ["--model-path", &c.model]));
        assert!(args.windows(2).any(|w| w == ["--drafting", "off"]));
        c.backend = Backend::Llama;
        c.draft_model = "mtp-model.gguf".into();
        c.mtp = true;
        assert!(!c.arguments().iter().any(|s| s.contains("draft")));
        c.speculation = true;
        assert!(c
            .arguments()
            .windows(2)
            .any(|w| w == ["--spec-type", "draft-mtp"]));
    }
    #[test]
    fn flags_preserve_spaces_and_map_real_engine_options() {
        let c = EngineConfig {
            model: "C:/models/my model.gguf".into(),
            no_mmap: true,
            draft_model: "draft.gguf".into(),
            speculation: true,
            tensor_split: "2,1".into(),
            cpu_moe: 3,
            ..Default::default()
        };
        let a = c.arguments();
        assert_eq!(a[1], "C:/models/my model.gguf");
        assert!(a.windows(2).any(|w| w == ["--load-mode", "none"]));
        assert!(a.windows(2).any(|w| w == ["--spec-type", "draft-simple"]));
        assert!(a.windows(2).any(|w| w == ["--tensor-split", "2,1"]));
        assert!(a.windows(2).any(|w| w == ["--n-cpu-moe", "3"]));
        assert!(a.windows(2).any(|w| w == ["--n-gpu-layers", "auto"]));
    }
    #[test]
    fn endpoints_do_not_duplicate_v1_or_route() {
        assert_eq!(
            endpoint("http://localhost:8080/v1/", "/chat/completions").unwrap(),
            "http://localhost:8080/v1/chat/completions"
        );
        assert_eq!(
            endpoint("https://a.example/api/v1/responses", "/responses").unwrap(),
            "https://a.example/api/v1/responses"
        );
        assert_eq!(endpoint("file:///etc/passwd", "/responses").is_err(), true);
    }
    #[test]
    fn sse_handles_chunked_utf8_comments_and_crlf() {
        let b = "data: {\"text\":\"你好\"}\r\n\r\n: ping\r\n\r\ndata: [DONE]\n\n".as_bytes();
        let mut p = SseDecoder::default();
        let mut out = Vec::new();
        for c in b.chunks(3) {
            out.extend(p.push(c).unwrap());
        }
        assert_eq!(out, vec!["{\"text\":\"你好\"}", "[DONE]"]);
    }
    #[test]
    fn streaming_tools_and_metrics_are_not_estimated() {
        let (tx, rx) = mpsc::channel();
        let mut s = StreamState::new(Instant::now());
        s.consume(r#"{"choices":[{"delta":{"content":"Hi","tool_calls":[{"index":0,"id":"call_a","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#, &tx).unwrap();
        s.consume(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}],"usage":{"prompt_tokens":20,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":12}},"timings":{"predicted_per_second":24.5}}"#, &tx).unwrap();
        s.finish(&tx);
        let e: Vec<_> = rx.try_iter().collect();
        assert!(e.iter().any(|e| matches!(e,ChatEvent::Usage(u) if u.prompt_tokens==20 && u.completion_tokens==3 && u.cached_tokens==12 && u.tokens_per_second==Some(24.5))));
        assert!(e.iter().any(|e| matches!(e,ChatEvent::ToolCall(c) if c["function"]["arguments"]=="{\"path\":\"a.txt\"}")));
        assert!(matches!(e.last(), Some(ChatEvent::Done)));
    }
    #[test]
    fn missing_token_usage_is_not_fabricated() {
        let (tx, rx) = mpsc::channel();
        let mut s = StreamState::new(Instant::now());
        s.consume(
            r#"{"choices":[{"delta":{"content":"many characters are not many tokens"}}]}"#,
            &tx,
        )
        .unwrap();
        s.finish(&tx);
        assert!(rx.try_iter().any(|e| matches!(e,ChatEvent::Usage(u) if u.completion_tokens==0 && u.tokens_per_second.is_none())));
    }
    #[test]
    fn protocol_requests_preserve_tool_roundtrip() {
        let messages = vec![
            json!({"role":"assistant","content":null,"tool_calls":[{"id":"c1","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]}),
            json!({"role":"tool","tool_call_id":"c1","content":"hello"}),
        ];
        let mut c = ChatConfig::default();
        c.protocol = "responses".into();
        let (_, body) = request_body(&c, messages.clone()).unwrap();
        assert_eq!(body["input"][0]["type"], "function_call");
        assert_eq!(body["input"][1]["call_id"], "c1");
        c.protocol = "anthropic".into();
        let (_, body) = request_body(&c, messages).unwrap();
        assert_eq!(body["messages"][0]["content"][0]["input"]["path"], "a");
        assert_eq!(body["messages"][1]["content"][0]["tool_use_id"], "c1");
    }
    #[test]
    fn anthropic_and_responses_events_are_supported() {
        let (tx, rx) = mpsc::channel();
        let mut s = StreamState::new(Instant::now());
        s.consume(r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":4}}}"#,&tx).unwrap();
        s.consume(
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"OK"}}"#,
            &tx,
        )
        .unwrap();
        s.consume(
            r#"{"type":"message_delta","usage":{"output_tokens":2}}"#,
            &tx,
        )
        .unwrap();
        s.consume(r#"{"type":"message_stop"}"#, &tx).unwrap();
        assert!(s.terminal);
        s.finish(&tx);
        assert!(rx.try_iter().any(|e|matches!(e,ChatEvent::Usage(u) if u.prompt_tokens==14 && u.completion_tokens==2 && u.cached_tokens==4)));
        let mut s = StreamState::new(Instant::now());
        s.consume(
            r#"{"type":"response.output_text.delta","delta":"Hello"}"#,
            &tx,
        )
        .unwrap();
        s.consume(r#"{"type":"response.completed","response":{"usage":{"input_tokens":6,"output_tokens":1}}}"#,&tx).unwrap();
        assert!(s.terminal);
    }
    #[test]
    fn cancellation_drops_an_unresponsive_http_request_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (connected, ready) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = [0; 4096];
            let _ = socket.read(&mut buf);
            let _ = connected.send(());
            thread::sleep(Duration::from_millis(500));
        });
        let task = spawn_chat(
            ChatConfig {
                base_url: format!("http://{}", address),
                ..Default::default()
            },
            vec![json!({"role":"user","content":"hello"})],
        );
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let start = Instant::now();
        task.stop();
        assert!(matches!(
            task.rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ChatEvent::Error(_)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
        let _ = server.join();
    }

    fn fixture_http(status: &str, content_type: &str, body: &str) -> (String, JoinHandle<String>) {
        use std::io::Write;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            status,
            content_type,
            body.len(),
            body
        );
        let handle = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut all = Vec::new();
            loop {
                let mut b = [0; 1024];
                let count = socket.read(&mut b).unwrap();
                if count == 0 {
                    break;
                }
                all.extend_from_slice(&b[..count]);
                if let Some(end) = all.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&all[..end]);
                    let length = headers
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if all.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            // Split across arbitrary Unicode and SSE boundaries, like real TCP.
            for bytes in response.as_bytes().chunks(11) {
                if socket.write_all(bytes).is_err() {
                    break;
                }
            }
            String::from_utf8(all).unwrap()
        });
        (format!("http://{}", address), handle)
    }

    #[test]
    fn real_http_sse_round_trip_delivers_provider_usage() {
        let body = concat!("data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2},\"timings\":{\"predicted_per_second\":12.5}}\n\n", "data: [DONE]\n\n");
        let (base, server) = fixture_http("200 OK", "text/event-stream", body);
        let task = spawn_chat(
            ChatConfig {
                base_url: base,
                ..Default::default()
            },
            vec![json!({"role":"user","content":"你好"})],
        );
        let mut events = Vec::new();
        loop {
            let e = task.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let done = matches!(e, ChatEvent::Done | ChatEvent::Error(_));
            events.push(e);
            if done {
                break;
            }
        }
        assert!(events
            .iter()
            .any(|e| matches!(e,ChatEvent::Delta(t) if t=="你好")));
        assert!(events.iter().any(|e|matches!(e,ChatEvent::Usage(u) if u.completion_tokens==2 && u.tokens_per_second==Some(12.5))));
        assert!(matches!(events.last(), Some(ChatEvent::Done)));
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions "));
        assert!(request.contains("include_usage"));
    }

    #[test]
    fn http_failures_and_truncated_streams_never_report_success() {
        for (status, kind, body) in [
            (
                "401 Unauthorized",
                "application/json",
                r#"{"error":{"message":"invalid key"}}"#,
            ),
            (
                "200 OK",
                "text/event-stream",
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            ),
        ] {
            let (base, server) = fixture_http(status, kind, body);
            let task = spawn_chat(
                ChatConfig {
                    base_url: base,
                    ..Default::default()
                },
                vec![json!({"role":"user","content":"hello"})],
            );
            let mut failed = false;
            while let Ok(e) = task.rx.recv_timeout(Duration::from_secs(5)) {
                match e {
                    ChatEvent::Error(_) => {
                        failed = true;
                        break;
                    }
                    ChatEvent::Done => panic!("failed HTTP request reported Done"),
                    _ => (),
                }
            }
            assert!(failed);
            let _ = server.join();
        }
    }
}
