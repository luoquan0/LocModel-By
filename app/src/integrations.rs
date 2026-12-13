//! Optional backends with real requests and persistent, local artifacts.
//! A backend being configured is not a claim that its models or nodes are installed.
mod backend;
mod h3;
mod imports;
mod local_image;
mod mcp_stdio;
mod media_server;
mod workflow;

use egui::{Color32, RichText};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver},
    Arc,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionConfig {
    pub base_url: String,
    #[serde(skip)]
    pub api_key: String,
    pub protocol: String,
    pub model: String,
}

#[derive(Clone)]
pub struct McpConfig {
    pub url: String,
    pub token: String,
    pub session: Option<String>,
    pub protocol: String,
    pub tools: Vec<Value>,
    pub stdio: Option<Arc<mcp_stdio::StdioConnection>>,
}

pub fn call_mcp_tool(config: &McpConfig, name: &str, arguments: Value) -> Result<Value, String> {
    let tool = config
        .tools
        .iter()
        .enumerate()
        .find(|(i, t)| mcp_function_name(*i, t["name"].as_str().unwrap_or_default()) == name)
        .map(|(_, t)| t)
        .ok_or("未知 MCP 工具，请重新连接。")?;
    if !arguments.is_object() {
        return Err("MCP 工具参数必须是 JSON 对象。".into());
    }
    if let Some(connection) = &config.stdio {
        return connection.request(
            "tools/call",
            serde_json::json!({"name":tool["name"],"arguments":arguments}),
            std::time::Duration::from_secs(90),
        );
    }
    let (value, _) = backend::mcp_request(
        &config.url,
        &config.token,
        config.session.as_deref(),
        &config.protocol,
        serde_json::json!({"jsonrpc":"2.0","id":1001,"method":"tools/call","params":{"name":tool["name"],"arguments":arguments}}),
    )?;
    Ok(value)
}

fn mcp_function_name(index: usize, name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    format!("mcp_{index}_{safe}")
}
impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8080/v1".into(),
            api_key: String::new(),
            protocol: "openai".into(),
            model: String::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    local_image: local_image::ImageSettings,
    h3: h3::VideoSettings,
    h3_enabled: bool,
    image_provider: String,
    image_api_url: String,
    image_api_model: String,
    image_api_size: String,
    #[serde(skip)]
    image_api_key: String,
    a1111_url: String,
    checkpoint: String,
    comfy_url: String,
    mcp_url: String,
    mcp_transport: String,
    mcp_command: String,
    mcp_args: String,
    #[serde(skip)]
    mcp_env: HashMap<String, String>,
    #[serde(skip)]
    mcp_token: String,
    connection: ConnectionConfig,
    prompt: String,
    negative: String,
    width: u32,
    height: u32,
    steps: u32,
    cfg: f64,
    seed: i64,
    batch: u32,
    denoise: f64,
    lora: String,
    lora_enabled: bool,
    lora_strength: f64,
    workflow: String,
    enabled_skills: Vec<String>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            h3: h3::VideoSettings::default(),
            local_image: Default::default(),
            h3_enabled: false,
            image_provider: "a1111".into(),
            image_api_url: "http://127.0.0.1:8080/v1".into(),
            image_api_model: String::new(),
            image_api_size: "1024x1024".into(),
            image_api_key: String::new(),
            a1111_url: "http://127.0.0.1:7860".into(),
            checkpoint: String::new(),
            comfy_url: "http://127.0.0.1:8188".into(),
            mcp_url: "http://127.0.0.1:8000/mcp".into(),
            mcp_transport: "http".into(),
            mcp_command: String::new(),
            mcp_args: "[]".into(),
            mcp_env: HashMap::new(),
            mcp_token: String::new(),
            connection: ConnectionConfig::default(),
            prompt: String::new(),
            negative: String::new(),
            width: 768,
            height: 768,
            steps: 24,
            cfg: 7.0,
            seed: -1,
            batch: 1,
            denoise: 0.65,
            lora: String::new(),
            lora_enabled: false,
            lora_strength: 0.8,
            workflow: String::new(),
            enabled_skills: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Artifact {
    id: String,
    file: String,
    prompt: String,
    backend: String,
    created: String,
    #[serde(default)]
    favorite: bool,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    metadata: Value,
}

enum Event {
    Status(String),
    Done(String),
    Error(String),
    Artifacts(Vec<Artifact>),
    Models(Vec<String>),
    ImageModels(Vec<String>),
    McpTools {
        session: Option<String>,
        protocol: String,
        tools: Vec<Value>,
    },
    StdioTools {
        connection: Arc<mcp_stdio::StdioConnection>,
        tools: Vec<Value>,
    },
    Json(Value),
    Workflow(Value),
    CancelTarget(CancelTarget),
    Uploads(Vec<Value>),
}

#[derive(Clone)]
enum CancelTarget {
    A1111(String),
    Comfy(String, String),
}

pub struct Integrations {
    data_dir: PathBuf,
    config: Config,
    history: Vec<Artifact>,
    rx: Option<Receiver<Event>>,
    cancel_rx: Option<Receiver<Result<String, String>>>,
    cancel_target: Option<CancelTarget>,
    cancel: Arc<AtomicBool>,
    status: String,
    error: bool,
    references: Vec<PathBuf>,
    models: Vec<String>,
    image_models: Vec<String>,
    mcp_session: Option<String>,
    mcp_protocol: String,
    mcp_tools: Vec<Value>,
    stdio: Option<Arc<mcp_stdio::StdioConnection>>,
    imported_servers: Vec<(String, String, Vec<String>, HashMap<String, String>)>,
    selected_tool: String,
    tool_args: String,
    response: String,
    textures: HashMap<String, egui::TextureHandle>,
    gallery_filter: String,
    favorites_only: bool,
    selected_artifact: Option<String>,
    player: Option<media_server::MediaServer>,
    skill_content: String,
    skill_to_remove: Option<PathBuf>,
    github_url: String,
    uploaded_files: Vec<String>,
    dirty: bool,
}

impl Integrations {
    pub fn disconnect_mcp(&mut self) {
        if let Some(connection) = self.stdio.take() {
            connection.terminate();
        }
        self.mcp_tools.clear();
        self.mcp_session = None;
    }
    pub fn shutdown(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.disconnect_mcp();
        if let Some(mut player) = self.player.take() {
            player.shutdown();
        }
    }
    pub fn is_busy(&self) -> bool {
        self.rx.is_some() || self.cancel_rx.is_some()
    }
    pub fn new(data_dir: PathBuf) -> Self {
        let config: Config = read_json(&data_dir.join("integrations.json")).unwrap_or_default();
        let mut history: Vec<Artifact> =
            read_json(&data_dir.join("artifacts.json")).unwrap_or_default();
        backend::scan_artifacts(&data_dir, &mut history);
        Self {
            data_dir,
            config,
            history,
            rx: None,
            cancel_rx: None,
            cancel_target: None,
            cancel: Arc::new(AtomicBool::new(false)),
            status: "配置本地服务后即可开始。模型和工作流在你的电脑上运行。".into(),
            error: false,
            references: Vec::new(),
            models: Vec::new(),
            image_models: Vec::new(),
            mcp_session: None,
            mcp_protocol: "2025-03-26".into(),
            mcp_tools: Vec::new(),
            stdio: None,
            imported_servers: Vec::new(),
            selected_tool: String::new(),
            tool_args: "{}".into(),
            response: String::new(),
            textures: HashMap::new(),
            gallery_filter: String::new(),
            favorites_only: false,
            selected_artifact: None,
            player: None,
            skill_content: String::new(),
            skill_to_remove: None,
            github_url: String::new(),
            uploaded_files: Vec::new(),
            dirty: false,
        }
    }

    pub fn connection_config(&self) -> ConnectionConfig {
        self.config.connection.clone()
    }
    pub fn mcp_config(&self) -> McpConfig {
        McpConfig {
            url: self.config.mcp_url.clone(),
            token: self.config.mcp_token.clone(),
            session: self.mcp_session.clone(),
            protocol: self.mcp_protocol.clone(),
            tools: self.mcp_tools.clone(),
            stdio: self.stdio.clone(),
        }
    }
    pub fn mcp_tools(&self) -> Vec<Value> {
        self.mcp_tools.iter().enumerate().map(|(i,t)| serde_json::json!({"type":"function","function":{"name":mcp_function_name(i,t["name"].as_str().unwrap_or_default()),"description":t["description"].as_str().unwrap_or("MCP tool"),"parameters":t.get("inputSchema").cloned().unwrap_or_else(||serde_json::json!({"type":"object","properties":{}}))}})).collect()
    }
    pub fn skill_context(&self) -> String {
        let root = self.data_dir.join("skills");
        let Ok(canonical_root) = root.canonicalize() else {
            return String::new();
        };
        let mut context = String::new();
        for name in &self.config.enabled_skills {
            if name.contains('/') || name.contains('\\') || name == ".." {
                continue;
            }
            let Ok(path) = root.join(name).join("SKILL.md").canonicalize() else {
                continue;
            };
            if !path.starts_with(&canonical_root) {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(path) {
                if context.len() + content.len() <= 128 * 1024 {
                    context.push_str(&format!("\n\n--- 用户启用的技能：{name} ---\n{content}"));
                }
            }
        }
        context
    }
    pub fn save_connection(&mut self, config: ConnectionConfig) {
        self.config.connection = config;
        self.persist();
    }

    fn persist(&mut self) {
        if let Err(e) = write_json(&self.data_dir.join("integrations.json"), &self.config)
            .and_then(|_| write_json(&self.data_dir.join("artifacts.json"), &self.history))
        {
            self.status = format!("保存失败：{e}");
            self.error = true;
        }
        self.dirty = false;
    }

    fn run<F>(&mut self, label: &str, job: F)
    where
        F: FnOnce(mpsc::Sender<Event>, Arc<AtomicBool>) -> Result<(), String> + Send + 'static,
    {
        if self.is_busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.rx = Some(rx);
        self.cancel_target = None;
        self.status = label.into();
        self.error = false;
        std::thread::spawn(move || {
            if let Err(e) = job(tx.clone(), cancel) {
                let _ = tx.send(Event::Error(e));
            }
        });
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(receiver) = &self.rx {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for event in events {
            match event {
                Event::Status(s) => self.status = s,
                Event::Done(s) => {
                    self.status = s;
                    self.rx = None;
                }
                Event::Error(s) => {
                    self.status = s.chars().take(2400).collect();
                    self.error = true;
                    self.rx = None;
                }
                Event::Artifacts(items) => {
                    self.status = format!("已完成，{} 个作品已保存到本地作品库。", items.len());
                    self.selected_artifact = items.first().map(|a| a.id.clone());
                    self.history.extend(items);
                    self.rx = None;
                    self.persist();
                }
                Event::Models(models) => {
                    self.status = format!("连接成功，服务返回 {} 个模型。", models.len());
                    self.models = models;
                    self.rx = None;
                }
                Event::ImageModels(models) => {
                    self.image_models = models;
                    self.rx = None;
                }
                Event::McpTools {
                    session,
                    protocol,
                    tools,
                } => {
                    self.status = format!("MCP 初始化成功，发现 {} 个工具。", tools.len());
                    self.selected_tool = tools
                        .first()
                        .and_then(|t| t["name"].as_str())
                        .unwrap_or_default()
                        .into();
                    self.mcp_tools = tools;
                    self.stdio = None;
                    self.mcp_session = session;
                    self.mcp_protocol = protocol;
                    self.rx = None;
                }
                Event::StdioTools { connection, tools } => {
                    self.status = format!("本机 MCP 已连接，发现 {} 个工具。", tools.len());
                    self.selected_tool = tools
                        .first()
                        .and_then(|t| t["name"].as_str())
                        .unwrap_or_default()
                        .into();
                    self.mcp_tools = tools;
                    self.stdio = Some(connection);
                    self.rx = None;
                }
                Event::Json(value) => {
                    self.response = serde_json::to_string_pretty(&value).unwrap_or_default();
                    self.status = "请求完成。".into();
                    self.rx = None;
                }
                Event::Workflow(value) => {
                    self.config.workflow = serde_json::to_string_pretty(&value).unwrap_or_default();
                    self.dirty = true;
                    self.status =
                        "已按后端节点定义转换为 API 工作流，请检查输入参数后运行。".into();
                    self.error = false;
                    self.rx = None;
                }
                Event::CancelTarget(target) => self.cancel_target = Some(target),
                Event::Uploads(values) => {
                    for value in &values {
                        if let Some(name) = value["name"].as_str() {
                            let folder = value["subfolder"].as_str().unwrap_or("");
                            self.uploaded_files.push(if folder.is_empty() {
                                name.to_owned()
                            } else {
                                format!("{folder}/{name}")
                            });
                        }
                    }
                    self.response = serde_json::to_string_pretty(&values).unwrap_or_default();
                    self.status =
                        format!("已上传 {} 个素材，可在下面的素材节点中选择。", values.len());
                    self.rx = None;
                }
            }
            ctx.request_repaint();
        }
        if disconnected && self.rx.is_some() {
            self.rx = None;
            self.error = true;
            self.status = "后台任务意外结束，请重试。".into();
        }
        if let Some(receiver) = &self.cancel_rx {
            match receiver.try_recv() {
                Ok(result) => {
                    match result {
                        Ok(message) => {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.cancel_target = None;
                            self.status = message;
                            self.error = false;
                        }
                        Err(error) => {
                            self.status = error;
                            self.error = true;
                        }
                    }
                    self.cancel_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.cancel_rx = None;
                    self.status = "停止请求意外结束；后端任务状态尚未确认。".into();
                    self.error = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.rx.is_none() && !self.cancel.load(Ordering::Relaxed) {
            self.cancel_target = None;
        }
        if self.rx.is_some() || self.cancel_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, section: &str) {
        self.poll(ctx);
        ui.horizontal_wrapped(|ui| {
            if self.rx.is_some() {
                ui.spinner();
            }
            ui.label(RichText::new(&self.status).color(if self.error {
                Color32::from_rgb(185, 55, 55)
            } else {
                Color32::from_rgb(84, 107, 129)
            }));
            if self.rx.is_some() && ui.small_button("取消等待").clicked() {
                self.cancel.store(true, Ordering::Relaxed);
                self.status = "已请求取消；已提交的后端任务可能仍在执行。".into();
            }
            if let Some(target) = self.cancel_target.clone() {
                let label = match &target {
                    CancelTarget::A1111(_) => "停止后端当前生成",
                    CancelTarget::Comfy(_, _) => "停止此工作流",
                };
                let response = ui.add_enabled(self.cancel_rx.is_none(), egui::Button::new(label));
                let clicked = response.clicked();
                response.on_hover_text(
                    "A1111 的停止接口作用于后端当前任务；ComfyUI 按本任务 ID 取消队列和执行。",
                );
                if clicked {
                    // Stop dispatching additional references before the backend responds.
                    self.cancel.store(true, Ordering::Relaxed);
                    let (tx, rx) = mpsc::channel();
                    self.cancel_rx = Some(rx);
                    std::thread::spawn(move || {
                        let _ = tx.send(backend::cancel_job(target));
                    });
                    self.status = "正在请求后端停止任务…".into();
                }
            }
        });
        ui.add_space(12.0);
        match section {
            "media" => self.media_ui(ui, ctx),
            "workflows" => self.workflows_ui(ui),
            "connections" => self.connections_ui(ui),
            "skills" => self.skills_ui(ui),
            "gallery" => self.gallery_ui(ui, ctx),
            _ => {
                ui.label("未选择工作区。");
            }
        }
        if self.dirty && ui.button("保存此页设置").clicked() {
            self.persist();
            if !self.error {
                self.status = "设置已保存；密钥只保留在当前会话。".into();
            }
        }
    }

    fn media_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal_wrapped(|ui| {
            self.dirty |= ui
                .selectable_value(
                    &mut self.config.image_provider,
                    "local".into(),
                    "本地 Krea 2 / MOSS",
                )
                .changed();
            self.dirty |= ui
                .selectable_value(
                    &mut self.config.image_provider,
                    "a1111".into(),
                    "A1111 / Forge",
                )
                .changed();
            self.dirty |= ui
                .selectable_value(
                    &mut self.config.image_provider,
                    "openai".into(),
                    "兼容图片 API",
                )
                .changed();
        });
        if self.config.image_provider == "local" {
            self.local_image_ui(ui, ctx);
            return;
        }
        if self.config.image_provider == "openai" {
            ui.horizontal_wrapped(|ui| {
                ui.label("模型预设");
                for (label, id, steps) in [
                    ("Krea 2 Turbo", "krea-2-turbo", 8),
                    ("MOSS-Image", "MOSS-Image", 30),
                ] {
                    if ui
                        .button(label)
                        .on_hover_text("填入兼容服务的模型 ID，可按服务端实际名称调整")
                        .clicked()
                    {
                        self.config.image_provider = "openai".into();
                        self.config.image_api_model = id.into();
                        self.config.steps = steps;
                        self.dirty = true;
                    }
                }
                ui.weak("需服务端已部署对应模型");
            });
        }
        ui.add_space(10.0);
        if self.config.image_provider == "openai" {
            self.image_api_ui(ui, ctx);
            return;
        }
        card(
            ui,
            "图像创作",
            "连接 A1111 / Forge 的兼容 API。文字生成或参考图重绘，输出自动进入作品库。",
            |ui| {
                self.dirty |= field(ui, "服务地址", &mut self.config.a1111_url);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.rx.is_none(), egui::Button::new("测试连接"))
                        .clicked()
                    {
                        let url = self.config.a1111_url.clone();
                        self.run("正在读取图像后端…", move |tx, _| {
                            let value = backend::get_json(&url, "/sdapi/v1/options")?;
                            let _ = tx.send(Event::Status(format!(
                                "图像服务已连接，模型：{}",
                                value["sd_model_checkpoint"]
                                    .as_str()
                                    .unwrap_or("由服务端选择")
                            )));
                            let models = backend::get_json(&url, "/sdapi/v1/sd-models")?
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|v| v["title"].as_str().map(str::to_owned))
                                .collect();
                            let _ = tx.send(Event::ImageModels(models));
                            Ok(())
                        });
                    }
                    ui.weak("服务需要启用 --api；测试连接可读取后端模型列表。");
                });
                self.dirty |= field(ui, "生成模型", &mut self.config.checkpoint);
                if !self.image_models.is_empty() {
                    egui::ComboBox::from_id_salt("image_models")
                        .selected_text(if self.config.checkpoint.is_empty() {
                            "使用后端当前模型"
                        } else {
                            &self.config.checkpoint
                        })
                        .show_ui(ui, |ui| {
                            self.dirty |= ui
                                .selectable_value(
                                    &mut self.config.checkpoint,
                                    String::new(),
                                    "使用后端当前模型",
                                )
                                .changed();
                            for model in &self.image_models {
                                self.dirty |= ui
                                    .selectable_value(
                                        &mut self.config.checkpoint,
                                        model.clone(),
                                        model,
                                    )
                                    .changed();
                            }
                        });
                }
                ui.add_space(10.0);
                ui.label("描述你想创作的画面");
                self.dirty |= ui
                    .add(
                        egui::TextEdit::multiline(&mut self.config.prompt)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY)
                            .hint_text("主体、构图、光线、材质与风格…"),
                    )
                    .changed();
                self.dirty |= field(ui, "反向提示", &mut self.config.negative);
                self.dirty |= field(ui, "LoRA", &mut self.config.lora);
                ui.horizontal(|ui| {
                    self.dirty |= ui
                        .checkbox(&mut self.config.lora_enabled, "启用 LoRA")
                        .changed();
                    ui.label("权重");
                    self.dirty |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.lora_strength)
                                .range(-2.0..=2.0)
                                .speed(0.05),
                        )
                        .changed();
                });
                ui.weak("填写后端已安装的 LoRA 名称；启用后会加入 <lora:名称:权重>。");
                ui.horizontal_wrapped(|ui| {
                    ui.label("宽");
                    self.dirty |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.width)
                                .range(128..=4096)
                                .speed(64),
                        )
                        .changed();
                    ui.label("高");
                    self.dirty |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.height)
                                .range(128..=4096)
                                .speed(64),
                        )
                        .changed();
                    ui.label("步数");
                    self.dirty |= ui
                        .add(egui::DragValue::new(&mut self.config.steps).range(1..=150))
                        .changed();
                    ui.label("CFG");
                    self.dirty |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.cfg)
                                .range(1.0..=30.0)
                                .speed(0.1),
                        )
                        .changed();
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("种子");
                    self.dirty |= ui
                        .add(egui::DragValue::new(&mut self.config.seed).range(-1..=i64::MAX))
                        .changed();
                    ui.label("批量");
                    self.dirty |= ui
                        .add(egui::DragValue::new(&mut self.config.batch).range(1..=20))
                        .changed();
                    ui.label("重绘幅度");
                    self.dirty |= ui
                        .add(egui::Slider::new(&mut self.config.denoise, 0.0..=1.0))
                        .changed();
                });
                ui.horizontal(|ui| {
                    if ui.button("添加参考图").clicked() {
                        if let Some(files) = rfd::FileDialog::new()
                            .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
                            .pick_files()
                        {
                            self.references.extend(files);
                        }
                    }
                    if !self.references.is_empty() && ui.button("清空参考图").clicked() {
                        self.references.clear();
                    }
                    ui.weak("多张参考图按顺序分别重绘，每张均应用批量参数。");
                });
                for (i, path) in self.references.iter().enumerate() {
                    ui.label(
                        RichText::new(format!(
                            "参考图 {} · {}",
                            i + 1,
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ))
                        .small(),
                    );
                }
                ui.add_space(8.0);
                let action = if self.references.is_empty() {
                    "生成图像"
                } else {
                    "开始参考图重绘"
                };
                if ui
                    .add_enabled(
                        self.rx.is_none() && !self.config.prompt.trim().is_empty(),
                        egui::Button::new(action).min_size(egui::vec2(130.0, 36.0)),
                    )
                    .clicked()
                {
                    self.persist();
                    let config = self.config.clone();
                    let refs = self.references.clone();
                    let dir = self.data_dir.clone();
                    self.run(
                        "已提交图像任务，等待后端返回…",
                        move |tx, cancel| backend::generate_images(config, refs, dir, tx, cancel),
                    );
                }
            },
        );
        if let Some(id) = self.selected_artifact.clone() {
            self.artifact_preview(ui, ctx, &id);
        }
    }

    fn image_api_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        card(ui,"图片 API 创作","调用兼容 /images/generations 的服务。生成请求会发送到填写的服务，费用由服务提供方决定。",|ui|{
            self.dirty|=field(ui,"API 基础地址",&mut self.config.image_api_url);
            ui.horizontal(|ui|{ui.label("API Key");ui.add(egui::TextEdit::singleline(&mut self.config.image_api_key).password(true).desired_width(360.0).hint_text("只保留在当前会话"));});
            self.dirty|=field(ui,"图片模型 ID",&mut self.config.image_api_model);
            self.dirty|=field(ui,"尺寸",&mut self.config.image_api_size);ui.weak("例如 1024x1024、1536x1024、1024x1536 或 auto；以服务支持范围为准。");
            ui.label("画面描述");self.dirty|=ui.add(egui::TextEdit::multiline(&mut self.config.prompt).desired_rows(5).desired_width(f32::INFINITY)).changed();
            ui.horizontal(|ui|{ui.label("数量");self.dirty|=ui.add(egui::DragValue::new(&mut self.config.batch).range(1..=20)).changed();});
            ui.weak("返回的 base64 图像自动保存到作品库；URL 结果仅展示链接，由你决定打开，不自动从其他域名下载。");
            if ui.add_enabled(self.rx.is_none()&&!self.config.prompt.trim().is_empty()&&!self.config.image_api_model.trim().is_empty(),egui::Button::new("发送生成请求").min_size(egui::vec2(140.0,36.0))).clicked(){
                let config=self.config.clone();let dir=self.data_dir.clone();self.persist();self.run("图片请求已提交，等待服务返回…",move|tx,cancel|backend::generate_compatible_images(config,dir,tx,cancel));
            }
            if !self.response.is_empty(){ui.collapsing("最近服务响应",|ui|{ui.monospace(&self.response);if let Ok(value)=serde_json::from_str::<Value>(&self.response){if let Some(urls)=value["urls"].as_array(){for url in urls.iter().filter_map(Value::as_str){ui.hyperlink_to("打开服务返回的图片链接",url);}}}});}
        });
        if let Some(id) = self.selected_artifact.clone() {
            self.artifact_preview(ui, ctx, &id);
        }
    }

    fn workflows_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            self.dirty |= ui
                .selectable_value(&mut self.config.h3_enabled, false, "ComfyUI 工作流")
                .changed();
            self.dirty |= ui
                .selectable_value(&mut self.config.h3_enabled, true, "MiniMax H3 · 有声视频")
                .changed();
        });
        if self.config.h3_enabled {
            self.h3_ui(ui);
            return;
        }
        card(ui, "ComfyUI 工作流", "导入 API 格式工作流，可运行生图、视频、对口型和多参考图流程。需要服务端安装对应模型与节点。", |ui| {
            self.dirty |= field(ui, "ComfyUI 地址", &mut self.config.comfy_url);
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(self.rx.is_none(), egui::Button::new("检查后端与节点")).clicked() {
                    let url = self.config.comfy_url.clone(); let workflow = self.config.workflow.clone();
                    self.run("正在检查 ComfyUI…", move |tx, _| {
                        let stats = backend::get_json(&url, "/system_stats")?;
                        let nodes = backend::get_json(&url, "/object_info")?;
                        let mut message = format!("ComfyUI 已连接，{} 类可用节点。", nodes.as_object().map(|o| o.len()).unwrap_or(0));
                        if !workflow.trim().is_empty() {
                            let graph = backend::parse_workflow(&workflow)?;
                            let missing: Vec<_> = graph.as_object().unwrap().values().filter_map(|v| v["class_type"].as_str()).filter(|name| nodes.get(*name).is_none()).collect();
                            if !missing.is_empty() { return Err(format!("工作流缺少节点：{}", missing.join("、"))); }
                            message.push_str(" 工作流节点检查通过。");
                        }
                        if let Some(v) = stats["system"]["comfyui_version"].as_str() { message.push_str(&format!(" 版本 {v}")); }
                        let _ = tx.send(Event::Done(message)); Ok(())
                    });
                }
                if ui.button("导入工作流 JSON").clicked() {
                    if let Some(path) = rfd::FileDialog::new().add_filter("API workflow", &["json"]).pick_file() {
                        match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e|e.to_string()).map(|v| serde_json::to_string_pretty(&v).unwrap_or(s))) {
                            Ok(s) => { self.config.workflow = s; self.dirty = true; self.status = "已导入 API 工作流，可编辑节点输入后运行。".into(); self.error = false; },
                            Err(e) => { self.status = e; self.error = true; },
                        }
                    }
                }
                if ui.add_enabled(self.rx.is_none(), egui::Button::new("上传参考素材")).clicked() {
                    if let Some(paths) = rfd::FileDialog::new().add_filter("参考素材", &["png", "jpg", "jpeg", "webp", "mp4", "wav", "mp3"]).pick_files() {
                        let url = self.config.comfy_url.clone();
                        self.run("正在上传参考素材到 ComfyUI…", move |tx, cancel| {
                            let mut values=Vec::new();for path in paths{if cancel.load(Ordering::Relaxed){break;}values.push(backend::upload_comfy(&url,&path)?);}
                            let _ = tx.send(Event::Uploads(values)); Ok(())
                        });
                    }
                }
            });
            if ui.add_enabled(self.rx.is_none()&&!self.config.workflow.is_empty(),egui::Button::new("将前端工作流转换为 API 格式")).clicked(){
                let text=self.config.workflow.clone();let url=self.config.comfy_url.clone();self.run("正在读取节点定义并转换工作流…",move|tx,_|{
                    let graph:Value=serde_json::from_str(&text).map_err(|e|e.to_string())?;
                    let converted=if graph.get("nodes").is_some(){workflow::convert_frontend(&graph,&backend::get_json(&url,"/object_info")?)?}else{backend::parse_workflow(&text)?};
                    let _=tx.send(Event::Workflow(converted));Ok(())
                });
            }
            ui.weak("支持常见前端 JSON 转换；自定义控件、旁路或缺少节点定义时会说明原因，不会猜测参数。也可在 ComfyUI 导出 API 格式。上传返回的 name 可填入素材节点。");
            self.dirty |= workflow_controls(ui,&mut self.config.workflow,&self.uploaded_files);
            ui.collapsing("高级 · 工作流 JSON",|ui|{self.dirty |= ui.add(egui::TextEdit::multiline(&mut self.config.workflow).code_editor().desired_rows(15).desired_width(f32::INFINITY).hint_text("{\n  \"3\": { \"class_type\": \"KSampler\", \"inputs\": { ... } }\n}")).changed();});
            if ui.add_enabled(self.rx.is_none() && !self.config.workflow.is_empty(), egui::Button::new("运行工作流").min_size(egui::vec2(130.0, 36.0))).clicked() {
                let url = self.config.comfy_url.clone(); let workflow = self.config.workflow.clone(); let dir = self.data_dir.clone();
                self.persist();
                self.run("正在提交工作流…", move |tx, cancel| backend::run_workflow(url, workflow, dir, tx, cancel));
            }
            if !self.response.is_empty() { ui.separator(); ui.label("服务响应"); egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| { ui.monospace(&self.response); }); }
        });
    }

    fn connections_ui(&mut self, ui: &mut egui::Ui) {
        card(ui, "模型 API", "连接 OpenAI 兼容、Responses 或 Anthropic 接口。对话页可选择此连接。密钥只保留在当前会话。", |ui| {
            self.dirty |= field(ui, "API 基础地址", &mut self.config.connection.base_url);
            ui.horizontal(|ui| {
                ui.label("协议");
                for (value, title) in [("openai", "Chat Completions"), ("responses", "Responses"), ("anthropic", "Anthropic")] {
                    self.dirty |= ui.selectable_value(&mut self.config.connection.protocol, value.into(), title).changed();
                }
            });
            ui.horizontal(|ui| { ui.label("API Key"); ui.add(egui::TextEdit::singleline(&mut self.config.connection.api_key).password(true).desired_width(360.0).hint_text("本地服务可留空")); });
            self.dirty |= field(ui, "模型 ID", &mut self.config.connection.model);
            if ui.add_enabled(self.rx.is_none(), egui::Button::new("测试连接 / 获取模型")).clicked() {
                let conn = self.config.connection.clone();
                self.run("正在连接模型服务…", move |tx, _| { let _ = tx.send(Event::Models(backend::list_models(&conn)?)); Ok(()) });
            }
            if !self.models.is_empty() {
                egui::ComboBox::from_id_salt("remote_models").selected_text(if self.config.connection.model.is_empty() { "选择模型" } else { &self.config.connection.model }).show_ui(ui, |ui| {
                    for m in &self.models { self.dirty |= ui.selectable_value(&mut self.config.connection.model, m.clone(), m).changed(); }
                });
            }
        });
        card(
            ui,
            "MCP 工具连接",
            "连接 HTTP 服务或本机 stdio 程序。工具可手动使用，也可在 Agent 中逐次确认后调用。",
            |ui| {
                ui.horizontal(|ui| {
                    for (transport, label) in
                        [("http", "Streamable HTTP"), ("stdio", "本机程序 · stdio")]
                    {
                        if ui
                            .selectable_value(
                                &mut self.config.mcp_transport,
                                transport.into(),
                                label,
                            )
                            .changed()
                        {
                            self.dirty = true;
                            self.disconnect_mcp();
                        }
                    }
                    if (!self.mcp_tools.is_empty() || self.stdio.is_some())
                        && ui.button("断开连接").clicked()
                    {
                        self.disconnect_mcp();
                        self.status = "MCP 已断开。".into();
                    }
                });
                if self.config.mcp_transport == "stdio" {
                    self.dirty |= field(ui, "可执行程序", &mut self.config.mcp_command);
                    ui.horizontal(|ui| {
                        if ui.button("选择程序").clicked() {
                            if let Some(path) = rfd::FileDialog::new().pick_file() {
                                self.config.mcp_command = path.to_string_lossy().into();
                                self.dirty = true;
                            }
                        }
                        if ui.button("导入 MCP 配置 JSON").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("MCP config", &["json"])
                                .pick_file()
                            {
                                match std::fs::read_to_string(path)
                                    .map_err(|e| e.to_string())
                                    .and_then(|s| mcp_stdio::parse_desktop_config(&s))
                                {
                                    Ok(servers) => {
                                        self.imported_servers = servers;
                                        self.status =
                                            "选择下面的服务后点击连接；导入没有启动程序。".into();
                                        self.error = false;
                                    }
                                    Err(e) => {
                                        self.status = e;
                                        self.error = true;
                                    }
                                }
                            }
                        }
                    });
                    for (name, command, args, env) in self.imported_servers.clone() {
                        if ui.button(format!("使用配置：{name}")).clicked() {
                            self.config.mcp_command = command;
                            self.config.mcp_args =
                                serde_json::to_string(&args).unwrap_or("[]".into());
                            self.config.mcp_env = env;
                            self.dirty = true;
                        }
                    }
                    ui.label("参数数组 JSON");
                    ui.add(
                        egui::TextEdit::multiline(&mut self.config.mcp_args)
                            .code_editor()
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.weak("示例程序 node.exe，参数 [\"C:/mcp/server.js\"]。直接启动程序，不通过 shell；配置中的环境变量只保留在当前会话。");
                    if ui
                        .add_enabled(self.rx.is_none(), egui::Button::new("启动本机服务并连接"))
                        .clicked()
                    {
                        let command = self.config.mcp_command.clone();
                        let args = self.config.mcp_args.clone();
                        let env = self.config.mcp_env.clone();
                        self.run("正在启动本机 MCP…", move |tx, _| {
                            let args: Vec<String> = serde_json::from_str(&args)
                                .map_err(|e| format!("参数必须是字符串数组：{e}"))?;
                            let (connection, tools) =
                                mcp_stdio::StdioConnection::connect(&command, &args, &env)?;
                            let _ = tx.send(Event::StdioTools { connection, tools });
                            Ok(())
                        });
                    }
                } else {
                    if field(ui, "MCP URL", &mut self.config.mcp_url) {
                        self.dirty = true;
                        self.mcp_session = None;
                        self.mcp_tools.clear();
                    }
                    ui.horizontal(|ui| {
                        ui.label("访问令牌");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.config.mcp_token)
                                .password(true)
                                .desired_width(360.0),
                        );
                    });
                    if ui
                        .add_enabled(self.rx.is_none(), egui::Button::new("连接并发现工具"))
                        .clicked()
                    {
                        let url = self.config.mcp_url.clone();
                        let token = self.config.mcp_token.clone();
                        self.run("正在初始化 MCP…", move |tx, _| {
                            backend::connect_mcp(url, token, tx)
                        });
                    }
                }
                if !self.mcp_tools.is_empty() {
                    ui.add_space(8.0);
                    egui::ComboBox::from_id_salt("mcp_tools")
                        .selected_text(&self.selected_tool)
                        .show_ui(ui, |ui| {
                            for tool in &self.mcp_tools {
                                if let Some(name) = tool["name"].as_str() {
                                    ui.selectable_value(&mut self.selected_tool, name.into(), name);
                                }
                            }
                        });
                    if let Some(tool) = self
                        .mcp_tools
                        .iter()
                        .find(|t| t["name"].as_str() == Some(&self.selected_tool))
                    {
                        ui.label(tool["description"].as_str().unwrap_or(""));
                        ui.collapsing("输入格式", |ui| {
                            ui.monospace(
                                serde_json::to_string_pretty(&tool["inputSchema"])
                                    .unwrap_or_default(),
                            );
                        });
                    }
                    ui.label("工具参数 JSON");
                    ui.add(
                        egui::TextEdit::multiline(&mut self.tool_args)
                            .code_editor()
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
                    ui.weak("点击运行会调用该工具；请先查看说明及参数。工具可能修改文件或调用外部服务。");
                    if ui
                        .add_enabled(self.rx.is_none(), egui::Button::new("运行所选工具"))
                        .clicked()
                    {
                        let url = self.config.mcp_url.clone();
                        let token = self.config.mcp_token.clone();
                        let session = self.mcp_session.clone();
                        let protocol = self.mcp_protocol.clone();
                        let name = self.selected_tool.clone();
                        let args = self.tool_args.clone();
                        let stdio = self.stdio.clone();
                        self.run("正在调用 MCP 工具…", move |tx, _| {
                        let arguments: Value = serde_json::from_str(&args).map_err(|e| format!("参数不是有效 JSON：{e}"))?;
                        if !arguments.is_object() { return Err("工具参数必须是 JSON 对象。".into()); }
                        let value=if let Some(connection)=stdio { connection.request("tools/call",serde_json::json!({"name":name,"arguments":arguments}),std::time::Duration::from_secs(90))? }
                            else {backend::mcp_request(&url, &token, session.as_deref(), &protocol, serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":name,"arguments":arguments}}))?.0};
                        let _ = tx.send(Event::Json(value)); Ok(())
                    });
                    }
                }
                if !self.response.is_empty() {
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            ui.monospace(&self.response);
                        });
                }
            },
        );
    }

    fn gallery_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.gallery_filter)
                    .hint_text("搜索提示词、标签或来源"),
            );
            ui.checkbox(&mut self.favorites_only, "只看收藏");
            ui.weak(format!("{} 个本地作品", self.history.len()));
            if ui.button("刷新作品目录").clicked() {
                backend::scan_artifacts(&self.data_dir, &mut self.history);
                self.persist();
            }
        });
        ui.add_space(10.0);
        let query = self.gallery_filter.to_lowercase();
        let items: Vec<Artifact> = self
            .history
            .iter()
            .rev()
            .filter(|a| {
                (!self.favorites_only || a.favorite)
                    && format!("{} {} {}", a.prompt, a.tags, a.backend)
                        .to_lowercase()
                        .contains(&query)
            })
            .cloned()
            .collect();
        if items.is_empty() {
            ui.add_space(30.0);
            ui.label(RichText::new("作品会出现在这里").size(22.0));
            ui.weak("完成图像生成或工作流后，作品与生成参数会保存在本地。");
        }
        for item in items {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.selected_artifact.as_deref() == Some(&item.id),
                            format!(
                                "{}  {}",
                                if item.favorite { "★" } else { "◇" },
                                item.created
                            ),
                        )
                        .clicked()
                    {
                        self.selected_artifact = Some(item.id.clone());
                    }
                    ui.weak(&item.backend);
                    if ui
                        .small_button(if item.favorite {
                            "取消收藏"
                        } else {
                            "收藏"
                        })
                        .clicked()
                    {
                        if let Some(a) = self.history.iter_mut().find(|a| a.id == item.id) {
                            a.favorite = !a.favorite;
                        }
                        self.persist();
                    }
                });
                ui.label(if item.prompt.is_empty() {
                    "ComfyUI 工作流输出"
                } else {
                    &item.prompt
                });
                ui.weak(&item.file);
            });
        }
        if let Some(id) = self.selected_artifact.clone() {
            self.artifact_preview(ui, ctx, &id);
        }
    }

    fn artifact_preview(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, id: &str) {
        let Some(item) = self.history.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        if !backend::safe_artifact_name(&item.file) {
            ui.colored_label(Color32::RED, "作品路径不合法。");
            return;
        }
        let path = self.data_dir.join("artifacts").join(&item.file);
        ui.add_space(12.0);
        card(ui, "作品预览", &item.created, |ui| {
            let texture = self.texture_for(ctx, &item.id, &path);
            if let Some(texture) = texture {
                let size = texture.size_vec2();
                let scale = (ui.available_width().min(720.0) / size.x)
                    .min(480.0 / size.y)
                    .min(1.0);
                ui.image((texture.id(), size * scale));
            } else {
                ui.label("音视频可在本地浏览器播放器或系统播放器打开。");
            }
            ui.horizontal(|ui| {
                if media_server::supports(&path) && ui.button("浏览器播放").clicked() {
                    let result = (|| -> Result<String, String> {
                        if self.player.is_none() {
                            self.player = Some(media_server::MediaServer::start()?);
                        }
                        self.player.as_ref().ok_or("播放器未就绪。")?.select(&path)
                    })();
                    match result {
                        Ok(url) => {
                            ctx.open_url(egui::OpenUrl::new_tab(url));
                            self.status = "已请求在浏览器打开本地播放器；关闭应用后停止。".into();
                            self.error = false;
                        }
                        Err(error) => {
                            self.status = error;
                            self.error = true;
                        }
                    }
                }
                if ui.button("打开文件").clicked() {
                    if let Err(e) = open_local(&path) {
                        self.status = e;
                        self.error = true;
                    }
                }
                if ui.button("另存为…").clicked() {
                    if let Some(dest) = rfd::FileDialog::new().set_file_name(&item.file).save_file()
                    {
                        match std::fs::copy(&path, dest) {
                            Ok(_) => {
                                self.status = "作品已导出。".into();
                                self.error = false;
                            }
                            Err(e) => {
                                self.status = e.to_string();
                                self.error = true;
                            }
                        }
                    }
                }
                if ui.button("复用提示词").clicked() {
                    self.config.prompt = item.prompt.clone();
                    self.dirty = true;
                    self.status = "已复制到图像创作提示词。".into();
                }
            });
            let mut tags = item.tags.clone();
            if field(ui, "标签", &mut tags) {
                if let Some(a) = self.history.iter_mut().find(|a| a.id == id) {
                    a.tags = tags;
                }
                self.dirty = true;
            }
            ui.collapsing("生成参数", |ui| {
                ui.monospace(serde_json::to_string_pretty(&item.metadata).unwrap_or_default());
            });
        });
    }

    fn texture_for(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        path: &Path,
    ) -> Option<egui::TextureHandle> {
        if let Some(t) = self.textures.get(key) {
            return Some(t.clone());
        }
        let img = image::open(path).ok()?.thumbnail(1024, 1024).to_rgba8();
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [img.width() as usize, img.height() as usize],
            img.as_raw(),
        );
        let handle = ctx.load_texture(key, color, egui::TextureOptions::LINEAR);
        if self.textures.len() > 30 {
            self.textures.clear();
        }
        self.textures.insert(key.into(), handle.clone());
        Some(handle)
    }

    fn skills_ui(&mut self, ui: &mut egui::Ui) {
        card(ui, "Skills 技能库", "导入含 SKILL.md 的文件夹并保留配套资源。导入只复制文件，不会自动执行其中的脚本或指令。", |ui| {
            ui.horizontal(|ui| {
                if ui.add_enabled(self.rx.is_none(),egui::Button::new("导入技能 ZIP")).clicked(){
                    if let Some(path)=rfd::FileDialog::new().add_filter("技能 ZIP",&["zip"]).pick_file(){
                        let root=self.data_dir.join("skills");self.run("正在检查并导入技能 ZIP…",move|tx,_|{let paths=imports::import_zip(&path,&root)?;let _=tx.send(Event::Done(format!("已导入 {} 个技能。",paths.len())));Ok(())});
                    }
                }
                ui.weak("支持文件夹、ZIP 和公开 GitHub 仓库。");
            });
            field(ui,"GitHub 仓库",&mut self.github_url);
            if ui.add_enabled(self.rx.is_none()&&!self.github_url.trim().is_empty(),egui::Button::new("下载并导入 GitHub 技能")).clicked(){
                let url=self.github_url.clone();let root=self.data_dir.join("skills");self.run("正在下载公开仓库并检查技能…",move|tx,_|{let paths=imports::import_github(&url,&root)?;let _=tx.send(Event::Done(format!("已从 GitHub 导入 {} 个技能。",paths.len())));Ok(())});
            }
            if ui.button("导入技能文件夹").clicked() {
                if let Some(source) = rfd::FileDialog::new().pick_folder() {
                    match backend::import_skill(&source, &self.data_dir.join("skills")) {
                        Ok(path) => { self.status = format!("已导入 {}", path.file_name().unwrap_or_default().to_string_lossy()); self.error = false; },
                        Err(e) => { self.status = e; self.error = true; },
                    }
                }
            }
            let root = self.data_dir.join("skills");
            let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root).into_iter().flatten().filter_map(Result::ok).map(|e| e.path()).filter(|p| p.join("SKILL.md").is_file()).collect();
            dirs.sort();
            if dirs.is_empty() { ui.add_space(14.0); ui.weak("尚未导入技能。导入后可在这里阅读，或复制到对话中使用。"); }
            for path in dirs {
                ui.horizontal(|ui| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let mut enabled = self.config.enabled_skills.contains(&name);
                    if ui.checkbox(&mut enabled, "用于对话").changed() {
                        self.config.enabled_skills.retain(|n| n != &name);
                        if enabled { self.config.enabled_skills.push(name); }
                        self.persist();
                    }
                    ui.strong(path.file_name().unwrap_or_default().to_string_lossy());
                    if ui.small_button("阅读").clicked() { self.skill_content = std::fs::read_to_string(path.join("SKILL.md")).unwrap_or_else(|e| e.to_string()); }
                    if ui.small_button("复制说明").clicked() { if let Ok(s) = std::fs::read_to_string(path.join("SKILL.md")) { ui.output_mut(|o| o.copied_text = s); } }
                    if ui.small_button("移除导入副本").clicked() { self.skill_to_remove = Some(path.clone()); }
                });
            }
            if let Some(path) = self.skill_to_remove.clone() {
                ui.separator(); ui.label(format!("移除导入副本 {}？原文件夹不受影响。", path.file_name().unwrap_or_default().to_string_lossy()));
                ui.horizontal(|ui| {
                    if ui.button("确认移除").clicked() {
                        match backend::remove_skill(&root, &path) { Ok(_) => { self.status = "导入副本已移除。".into(); self.error = false; }, Err(e) => { self.status = e; self.error = true; } }
                        self.skill_to_remove = None;
                    }
                    if ui.button("保留").clicked() { self.skill_to_remove = None; }
                });
            }
            if !self.skill_content.is_empty() { ui.separator(); egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| { ui.add(egui::TextEdit::multiline(&mut self.skill_content).desired_width(f32::INFINITY).interactive(false)); }); }
        });
    }
}
impl Drop for Integrations {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn workflow_controls(ui: &mut egui::Ui, text: &mut String, uploads: &[String]) -> bool {
    let Ok(mut graph) = backend::parse_workflow(text) else {
        return false;
    };
    let mut changed = false;
    let Some(nodes) = graph.as_object_mut() else {
        return false;
    };
    for (id, node) in nodes {
        let class = node["class_type"].as_str().unwrap_or("").to_owned();
        let title = node["_meta"]["title"].as_str().unwrap_or(&class).to_owned();
        let Some(inputs) = node["inputs"].as_object_mut() else {
            continue;
        };
        let show = inputs.iter().any(|(name, v)| {
            workflow_field(name).is_some() && (v.is_string() || v.is_number() || v.is_boolean())
        });
        if !show {
            continue;
        }
        egui::CollapsingHeader::new(format!("{title} · {id}"))
            .id_salt(format!("workflow-inputs-{id}"))
            .default_open(true)
            .show(ui, |ui| {
                if class.to_ascii_lowercase().contains("loraloader")
                    && ["strength_model", "strength_clip"]
                        .iter()
                        .any(|field| inputs.get(*field).is_some_and(Value::is_number))
                {
                    let mut enabled = inputs
                        .get("strength_model")
                        .and_then(Value::as_f64)
                        .unwrap_or(1.0)
                        != 0.0
                        || inputs
                            .get("strength_clip")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                            != 0.0;
                    if ui.checkbox(&mut enabled, "启用此 LoRA").changed() {
                        for field in ["strength_model", "strength_clip"] {
                            if inputs.get(field).is_some_and(Value::is_number) {
                                inputs.insert(
                                    field.into(),
                                    serde_json::json!(if enabled { 1.0 } else { 0.0 }),
                                );
                            }
                        }
                        changed = true;
                    }
                }
                for (name, value) in inputs {
                    let Some(label) = workflow_field(name) else {
                        continue;
                    };
                    ui.push_id(format!("{id}-{name}"), |ui| {
                        if let Some(old) = value.as_str() {
                            let mut new = old.to_owned();
                            if matches!(
                                name.as_str(),
                                "text" | "prompt" | "positive" | "negative" | "negative_prompt"
                            ) {
                                ui.label(label);
                                if ui
                                    .add(
                                        egui::TextEdit::multiline(&mut new)
                                            .desired_rows(3)
                                            .desired_width(f32::INFINITY),
                                    )
                                    .changed()
                                {
                                    *value = Value::String(new);
                                    changed = true;
                                }
                            } else {
                                if field(ui, label, &mut new) {
                                    *value = Value::String(new.clone());
                                    changed = true;
                                }
                                if matches!(name.as_str(), "image" | "video" | "audio")
                                    && !uploads.is_empty()
                                {
                                    egui::ComboBox::from_id_salt("uploaded_asset")
                                        .selected_text("选择已上传素材")
                                        .show_ui(ui, |ui| {
                                            for (index, file) in uploads.iter().enumerate() {
                                                if ui
                                                    .selectable_label(
                                                        new == *file,
                                                        format!("素材 {} · {}", index + 1, file),
                                                    )
                                                    .clicked()
                                                {
                                                    *value = Value::String(file.clone());
                                                    changed = true;
                                                }
                                            }
                                        });
                                }
                            }
                        } else if let Some(n) = value.as_i64() {
                            let mut n = n;
                            ui.horizontal(|ui| {
                                ui.label(label);
                                if ui.add(egui::DragValue::new(&mut n).speed(1)).changed() {
                                    *value = serde_json::json!(n);
                                    changed = true;
                                }
                            });
                        } else if let Some(n) = value.as_u64() {
                            let mut n = n;
                            ui.horizontal(|ui| {
                                ui.label(label);
                                if ui.add(egui::DragValue::new(&mut n).speed(1)).changed() {
                                    *value = serde_json::json!(n);
                                    changed = true;
                                }
                            });
                        } else if let Some(n) = value.as_f64() {
                            let mut n = n;
                            ui.horizontal(|ui| {
                                ui.label(label);
                                if ui.add(egui::DragValue::new(&mut n).speed(0.05)).changed() {
                                    if let Some(number) = serde_json::Number::from_f64(n) {
                                        *value = Value::Number(number);
                                        changed = true;
                                    }
                                }
                            });
                        } else if let Some(b) = value.as_bool() {
                            let mut b = b;
                            if ui.checkbox(&mut b, label).changed() {
                                *value = Value::Bool(b);
                                changed = true;
                            }
                        }
                    });
                }
            });
    }
    if changed {
        *text = serde_json::to_string_pretty(&graph).unwrap_or_else(|_| text.clone());
    }
    changed
}
fn workflow_field(name: &str) -> Option<&'static str> {
    Some(match name {
        "text" | "prompt" | "positive" => "提示词",
        "negative" | "negative_prompt" => "反向提示词",
        "image" => "参考图",
        "video" => "视频素材",
        "audio" => "音频素材",
        "ckpt_name" | "model_name" | "unet_name" => "模型",
        "clip_name" => "文本编码器",
        "vae_name" => "VAE",
        "lora_name" => "LoRA 模型",
        "strength_model" => "LoRA 模型权重",
        "strength_clip" => "LoRA 文本权重",
        "seed" | "noise_seed" => "随机种子",
        "steps" => "采样步数",
        "cfg" => "提示强度",
        "width" => "宽度",
        "height" => "高度",
        "denoise" => "重绘幅度",
        "batch_size" => "批量大小",
        "length" | "frames" => "帧数",
        "fps" | "frame_rate" => "帧率",
        "filename_prefix" => "文件名前缀",
        "sampler_name" => "采样器",
        "scheduler" => "调度器",
        _ => return None,
    })
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String) -> bool {
    ui.horizontal(|ui| {
        ui.add_sized([104.0, 24.0], egui::Label::new(label));
        ui.add(egui::TextEdit::singleline(value).desired_width(ui.available_width()))
            .changed()
    })
    .inner
}
fn card(ui: &mut egui::Ui, title: &str, subtitle: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .fill(ui.visuals().window_fill)
        .rounding(12.0)
        .inner_margin(18.0)
        .show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 2.0).max(100.0));
            ui.label(RichText::new(title).size(20.0).strong());
            ui.weak(subtitle);
            ui.add_space(12.0);
            body(ui);
        });
    ui.add_space(12.0);
}
fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    f.write_all(&bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())?;
    drop(f);
    std::fs::rename(tmp, path).map_err(|e| e.to_string())
}
fn open_local(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("作品文件不存在。".into());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
