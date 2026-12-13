use super::{Artifact, CancelTarget, Config, ConnectionConfig, Event};
use base64::Engine;
use reqwest::blocking::{Client, Response};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::Sender,
    Arc,
};
use std::time::{Duration, Instant};

fn client(base: &str, seconds: u64) -> Result<Client, String> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(seconds));
    if reqwest::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host.ends_with(".localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| e.to_string())
}
fn endpoint(base: &str, route: &str) -> Result<String, String> {
    let parsed =
        reqwest::Url::parse(base.trim()).map_err(|_| "服务地址不是有效 URL。".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("服务地址必须使用 HTTP 或 HTTPS。".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("请使用密钥字段，不要把用户名或密码写入 URL。".into());
    }
    Ok(format!("{}{}", base.trim().trim_end_matches('/'), route))
}
fn response_json(response: Response) -> Result<Value, String> {
    let status = response.status();
    let mut text = String::new();
    response
        .take(32 * 1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|e| format!("读取服务响应失败：{e}"))?;
    if !status.is_success() {
        return Err(format!(
            "服务返回 HTTP {}：{}",
            status.as_u16(),
            text.chars().take(900).collect::<String>()
        ));
    }
    serde_json::from_str(&text).map_err(|e| format!("服务未返回有效 JSON：{e}"))
}

fn post_json_cancellable(
    api: Client,
    url: String,
    payload: Value,
    cancel: &AtomicBool,
) -> Result<Option<Value>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = api
            .post(url)
            .json(&payload)
            .send()
            .map_err(|e| format!("生成请求失败：{e}"))
            .and_then(response_json);
        let _ = tx.send(result);
    });
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(result) => return result.map(Some),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("生成请求意外中断。".into())
            }
        }
    }
}
pub(super) fn get_json(base: &str, route: &str) -> Result<Value, String> {
    response_json(
        client(base, 30)?
            .get(endpoint(base, route)?)
            .send()
            .map_err(|e| format!("无法连接服务：{e}"))?,
    )
}

fn prompt_with_lora(config: &Config) -> String {
    let lora = config.lora.trim();
    if lora.is_empty() || !config.lora_enabled {
        return config.prompt.clone();
    }
    let tag = if lora.starts_with("<lora:") && lora.ends_with('>') {
        lora.to_owned()
    } else {
        format!("<lora:{lora}:{}>", config.lora_strength)
    };
    format!("{} {tag}", config.prompt)
}
fn artifact_dir(dir: &Path) -> Result<PathBuf, String> {
    let path = dir.join("artifacts");
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Ok(path)
}
fn unique_id() -> String {
    format!(
        "{}-{}",
        chrono::Utc::now().format("%Y%m%d-%H%M%S-%f"),
        std::process::id()
    )
}
pub(super) fn write_artifact(
    dir: &Path,
    bytes: &[u8],
    extension: &str,
    prompt: &str,
    backend: &str,
    metadata: Value,
) -> Result<Artifact, String> {
    let id = unique_id();
    let ext = safe_extension(extension);
    let file = format!("{id}.{ext}");
    let dest = artifact_dir(dir)?.join(&file);
    std::fs::write(&dest, bytes).map_err(|e| e.to_string())?;
    let artifact = Artifact {
        id,
        file,
        prompt: prompt.into(),
        backend: backend.into(),
        created: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        favorite: false,
        tags: String::new(),
        metadata,
    };
    super::write_json(&dest.with_extension(format!("{ext}.json")), &artifact)?;
    Ok(artifact)
}

pub(super) fn scan_artifacts(dir: &Path, history: &mut Vec<Artifact>) {
    history.retain(|item| safe_artifact_name(&item.file));
    let mut paths: Vec<_> = std::fs::read_dir(dir.join("artifacts"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    paths.sort();
    for path in paths {
        let Some(filename) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if history.iter().any(|a| a.file == filename) {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if safe_extension(&ext) == "bin" {
            continue;
        }
        if let Some(item) =
            super::read_json::<Artifact>(&path.with_extension(format!("{ext}.json")))
        {
            if item.file == filename && safe_artifact_name(&item.file) {
                history.push(item);
                continue;
            }
        }
        if path.is_file() {
            history.push(Artifact {
                id: unique_id(),
                file: filename.into(),
                prompt: String::new(),
                backend: "本地作品".into(),
                created: std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .map(|t| {
                        chrono::DateTime::<chrono::Local>::from(t)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_default(),
                favorite: false,
                tags: String::new(),
                metadata: json!({"source":"artifacts directory scan"}),
            });
        }
    }
}

pub(super) fn safe_artifact_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && Path::new(name).file_name().and_then(|n| n.to_str()) == Some(name)
}
fn safe_extension(extension: &str) -> &str {
    match extension {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "mp4" | "webm" | "mov" | "wav" | "mp3"
        | "flac" | "ogg" => extension,
        _ => "bin",
    }
}
fn encode_reference(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if metadata.len() > 32 * 1024 * 1024 {
        return Err(format!("参考图超过 32 MiB：{}", path.display()));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    image::load_from_memory(&bytes).map_err(|_| "参考文件不是有效图片。".to_owned())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}
pub(super) fn generate_images(
    config: Config,
    references: Vec<PathBuf>,
    dir: PathBuf,
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    let _ = tx.send(Event::CancelTarget(CancelTarget::A1111(
        config.a1111_url.clone(),
    )));
    let api = client(&config.a1111_url, 1800)?;
    let prompt = prompt_with_lora(&config);
    let refs: Vec<Option<PathBuf>> = if references.is_empty() {
        vec![None]
    } else {
        references.into_iter().map(Some).collect()
    };
    let mut artifacts = Vec::new();
    for (index, reference) in refs.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let _ = tx.send(Event::Status(format!(
            "图像任务 {}/{} 正在生成…",
            index + 1,
            refs.len()
        )));
        let mut payload = json!({"prompt":prompt,"negative_prompt":config.negative,"width":config.width / 8 * 8,"height":config.height / 8 * 8,"steps":config.steps,"cfg_scale":config.cfg,"seed":config.seed,"batch_size":config.batch.clamp(1,20),"n_iter":1,"save_images":false});
        if !config.checkpoint.trim().is_empty() {
            payload["override_settings"] = json!({"sd_model_checkpoint":config.checkpoint.trim()});
            payload["override_settings_restore_afterwards"] = json!(true);
        }
        let route = if let Some(path) = reference {
            payload["init_images"] = json!([encode_reference(path)?]);
            payload["denoising_strength"] = json!(config.denoise);
            "/sdapi/v1/img2img"
        } else {
            "/sdapi/v1/txt2img"
        };
        let Some(result) = post_json_cancellable(
            api.clone(),
            endpoint(&config.a1111_url, route)?,
            payload.clone(),
            &cancel,
        )?
        else {
            break;
        };
        let images = result["images"]
            .as_array()
            .ok_or("服务未返回 images 数组。")?;
        if images.is_empty() {
            return Err("后端返回空图像列表，请检查模型与服务日志。".into());
        }
        let info = result["info"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_else(|| result["info"].clone());
        payload.as_object_mut().unwrap().remove("init_images");
        for image in images {
            let encoded = image.as_str().ok_or("服务返回了无效图像编码。")?;
            let encoded = encoded
                .split_once(",")
                .filter(|(p, _)| p.starts_with("data:"))
                .map(|(_, b)| b)
                .unwrap_or(encoded);
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|e| format!("图像解码失败：{e}"))?;
            let format = image::guess_format(&bytes).map_err(|e| format!("图像格式不合法：{e}"))?;
            let extension = match format {
                image::ImageFormat::Jpeg => "jpg",
                image::ImageFormat::WebP => "webp",
                _ => "png",
            };
            artifacts.push(write_artifact(&dir, &bytes, extension, &config.prompt, "A1111", json!({"request":payload,"info":info,"reference":reference.as_ref().map(|p|p.file_name().unwrap_or_default().to_string_lossy())}))?);
        }
    }
    if artifacts.is_empty() {
        let _ = tx.send(Event::Done(
            "已取消等待；服务端可能仍在完成当前任务。".into(),
        ));
    } else {
        let _ = tx.send(Event::Artifacts(artifacts));
    }
    Ok(())
}

pub(super) fn generate_compatible_images(
    config: Config,
    dir: PathBuf,
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    let mut base = config.image_api_url.trim().trim_end_matches('/').to_owned();
    if !base.ends_with("/v1") {
        base.push_str("/v1");
    }
    let url = endpoint(&base, "/images/generations")?;
    let mut payload = json!({"model":config.image_api_model,"prompt":config.prompt,"n":config.batch.clamp(1,20),"size":config.image_api_size});
    if !config.image_api_model.starts_with("gpt-image") {
        payload["response_format"] = json!("b64_json");
    }
    let api = client(&url, 1800)?;
    let key = config.image_api_key.clone();
    let request_payload = payload.clone();
    let (rtx, rrx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut request = api.post(url).json(&request_payload);
        if !key.is_empty() {
            request = request.bearer_auth(key);
        }
        let result = request
            .send()
            .map_err(|e| e.to_string())
            .and_then(response_json);
        let _ = rtx.send(result);
    });
    let value = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(Event::Done(
                "已停止等待；服务端任务可能继续执行并计费。".into(),
            ));
            return Ok(());
        }
        match rrx.recv_timeout(Duration::from_millis(150)) {
            Ok(value) => break value?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err("图片 API 请求意外中断。".into()),
        }
    };
    let items = value["data"]
        .as_array()
        .ok_or("服务没有返回图像 data 数组。")?;
    let mut artifacts = Vec::new();
    let mut urls = Vec::new();
    for item in items {
        if let Some(encoded) = item["b64_json"].as_str() {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|e| format!("图像解码失败：{e}"))?;
            let ext = match image::guess_format(&bytes)
                .map_err(|e| format!("返回的图像格式无效：{e}"))?
            {
                image::ImageFormat::Jpeg => "jpg",
                image::ImageFormat::WebP => "webp",
                _ => "png",
            };
            artifacts.push(write_artifact(&dir,&bytes,ext,&config.prompt,"图片 API",json!({"request":payload,"revised_prompt":item["revised_prompt"],"usage":value["usage"]}))?);
        } else if let Some(url) = item["url"].as_str() {
            if reqwest::Url::parse(url).ok().is_some_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.username().is_empty()
                    && u.password().is_none()
            }) {
                urls.push(url.to_owned());
            }
        }
    }
    if artifacts.is_empty() && urls.is_empty() {
        return Err("服务未返回有效图像或链接。".into());
    }
    if !artifacts.is_empty() {
        let _ = tx.send(Event::Artifacts(artifacts));
    }
    if !urls.is_empty() {
        let _ = tx.send(Event::Json(
            json!({"urls":urls,"note":"服务返回远程链接，未自动下载。"}),
        ));
    }
    Ok(())
}

pub(super) fn parse_workflow(text: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("工作流 JSON 无效：{e}"))?;
    let graph = value.get("prompt").cloned().unwrap_or(value);
    if graph.get("nodes").is_some() && graph.get("links").is_some() {
        return Err("这是界面工作流格式，请从 ComfyUI 导出 API 格式。".into());
    }
    let nodes = graph
        .as_object()
        .ok_or("API 工作流必须是节点 ID 到节点的 JSON 对象。")?;
    if nodes.is_empty() {
        return Err("工作流没有节点。".into());
    }
    for (id, node) in nodes {
        if !node["class_type"].is_string() || !node["inputs"].is_object() {
            return Err(format!("节点 {id} 缺少 class_type 或 inputs 对象。"));
        }
    }
    Ok(graph)
}
pub(super) fn upload_comfy(base: &str, path: &Path) -> Result<Value, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > 256 * 1024 * 1024 {
        return Err("单个上传素材不能超过 256 MiB。".into());
    }
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("素材文件名无效。")?;
    let form = reqwest::blocking::multipart::Form::new()
        .part(
            "image",
            reqwest::blocking::multipart::Part::file(path)
                .map_err(|e| e.to_string())?
                .file_name(filename.to_owned()),
        )
        .text("type", "input")
        .text("overwrite", "false");
    response_json(
        client(base, 300)?
            .post(endpoint(base, "/upload/image")?)
            .multipart(form)
            .send()
            .map_err(|e| e.to_string())?,
    )
}
pub(super) fn run_workflow(
    base: String,
    workflow: String,
    dir: PathBuf,
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    let graph = parse_workflow(&workflow)?;
    let api = client(&base, 60)?;
    let submitted = response_json(
        api.post(endpoint(&base, "/prompt")?)
            .json(&json!({"prompt":graph,"client_id":format!("locmodel-{}",unique_id())}))
            .send()
            .map_err(|e| e.to_string())?,
    )?;
    if let Some(error) = submitted.get("error") {
        return Err(format!("ComfyUI 拒绝工作流：{error}"));
    }
    let prompt_id = submitted["prompt_id"]
        .as_str()
        .ok_or_else(|| format!("未获得任务 ID：{submitted}"))?
        .to_owned();
    let _ = tx.send(Event::CancelTarget(CancelTarget::Comfy(
        base.clone(),
        prompt_id.clone(),
    )));
    if prompt_id
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && c != '-')
    {
        return Err("服务返回的任务 ID 无效。".into());
    }
    let _ = tx.send(Event::Status(format!(
        "工作流已入队：{prompt_id}，等待后端输出…"
    )));
    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(Event::Done(format!(
                "已停止等待。服务端任务 {prompt_id} 可在 ComfyUI 中管理。"
            )));
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(3600) {
            return Err(format!(
                "等待超过 60 分钟，任务 {prompt_id} 可在 ComfyUI 中继续查看。"
            ));
        }
        let history = response_json(
            api.get(endpoint(&base, &format!("/history/{prompt_id}"))?)
                .send()
                .map_err(|e| e.to_string())?,
        )?;
        if let Some(job) = history.get(&prompt_id) {
            if job["status"]["status_str"].as_str() == Some("error") {
                return Err(format!("工作流执行失败：{}", job["status"]["messages"]));
            }
            if let Some(outputs) = job["outputs"].as_object() {
                let mut files = Vec::new();
                for (node_id, output) in outputs {
                    for kind in ["images", "gifs", "videos", "audio"] {
                        if let Some(items) = output[kind].as_array() {
                            for file in items {
                                if file["filename"].is_string() {
                                    files.push((node_id, file));
                                }
                            }
                        }
                    }
                }
                if files.is_empty() {
                    return Err("工作流已结束，但没有可下载的图像、视频或音频输出。请包含 SaveImage 或相应保存节点。".into());
                }
                let mut artifacts = Vec::new();
                for (node_id, file) in files {
                    let filename = file["filename"].as_str().unwrap();
                    let subfolder = file["subfolder"].as_str().unwrap_or("");
                    let kind = file["type"].as_str().unwrap_or("output");
                    let response = client(&base, 600)?
                        .get(endpoint(&base, "/view")?)
                        .query(&[
                            ("filename", filename),
                            ("subfolder", subfolder),
                            ("type", kind),
                        ])
                        .send()
                        .map_err(|e| e.to_string())?;
                    if !response.status().is_success() {
                        return Err(format!("下载作品失败：HTTP {}", response.status()));
                    }
                    if response.content_length().unwrap_or(0) > 1024 * 1024 * 1024 {
                        return Err("作品超过 1 GiB，请在 ComfyUI 输出目录取用。".into());
                    }
                    let mut bytes = Vec::new();
                    response
                        .take(1024 * 1024 * 1024 + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|e| e.to_string())?;
                    if bytes.len() > 1024 * 1024 * 1024 {
                        return Err("作品超过 1 GiB，请在 ComfyUI 输出目录取用。".into());
                    }
                    let ext = Path::new(filename)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("bin")
                        .to_ascii_lowercase();
                    let prompt = graph
                        .as_object()
                        .unwrap()
                        .values()
                        .filter_map(|node| node["inputs"]["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    artifacts.push(write_artifact(&dir, &bytes, &ext, &prompt, "ComfyUI", json!({"prompt_id":prompt_id,"node":node_id,"workflow":graph,"output":file}))?);
                }
                let _ = tx.send(Event::Artifacts(artifacts));
                return Ok(());
            }
        }
        for _ in 0..10 {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

pub(super) fn cancel_job(target: CancelTarget) -> Result<String, String> {
    match target {
        CancelTarget::A1111(base) => {
            let response = client(&base, 20)?
                .post(endpoint(&base, "/sdapi/v1/interrupt")?)
                .send()
                .map_err(|e| format!("发送停止请求失败：{e}"))?;
            if !response.status().is_success() {
                return Err(format!("停止生成失败：HTTP {}", response.status()));
            }
            Ok("后端已接受停止生成请求。".into())
        }
        CancelTarget::Comfy(base, prompt_id) => {
            let api = client(&base, 20)?;
            for (route, payload) in [
                ("/queue", json!({"delete":[prompt_id]})),
                ("/interrupt", json!({"prompt_id":prompt_id})),
            ] {
                let response = api
                    .post(endpoint(&base, route)?)
                    .json(&payload)
                    .send()
                    .map_err(|e| format!("停止工作流失败：{e}"))?;
                if !response.status().is_success() {
                    return Err(format!("停止工作流失败：HTTP {}", response.status()));
                }
            }
            Ok("后端已接受该工作流的取消请求。".into())
        }
    }
}

pub(super) fn list_models(config: &ConnectionConfig) -> Result<Vec<String>, String> {
    let api = client(&config.base_url, 30)?;
    let mut url = config.base_url.trim().trim_end_matches('/').to_owned();
    if !url.ends_with("/v1") {
        url.push_str("/v1");
    }
    let mut request = api.get(endpoint(&url, "/models")?);
    if config.protocol == "anthropic" {
        request = request
            .header("x-api-key", &config.api_key)
            .header("anthropic-version", "2023-06-01");
    } else if !config.api_key.is_empty() {
        request = request.bearer_auth(&config.api_key);
    }
    let value = response_json(request.send().map_err(|e| e.to_string())?)?;
    let models = value["data"]
        .as_array()
        .ok_or("服务未返回模型列表 data。可手动填写模型 ID。")?
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    Ok(models)
}

pub(super) fn parse_mcp_reply(text: &str) -> Result<Value, String> {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return Ok(v);
    }
    let mut data = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if let Some(fragment) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(fragment.trim_start());
        } else if line.is_empty() && !data.is_empty() {
            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                if v.get("result").is_some() || v.get("error").is_some() {
                    return Ok(v);
                }
            }
            data.clear();
        }
    }
    Err("MCP 服务未返回有效 JSON-RPC 结果。".into())
}
pub(super) fn mcp_request(
    url: &str,
    token: &str,
    session: Option<&str>,
    protocol: &str,
    body: Value,
) -> Result<(Value, Option<String>), String> {
    let url = endpoint(url, "")?;
    let mut request = client(&url, 90)?
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", protocol)
        .json(&body);
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    if let Some(session) = session {
        request = request.header("Mcp-Session-Id", session);
    }
    let mut response = request.send().map_err(|e| format!("MCP 连接失败：{e}"))?;
    let new_session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|s| s.to_str().ok())
        .map(str::to_owned);
    let status = response.status();
    if !status.is_success() {
        return Err(format!("MCP 服务返回 HTTP {status}"));
    }
    if body.get("id").is_none() {
        return Ok((Value::Null, new_session));
    }
    let is_sse = response
        .headers()
        .get("content-type")
        .and_then(|s| s.to_str().ok())
        .unwrap_or("")
        .contains("text/event-stream");
    let value = if is_sse {
        // Streamable HTTP responses may keep the connection open after one result.
        // Stop at the matching JSON-RPC response rather than waiting for EOF.
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(response);
        let mut block = String::new();
        let mut total = 0;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("MCP 事件流在响应前结束。".into());
            }
            total += n;
            if total > 16 * 1024 * 1024 {
                return Err("MCP 响应超过 16 MiB。".into());
            }
            block.push_str(&line);
            if line.trim().is_empty() {
                if let Ok(value) = parse_mcp_reply(&block) {
                    if value.get("id") == body.get("id") {
                        break value;
                    }
                }
                block.clear();
            }
        }
    } else {
        let mut text = String::new();
        response
            .by_ref()
            .take(16 * 1024 * 1024)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        parse_mcp_reply(&text)?
    };
    if value.get("id") != body.get("id") {
        return Err("MCP 响应 ID 与请求不匹配。".into());
    }
    if let Some(error) = value.get("error") {
        return Err(format!("MCP 工具错误：{error}"));
    }
    Ok((value.get("result").cloned().unwrap_or(value), new_session))
}
pub(super) fn connect_mcp(url: String, token: String, tx: Sender<Event>) -> Result<(), String> {
    let (init, session) = mcp_request(
        &url,
        &token,
        None,
        "2025-03-26",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"LocModel Workbench","version":env!("CARGO_PKG_VERSION")}}}),
    )?;
    let protocol = init["protocolVersion"]
        .as_str()
        .unwrap_or("2025-03-26")
        .to_owned();
    mcp_request(
        &url,
        &token,
        session.as_deref(),
        &protocol,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )?;
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..100 {
        let params = cursor
            .as_ref()
            .map(|c| json!({"cursor":c}))
            .unwrap_or_else(|| json!({}));
        let (result, _) = mcp_request(
            &url,
            &token,
            session.as_deref(),
            &protocol,
            json!({"jsonrpc":"2.0","id":page+2,"method":"tools/list","params":params}),
        )?;
        if let Some(tools) = result["tools"].as_array() {
            all.extend(tools.iter().cloned());
        }
        cursor = result["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    let _ = tx.send(Event::McpTools {
        session,
        protocol,
        tools: all,
    });
    Ok(())
}

pub(super) fn import_skill(source: &Path, root: &Path) -> Result<PathBuf, String> {
    if !source.join("SKILL.md").is_file() {
        return Err("请选择包含 SKILL.md 的技能文件夹。".into());
    }
    let source = source.canonicalize().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if root.starts_with(&source) || source.starts_with(&root) {
        return Err("请从技能库以外的文件夹导入。".into());
    }
    let name = source
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("skill");
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    let name = if name.is_empty() {
        "skill".to_owned()
    } else {
        name
    };
    let dest = root.join(format!("{name}-{}", unique_id()));
    let temp = root.join(format!(".import-{}", unique_id()));
    std::fs::create_dir(&temp).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    let mut bytes = 0u64;
    let result = copy_skill_tree(&source, &source, &temp, &mut count, &mut bytes, 0);
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&temp);
        return Err(error);
    }
    std::fs::rename(&temp, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}
fn copy_skill_tree(
    root: &Path,
    source: &Path,
    dest: &Path,
    count: &mut usize,
    bytes: &mut u64,
    depth: usize,
) -> Result<(), String> {
    if depth > 12 {
        return Err("技能目录层级过深。".into());
    }
    for entry in std::fs::read_dir(source).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink()
            || !path
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(root)
        {
            return Err("技能目录包含符号链接或外部路径，无法导入。".into());
        }
        let target = dest.join(entry.file_name());
        if meta.is_dir() {
            std::fs::create_dir(&target).map_err(|e| e.to_string())?;
            copy_skill_tree(root, &path, &target, count, bytes, depth + 1)?;
        } else if meta.is_file() {
            *count += 1;
            *bytes += meta.len();
            if *count > 1000 || *bytes > 64 * 1024 * 1024 {
                return Err("技能包超过 1000 个文件或 64 MiB。".into());
            }
            std::fs::copy(path, target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
pub(super) fn remove_skill(root: &Path, target: &Path) -> Result<(), String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let target = target.canonicalize().map_err(|e| e.to_string())?;
    if target.parent() != Some(root.as_path()) || !target.join("SKILL.md").is_file() {
        return Err("只能移除技能库内的导入副本。".into());
    }
    std::fs::remove_dir_all(target).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    fn mock_server(
        replies: Vec<(&'static str, Value)>,
    ) -> (
        String,
        std::sync::mpsc::Receiver<(String, Value)>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            for (headers, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                    request.push_str(&line);
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                tx.send((
                    request,
                    serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                ))
                .unwrap();
                let text = serde_json::to_string(&body).unwrap();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{}",text.len(),text).unwrap();
                stream.flush().unwrap();
            }
        });
        (address, rx, task)
    }

    #[test]
    fn cancellation_targets_the_submitted_comfy_job() {
        let (url, requests, server) = mock_server(vec![("", json!({})), ("", json!({}))]);
        cancel_job(CancelTarget::Comfy(url, "my-job".into())).unwrap();
        let (request, payload) = requests.recv().unwrap();
        assert!(request.starts_with("POST /queue"));
        assert_eq!(payload, json!({"delete":["my-job"]}));
        let (request, payload) = requests.recv().unwrap();
        assert!(request.starts_with("POST /interrupt"));
        assert_eq!(payload, json!({"prompt_id":"my-job"}));
        server.join().unwrap();
    }

    #[test]
    fn cancellation_reaches_a1111_interrupt_endpoint() {
        let (url, requests, server) = mock_server(vec![("", json!({}))]);
        cancel_job(CancelTarget::A1111(url)).unwrap();
        let (request, _) = requests.recv().unwrap();
        assert!(request.starts_with("POST /sdapi/v1/interrupt"));
        server.join().unwrap();
    }

    #[test]
    fn image_generation_sends_real_parameters_and_saves_output() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
        let (url, requests, server) = mock_server(vec![(
            "",
            json!({"images":[encoded],"info":"{\"seed\":123}"}),
        )]);
        let config = Config {
            a1111_url: url,
            prompt: "test scene".into(),
            seed: 123,
            steps: 12,
            lora: "test-style".into(),
            lora_enabled: true,
            lora_strength: 0.65,
            ..Config::default()
        };
        let tmp = std::env::temp_dir().join(format!("locmodel-images-test-{}", unique_id()));
        let (tx, rx) = std::sync::mpsc::channel();
        generate_images(
            config,
            Vec::new(),
            tmp.clone(),
            tx,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let (request, payload) = requests.recv().unwrap();
        assert!(request.starts_with("POST /sdapi/v1/txt2img"));
        assert_eq!(payload["steps"], 12);
        assert_eq!(payload["seed"], 123);
        assert!(payload["prompt"]
            .as_str()
            .unwrap()
            .contains("<lora:test-style:0.65>"));
        let artifacts = rx
            .into_iter()
            .find_map(|e| match e {
                Event::Artifacts(a) => Some(a),
                _ => None,
            })
            .unwrap();
        assert_eq!(artifacts.len(), 1);
        assert!(tmp.join("artifacts").join(&artifacts[0].file).is_file());
        let mut rediscovered = Vec::new();
        scan_artifacts(&tmp, &mut rediscovered);
        assert_eq!(rediscovered[0].prompt, "test scene");
        server.join().unwrap();
        std::fs::remove_dir_all(tmp).unwrap();
    }
    #[test]
    fn compatible_images_preserves_url_results_without_fetching_them() {
        let (url, requests, server) = mock_server(vec![(
            "",
            json!({"data":[{"url":"https://example.invalid/remote.png"}]}),
        )]);
        let config = Config {
            image_api_url: url,
            image_api_model: "test-image-model".into(),
            prompt: "paint".into(),
            ..Config::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        generate_compatible_images(
            config,
            std::env::temp_dir(),
            tx,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let (request, body) = requests.recv().unwrap();
        assert!(request.starts_with("POST /v1/images/generations"));
        assert_eq!(body["response_format"], "b64_json");
        match rx.recv().unwrap() {
            Event::Json(v) => assert_eq!(v["urls"][0], "https://example.invalid/remote.png"),
            _ => panic!("URL result expected"),
        };
        server.join().unwrap();
    }

    #[test]
    fn mcp_initialize_preserves_session_and_discovers_tools() {
        let (url, requests, server) = mock_server(vec![
            (
                "Mcp-Session-Id: session-42\r\n",
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}}),
            ),
            ("", Value::Null),
            (
                "",
                json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object","properties":{}}}]}}),
            ),
        ]);
        let (tx, rx) = std::sync::mpsc::channel();
        connect_mcp(url, String::new(), tx).unwrap();
        let (_, initialize) = requests.recv().unwrap();
        assert_eq!(initialize["method"], "initialize");
        let (notification, body) = requests.recv().unwrap();
        assert_eq!(body["method"], "notifications/initialized");
        assert!(notification
            .to_lowercase()
            .contains("mcp-session-id: session-42"));
        let (list, body) = requests.recv().unwrap();
        assert_eq!(body["method"], "tools/list");
        assert!(list.to_lowercase().contains("mcp-session-id: session-42"));
        match rx.recv().unwrap() {
            Event::McpTools { session, tools, .. } => {
                assert_eq!(session.as_deref(), Some("session-42"));
                assert_eq!(tools.len(), 1);
            }
            _ => panic!("expected MCP tools"),
        }
        server.join().unwrap();
    }
    #[test]
    fn workflow_formats_are_validated() {
        assert!(parse_workflow(r#"{"nodes":[],"links":[]}"#).is_err());
        assert!(parse_workflow(
            r#"{"prompt":{"1":{"class_type":"SaveImage","inputs":{"images":["2",0]}}}}"#
        )
        .is_ok());
        assert!(parse_workflow(r#"{"1":{"class_type":"SaveImage","inputs":[]}}"#).is_err());
    }
    #[test]
    fn mcp_handles_json_and_sse_notifications() {
        assert_eq!(parse_mcp_reply("event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[]}}\n\n").unwrap()["id"],1);
        assert_eq!(
            parse_mcp_reply(r#"{"id":2,"result":{"ok":true}}"#).unwrap()["result"]["ok"],
            true
        );
    }
    #[test]
    fn endpoint_and_extensions_reject_unsafe_paths() {
        assert!(endpoint("file:///tmp", "/models").is_err());
        assert!(endpoint("http://user:secret@localhost", "/models").is_err());
        assert_eq!(safe_extension("../exe"), "bin");
        assert_eq!(safe_extension("mp4"), "mp4");
        assert!(!safe_artifact_name("../image.png"));
        assert!(!safe_artifact_name("C:\\secret.png"));
        assert!(!safe_artifact_name("x.png:payload"));
        assert!(safe_artifact_name("20261203-123.png"));
    }
    #[test]
    fn skills_import_and_removal_are_scoped() {
        let tmp = std::env::temp_dir().join(format!("locmodel-skills-test-{}", unique_id()));
        let source = tmp.join("source");
        let root = tmp.join("library");
        std::fs::create_dir_all(source.join("assets")).unwrap();
        std::fs::write(source.join("SKILL.md"), "# Test").unwrap();
        std::fs::write(source.join("assets/a.txt"), "asset").unwrap();
        let imported = import_skill(&source, &root).unwrap();
        assert!(imported.join("assets/a.txt").is_file());
        assert!(remove_skill(&root, &source).is_err());
        remove_skill(&root, &imported).unwrap();
        assert!(source.join("SKILL.md").is_file());
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
