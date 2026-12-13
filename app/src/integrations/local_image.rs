use super::*;
use h3::choose;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Weights {
    model: String,
    llm: String,
    vae: String,
    tokenizer: String,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct ImageSettings {
    exe: String,
    moss: bool,
    krea_files: Weights,
    moss_files: Weights,
    offload: bool,
}
impl ImageSettings {
    fn args(&self, c: &Config, pending: &Path, iteration: u32) -> Result<Vec<String>, String> {
        let files = if self.moss {
            &self.moss_files
        } else {
            &self.krea_files
        };
        if !Path::new(&self.exe).is_file() {
            return Err("请选择 sd-cli.exe。".into());
        }
        let mut args = Vec::new();
        for (flag, label, path) in [
            ("--diffusion-model", "扩散模型", &files.model),
            ("--llm", "文本编码器", &files.llm),
            ("--vae", "VAE", &files.vae),
            ("--tokenizer", "分词器", &files.tokenizer),
        ] {
            if flag == "--tokenizer" && !self.moss {
                continue;
            }
            if !Path::new(path).is_file() {
                return Err(format!("请检查{label}文件。"));
            }
            args.extend([flag.to_string(), path.to_owned()]);
        }
        let seed = if c.seed < 0 {
            -1
        } else {
            c.seed.saturating_add(iteration.into())
        };
        args.extend([
            "-p".into(),
            c.prompt.clone(),
            "-W".into(),
            (c.width / 16 * 16).to_string(),
            "-H".into(),
            (c.height / 16 * 16).to_string(),
            "--steps".into(),
            if self.moss { 30 } else { 8 }.to_string(),
            "--cfg-scale".into(),
            if self.moss { "3.0" } else { "1.0" }.into(),
            "-s".into(),
            seed.to_string(),
            "-o".into(),
            pending.display().to_string(),
        ]);
        if self.offload {
            args.push("--offload-to-cpu".into());
        }
        Ok(args)
    }
}
impl Integrations {
    pub(super) fn local_image_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut generate = false;
        let busy = self.is_busy();
        card(
            ui,
            "本地文生图",
            "使用 stable-diffusion.cpp 的 sd-cli。引擎可在下载中心获取，权重需单独准备。",
            |ui| {
                let settings = &mut self.config.local_image;
                ui.horizontal_wrapped(|ui|{
                self.dirty|=ui.selectable_value(&mut settings.moss,false,"Krea 2 Turbo · 8 步").changed();
                self.dirty|=ui.selectable_value(&mut settings.moss,true,"MOSS-Image · 30 步").changed();
                let guide=if settings.moss{"moss_image"}else{"krea2"};
                ui.hyperlink_to("权重清单和下载地址",format!("https://github.com/leejet/stable-diffusion.cpp/blob/master/docs/models/{guide}.md"));
            });
                let weights = if settings.moss {
                    &mut settings.moss_files
                } else {
                    &mut settings.krea_files
                };
                let exts = &["safetensors", "gguf", "bin"];
                self.dirty |= choose(ui, "绘图引擎", &mut settings.exe, &["exe"]);
                self.dirty |= choose(ui, "扩散模型", &mut weights.model, exts);
                self.dirty |= choose(ui, "文本编码器", &mut weights.llm, exts);
                self.dirty |= choose(ui, "VAE", &mut weights.vae, exts);
                if settings.moss {
                    self.dirty |= choose(ui, "分词器", &mut weights.tokenizer, &["json"]);
                }
                self.dirty |= ui
                    .add(
                        egui::TextEdit::multiline(&mut self.config.prompt)
                            .hint_text("描述你想生成的画面")
                            .desired_width(f32::INFINITY)
                            .desired_rows(3),
                    )
                    .changed();
                ui.horizontal_wrapped(|ui| {
                    for (label, value) in [
                        ("宽", &mut self.config.width),
                        ("高", &mut self.config.height),
                    ] {
                        ui.label(label);
                        self.dirty |= ui
                            .add(egui::DragValue::new(value).range(256..=4096).speed(16))
                            .changed();
                    }
                    ui.label("张数");
                    self.dirty |= ui
                        .add(egui::DragValue::new(&mut self.config.batch).range(1..=20))
                        .changed();
                    self.dirty |= ui
                        .checkbox(&mut settings.offload, "部分卸载到 CPU")
                        .changed();
                    generate = ui
                        .add_enabled(
                            !busy && !self.config.prompt.trim().is_empty(),
                            egui::Button::new("开始生成"),
                        )
                        .clicked();
                });
            },
        );
        if generate {
            self.persist();
            let c = self.config.clone();
            let dir = self.data_dir.clone();
            self.run("正在准备绘图引擎…", move |tx, cancel| {
                let cfg = &c.local_image;
                let total = c.batch.clamp(1, 20);
                let mut output = vec![];
                for i in 0..total {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let _ = tx.send(Event::Status(format!("正在本机绘图 · {} / {total}", i + 1)));
                    let path = dir.join(format!("preview-{}.png", crate::storage::id()));
                    let args = cfg.args(&c, &path, i)?;
                    let tail = h3::run_cli(&cfg.exe, &args, &path, &cancel)?;
                    let bytes =
                        std::fs::read(&path).map_err(|_| format!("引擎未生成图片。{tail}"))?;
                    image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
                    let name = if cfg.moss {
                        "MOSS-Image"
                    } else {
                        "Krea 2 Turbo"
                    };
                    output.push(backend::write_artifact(
                        &dir,
                        &bytes,
                        "png",
                        &c.prompt,
                        name,
                        serde_json::json!({"batch_index":i+1}),
                    )?);
                    let _ = std::fs::remove_file(path);
                }
                let _ = tx.send(Event::Artifacts(output));
                Ok(())
            });
        }
        if let Some(id) = self.selected_artifact.clone() {
            self.artifact_preview(ui, ctx, &id);
        }
    }
}
