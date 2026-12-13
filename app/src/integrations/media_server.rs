//! A short-lived, token-protected loopback player for one explicitly selected file.
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

pub(super) fn supports(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    ["mp4", "webm", "mov", "m4v", "mp3", "wav", "ogg", "flac"].contains(&extension.as_str())
}

pub struct MediaServer {
    address: SocketAddr,
    token: String,
    file: Arc<Mutex<Option<SelectedMedia>>>,
    stopped: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
}
#[derive(Clone)]
struct SelectedMedia {
    path: PathBuf,
    id: String,
}
impl MediaServer {
    pub fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let token = random_token()?;
        let file = Arc::new(Mutex::new(None));
        let stopped = Arc::new(AtomicBool::new(false));
        let source = file.clone();
        let stop = stopped.clone();
        let secret = token.clone();
        let clients = Arc::new(AtomicUsize::new(0));
        let task = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                workers.retain(|worker: &std::thread::JoinHandle<()>| !worker.is_finished());
                match listener.accept() {
                    Ok((mut stream, peer)) => {
                        if !peer.ip().is_loopback() || clients.load(Ordering::Relaxed) >= 8 {
                            let _ = error(&mut stream, 503, "Service Unavailable", None);
                            continue;
                        }
                        let source = source.clone();
                        let stop = stop.clone();
                        let secret = secret.clone();
                        let active = clients.clone();
                        active.fetch_add(1, Ordering::Relaxed);
                        workers.push(std::thread::spawn(move || {
                            let _ = serve(&mut stream, address, &secret, &source, &stop);
                            active.fetch_sub(1, Ordering::Relaxed);
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(30))
                    }
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Ok(Self {
            address,
            token,
            file,
            stopped,
            task: Some(task),
        })
    }
    pub fn select(&self, path: &Path) -> Result<String, String> {
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        if !path.is_file() {
            return Err("作品文件不存在。".into());
        }
        if !supports(&path) {
            return Err("此文件不是支持的音视频格式。".into());
        }
        let id = random_token()?;
        *self.file.lock().map_err(|_| "播放器状态异常。")? = Some(SelectedMedia {
            path,
            id: id.clone(),
        });
        Ok(format!("http://{}/{}/{id}/", self.address, self.token))
    }
    pub fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}
impl Drop for MediaServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            #[link_name = "SystemFunction036"]
            fn random(buffer: *mut u8, len: u32) -> u8;
        }
        if unsafe { random(bytes.as_mut_ptr(), bytes.len() as u32) } == 0 {
            return Err("无法生成播放器访问令牌。".into());
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|e| e.to_string())?;
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn serve(
    stream: &mut TcpStream,
    address: SocketAddr,
    token: &str,
    source: &Mutex<Option<SelectedMedia>>,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    stream.set_write_timeout(Some(Duration::from_millis(800)))?;
    let mut bytes = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut buffer = [0u8; 2048];
    while !bytes.windows(4).any(|end| end == b"\r\n\r\n") {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return error(stream, 408, "Request Timeout", None);
        }
        match stream.read(&mut buffer) {
            Ok(0) => return error(stream, 400, "Bad Request", None),
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
        if bytes.len() > 16384 {
            return error(stream, 431, "Request Header Fields Too Large", None);
        }
    }
    let request = match std::str::from_utf8(&bytes) {
        Ok(request) => request,
        Err(_) => return error(stream, 400, "Bad Request", None),
    };
    let mut lines = request.split("\r\n");
    let first = lines.next().unwrap_or("");
    let words: Vec<_> = first.split_whitespace().collect();
    if words.len() != 3 || first.len() > 8192 || !matches!(words[2], "HTTP/1.1" | "HTTP/1.0") {
        return error(stream, 400, "Bad Request", None);
    }
    let method = words[0];
    let route = words[1];
    if !matches!(method, "GET" | "HEAD") {
        return error(stream, 405, "Method Not Allowed", None);
    }
    let mut host = String::new();
    let mut range = None;
    let mut origin = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            match key.to_ascii_lowercase().as_str() {
                "host" => host = value.trim().into(),
                "range" => range = Some(value.trim().to_owned()),
                "origin" => origin = Some(value.trim().to_owned()),
                _ => {}
            }
        }
    }
    if host != address.to_string()
        || origin
            .as_ref()
            .is_some_and(|o| o != &format!("http://{address}"))
    {
        return error(stream, 403, "Forbidden", None);
    }
    let selection = match source.lock() {
        Ok(source) => match source.as_ref() {
            Some(path) => path.clone(),
            None => return error(stream, 404, "Not Found", None),
        },
        Err(_) => return error(stream, 500, "Internal Server Error", None),
    };
    let page = format!("/{token}/{}/", selection.id);
    let media = format!("/{token}/{}/media", selection.id);
    if route != page && route != media {
        return error(stream, 404, "Not Found", None);
    }
    let path = selection.path;
    if route == page {
        let name = escape_html(&path.file_name().unwrap_or_default().to_string_lossy());
        let html=format!("<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{name} · LocModel</title><style>body{{margin:0;background:#121923;color:#e8eef6;font:16px system-ui}}main{{max-width:1100px;margin:32px auto;padding:24px}}h1{{font-size:22px}}video{{width:100%;max-height:75vh;background:#080d14;border-radius:16px}}p{{color:#9aacc2}}a{{color:#7dbaff}}</style><main><h1>{name}</h1><video controls autoplay preload=\"metadata\" src=\"{media}\"></video><p>LocModel 本地播放器 · 文件仅通过本机回环地址提供。关闭应用后播放器失效。</p><p>若当前浏览器不支持此编码，请使用作品库的「打开文件」。</p><a href=\"{media}\" download>保存文件</a></main></html>");
        headers(
            stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            html.len() as u64,
            None,
        )?;
        if method == "GET" {
            stream.write_all(html.as_bytes())?;
        }
        return Ok(());
    }
    let mut file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => return error(stream, 404, "Not Found", None),
    };
    let length = file.metadata()?.len();
    let selected = match parse_range(range.as_deref(), length) {
        Ok(v) => v,
        Err(_) => return error(stream, 416, "Range Not Satisfiable", Some(length)),
    };
    let (start, end, partial) = selected;
    let count = if length == 0 { 0 } else { end - start + 1 };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mime = match ext.as_str() {
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        _ => "video/mp4",
    };
    headers(
        stream,
        if partial { 206 } else { 200 },
        if partial { "Partial Content" } else { "OK" },
        mime,
        count,
        if partial {
            Some(format!("bytes {start}-{end}/{length}"))
        } else {
            None
        },
    )?;
    if method == "HEAD" {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = count;
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 && !stop.load(Ordering::Relaxed) {
        let n = file.read(&mut buffer[..remaining.min(65536) as usize])?;
        if n == 0 {
            break;
        }
        stream.write_all(&buffer[..n])?;
        remaining -= n as u64;
    }
    Ok(())
}
fn parse_range(range: Option<&str>, length: u64) -> Result<(u64, u64, bool), ()> {
    let Some(range) = range else {
        return Ok((0, length.saturating_sub(1), false));
    };
    let bytes = range.strip_prefix("bytes=").ok_or(())?;
    if bytes.contains(',') || length == 0 {
        return Err(());
    }
    let (start, end) = bytes.split_once('-').ok_or(())?;
    if start.is_empty() {
        let suffix: u64 = end.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        return Ok((length.saturating_sub(suffix), length - 1, true));
    }
    let start: u64 = start.parse().map_err(|_| ())?;
    let end = if end.is_empty() {
        length - 1
    } else {
        end.parse::<u64>().map_err(|_| ())?.min(length - 1)
    };
    if start >= length || end < start {
        return Err(());
    }
    Ok((start, end, true))
}
fn headers(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    mime: &str,
    length: u64,
    range: Option<String>,
) -> std::io::Result<()> {
    write!(stream,"HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {length}\r\nAccept-Ranges: bytes\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; media-src 'self'; style-src 'unsafe-inline'\r\n")?;
    if let Some(range) = range {
        write!(stream, "Content-Range: {range}\r\n")?;
    }
    write!(stream, "\r\n")
}
fn error(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    length: Option<u64>,
) -> std::io::Result<()> {
    headers(
        stream,
        code,
        reason,
        "text/plain",
        0,
        length.map(|n| format!("bytes */{n}")),
    )
}
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn range_boundaries() {
        assert_eq!(parse_range(Some("bytes=2-5"), 10), Ok((2, 5, true)));
        assert_eq!(parse_range(Some("bytes=-3"), 10), Ok((7, 9, true)));
        assert_eq!(parse_range(Some("bytes=8-"), 10), Ok((8, 9, true)));
        assert_eq!(parse_range(Some("bytes=8-100"), 10), Ok((8, 9, true)));
        assert!(parse_range(Some("bytes=10-"), 10).is_err());
        assert!(parse_range(Some("bytes=1-2,4-5"), 10).is_err());
        assert!(parse_range(Some("bytes=-0"), 10).is_err());
    }
    #[test]
    fn shutdown_does_not_wait_for_incomplete_requests() {
        let mut server = MediaServer::start().unwrap();
        let mut pending = TcpStream::connect(server.address).unwrap();
        pending.write_all(b"GET /").unwrap();
        std::thread::sleep(Duration::from_millis(80));
        let start = Instant::now();
        server.shutdown();
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn serves_only_selected_media_and_honors_range_and_head() {
        let path = std::env::temp_dir().join(format!(
            "locmodel-player-test-{}.mp4",
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::write(&path, b"0123456789").unwrap();
        let mut server = MediaServer::start().unwrap();
        let page = server.select(&path).unwrap();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let response = client
            .get(format!("{page}media"))
            .header("Range", "bytes=2-5")
            .send()
            .unwrap();
        assert_eq!(response.status().as_u16(), 206);
        assert_eq!(response.headers()["content-range"], "bytes 2-5/10");
        assert_eq!(response.text().unwrap(), "2345");
        let response = client.head(format!("{page}media")).send().unwrap();
        assert_eq!(response.headers()["content-length"], "10");
        assert_eq!(response.bytes().unwrap().len(), 0);
        assert_eq!(
            client
                .get(format!("{page}media"))
                .header("Range", "bytes=99-")
                .send()
                .unwrap()
                .status()
                .as_u16(),
            416
        );
        assert_eq!(
            client
                .get(format!("http://{}/wrong/media", server.address))
                .send()
                .unwrap()
                .status()
                .as_u16(),
            404
        );
        assert_eq!(
            client
                .get(&page)
                .header("Host", "attacker.invalid")
                .send()
                .unwrap()
                .status()
                .as_u16(),
            403
        );
        let next_page = server.select(&path).unwrap();
        assert_ne!(page, next_page);
        assert_eq!(
            client
                .get(format!("{page}media"))
                .header("Range", "bytes=2-5")
                .send()
                .unwrap()
                .status()
                .as_u16(),
            404
        );
        assert_eq!(
            client
                .get(format!("{next_page}media"))
                .send()
                .unwrap()
                .text()
                .unwrap(),
            "0123456789"
        );
        server.shutdown();
        std::fs::remove_file(path).unwrap();
    }
}
