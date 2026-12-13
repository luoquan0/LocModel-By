use egui::{Color32, FontFamily, FontId, RichText, Vec2};
pub const BLUE: Color32 = Color32::from_rgb(53, 91, 230);
pub const INK: Color32 = Color32::from_rgb(29, 36, 55);
pub const MUTED: Color32 = Color32::from_rgb(115, 126, 147);
pub const BG: Color32 = Color32::from_rgb(247, 249, 253);
pub const LINE: Color32 = Color32::from_rgb(230, 235, 244);

pub fn app_icon() -> egui::IconData {
    let mut rgba = vec![0; 32 * 32 * 4];
    for y in 0..32 {
        for x in 0..32 {
            let i = (y * 32 + x) * 4;
            let letter = (9..=12).contains(&x) && (7..=24).contains(&y)
                || (9..=23).contains(&x) && (21..=24).contains(&y);
            rgba[i..i + 4].copy_from_slice(if letter {
                &[255, 255, 255, 255]
            } else {
                &[53, 91, 230, 255]
            });
        }
    }
    egui::IconData {
        rgba,
        width: 32,
        height: 32,
    }
}

pub fn install(ctx: &egui::Context, dark: bool, font_size: f32) {
    let mut fonts = egui::FontDefinitions::default();
    for path in [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/Deng.ttf",
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ] {
        if let Ok(data) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".into(), egui::FontData::from_owned(data));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk".into());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
    style(ctx, dark, font_size);
}
pub fn style(ctx: &egui::Context, dark: bool, font_size: f32) {
    // egui stores distinct styles for each theme. Select the user's theme before
    // mutating it so the first native system-theme event cannot switch to a
    // different, uncustomized style.
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    if !dark {
        v.panel_fill = BG;
        v.window_fill = Color32::WHITE;
        v.extreme_bg_color = Color32::from_rgb(242, 245, 250);
        v.override_text_color = None;
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
        v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, INK);
        v.widgets.inactive.bg_fill = Color32::WHITE;
        v.widgets.inactive.weak_bg_fill = Color32::WHITE;
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, Color32::from_rgb(207, 217, 235));
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, INK);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(232, 238, 255);
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, BLUE);
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, BLUE);
        // egui also uses the active foreground for all strong text.
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, INK);
        v.hyperlink_color = Color32::from_rgb(41, 77, 191);
    } else {
        v.panel_fill = Color32::from_rgb(17, 22, 31);
        v.window_fill = Color32::from_rgb(28, 34, 47);
        v.extreme_bg_color = Color32::from_rgb(18, 24, 35);
        v.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(220, 228, 242);
        v.widgets.noninteractive.bg_stroke.color = Color32::from_rgb(57, 68, 87);
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(37, 46, 63);
        v.widgets.inactive.bg_fill = Color32::from_rgb(41, 51, 69);
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, Color32::from_rgb(66, 80, 102));
        v.widgets.inactive.fg_stroke.color = Color32::from_rgb(222, 230, 248);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(49, 63, 95);
        v.hyperlink_color = Color32::from_rgb(151, 185, 255);
    }
    v.selection.bg_fill = BLUE;
    v.selection.stroke = egui::Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.hovered.bg_fill = if dark {
        Color32::from_rgb(49, 63, 95)
    } else {
        Color32::from_rgb(232, 238, 255)
    };
    let pressed = if dark {
        BLUE
    } else {
        Color32::from_rgb(213, 225, 255)
    };
    v.widgets.active.bg_fill = pressed;
    v.widgets.active.weak_bg_fill = pressed;
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, BLUE);
    v.widgets.noninteractive.rounding = 6.0.into();
    v.widgets.inactive.rounding = 6.0.into();
    v.widgets.hovered.rounding = 6.0.into();
    v.widgets.active.rounding = 6.0.into();
    v.window_rounding = 12.0.into();
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(10.0, 10.0);
        s.spacing.button_padding = Vec2::new(10.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(font_size));
        s.text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(font_size));
        s.text_styles.insert(
            egui::TextStyle::Small,
            FontId::proportional((font_size - 2.0).max(10.0)),
        );
        s.text_styles.insert(
            egui::TextStyle::Heading,
            FontId::proportional(font_size + 7.0),
        );
    });
}
pub fn card(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::none()
        .fill(if ui.visuals().dark_mode {
            Color32::from_rgb(28, 34, 47)
        } else {
            Color32::WHITE
        })
        .rounding(12.0_f32)
        .stroke(egui::Stroke::new(
            1.0_f32,
            if ui.visuals().dark_mode {
                Color32::from_rgb(54, 63, 79)
            } else {
                LINE
            },
        ))
        .inner_margin(20.0_f32)
}
pub fn primary(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).color(Color32::WHITE))
        .fill(BLUE)
        .rounding(8.0_f32)
}
pub fn pill(ui: &mut egui::Ui, text: &str, ready: bool) {
    let c = match (ui.visuals().dark_mode, ready) {
        (true, true) => Color32::from_rgb(87, 209, 168),
        (true, false) => Color32::from_rgb(172, 188, 214),
        (false, true) => Color32::from_rgb(19, 118, 84),
        (false, false) => Color32::from_rgb(87, 102, 132),
    };
    egui::Frame::none()
        .fill(c.gamma_multiply(0.11))
        .rounding(20.0_f32)
        .inner_margin(egui::Margin::symmetric(10.0, 5.0))
        .show(ui, |ui| {
            ui.label(RichText::new(format!("●  {}", text)).size(11.0).color(c));
        });
}
pub fn small_label(ui: &mut egui::Ui, text: impl Into<String>) {
    let c = if ui.visuals().dark_mode {
        Color32::from_rgb(170, 184, 208)
    } else {
        Color32::from_rgb(92, 107, 132)
    };
    ui.label(RichText::new(text.into()).size(12.0).color(c));
}
pub fn icon(ui: &mut egui::Ui, id: usize, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = size * 0.30;
    let stroke = egui::Stroke::new(1.6_f32, color);
    let xy = |x: f32, y: f32| c + Vec2::new(r * x, r * y);
    let line = |a: f32, b: f32, d: f32, e: f32| {
        p.line_segment([xy(a, b), xy(d, e)], stroke);
    };
    let frame = |w: f32, h: f32| {
        p.rect_stroke(
            egui::Rect::from_center_size(c, Vec2::new(w * r, h * r)),
            2.,
            stroke,
        );
    };
    match id {
        0 => {
            for x in [-1.0, 1.0] {
                for y in [-1.0, 1.0] {
                    p.rect_stroke(
                        egui::Rect::from_center_size(
                            c + Vec2::new(x * r * 0.64, y * r * 0.64),
                            Vec2::splat(r),
                        ),
                        2.0,
                        stroke,
                    );
                }
            }
        }
        1 => {
            p.rect_stroke(
                egui::Rect::from_center_size(c, Vec2::new(r * 2.3, r * 1.8)),
                4.0,
                stroke,
            );
            p.line_segment(
                [
                    c + Vec2::new(-r * 0.6, r * 0.9),
                    c + Vec2::new(-r * 0.8, r * 1.4),
                ],
                stroke,
            );
        }
        2 => {
            frame(2.1, 1.6);
            line(0., -0.8, 0., -1.3);
            for x in [-0.45, 0.45] {
                p.circle_filled(xy(x, 0.), 1.4, color);
            }
        }
        4 => {
            line(0., -1.1, 0., 0.45);
            line(-0.6, -0.05, 0., 0.5);
            line(0., 0.5, 0.6, -0.05);
            line(-1., 0.6, -1., 1.05);
            line(-1., 1.05, 1., 1.05);
            line(1., 1.05, 1., 0.6);
        }
        5 => {
            frame(1.8, 1.8);
            frame(0.8, 0.8);
            for n in [-0.5, 0.5] {
                for d in [-1., 1.] {
                    line(n, d * 0.9, n, d * 1.3);
                    line(d * 0.9, n, d * 1.3, n);
                }
            }
        }
        6 => {
            frame(2.3, 1.65);
            line(0., 0.85, 0., 1.25);
            line(-0.6, 1.25, 0.6, 1.25);
        }
        7 => {
            frame(2.25, 1.9);
            p.circle_filled(xy(0.52, -0.4), 1.45, color);
            line(-1., 0.65, -0.32, -0.15);
            line(-0.32, -0.15, 0.85, 0.9);
        }
        8 => {
            frame(2.45, 1.8);
            p.add(egui::Shape::convex_polygon(
                vec![xy(-0.28, -0.52), xy(0.55, 0.), xy(-0.28, 0.52)],
                color,
                egui::Stroke::NONE,
            ));
        }
        9 => {
            frame(1.8, 1.55);
            line(-1.32, -0.5, -1.32, 1.18);
            line(-1.32, 1.18, 0.7, 1.18);
            line(-0.6, 0.3, 0.55, 0.3);
        }
        10 => {
            frame(2.1, 1.95);
            line(0., -0.95, 0., 0.95);
            line(-0.65, -0.4, -0.3, -0.4);
            line(0.3, -0.4, 0.65, -0.4);
        }
        11 => {
            p.circle_stroke(c, r * 1.15, stroke);
            line(0., -0.72, 0., 0.);
            line(0., 0., 0.56, 0.36);
        }
        12 => {
            for d in [-1., 1.] {
                p.circle_stroke(xy(-0.62 * d, 0.52 * d), r * 0.6, stroke);
            }
            line(-0.5, 0.4, 0.5, -0.4);
        }
        13 => {
            p.circle_stroke(c, r, stroke);
            p.line_segment(
                [c - Vec2::new(r * 0.45, 0.0), c + Vec2::new(r * 0.45, 0.0)],
                stroke,
            );
            p.line_segment(
                [c - Vec2::new(0.0, r * 0.45), c + Vec2::new(0.0, r * 0.45)],
                stroke,
            );
        }
        3 => {
            for y in [-1.0, 0.0, 1.0] {
                let rect = egui::Rect::from_center_size(
                    c + Vec2::new(0.0, y * r * 0.8),
                    Vec2::new(r * 2.2, r * 0.55),
                );
                p.rect_stroke(rect, 2.0, stroke);
            }
        }
        14 => {
            for (y, x) in [(-0.85, 0.45), (0., -0.45), (0.85, 0.45)] {
                line(-1.15, y, x - 0.25, y);
                line(x + 0.25, y, 1.15, y);
                p.circle_stroke(xy(x, y), r * 0.25, stroke);
            }
        }
        _ => {
            frame(2.3, 1.85);
            line(-0.75, -0.4, -0.3, 0.);
            line(-0.3, 0., -0.75, 0.4);
            line(0., 0.4, 0.7, 0.4);
        }
    }
}
fn formula(ui: &mut egui::Ui, source: &str, display: bool) {
    let source = source.trim();
    if source.len() > 1200
        || source.matches('{').count() > 80
        || source.contains("\\rule")
        || source.contains("\\hspace")
        || source.contains("\\kern")
    {
        ui.monospace(source);
        return;
    }
    let fg = ui.visuals().text_color();
    let key = egui::Id::new(("formula", source, fg, display));
    let texture = ui
        .ctx()
        .data_mut(|d| d.get_temp::<Option<egui::TextureHandle>>(key))
        .unwrap_or_else(|| {
            let handle = (|| {
                let font = latex_rust::MathFont::stix_two_math().ok()?;
                let opts = latex_rust::PngOptions {
                    display,
                    color: latex_rust::Color::rgb(fg.r(), fg.g(), fg.b()),
                    ..Default::default()
                };
                let png =
                    std::panic::catch_unwind(|| latex_rust::latex_to_png(source, &font, &opts))
                        .ok()?
                        .ok()?;
                let img = image::load_from_memory(&png).ok()?.to_rgba8();
                let pixels = egui::ColorImage::from_rgba_unmultiplied(
                    [img.width() as usize, img.height() as usize],
                    img.as_raw(),
                );
                Some(
                    ui.ctx()
                        .load_texture("formula", pixels, egui::TextureOptions::LINEAR),
                )
            })();
            ui.ctx().data_mut(|d| d.insert_temp(key, handle.clone()));
            handle
        });
    if let Some(t) = texture {
        let size = t.size_vec2() * (ui.text_style_height(&egui::TextStyle::Body) / 24.);
        ui.add(
            egui::Image::new(&t).fit_to_exact_size(size * (ui.available_width() / size.x).min(1.)),
        )
        .on_hover_text(source);
    } else {
        ui.monospace(source);
    }
}

pub fn markdown(ui: &mut egui::Ui, text: &str, id: &str) {
    let mut code = false;
    let mut block = String::new();
    let mut language = String::new();
    let mut index = 0;
    let mut math = None::<String>;
    for line in text.lines() {
        if let Some(block) = &mut math {
            if matches!(line.trim(), "$$" | r"\]") {
                formula(ui, block, true);
                math = None;
            } else {
                block.push_str(line);
                block.push(' ');
            }
            continue;
        }
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            if code {
                code_block(ui, &block, &language, &format!("{id}-{index}"));
                block.clear();
                index += 1;
            } else {
                language = rest.trim().into();
            }
            code = !code;
            continue;
        }
        if code {
            block.push_str(line);
            block.push('\n');
            continue;
        }
        if line.is_empty() {
            ui.add_space(4.0);
            continue;
        }
        if matches!(line.trim(), "$$" | r"\[") {
            math = Some(String::new());
            continue;
        }
        if let Some(eq) = line
            .trim()
            .strip_prefix("$$")
            .and_then(|s| s.strip_suffix("$$"))
            .or_else(|| {
                line.trim()
                    .strip_prefix(r"\[")
                    .and_then(|s| s.strip_suffix(r"\]"))
            })
        {
            formula(ui, eq, true);
            continue;
        }
        if line.contains(r"\(") || line.matches('$').count() >= 2 {
            let normalized = line.replace(r"\(", "$").replace(r"\)", "$");
            if normalized.matches('$').count() % 2 == 0 {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.;
                    for (i, part) in normalized.split('$').enumerate() {
                        if part.is_empty() {
                            continue;
                        }
                        if i % 2 == 1 {
                            formula(ui, part, false);
                        } else {
                            ui.label(part);
                        }
                    }
                });
                continue;
            }
        }
        if let Some(s) = line.strip_prefix("### ") {
            ui.label(RichText::new(s).strong().size(17.0));
        } else if let Some(s) = line.strip_prefix("## ") {
            ui.label(RichText::new(s).strong().size(19.0));
        } else if let Some(s) = line.strip_prefix("# ") {
            ui.label(RichText::new(s).strong().size(21.0));
        } else {
            let display = if let Some(s) = line.strip_prefix("- ") {
                format!("•  {s}")
            } else {
                line.into()
            };
            let mut job = egui::text::LayoutJob::default();
            for (i, part) in display.split("**").enumerate() {
                job.append(
                    part,
                    0.0,
                    egui::TextFormat {
                        font_id: ui.style().text_styles[&egui::TextStyle::Body].clone(),
                        color: ui.visuals().text_color(),
                        extra_letter_spacing: if i % 2 == 1 { 0.15 } else { 0.0 },
                        ..Default::default()
                    },
                );
            }
            ui.add(egui::Label::new(job).wrap());
        }
    }
    if let Some(s) = math {
        ui.monospace(s);
    }
    if code || !block.is_empty() {
        code_block(ui, &block, &language, &format!("{id}-{index}"));
    }
}
fn code_block(ui: &mut egui::Ui, code: &str, language: &str, id: &str) {
    egui::Frame::none()
        .fill(if ui.visuals().dark_mode {
            Color32::from_rgb(18, 23, 33)
        } else {
            Color32::from_rgb(245, 247, 251)
        })
        .rounding(8.0_f32)
        .inner_margin(12.0_f32)
        .show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(100.0));
            ui.horizontal(|ui| {
                small_label(
                    ui,
                    if language.is_empty() {
                        "CODE"
                    } else {
                        language
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("复制").clicked() {
                        ui.ctx().copy_text(code.into());
                    }
                    if ui.small_button("导出").clicked() {
                        let ext = match language {
                            "python" | "py" => "py",
                            "javascript" | "js" => "js",
                            "typescript" | "ts" => "ts",
                            "rust" | "rs" => "rs",
                            "powershell" | "ps1" => "ps1",
                            "bash" | "sh" => "sh",
                            "html" => "html",
                            "json" => "json",
                            _ => "txt",
                        };
                        if let Some(path) = rfd::FileDialog::new()
                            .set_file_name(format!("code.{ext}"))
                            .save_file()
                        {
                            if let Err(e) = std::fs::write(path, code) {
                                ui.ctx().copy_text(format!("导出失败：{e}"));
                            }
                        }
                    }
                });
            });
            egui::ScrollArea::horizontal().id_salt(id).show(ui, |ui| {
                ui.add(
                    egui::Label::new(RichText::new(code.trim_end()).monospace()).selectable(true),
                );
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_theme_events_preserve_user_theme_and_control_style() {
        let ctx = egui::Context::default();
        for (dark, font_size) in [(false, 16.0), (true, 18.0), (false, 14.0)] {
            style(&ctx, dark, font_size);
            for system_theme in [egui::Theme::Light, egui::Theme::Dark] {
                let _ = ctx.run(
                    egui::RawInput {
                        system_theme: Some(system_theme),
                        ..Default::default()
                    },
                    |ctx| {
                        let style = ctx.style();
                        assert_eq!(style.visuals.dark_mode, dark);
                        assert_eq!(style.visuals.selection.bg_fill, BLUE);
                        assert_eq!(style.spacing.button_padding, Vec2::new(10.0, 6.0));
                        assert_eq!(style.spacing.interact_size.y, 30.0);
                        assert_eq!(style.text_styles[&egui::TextStyle::Body].size, font_size);
                        if !dark {
                            assert_eq!(style.visuals.strong_text_color(), INK);
                            assert_eq!(style.visuals.widgets.noninteractive.bg_stroke.color, LINE);
                        }
                        egui::CentralPanel::default().show(ctx, |ui| {
                            assert!(ui.button("Start").rect.height() >= 30.0);
                        });
                    },
                );
            }
        }
    }
}
