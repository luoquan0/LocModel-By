use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct VideoSettings {
    exe: String,
    weights: String,
    prompt: String,
    mode: usize,
    first: String,
    last: String,
    images: Vec<String>,
    videos: Vec<String>,
    audio: Vec<String>,
    fast: bool,
    adapter: String,
    width: u32,
    height: u32,
    frames: u32,
    device: i32,
    vram: u32,
    ram: u32,
}
impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            exe: String::new(),
            weights: String::new(),
            prompt: String::new(),
            mode: 0,
            first: String::new(),
            last: String::new(),
            images: vec![],
            videos: vec![],
            audio: vec![],
            fast: false,
            adapter: String::new(),
            width: 384,
            height: 256,
            frames: 56,
            device: -1,
            vram: 0,
            ram: 0,
        }
    }
}
impl VideoSettings {
    fn args(&self, estimate: bool, out: &Path) -> Result<Vec<String>, String> {
        let mode = ["t2va", "fl2va", "ref2va"]
            .get(self.mode)
            .ok_or("无效的视频模式")?;
        if self.prompt.trim().is_empty() && !estimate {
            return Err("请填写视频描述。".into());
        }
        let mut args = vec![
            "-m".into(),
            self.weights.clone(),
            "-t".into(),
            mode.to_string(),
            "-s".into(),
            format!("{},{}", self.width / 32 * 32, self.height / 32 * 32),
            "-f".into(),
            self.frames.to_string(),
            "-p".into(),
            if estimate && self.prompt.is_empty() {
                "test".into()
            } else {
                self.prompt.clone()
            },
            "--ram-budget".into(),
            self.ram.to_string(),
            "--vram-budget".into(),
            self.vram.to_string(),
            "-o".into(),
            out.display().to_string(),
        ];
        if self.device >= 0 {
            args.extend(["-g".into(), self.device.to_string()]);
        }
        let mut add = |key: &str, file: &str| -> Result<(), String> {
            if !Path::new(file).is_file() {
                return Err(format!("请检查素材或适配器路径 {file}"));
            }
            args.extend([key.into(), file.into()]);
            Ok(())
        };
        if self.mode == 1 {
            if self.first.is_empty() && self.last.is_empty() && self.audio.is_empty() {
                return Err("请选择首帧、尾帧或参考音频。".into());
            }
            if !self.first.is_empty() {
                add("-i", &self.first)?;
            }
            if !self.last.is_empty() {
                add("--last-image", &self.last)?;
            }
            if let Some(file) = self.audio.first() {
                add("--reference-audio", file)?;
            }
        } else if self.mode == 2 {
            if self.images.is_empty() && self.audio.is_empty() && self.videos.is_empty() {
                return Err("请添加至少一份参考素材。".into());
            }
            for (key, list, n) in [
                ("-i", &self.images, 9),
                ("--reference-video", &self.videos, 3),
                ("--reference-audio", &self.audio, 3),
            ] {
                if list.len() > n {
                    return Err(format!("参考素材 {key} 超过 {n} 份。"));
                }
                for path in list {
                    add(key, path)?;
                }
            }
        }
        if self.fast {
            add("--lora", &self.adapter)?;
        }
        if estimate {
            args.push("--estimate-memory".into());
        }
        Ok(args)
    }
    fn run(
        &self,
        dir: PathBuf,
        estimate: bool,
        tx: mpsc::Sender<Event>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), String> {
        if !Path::new(&self.exe).is_file() || !Path::new(&self.weights).is_dir() {
            return Err("请配置 h3-ncnn-vulkan.exe 和 models/h3 权重目录。".into());
        }
        let id = crate::storage::id();
        let folder = dir.join("artifacts");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let file = format!("h3-{id}.webm");
        let pending = dir.join(format!(".h3-{id}.webm"));
        let args = self.args(estimate, &pending)?;
        let tail = run_cli(&self.exe, &args, &pending, &cancel)?;
        if estimate {
            let _ = tx.send(Event::Done(format!("H3 内存估算\n{tail}")));
            return Ok(());
        }
        if !pending.metadata().is_ok_and(|m| m.len() > 0) {
            return Err(format!("未找到视频输出。\n{tail}"));
        }
        let dest = folder.join(&file);
        std::fs::rename(&pending, &dest).map_err(|e| e.to_string())?;
        let artifact = Artifact {
            id,
            file,
            prompt: self.prompt.clone(),
            backend: "H3 Vulkan".into(),
            created: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            favorite: false,
            tags: String::new(),
            metadata: serde_json::json!({"width":self.width,"height":self.height,"frames":self.frames,"fast":self.fast}),
        };
        write_json(&dest.with_extension("webm.json"), &artifact)?;
        let _ = tx.send(Event::Artifacts(vec![artifact]));
        Ok(())
    }
}

pub(super) fn run_cli(
    exe: &str,
    args: &[String],
    pending: &Path,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("创作引擎启动失败，{e}"))?;
    let log = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let readers: [Box<dyn std::io::Read + Send>; 2] = [
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    let workers = readers.map(|reader| {
        let log = log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                let mut lines = log.lock().unwrap();
                if lines.len() >= 20 {
                    lines.pop_front();
                }
                lines.push_back(line.chars().take(300).collect::<String>());
            }
        })
    });
    let result = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(pending);
            return Err("已停止生成。".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(180)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        }
    };
    for w in workers {
        let _ = w.join();
    }
    let tail = log
        .lock()
        .unwrap()
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if !result.success() {
        let _ = std::fs::remove_file(pending);
        return Err(format!(
            "创作引擎运行失败 ({result})，请检查显存预算、Vulkan 和权重。\n{tail}"
        ));
    }
    Ok(tail)
}

pub(super) fn choose(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    extensions: &[&str],
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_sized(
            [105., 30.],
            egui::Label::new(label).halign(egui::Align::Min),
        );
        changed |= ui
            .add(
                egui::TextEdit::singleline(value)
                    .desired_width((ui.available_width() - 100.).max(170.)),
            )
            .changed();
        if ui.button("浏览").clicked() {
            let dialog = rfd::FileDialog::new();
            if let Some(p) = if extensions.is_empty() {
                dialog.pick_folder()
            } else {
                dialog.add_filter(label, extensions).pick_file()
            } {
                *value = p.display().to_string();
                changed = true;
            }
        }
    });
    changed
}
fn references(
    ui: &mut egui::Ui,
    label: &str,
    list: &mut Vec<String>,
    ext: &[&str],
    max: usize,
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        if ui.button(format!("选择{label} · 最多 {max} 份")).clicked() {
            if let Some(files) = rfd::FileDialog::new().add_filter(label, ext).pick_files() {
                *list = files
                    .into_iter()
                    .take(max)
                    .map(|p| p.display().to_string())
                    .collect();
                changed = true;
            }
        }
        if !list.is_empty() && ui.button("清空").clicked() {
            list.clear();
            changed = true;
        }
        for path in list {
            ui.small(
                Path::new(path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
            );
        }
    });
    changed
}

impl Integrations {
    pub(super) fn h3_ui(&mut self, ui: &mut egui::Ui) {
        let mut run = None;
        let h = &mut self.config.h3;
        let changed = &mut self.dirty;
        card(
            ui,
            "MiniMax H3 · 本地有声视频",
            "使用 h3-ncnn-vulkan。基础权重约 128 GB，参考素材模式还需额外权重。",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to(
                        "下载模型 · Hugging Face",
                        "https://huggingface.co/nihui-szyl/h3-ncnn/tree/main/h3",
                    );
                    ui.hyperlink_to(
                        "下载模型 · 魔搭",
                        "https://www.modelscope.cn/models/nihuisyzl/h3-ncnn",
                    );
                    ui.hyperlink_to(
                        "分模式文件清单与适配器",
                        "https://github.com/nihui/h3-ncnn-vulkan#prepare-model-files",
                    );
                });
                *changed |= choose(ui, "引擎程序", &mut h.exe, &["exe"]);
                *changed |= choose(ui, "权重目录", &mut h.weights, &[]);
                ui.horizontal_wrapped(|ui| {
                    for (i, label) in ["文生视频", "首尾帧", "多素材参考"].into_iter().enumerate()
                    {
                        *changed |= ui.selectable_value(&mut h.mode, i, label).changed();
                    }
                });
                *changed|=ui.add(egui::TextEdit::multiline(&mut h.prompt).desired_rows(3).desired_width(f32::INFINITY).hint_text("描述画面、动作和声音。引用素材时可写 <Picture 1>、<Audio 1>、<Video 1>。")).changed();
                let img = &["png", "jpg", "jpeg", "webp"];
                if h.mode == 1 {
                    *changed |= choose(ui, "首帧", &mut h.first, img);
                    *changed |= choose(ui, "尾帧", &mut h.last, img);
                } else if h.mode == 2 {
                    *changed |= references(ui, "参考图", &mut h.images, img, 9);
                    *changed |= references(ui, "视频", &mut h.videos, &["webm", "mkv"], 3);
                }
                if h.mode != 0 {
                    *changed |= references(
                        ui,
                        "音频",
                        &mut h.audio,
                        &["wav", "webm", "mkv"],
                        if h.mode == 1 { 1 } else { 3 },
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    for (s, n) in [("宽", &mut h.width), ("高", &mut h.height)] {
                        ui.label(s);
                        *changed |= ui
                            .add(egui::DragValue::new(n).range(32..=4096).speed(32))
                            .changed();
                    }
                    ui.label("帧数");
                    *changed |= ui
                        .add(
                            egui::DragValue::new(&mut h.frames)
                                .range(22..=345)
                                .speed(17),
                        )
                        .changed();
                    ui.small(format!(
                        "实际 {} × {}  ·  24 fps",
                        h.width / 32 * 32,
                        h.height / 32 * 32
                    ));
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Vulkan 显卡编号");
                    *changed |= ui
                        .add(egui::DragValue::new(&mut h.device).range(-1..=31))
                        .changed();
                    for (label, n) in [("显存", &mut h.vram), ("内存", &mut h.ram)] {
                        ui.label(label);
                        *changed |= ui
                            .add(
                                egui::DragValue::new(n)
                                    .range(0..=1048576)
                                    .suffix(" MiB")
                                    .speed(128),
                            )
                            .changed();
                    }
                });
                ui.weak("显卡 -1 自动选择，指定独显编号可固定使用该设备。预算为 0 时自动分配。");
                *changed |= ui
                    .checkbox(&mut h.fast, "四步快速模式 · 需要 pi-H3 4-step 适配器")
                    .changed();
                if h.fast {
                    *changed |= choose(ui, "适配器", &mut h.adapter, &["safetensors"]);
                }
                ui.horizontal_wrapped(|ui| {
                    for (label, estimate) in [("估算内存", true), ("生成有声视频", false)]
                    {
                        if ui
                            .add_enabled(self.rx.is_none(), egui::Button::new(label))
                            .clicked()
                        {
                            run = Some(estimate);
                        }
                    }
                });
            },
        );
        if let Some(estimate) = run {
            let cfg = h.clone();
            let dir = self.data_dir.clone();
            self.persist();
            self.run("正在运行 H3…", move |tx, cancel| {
                cfg.run(dir, estimate, tx, cancel)
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_mode_ignores_old_references_and_passes_budgets() {
        let cfg = VideoSettings {
            images: vec!["unused.png".into()],
            device: 1,
            vram: 6200,
            width: 641,
            ..Default::default()
        };
        let args = cfg.args(true, Path::new("test.webm")).unwrap();
        assert!(!args.iter().any(|s| s == "-i"));
        assert!(args.windows(2).any(|pair| pair == ["-s", "640,256"]));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--vram-budget", "6200"]));
        assert!(args.contains(&"--estimate-memory".to_owned()));
    }
}
