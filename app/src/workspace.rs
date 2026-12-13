use super::*;

impl Studio {
    pub(super) fn migration_ui(&mut self, ctx: &egui::Context) {
        use locmodel::migration::Progress;
        let Some(m) = &mut self.migration else {
            return;
        };
        let mut resume = false;
        if m.finished.is_none() {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            for update in m.updates.try_iter() {
                match update {
                    Progress::Copy(done, total, name) => m.progress = (done, total, name),
                    Progress::Done(Ok(dest)) => m.finished = Some(dest),
                    Progress::Done(Err(e)) => {
                        self.notice = e;
                        resume = true;
                    }
                }
            }
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(80.);
            ui.vertical_centered(|ui| {
                ui.set_max_width(580.);
                if let Some(path) = &m.finished {
                    ui.heading("迁移完成，重新打开应用后生效");
                    ui.label(path.display().to_string());
                    ui.label("原目录仍然保留。若要撤销，可以恢复到迁移前的位置。");
                    if ui.add(ui::primary("退出应用")).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button("撤销切换，继续使用原目录").clicked() {
                        match storage::save(
                            &storage::base_dir().join("data-location.json"),
                            &self.data,
                        ) {
                            Ok(()) => {
                                self.notice = "已恢复原目录，新目录的副本仍保留。".into();
                                resume = true;
                            }
                            Err(e) => self.notice = e,
                        }
                    }
                    if !self.notice.is_empty() {
                        ui.label(&self.notice);
                    }
                } else {
                    ui.heading("正在复制并校验数据");
                    ui.add(
                        egui::ProgressBar::new(m.progress.0 as f32 / m.progress.1.max(1) as f32)
                            .show_percentage(),
                    );
                    ui.label(&m.progress.2);
                    if ui.button("取消迁移").clicked() {
                        m.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        });
        if resume {
            self.migration = None;
        }
        ctx.request_repaint_after(Duration::from_millis(120));
    }
    fn can_switch(&mut self) -> bool {
        if self.request.is_some() || self.pending_task.is_some() || self.agent.running() {
            self.notice = "生成或任务正在进行，请先停止任务再切换模型。".into();
            return false;
        }
        true
    }
    fn swap_backend(&mut self, backend: Backend) {
        if self.prefs.engine.backend == backend {
            return;
        }
        self.prefs.engine.extra_args = self
            .extra_args
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let profiles = &mut self.prefs.profiles;
        let next = profiles
            .iter()
            .position(|e| e.backend == backend)
            .map(|i| profiles.remove(i))
            .unwrap_or_else(|| EngineConfig {
                backend,
                port: if backend == Backend::Magnitude {
                    10100
                } else {
                    8080
                },
                ..Default::default()
            });
        profiles.push(std::mem::replace(&mut self.prefs.engine, next));
        self.extra_args = self.prefs.engine.extra_args.join("\n");
    }
    pub(super) fn select_model(&mut self, model: String) -> bool {
        if !self.can_switch() {
            return false;
        }
        let kind = if models::is_strata(Path::new(&model)) {
            Backend::Strata
        } else {
            Backend::Llama
        };
        if self.prefs.engine.backend != kind || self.prefs.engine.model != model {
            self.engine.stop();
            self.swap_backend(kind);
            if self.prefs.engine.model != model {
                self.prefs.engine.mmproj.clear();
                self.prefs.engine.speculation = false;
                self.prefs.engine.draft_model =
                    models::find_mtp(Path::new(&model)).unwrap_or_default();
                self.prefs.engine.mtp = !self.prefs.engine.draft_model.is_empty();
            }
            self.prefs.engine.model = model;
        }
        self.prefs.remote = false;
        self.save();
        true
    }
    pub(super) fn backend_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("本地引擎");
            for backend in [Backend::Llama, Backend::Strata, Backend::Magnitude] {
                if backend == Backend::Strata {
                    ui.separator();
                    ui::small_label(ui, "加速引擎");
                }
                let selected = self.prefs.engine.backend == backend;
                if ui.selectable_label(selected, backend.name()).clicked()
                    && !selected
                    && self.can_switch()
                {
                    self.engine.stop();
                    self.swap_backend(backend);
                    self.prefs.remote = false;
                    self.notice.clear();
                    self.save();
                }
            }
        });
    }
    fn model_picker(&mut self, ui: &mut egui::Ui) {
        let mut selected = None;
        let path = &self.prefs.engine.model;
        let label = if path.is_empty() {
            "选择本地模型".to_owned()
        } else {
            Path::new(path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        };
        egui::ComboBox::from_id_salt("local-model")
            .width((ui.available_width() * 0.48).clamp(200., 460.))
            .truncate()
            .selected_text(label)
            .show_ui(ui, |ui| {
                for strata in [false, true] {
                    ui::small_label(
                        ui,
                        if strata {
                            "Strata 专用模型"
                        } else {
                            "普通模型 · GGUF"
                        },
                    );
                    let mut any = false;
                    for p in self
                        .hub
                        .model_paths()
                        .filter(|p| models::is_strata(p) == strata)
                    {
                        any = true;
                        if ui
                            .selectable_label(
                                p == Path::new(path),
                                p.file_name().unwrap_or_default().to_string_lossy(),
                            )
                            .on_hover_text(p.display().to_string())
                            .clicked()
                        {
                            selected = Some(p.to_string_lossy().to_string());
                        }
                    }
                    if !any {
                        ui.weak("暂无模型");
                    }
                }
                ui.separator();
                if ui.button("导入或管理模型").clicked() {
                    self.page = Page::Models;
                }
            });
        if let Some(path) = selected {
            self.select_model(path);
        }
    }
    pub(super) fn overview(&mut self, ui: &mut egui::Ui) {
        ui::card(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui::icon(ui, 5, 26., ui::BLUE);
                ui.label(RichText::new("推理服务").size(18.).strong());
                ui::pill(ui, self.engine_label(), self.engine.is_ready());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.link("引擎设置  →").clicked() {
                        self.page = Page::Engine;
                    }
                });
            });
            self.backend_tabs(ui);
            ui.horizontal_wrapped(|ui| {
                self.model_picker(ui);
                let active = matches!(
                    self.engine.state,
                    EngineState::Starting | EngineState::Ready
                );
                if active {
                    if ui.button("停止引擎").clicked() && self.can_switch() {
                        self.engine.stop();
                    }
                } else if self.prefs.engine.executable.is_empty() {
                    if ui.add(ui::primary("安装引擎")).clicked() {
                        self.page = Page::Downloads;
                    }
                } else if self.prefs.engine.model.is_empty() {
                    if ui.add(ui::primary("选择模型")).clicked() {
                        self.page = if self.prefs.engine.backend == Backend::Magnitude {
                            Page::Engine
                        } else {
                            Page::Models
                        };
                    }
                } else if ui.add(ui::primary("启动模型")).clicked() {
                    self.start_engine();
                }
                if ui.button("模型库").clicked() {
                    self.page = Page::Models;
                }
                if ui.button("配置 API").clicked() {
                    self.page = Page::Connections;
                }
            });
            if self.prefs.remote {
                ui::small_label(
                    ui,
                    format!(
                        "对话使用外部 API  ·  {}",
                        self.integrations.connection_config().model
                    ),
                );
            } else if let EngineState::Failed(e) = &self.engine.state {
                ui.colored_label(ui.visuals().error_fg_color, e);
            } else if self.prefs.engine.model.is_empty() {
                ui::small_label(
                    ui,
                    "首次使用可在下载中心获取引擎和模型，已有文件可直接从模型库导入。",
                );
            } else {
                ui::small_label(
                    ui,
                    format!(
                        "{}  ·  上下文 {}  ·  {}",
                        self.prefs.engine.backend.name(),
                        self.prefs.engine.ctx_size,
                        self.prefs.engine.base_url()
                    ),
                );
            }
        });
        ui.add_space(6.);
        ui.columns(2, |columns| {
            let ui = &mut columns[0];
            ui::card(ui).show(ui, |ui| {
                ui.set_min_size(egui::vec2(ui.available_width(), 174.));
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("最近对话").size(17.).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::primary("＋ 新对话")).clicked() {
                            self.new_chat();
                        }
                    });
                });
                let mut empty = true;
                for c in self
                    .conversations
                    .iter()
                    .rev()
                    .filter(|c| !c.messages.is_empty())
                    .take(4)
                {
                    empty = false;
                    ui.horizontal(|ui| {
                        ui::small_label(ui, &c.date);
                        if ui
                            .add(egui::Button::new(&c.title).truncate().frame(false))
                            .clicked()
                        {
                            self.selected = c.id.clone();
                            self.input.clear();
                            self.attachments.clear();
                            self.attachment_rx = None;
                            self.web_enabled = false;
                            self.page = Page::Chat;
                        }
                    });
                }
                if empty {
                    ui.add_space(14.);
                    ui.label("还没有对话记录");
                    ui::small_label(ui, "从一个问题或一份文档开始，最近的对话会保存在这里。");
                    if ui.link("打开对话  →").clicked() {
                        self.page = Page::Chat;
                    }
                }
            });
            let ui = &mut columns[1];
            ui::card(ui).show(ui, |ui| {
                ui.set_min_size(egui::vec2(ui.available_width(), 174.));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("本机资源").size(17.).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.link("硬件详情  →").clicked() {
                            self.page = Page::Hardware;
                        }
                    });
                });
                ui.label(self.hub.hardware_summary());
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(format!("本地模型   {}", self.hub.model_count()))
                        .clicked()
                    {
                        self.page = Page::Models;
                    }
                    if ui
                        .button(format!("下载中   {}", self.hub.download_count()))
                        .clicked()
                    {
                        self.page = Page::Downloads;
                    }
                });
            });
        });
        ui.add_space(6.);
        ui::card(ui).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for p in [
                    Page::Agent,
                    Page::Knowledge,
                    Page::Media,
                    Page::Workflows,
                    Page::Tasks,
                ] {
                    ui.horizontal(|ui| {
                        ui::icon(ui, p as usize, 21., ui::BLUE);
                        if ui.add(egui::Button::new(p.title()).frame(false)).clicked() {
                            self.page = p;
                        }
                    });
                }
            });
        });
    }
}
