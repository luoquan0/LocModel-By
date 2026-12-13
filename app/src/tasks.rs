use crate::storage;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub enabled: bool,
    pub next: i64,
    pub interval_minutes: u64,
    pub last_result: String,
    pub last_run: String,
    pub webhook: String,
}
impl Default for Task {
    fn default() -> Self {
        Self {
            id: storage::id(),
            name: "每日助手".into(),
            prompt: String::new(),
            enabled: true,
            next: Utc::now().timestamp() + 3600,
            interval_minutes: 1440,
            last_result: String::new(),
            last_run: String::new(),
            webhook: String::new(),
        }
    }
}
pub struct Tasks {
    pub items: Vec<Task>,
    path: PathBuf,
    pub notice: String,
    draft: Task,
    when: String,
    run_now: Option<Task>,
    pub running: Option<String>,
}
impl Tasks {
    pub fn new(dir: &Path) -> Self {
        let path = dir.join("tasks.json");
        let (items, notice) = match storage::load(&path) {
            Ok(v) => (v, String::new()),
            Err(e) => (vec![], e),
        };
        Self {
            items,
            path,
            notice,
            draft: Task::default(),
            when: (Local::now() + chrono::Duration::hours(1))
                .format("%Y-%m-%d %H:%M")
                .to_string(),
            run_now: None,
            running: None,
        }
    }
    fn persist(&mut self) {
        if let Err(e) = storage::save(&self.path, &self.items) {
            self.notice = e;
        }
    }
    pub fn due(&mut self) -> Option<Task> {
        if self.running.is_some() {
            return None;
        }
        let task = self.run_now.take().or_else(|| {
            self.items
                .iter()
                .find(|t| t.enabled && t.next <= Utc::now().timestamp())
                .cloned()
        });
        if let Some(t) = &task {
            self.running = Some(t.id.clone());
            if let Some(row) = self.items.iter_mut().find(|x| x.id == t.id) {
                advance(row, Utc::now().timestamp());
            }
            self.persist();
        }
        task
    }
    pub fn finish(&mut self, id: &str, result: &str) {
        if let Some(t) = self.items.iter_mut().find(|t| t.id == id) {
            t.last_result = result.into();
            t.last_run = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        }
        self.running = None;
        self.persist();
    }
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        ui.label("在应用运行或缩到托盘时按计划执行，结果会保存为一段对话。休眠期间错过的任务恢复后只补执行一次。");
        ui.small("任务使用当前对话连接；本地引擎未运行时会尝试启动。定时任务不执行 Agent 命令。联网内容需要在提示中提供可访问来源。");
        ui.add_space(16.0);
        egui::Frame::group(ui.style()).inner_margin(16.0).show(ui,|ui|{
   ui.heading("创建任务");ui.add_space(8.0);
   egui::Grid::new("schedule-form").num_columns(2).spacing([16.0,12.0]).show(ui,|ui|{
    ui.label("任务名称");ui.text_edit_singleline(&mut self.draft.name);ui.end_row();
    ui.label("首次执行（本机时间）");ui.add(egui::TextEdit::singleline(&mut self.when).hint_text("2026-12-04 09:00"));ui.end_row();
    ui.label("重复间隔");ui.horizontal(|ui|{egui::ComboBox::from_id_salt("repeat").selected_text(match self.draft.interval_minutes{0=>"仅一次",60=>"每小时",1440=>"每天",10080=>"每周",_=>"自定义"}).show_ui(ui,|ui|{for(v,n)in[(0,"仅一次"),(60,"每小时"),(1440,"每天"),(10080,"每周")]{ui.selectable_value(&mut self.draft.interval_minutes,v,n);}});ui.add(egui::DragValue::new(&mut self.draft.interval_minutes).range(0..=525600).suffix(" 分钟"));});ui.end_row();
   });
   ui.add_space(8.0);ui.add(egui::TextEdit::multiline(&mut self.draft.prompt).desired_width(f32::INFINITY).desired_rows(4).hint_text("例如：根据知识库，整理本周项目进度和下一步行动。"));
   ui.collapsing("完成后推送（可选）",|ui|{ui.small("填入你授权接收任务结果的 Webhook。保存后该任务每次完成会发送 JSON {title, content}。可接入自建服务或消息转发器。");ui.add(egui::TextEdit::singleline(&mut self.draft.webhook).password(true).hint_text("https://...").desired_width(450.0));});
   if ui.button("＋ 保存任务").clicked(){match parse_time(&self.when){Ok(ts)if !self.draft.prompt.trim().is_empty()=>{self.draft.id=storage::id();self.draft.next=ts;self.items.push(self.draft.clone());self.draft=Task::default();self.notice="任务已保存".into();self.persist();},Ok(_)=>self.notice="请输入任务内容".into(),Err(e)=>self.notice=e}}
  });
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
        ui.add_space(20.0);
        let mut changed = false;
        let mut remove = None;
        for t in &mut self.items {
            egui::Frame::group(ui.style())
                .inner_margin(14.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        changed |= ui.checkbox(&mut t.enabled, &t.name).changed();
                        if ui
                            .add_enabled(self.running.is_none(), egui::Button::new("立即执行"))
                            .clicked()
                        {
                            self.run_now = Some(t.clone());
                        }
                        if ui.small_button("移除任务").clicked() {
                            remove = Some(t.id.clone());
                        }
                    });
                    let date = DateTime::from_timestamp(t.next, 0)
                        .map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_default();
                    ui.small(format!(
                        "下次：{date}  ·  {}",
                        if t.interval_minutes == 0 {
                            "仅一次".into()
                        } else {
                            format!("每 {} 分钟", t.interval_minutes)
                        }
                    ));
                    ui.label(&t.prompt);
                    if !t.last_result.is_empty() {
                        ui.collapsing(format!("上次结果 · {}", t.last_run), |ui| {
                            ui.label(&t.last_result);
                        });
                    }
                });
        }
        if let Some(id) = remove {
            self.items.retain(|t| t.id != id);
            changed = true;
        }
        if changed {
            self.persist();
        }
    }
}
fn parse_time(s: &str) -> Result<i64, String> {
    let dt = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M")
        .map_err(|_| "时间格式应为 2026-12-04 09:00".to_owned())?;
    Local
        .from_local_datetime(&dt)
        .single()
        .map(|d| d.timestamp())
        .ok_or_else(|| "该本机时间不存在或有歧义，请换一个时间".into())
}
fn advance(t: &mut Task, now: i64) {
    if t.interval_minutes == 0 {
        t.enabled = false;
    } else {
        let step = (t.interval_minutes.min(525600) * 60) as i64;
        let skipped = ((now - t.next).max(0) / step) + 1;
        t.next = t.next.saturating_add(skipped.saturating_mul(step));
    }
}
pub fn push_result(url: &str, title: &str, content: &str) -> Result<(), String> {
    if url.is_empty() {
        return Ok(());
    }
    let parsed = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if !["https", "http"].contains(&parsed.scheme()) {
        return Err("Webhook 必须使用 HTTP(S)".into());
    }
    let c = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(25))
        .build()
        .map_err(|e| e.to_string())?;
    c.post(parsed)
        .json(&serde_json::json!({"title":title,"content":content}))
        .send()
        .map_err(|_| "推送连接失败，请检查 Webhook".to_owned())?
        .error_for_status()
        .map_err(|e| format!("推送失败：HTTP {:?}", e.status()))?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missed_intervals_execute_only_once() {
        let mut t = Task {
            next: 100,
            interval_minutes: 1,
            ..Default::default()
        };
        advance(&mut t, 301);
        assert_eq!(t.next, 340);
        assert!(t.enabled);
    }
    #[test]
    fn one_shot_disables() {
        let mut t = Task {
            interval_minutes: 0,
            ..Default::default()
        };
        advance(&mut t, 100);
        assert!(!t.enabled);
    }
    #[test]
    fn bad_date_rejected() {
        assert!(parse_time("2026-13-66 25:61").is_err());
    }
}
