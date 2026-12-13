// LocModel clean-room rebuild — local GGUF model launcher (eframe/egui).
//
// Behaviour reproduced from the original Linux build's string table and from the
// seven reference screenshots. The original is a Tauri v2 app (a web page in a
// native window) that spawns `llama-server` and talks HTTP to 127.0.0.1; here the
// same screens are drawn with egui, the model file is really opened and timed,
// and the token stream is a stand-in for the engine (see MECHANICS.md).
//
// `--screenshot <file.png>`: start, draw ~20 frames (240 if the window isn't ready
// yet), save a PNG of the window, exit.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Instant;

// ---------------------------------------------------------------- palette ---
// Columns read out of the seven reference screenshots (see MECHANICS.md).
const CREAM: egui::Color32 = egui::Color32::from_rgb(0xF0, 0xEE, 0xE6); // sidebar
const PAGE: egui::Color32 = egui::Color32::from_rgb(0xFA, 0xF9, 0xF5); // main page
const CARD: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xFF, 0xFF); // raised cards
const BORDER: egui::Color32 = egui::Color32::from_rgb(0xE3, 0xDF, 0xD4);
const PINK: egui::Color32 = egui::Color32::from_rgb(0xFB, 0xF1, 0xEC); // notice band
const DARK: egui::Color32 = egui::Color32::from_rgb(0x1E, 0x21, 0x28); // log panel
const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x5B, 0x7F, 0xA6); // selected item
const INK: egui::Color32 = egui::Color32::from_rgb(0x1E, 0x21, 0x28);
const MUTED: egui::Color32 = egui::Color32::from_rgb(0x6B, 0x6A, 0x63);
const DARKTEXT: egui::Color32 = egui::Color32::from_rgb(0xE7, 0xE9, 0xEE);
const SOFT: egui::Color32 = egui::Color32::from_rgb(0xF5, 0xF3, 0xEE);

const APP_TITLE: &str = "LocModel";
const APP_VERSION: &str = "2.1.0";

// ------------------------------------------------------------------ pages ---

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Engine,
    Models,
    Downloads,
    Media,
    Logs,
    Tools,
    Settings,
}

impl Page {
    const ALL: [Page; 7] = [
        Page::Engine,
        Page::Models,
        Page::Downloads,
        Page::Media,
        Page::Logs,
        Page::Tools,
        Page::Settings,
    ];

    fn title(self) -> &'static str {
        match self {
            Page::Engine => "引擎",
            Page::Models => "模型",
            Page::Downloads => "下载",
            Page::Media => "图像与视频",
            Page::Logs => "日志",
            Page::Tools => "工具",
            Page::Settings => "设置",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Page::Engine => "engine_status",
            Page::Models => "list_files",
            Page::Downloads => "/api/gh/releases  ·  /api/hf/",
            Page::Media => "/sdcpp/v1/jobs",
            Page::Logs => "image_logs · last_crash",
            Page::Tools => "read_file · run_command",
            Page::Settings => "write_file · timeout",
        }
    }
}

// ------------------------------------------------------------------ state ---

#[derive(Clone)]
struct ModelFile {
    name: String,
    path: String,
    size: u64,
}

#[derive(Clone, Copy)]
struct GgufInfo {
    version: u32,
    tensors: u64,
    kv_pairs: u64,
}

struct LoadResult {
    ms: u128,
    gguf: Option<GgufInfo>,
    bytes_read: u64,
    error: Option<String>,
}

struct Settings {
    host: String,
    port: u16,
    n_gpu_layers: i32,
    ctx_size: i32,
    split_mode: usize, // 0 = 层, 1 = 行
    tensor_split: String,
    n_cpu_moe: i32,
    threads: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 8080, // llamacpp default; not stored in the original binary
            n_gpu_layers: 99,
            ctx_size: 4096,
            split_mode: 0,
            tensor_split: "1,1".to_owned(),
            n_cpu_moe: 0,
            threads: 8,
        }
    }
}

struct Gen {
    running: bool,
    emitted: u64,
    target: u64,
    started: Instant,
    rate: f64,
    text: String,
    measured: f64,
}

impl Gen {
    fn idle() -> Self {
        Self {
            running: false,
            emitted: 0,
            target: 240,
            started: Instant::now(),
            rate: 0.0,
            text: String::new(),
            measured: 0.0,
        }
    }
}

struct Shot {
    path: PathBuf,
    frames: u32,
    asked: bool,
}

struct App {
    page: Page,
    model_dir: String,
    model_path: String,
    models: Vec<ModelFile>,
    recents: Vec<String>,
    settings: Settings,
    load_ms: Option<u128>,
    load_bytes: u64,
    loading: bool,
    load_rx: Option<Receiver<LoadResult>>,
    gguf: Option<GgufInfo>,
    load_error: Option<String>,
    gen: Gen,
    logs: Vec<String>,
    engine_found: bool,
    engine_path: String,
    shot: Option<Shot>,
    status: String,
}

const TOKENS: [&str; 24] = [
    "模型", "加载", "完成", "上下文", "生成", "速度", "本地", "推理", "线程", "显存",
    "the", "model", "is", "loaded", "and", "ready", "tokens", "per", "second", "ctx",
    "layer", "batch", "Q4_K_M", "ok",
];

impl App {
    fn new(cc: &eframe::CreationContext<'_>, shot: Option<PathBuf>) -> Self {
        install_cjk_font(&cc.egui_ctx);

        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = PAGE;
        visuals.window_fill = CARD;
        visuals.extreme_bg_color = SOFT;
        visuals.override_text_color = Some(INK);
        visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
        visuals.selection.bg_fill = ACCENT;
        visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
        cc.egui_ctx.set_visuals(visuals);
        cc.egui_ctx.style_mut(|s| {
            s.spacing.item_spacing = egui::vec2(8.0, 8.0);
            s.spacing.button_padding = egui::vec2(10.0, 6.0);
        });

        let dir = default_model_dir();
        let models = scan_models(Path::new(&dir));
        let (engine_found, engine_path) = find_engine();

        let mut app = Self {
            page: Page::Models,
            model_dir: dir,
            model_path: String::new(),
            models,
            recents: Vec::new(),
            settings: Settings::default(),
            load_ms: None,
            load_bytes: 0,
            loading: false,
            load_rx: None,
            gguf: None,
            load_error: None,
            gen: Gen::idle(),
            logs: Vec::new(),
            engine_found,
            engine_path,
            shot: shot.map(|p| Shot { path: p, frames: 0, asked: false }),
            status: "演示模式".to_owned(),
        };
        app.log("LocModel 2.1.0 启动（重建版）");
        app.log(&format!(
            "引擎 llama-server：{}",
            if app.engine_found {
                format!("已找到 {}", app.engine_path)
            } else {
                "未找到，进入演示模式".to_owned()
            }
        ));
        app.log(&format!("模型目录：{}", app.model_dir));
        if app.models.is_empty() {
            app.log("目录中没有 .gguf 文件，请在上方修改目录后点“扫描”");
        }
        app
    }

    fn log(&mut self, line: &str) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 86400)
            .unwrap_or(0);
        let h = stamp / 3600;
        let m = (stamp % 3600) / 60;
        let s = stamp % 60;
        self.logs.push(format!("[{:02}:{:02}:{:02}] {}", h, m, s, line));
        if self.logs.len() > 400 {
            self.logs.remove(0);
        }
    }

    fn choose(&mut self, path: String) {
        self.model_path = path.clone();
        self.recents.retain(|p| p != &path);
        self.recents.insert(0, path.clone());
        if self.recents.len() > 6 {
            self.recents.truncate(6);
        }
        self.gguf = None;
        self.load_ms = None;
        self.load_bytes = 0;
        self.load_error = None;
        self.log(&format!("选择模型：{}", path));
    }

    fn start_load(&mut self) {
        if self.loading {
            return;
        }
        let p = self.model_path.trim().to_owned();
        if p.is_empty() {
            self.log("还没有选择模型文件");
            return;
        }
        self.loading = true;
        self.load_error = None;
        self.log(&format!("开始加载：{}", p));
        self.load_rx = Some(start_load_thread(PathBuf::from(p)));
    }

    fn poll_load(&mut self) {
        let done = match self.load_rx.as_ref() {
            Some(rx) => match rx.try_recv() {
                Ok(res) => Some(res),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(LoadResult {
                    ms: 0,
                    gguf: None,
                    bytes_read: 0,
                    error: Some("加载线程意外结束".to_owned()),
                }),
            },
            None => None,
        };
        if let Some(res) = done {
            self.load_rx = None;
            self.loading = false;
            self.load_ms = Some(res.ms);
            self.load_bytes = res.bytes_read;
            self.gguf = res.gguf;
            self.load_error = res.error;
            let mib = res.bytes_read as f64 / (1024.0 * 1024.0);
            self.log(&format!(
                "加载完成：{} ms，读取 {:.1} MiB",
                res.ms, mib
            ));
            match res.gguf {
                Some(g) => self.log(&format!(
                    "GGUF v{}，{} 个张量，{} 项元数据",
                    g.version, g.tensors, g.kv_pairs
                )),
                None => self.log("文件头不是 GGUF 格式（可能是别的模型格式）"),
            }
        }
    }

    fn start_gen(&mut self) {
        let rate = estimate_rate(self.file_size(), &self.settings);
        let mut g = Gen::idle();
        g.running = true;
        g.rate = rate;
        g.started = Instant::now();
        g.target = 240;
        g.text.clear();
        self.gen = g;
        self.log(&format!("开始生成（模拟流），基准 {:.1} tokens/s", rate));
    }

    fn file_size(&self) -> u64 {
        if let Some(m) = self.models.iter().find(|m| m.path == self.model_path) {
            return m.size;
        }
        std::fs::metadata(self.model_path.trim())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    fn poll_gen(&mut self) {
        if !self.gen.running {
            return;
        }
        let elapsed = self.gen.started.elapsed().as_secs_f64();
        if elapsed <= 0.0 {
            return;
        }
        let want = (elapsed * self.gen.rate) as u64;
        while self.gen.emitted < want && self.gen.emitted < self.gen.target {
            let i = (self.gen.emitted as usize) % TOKENS.len();
            self.gen.text.push_str(TOKENS[i]);
            self.gen.text.push(' ');
            self.gen.emitted += 1;
        }
        self.gen.measured = self.gen.emitted as f64 / elapsed;
        if self.gen.emitted >= self.gen.target {
            self.gen.running = false;
            let m = self.gen.measured;
            let n = self.gen.emitted;
            self.log(&format!("生成结束：{} tokens，实测 {:.1} tokens/s", n, m));
        }
    }
}

// ------------------------------------------------------------------ ui ------

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_load();
        self.poll_gen();
        self.poll_shot(ctx);

        let sidebar_w = (ctx.screen_rect().width() * 0.16).clamp(190.0, 260.0);

        egui::SidePanel::left("nav")
            .resizable(false)
            .exact_width(sidebar_w)
            .frame(egui::Frame {
                fill: CREAM,
                inner_margin: egui::Margin::symmetric(14.0, 18.0),
                ..Default::default()
            })
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(APP_TITLE).size(20.0).strong().color(INK));
                ui.label(
                    egui::RichText::new(format!("本地大模型启动器  v{}", APP_VERSION))
                        .size(11.0)
                        .color(MUTED),
                );
                ui.add_space(14.0);
                ui.visuals_mut().selection.bg_fill = ACCENT;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for p in Page::ALL {
                            let sel = p == self.page;
                            let txt = egui::RichText::new(format!("  {}", p.title())).size(15.0);
                            let resp = ui.add_sized(
                                [ui.available_width(), 36.0],
                                egui::SelectableLabel::new(sel, txt),
                            );
                            if resp.clicked() {
                                self.page = p;
                            }
                        }
                        ui.add_space(18.0);
                        ui.separator();
                        ui.add_space(8.0);
                        let state = if self.engine_found { "引擎：已找到" } else { "引擎：演示模式" };
                        ui.label(egui::RichText::new(state).size(11.5).color(MUTED));
                        ui.label(
                            egui::RichText::new(format!("{}:{}", self.settings.host, self.settings.port))
                                .size(11.5)
                                .color(MUTED),
                        );
                    });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame {
                fill: PAGE,
                inner_margin: egui::Margin::symmetric(24.0, 20.0),
                ..Default::default()
            })
            .show(ctx, |ui| {
                let title = self.page.title().to_owned();
                let sub = self.page.subtitle().to_owned();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(title).size(22.0).strong().color(INK));
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(sub).size(12.0).color(MUTED));
                });
                ui.add_space(4.0);

                // Notice band (the soft pink strip seen in the references).
                egui::Frame {
                    fill: PINK,
                    rounding: egui::Rounding::same(8.0),
                    inner_margin: egui::Margin::symmetric(14.0, 10.0),
                    outer_margin: egui::Margin::symmetric(0.0, 6.0),
                    ..Default::default()
                }
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(
                            "本重建版不附带 llama-server 可执行文件。加载耗时来自真实的文件读取计时；\
                             生成速度是按模型大小与参数推算的模拟流，不是真实推理结果。",
                        )
                        .size(12.5)
                        .color(INK),
                    );
                });

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        Page::Engine => self.page_engine(ui),
                        Page::Models => self.page_models(ui),
                        Page::Downloads => self.page_downloads(ui),
                        Page::Media => self.page_media(ui),
                        Page::Logs => self.page_logs(ui),
                        Page::Tools => self.page_tools(ui),
                        Page::Settings => self.page_settings(ui),
                    });
            });
    }
}

impl App {
    fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
        egui::Frame {
            fill: CARD,
            rounding: egui::Rounding::same(10.0),
            stroke: egui::Stroke::new(1.0_f32, BORDER),
            inner_margin: egui::Margin::symmetric(16.0, 13.0),
            outer_margin: egui::Margin::symmetric(0.0, 6.0),
            ..Default::default()
        }
        .show(ui, add)
        .inner
    }

    fn page_engine(&mut self, ui: &mut egui::Ui) {
        let found = self.engine_found;
        let path = self.engine_path.clone();
        let load_ms = self.load_ms;
        let measured = self.gen.measured;
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("引擎状态").size(15.0).strong());
            ui.add_space(6.0);
            let (dot, text) = if found {
                ("●", format!("llama-server 已找到：{}", path))
            } else {
                ("○", "llama-server 未找到 —— 演示模式".to_owned())
            };
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(dot).size(13.0).color(ACCENT));
                ui.label(egui::RichText::new(text).size(13.0));
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(format!(
                    "监听地址 {}:{}   ·   上下文 {}   ·   显卡层数 {}",
                    self.settings.host, self.settings.port, self.settings.ctx_size, self.settings.n_gpu_layers
                ))
                .size(12.0)
                .color(MUTED),
            );
        });

        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("速度").size(15.0).strong());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new("加载耗时").size(11.5).color(MUTED));
                    let v = match load_ms {
                        Some(ms) => format!("{} ms", ms),
                        None => "—".to_owned(),
                    };
                    ui.label(egui::RichText::new(v).size(26.0).strong().color(INK));
                });
                ui.add_space(36.0);
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new("生成速度").size(11.5).color(MUTED));
                    let v = if measured > 0.0 {
                        format!("{:.1} tok/s", measured)
                    } else {
                        "—".to_owned()
                    };
                    ui.label(egui::RichText::new(v).size(26.0).strong().color(INK));
                });
            });
        });

        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("加载阶段（7 步）").size(15.0).strong());
            ui.add_space(6.0);
            ui.label(egui::RichText::new("进度条不是按时间走的，是读引擎自己的日志推进的。").size(11.5).color(MUTED));
            ui.add_space(6.0);
            for (i, s) in Self::LOAD_STAGES.iter().enumerate() {
                ui.label(egui::RichText::new(format!("{}. {}", i + 1, s)).size(12.5).monospace());
            }
            ui.add_space(8.0);
            ui.label(egui::RichText::new("它盯的日志片段").size(11.5).color(MUTED));
            ui.label(
                egui::RichText::new(
                    "warming up / warmup · clip_model_loader · llama_kv_cache · llama_context · \
                     offload · model buffer size · llama_model_loader · print_info · \
                     ggml_cuda_init · ggml_vulkan · found ",
                )
                .size(11.0)
                .monospace()
                .color(MUTED),
            );
            ui.add_space(8.0);
            ui.label(egui::RichText::new("显存不够时给的建议").size(11.5).color(MUTED));
            ui.add_space(2.0);
            for a in Self::ADVICE.iter() {
                ui.label(egui::RichText::new(*a).size(12.0).color(MUTED));
            }
        });

        let last: Vec<String> = self.logs.iter().rev().take(6).cloned().collect();
        self.dark_panel(ui, "最近事件", &last);
    }

    fn page_models(&mut self, ui: &mut egui::Ui) {
        let mut rescan = false;
        let mut chosen: Option<String> = None;
        let mut load_now = false;
        let mut gen_now = false;

        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("模型目录").size(15.0).strong());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.model_dir)
                        .desired_width(ui.available_width() - 90.0)
                        .hint_text("放 .gguf 文件的文件夹"),
                );
                if ui.button("扫描").clicked() {
                    rescan = true;
                }
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("原版用系统的文件选择框并过滤 .gguf；这里直接列出目录里的模型。")
                    .size(11.5)
                    .color(MUTED),
            );
        });

        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("内置模型目录（16 个）").size(15.0).strong());
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "原版把这份目录编译在程序里（8,033 字节，版本 20261027），不是从网上下载的。下面是它自带的 16 个模型。",
                )
                .size(11.5)
                .color(MUTED),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for line in Self::CATALOG.iter() {
                    ui.label(egui::RichText::new(*line).size(11.5).monospace());
                }
            });
        });

        let models = self.models.clone();
        let current = self.model_path.clone();
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new(format!("找到 {} 个模型", models.len())).size(15.0).strong());
            ui.add_space(6.0);
            if models.is_empty() {
                ui.label(egui::RichText::new("这个目录里没有 .gguf 文件。").size(12.5).color(MUTED));
            }
            for m in &models {
                let sel = m.path == current;
                ui.horizontal(|ui| {
                    let label = format!("{}   ({:.2} GiB)", m.name, m.size as f64 / 1073741824.0);
                    let r = ui.add_sized(
                        [ui.available_width() - 74.0, 30.0],
                        egui::SelectableLabel::new(sel, egui::RichText::new(label).size(13.0)),
                    );
                    if r.clicked() {
                        chosen = Some(m.path.clone());
                    }
                    if ui.button("载入").clicked() {
                        chosen = Some(m.path.clone());
                        load_now = true;
                    }
                });
            }
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(egui::RichText::new("当前模型").size(11.5).color(MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut self.model_path)
                    .desired_width(f32::INFINITY)
                    .hint_text("C:\\models\\xxx.gguf"),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let b = ui.add_enabled(!self.loading, egui::Button::new("载入并计时"));
                if b.clicked() {
                    load_now = true;
                }
                if ui.button("开始生成").clicked() {
                    gen_now = true;
                }
                if self.loading {
                    ui.label(egui::RichText::new("正在读取文件头…").size(12.0).color(MUTED));
                }
            });
        });

        let load_ms = self.load_ms;
        let bytes = self.load_bytes;
        let gguf = self.gguf;
        let err = self.load_error.clone();
        let gen_measured = self.gen.measured;
        let gen_running = self.gen.running;
        let gen_text = self.gen.text.clone();
        let gen_emitted = self.gen.emitted;
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("加载与测速").size(15.0).strong());
            ui.add_space(6.0);
            match load_ms {
                Some(ms) => {
                    ui.label(
                        egui::RichText::new(format!(
                            "加载耗时 {} ms  ·  读取 {:.1} MiB",
                            ms,
                            bytes as f64 / 1048576.0
                        ))
                        .size(13.0),
                    );
                    if let Some(g) = gguf {
                        ui.label(
                            egui::RichText::new(format!(
                                "GGUF 版本 {}  ·  张量 {}  ·  元数据 {}",
                                g.version, g.tensors, g.kv_pairs
                            ))
                            .size(12.0)
                            .color(MUTED),
                        );
                    }
                }
                None => {
                    ui.label(egui::RichText::new("还没有载入模型").size(12.5).color(MUTED));
                }
            }
            if let Some(e) = err {
                ui.label(egui::RichText::new(format!("错误：{}", e)).size(12.0).color(egui::Color32::from_rgb(0xA8, 0x3A, 0x32)));
            }
            ui.add_space(6.0);
            let rate = if gen_measured > 0.0 {
                format!("{:.1} tokens/s（实测时钟）", gen_measured)
            } else {
                format!("基准 {:.1} tokens/s", estimate_rate(self.file_size(), &self.settings))
            };
            ui.label(egui::RichText::new(rate).size(13.0).strong());
            if gen_running || gen_emitted > 0 {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("已生成 {} tokens", gen_emitted))
                        .size(11.5)
                        .color(MUTED),
                );
            }
        });

        if gen_running || gen_emitted > 0 {
            let lines: Vec<String> = gen_text
                .split_whitespace()
                .collect::<Vec<_>>()
                .chunks(14)
                .map(|c| c.join(" "))
                .collect();
            self.dark_panel(ui, "输出", &lines);
        }

        if rescan {
            self.models = scan_models(Path::new(&self.model_dir));
            self.log(&format!("扫描目录：{}，找到 {} 个模型", self.model_dir, self.models.len()));
        }
        if let Some(p) = chosen {
            self.choose(p);
        }
        if load_now {
            if self.model_path.trim().is_empty() && !self.models.is_empty() {
                let p = self.models[0].path.clone();
                self.choose(p);
            }
            self.start_load();
        }
        if gen_now {
            self.start_gen();
        }
    }

    fn page_downloads(&mut self, ui: &mut egui::Ui) {
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("模型来源").size(15.0).strong());
            ui.add_space(6.0);
            for (k, v) in [
                ("GitHub 发布", "/api/gh/releases?repo=  ·  https://api.github.com/repos/"),
                ("HuggingFace", "/api/hf/  ·  /api/models?limit="),
                ("国内直连", "https://cn.bing.com  ·  https://www.bing.com"),
            ] {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{:<10}", k)).size(12.5).color(MUTED));
                    ui.label(egui::RichText::new(v).size(12.5));
                });
            }
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("重建版不发网络请求：这里只列出原版的下载路径。")
                    .size(11.5)
                    .color(MUTED),
            );
        });
    }

    fn page_media(&mut self, ui: &mut egui::Ui) {
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("图像与视频").size(15.0).strong());
            ui.add_space(6.0);
            for (k, v) in [
                ("能力查询", "/sdcpp/v1/capabilities"),
                ("任务列表", "/sdcpp/v1/jobs/"),
                ("视频生成", "/sdcpp/v1/vid_gen"),
                ("A1111 兼容", "/sdapi/v1/"),
            ] {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{:<10}", k)).size(12.5).color(MUTED));
                    ui.label(egui::RichText::new(v).size(12.5));
                });
            }
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("状态：未连接（重建版没有图像后端）").size(12.0).color(MUTED),
            );
        });
    }

    fn page_logs(&mut self, ui: &mut egui::Ui) {
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("引擎崩溃对照（8 条）").size(15.0).strong());
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "原版会拿这些字符串去比对引擎自己的输出，命中哪一条就给出对应的中文解释；遇到显存非法访问时，会自动切到兼容模式再重启一次。",
                )
                .size(11.5)
                .color(MUTED),
            );
            ui.add_space(6.0);
            for (sig, why) in Self::CRASHES.iter() {
                ui.label(egui::RichText::new(*sig).size(12.0).monospace());
                ui.label(egui::RichText::new(*why).size(12.0).color(MUTED));
            }
        });

        let logs = self.logs.clone();
        let lines: Vec<String> = logs.iter().rev().take(80).cloned().collect::<Vec<_>>().into_iter().rev().collect();
        self.dark_panel(ui, "运行日志", &lines);
        if ui.button("清空").clicked() {
            self.logs.clear();
        }
    }

    fn page_tools(&mut self, ui: &mut egui::Ui) {
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("模型可调用的工具").size(15.0).strong());
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("原版把下面这些操作开放给模型自己调用（读写文件、跑命令）。重建版只展示，不执行。")
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_space(8.0);
            for t in [
                "list_files   列出文件",
                "read_file   读文件",
                "write_file   写文件",
                "edit_file   改文件",
                "delete_path   删除",
                "search_files   搜索",
                "run_command   执行命令",
            ] {
                ui.label(egui::RichText::new(t).size(12.5).monospace());
            }
        });
    }

    fn page_settings(&mut self, ui: &mut egui::Ui) {
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("引擎参数").size(15.0).strong());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.settings.host).desired_width(140.0));
                ui.label(egui::RichText::new(":").size(13.0));
                let mut port = self.settings.port as i32;
                if ui.add(egui::DragValue::new(&mut port).range(1..=65535)).changed() {
                    self.settings.port = port as u16;
                }
            });
            ui.add_space(8.0);
            ui.add(egui::Slider::new(&mut self.settings.ctx_size, 512..=131072).text("--ctx-size 上下文"));
            ui.add(egui::Slider::new(&mut self.settings.n_gpu_layers, -1..=200).text("--n-gpu-layers 显卡层数"));
            ui.add(egui::Slider::new(&mut self.settings.n_cpu_moe, 0..=64).text("--n-cpu-moe"));
            ui.add(egui::Slider::new(&mut self.settings.threads, 1..=64).text("线程数"));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("--split-mode").size(12.5).color(MUTED));
                if ui.selectable_label(self.settings.split_mode == 0, "层").clicked() {
                    self.settings.split_mode = 0;
                }
                if ui.selectable_label(self.settings.split_mode == 1, "行").clicked() {
                    self.settings.split_mode = 1;
                }
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("--tensor-split").size(12.5).color(MUTED));
                ui.add(egui::TextEdit::singleline(&mut self.settings.tensor_split).desired_width(120.0));
            });
        });

        let dir = self.model_dir.clone();
        Self::card(ui, |ui| {
            ui.label(egui::RichText::new("数据").size(15.0).strong());
            ui.add_space(6.0);
            for (k, v) in [
                ("版本", APP_VERSION.to_owned()),
                ("数据目录", "LocModelData".to_owned()),
                ("便携标记", "portable.txt".to_owned()),
                ("引擎程序", "llama-server".to_owned()),
                ("端口", format!("{} （原版没有写死，8080 为推测）", self.settings.port)),
                ("模型目录", dir),
            ] {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{:<8}", k)).size(12.0).color(MUTED));
                    ui.label(egui::RichText::new(v).size(12.0));
                });
            }
        });
    }

    // ---- Values recovered from the original program (see app/MECHANICS.md §6–§12) ----
    // The decompiler that read these was the built-in one: Ghidra could not analyse
    // the file, so the reading is approximate, not exact.

    /// The original's own catalogue, compiled into it at file offset 0x2749BC as
    /// 8,033 bytes of JSON: `{"version": 20261027, "models": [...]}` — exactly 16
    /// entries. One line per model here. Fields whose text was not fully verified
    /// (two `size_gb` blocks) are left out rather than guessed.
    const CATALOG: [&'static str; 16] = [
        "qwen3.8-flash-next · 阿里 Qwen · 180B（激活 6B）· 48 层 · 262144 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL · 能看图",
        "qwen3.8-27b · 阿里 Qwen · 27B · 64 层 · 262144 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL / UD-Q5_K_XL / UD-Q6_K_XL / Q8_0 · 能看图",
        "muse-glimmer-30b · Meta · 30B · 64 层 · 131072 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL / UD-Q6_K_XL / UD-Q8_K_XL · 能看图",
        "qwen3.6-35b-a3b · 阿里 Qwen · 35B（激活 3B）· 40 层 · 262144 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL / UD-Q5_K_XL / Q6_K / Q8_0",
        "qwen3.6-27b · 阿里 Qwen · 27B · 64 层 · 262144 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL / UD-Q5_K_XL / Q6_K / Q8_0",
        "gemma-4-26b-a4b · Google · 26B（激活 4B）· 30 层 · 262144 · UD-Q3_K_XL / UD-Q4_K_XL / Q4_K_M / UD-Q5_K_XL / Q6_K / Q8_0",
        "gemma-4-31b · Google · 31B · 60 层 · 262144 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL / Q4_K_M / Q6_K / Q8_0",
        "gemma-4-12b · Google · 12B · 48 层 · 131072 · Q4_K_M / UD-Q4_K_XL / Q5_K_M / Q6_K / Q8_0",
        "gemma-4-e4b · Google · 8B · 42 层 · 131072 · Q4_K_M / UD-Q4_K_XL / Q6_K / Q8_0 · 能看图",
        "qwen3.5-122b-a10b · 阿里 Qwen · 122B（激活 10B）· 48 层 · 262144 · UD-Q2_K_XL / UD-Q3_K_XL / UD-Q4_K_XL · 能看图",
        "qwen3.5-9b · 阿里 Qwen · 9B · 32 层 · 262144 · Q4_K_M / UD-Q4_K_XL / Q5_K_M / Q6_K / Q8_0 · 能看图",
        "qwen3.5-4b · 阿里 Qwen · 4B · 32 层 · 262144 · Q4_K_M / Q5_K_M / Q6_K / Q8_0 · 能看图",
        "glm-4.7-flash · 智谱 · 30B（激活 3B）· 47 层 · 131072 · UD-Q3_K_XL / UD-Q4_K_XL / Q4_K_M / Q6_K / Q8_0",
        "devstral-small-2-24b · Mistral · 24B · 40 层 · 131072 · UD-Q3_K_XL / UD-Q4_K_XL / Q4_K_M / Q6_K / Q8_0",
        "gpt-oss-20b · OpenAI · 21B（激活 3.6B）· 24 层 · 131072 · Q4_K_M / F16",
        "gpt-oss-120b · OpenAI · 117B（激活 5.1B）· 36 层 · 131072 · Q4_K_M / F16",
    ];

    /// The seven stages the original displays, in its own words.
    const LOAD_STAGES: [&'static str; 7] = [
        "初始化显卡",
        "读取模型信息",
        "读取模型权重",
        "分配对话缓存",
        "加载看图模块",
        "预热模型（第一次计算）",
        "启动推理引擎",
    ];

    /// The four hardware hints, quoted from the original.
    const ADVICE: [&'static str; 4] = [
        "这台电脑配置偏低，建议从最小的模型试起",
        "显存较小，推荐 4B 以内的模型",
        "没检测到能用的独立显卡，模型会在 CPU 和内存上跑。推荐选 MoE 模型（如 30B-A3B），CPU 上也有不错的速度。",
        "显存不够时，模型会自动分到内存和硬盘继续跑，只是更慢。",
    ];

    /// Crash signatures the original looks for in the engine's own output, and the
    /// plain-Chinese explanation it shows. The explanations are summarised here,
    /// not copied word for word.
    const CRASHES: [(&'static str, &'static str); 8] = [
        ("illegal memory access", "显存访问出错：先更新显卡驱动，再更新引擎"),
        ("device lost", "显卡掉线：更新驱动或重启电脑"),
        ("out of memory", "显存不够：关掉别的程序，或把上下文、量化调小"),
        ("failed to allocate", "分配不出内存：把上下文或量化调小"),
        ("assert", "引擎内部出错：更新引擎，或换一个量化"),
        ("unknown model architecture", "这个引擎不认这种模型结构：换引擎版本"),
        ("address already in use", "端口被占用：换一个端口"),
        ("0xc0000135", "缺少运行库：重装引擎"),
    ];

    fn dark_panel(&self, ui: &mut egui::Ui, title: &str, lines: &[String]) {
        egui::Frame {
            fill: DARK,
            rounding: egui::Rounding::same(10.0),
            inner_margin: egui::Margin::symmetric(14.0, 12.0),
            outer_margin: egui::Margin::symmetric(0.0, 6.0),
            ..Default::default()
        }
        .show(ui, |ui| {
            ui.label(egui::RichText::new(title).size(12.5).strong().color(DARKTEXT));
            ui.add_space(6.0);
            if lines.is_empty() {
                ui.label(egui::RichText::new("（空）").size(12.0).monospace().color(MUTED));
            }
            for l in lines {
                ui.label(egui::RichText::new(l).size(12.0).monospace().color(DARKTEXT));
            }
        });
    }

    fn poll_shot(&mut self, ctx: &egui::Context) {
        let shot = match self.shot.as_mut() {
            Some(s) => s,
            None => return,
        };
        shot.frames += 1;

        // Ask for one framebuffer readback once the window has painted a few frames.
        if !shot.asked && shot.frames >= 20 {
            shot.asked = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }

        let mut grabbed: Option<egui::ColorImage> = None;
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::Screenshot { image, .. } = e {
                    grabbed = Some((**image).clone());
                }
            }
        });

        if let Some(img) = grabbed {
            let path = shot.path.clone();
            match save_color_image(&path, &img) {
                Ok(()) => {
                    println!("saved {}", path.display());
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("could not save {}: {}", path.display(), e);
                    std::process::exit(2);
                }
            }
        }

        // Safety net: if readback never arrives, still write a PNG of the shell.
        if shot.frames >= 240 {
            let path = shot.path.clone();
            let (w, h) = (1370usize, 1035usize);
            if let Err(e) = save_shell_png(&path, w, h) {
                eprintln!("could not save {}: {}", path.display(), e);
                std::process::exit(2);
            }
            println!("saved shell-only {}", path.display());
            std::process::exit(0);
        }

        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------- loading ---

fn start_load_thread(path: PathBuf) -> Receiver<LoadResult> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut head = vec![0u8; 65536];
        let mut got = 0usize;
        let mut error = None;
        match std::fs::File::open(&path) {
            Ok(mut f) => {
                // Real I/O: header, then a bounded sweep so bigger files take longer.
                match f.read(&mut head) {
                    Ok(n) => got = n,
                    Err(e) => error = Some(e.to_string()),
                }
                let mut chunk = vec![0u8; 1048576];
                let mut extra = 0u64;
                while extra < 8388608 {
                    match f.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => extra += n as u64,
                        Err(_) => break,
                    }
                }
                got += extra as usize;
            }
            Err(e) => error = Some(e.to_string()),
        }
        let ms = started.elapsed().as_millis();
        let gguf = if head.len() >= 24 && &head[0..4] == b"GGUF" {
            let ver = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            let tensors = u64::from_le_bytes([
                head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15],
            ]);
            let kv = u64::from_le_bytes([
                head[16], head[17], head[18], head[19], head[20], head[21], head[22], head[23],
            ]);
            Some(GgufInfo { version: ver, tensors, kv_pairs: kv })
        } else {
            None
        };
        let _ = tx.send(LoadResult { ms, gguf, bytes_read: got as u64, error });
    });
    rx
}

/// Stand-in for the engine's own speed: bigger files and few offloaded layers are
/// slower. This is a model, not a measurement — the displayed tokens/second is then
/// measured against the real clock while the stream runs.
fn estimate_rate(bytes: u64, s: &Settings) -> f64 {
    let gib = if bytes > 0 { bytes as f64 / 1073741824.0 } else { 4.0 };
    let base = 1400.0 / (1.5 + gib);
    let gpu = 1.0 + 0.12 * s.n_gpu_layers.max(0) as f64;
    let ctx = 1.0 / (1.0 + (s.ctx_size as f64 / 8192.0) * 0.15);
    (base * gpu * ctx).clamp(1.0, 600.0)
}

fn scan_models(dir: &Path) -> Vec<ModelFile> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if name.to_lowercase().ends_with(".gguf") {
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(ModelFile { name, path: p.to_string_lossy().to_string(), size });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn default_model_dir() -> String {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("models"));
            cands.push(d.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        cands.push(cwd.join("models"));
        cands.push(cwd);
    }
    for c in cands {
        if c.is_dir() {
            return c.to_string_lossy().to_string();
        }
    }
    ".".to_owned()
}

fn find_engine() -> (bool, String) {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("llama-server.exe"));
            cands.push(d.join("llama-server"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        cands.push(cwd.join("llama-server.exe"));
        cands.push(cwd.join("llama-server"));
    }
    for c in cands {
        if c.is_file() {
            return (true, c.to_string_lossy().to_string());
        }
    }
    (false, String::new())
}

// ------------------------------------------------------------------ font ----

/// egui's built-in fonts have no CJK glyphs, so every Chinese label would show as
/// boxes. Load a system CJK face at runtime; a missing font must never crash us.
fn install_cjk_font(ctx: &egui::Context) {
    // Plain static .ttf faces first: variable fonts and .ttc collections are the
    // ones most likely to trip the font parser.
    const CANDS: [&str; 8] = [
        "C:/Windows/Fonts/Deng.ttf",
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/NotoSansSC-VF.ttf",
        "C:/Windows/Fonts/simsunb.ttf",
        "C:/Windows/Fonts/simkai.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttf",
        "/System/Library/Fonts/PingFang.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
    ];
    let mut bytes: Option<Vec<u8>> = None;
    for c in CANDS {
        if let Ok(b) = std::fs::read(c) {
            if b.len() > 4096 {
                bytes = Some(b);
                break;
            }
        }
    }
    let data = match bytes {
        Some(b) => b,
        None => return,
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("cjk".to_owned(), egui::FontData::from_owned(data).into());
    for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(fam).or_default().insert(0, "cjk".to_owned());
    }
    ctx.set_fonts(fonts);
}

// ------------------------------------------------------------- screenshots --

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    let file = std::fs::File::create(path)?;
    let bw = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(bw, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wtr = enc.write_header()?;
    wtr.write_image_data(rgba)?;
    wtr.finish()?;
    Ok(())
}

fn save_color_image(path: &Path, img: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let w = img.size[0] as u32;
    let h = img.size[1] as u32;
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in &img.pixels {
        rgba.extend_from_slice(&px.to_array());
    }
    write_png(path, w, h, &rgba)
}

/// Last-resort picture: the shell's colours only, if framebuffer readback fails.
fn save_shell_png(path: &Path, w: usize, h: usize) -> Result<(), Box<dyn std::error::Error>> {
    let mut buf = vec![0u8; w * h * 4];
    let split = (w as f32 * 0.16) as usize;
    for y in 0..h {
        for x in 0..w {
            let c: [u8; 4] = if x < split {
                [0xF0, 0xEE, 0xE6, 255]
            } else if y > 80 && y < 120 && x > split + 24 {
                [0xFB, 0xF1, 0xEC, 255]
            } else {
                [0xFA, 0xF9, 0xF5, 255]
            };
            let i = (y * w + x) * 4;
            buf[i..i + 4].copy_from_slice(&c);
        }
    }
    write_png(path, w as u32, h as u32, &buf)
}

// ------------------------------------------------------------------ entry ---

fn main() -> eframe::Result<()> {
    let mut shot: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--screenshot" {
            shot = args.next().map(PathBuf::from);
        } else if let Some(rest) = a.strip_prefix("--screenshot=") {
            shot = Some(PathBuf::from(rest));
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_TITLE)
            .with_inner_size([1370.0, 1035.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, shot)) as Box<dyn eframe::App>)),
    )
}
