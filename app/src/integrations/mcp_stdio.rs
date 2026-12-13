use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub struct StdioConnection {
    inner: Mutex<Session>,
    child: Mutex<Child>,
    errors: Arc<Mutex<VecDeque<String>>>,
}
struct Session {
    input: ChildStdin,
    output: mpsc::Receiver<Result<Value, String>>,
    next_id: u64,
}
impl StdioConnection {
    pub fn connect(
        command: &str,
        arguments: &[String],
        env: &HashMap<String, String>,
    ) -> Result<(Arc<Self>, Vec<Value>), String> {
        if command.trim().is_empty() {
            return Err("请填写 MCP 可执行程序。".into());
        }
        let extension = std::path::Path::new(command)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if cfg!(windows) && ["cmd", "bat", "ps1"].contains(&extension.as_str()) {
            return Err("MCP 需要可执行程序；请选择 node.exe / python.exe，并将服务器脚本放入参数数组。不通过命令行脚本启动。".into());
        }
        let resolved = resolve_program(command)?;
        let mut cmd = Command::new(resolved);
        cmd.args(arguments)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd.spawn().map_err(|e| format!("MCP 程序启动失败：{e}"))?;
        let input = child.stdin.take().ok_or("无法打开 MCP 标准输入。")?;
        let output = child.stdout.take().ok_or("无法读取 MCP 标准输出。")?;
        let stderr = child.stderr.take().ok_or("无法读取 MCP 错误输出。")?;
        let (tx, rx) = mpsc::sync_channel(16);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            loop {
                let mut bytes = Vec::new();
                match reader
                    .by_ref()
                    .take(16 * 1024 * 1024 + 1)
                    .read_until(b'\n', &mut bytes)
                {
                    Ok(0) => break,
                    Ok(_) if bytes.len() > 16 * 1024 * 1024 => {
                        let _ = tx.send(Err("MCP 消息超过 16 MiB。".into()));
                        break;
                    }
                    Ok(_) => {
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            continue;
                        }
                        let result = serde_json::from_slice(&bytes).map_err(|_| {
                            "MCP stdout 必须只输出逐行 JSON-RPC。请将服务器日志输出到 stderr。"
                                .into()
                        });
                        if tx.send(result).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("MCP 输出读取失败：{e}")));
                        break;
                    }
                }
            }
        });
        let errors = Arc::new(Mutex::new(VecDeque::new()));
        let captured = errors.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut bytes = Vec::new();
                match reader.by_ref().take(4096).read_until(b'\n', &mut bytes) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(mut log) = captured.lock() {
                            log.push_back(String::from_utf8_lossy(&bytes).trim().to_owned());
                            while log.len() > 40 {
                                log.pop_front();
                            }
                        }
                    }
                }
            }
        });
        let connection = Arc::new(Self {
            inner: Mutex::new(Session {
                input,
                output: rx,
                next_id: 1,
            }),
            child: Mutex::new(child),
            errors,
        });
        connection.request("initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"LocModel Studio","version":env!("CARGO_PKG_VERSION")}}),Duration::from_secs(30))?;
        connection.notify("notifications/initialized", json!({}))?;
        let mut tools = Vec::new();
        let mut cursor = None;
        for _ in 0..100 {
            let params = cursor
                .as_ref()
                .map(|c| json!({"cursor":c}))
                .unwrap_or_else(|| json!({}));
            let result = connection.request("tools/list", params, Duration::from_secs(30))?;
            if let Some(items) = result["tools"].as_array() {
                tools.extend(items.iter().cloned());
            }
            cursor = result["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok((connection, tools))
    }
    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let mut session = self.inner.lock().map_err(|_| "MCP 会话锁异常。")?;
        send(
            &mut session.input,
            &json!({"jsonrpc":"2.0","method":method,"params":params}),
        )
    }
    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let mut session = self.inner.lock().map_err(|_| "MCP 会话锁异常。")?;
        if let Some(status) = self
            .child
            .lock()
            .map_err(|_| "MCP 进程锁异常。")?
            .try_wait()
            .map_err(|e| e.to_string())?
        {
            return Err(format!("MCP 程序已退出：{status}。{}", self.error_tail()));
        }
        let id = session.next_id;
        session.next_id += 1;
        send(
            &mut session.input,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )?;
        let started = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                self.terminate();
                return Err("MCP 请求超时，进程已终止。请重新连接。".into());
            }
            match session.output.recv_timeout(remaining) {
                Ok(Ok(value)) => {
                    if value.get("method").is_some() && value.get("id").is_some() {
                        send(
                            &mut session.input,
                            &json!({"jsonrpc":"2.0","id":value["id"],"error":{"code":-32601,"message":"Client method not supported"}}),
                        )?;
                        continue;
                    }
                    if value["id"] != id {
                        continue;
                    }
                    if let Some(error) = value.get("error") {
                        return Err(format!("MCP 错误：{error}"));
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
                Ok(Err(e)) => {
                    self.terminate();
                    return Err(e);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.terminate();
                    return Err("MCP 请求超时，进程已终止。请重新连接。".into());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!("MCP 标准输出已关闭。{}", self.error_tail()))
                }
            }
        }
    }
    fn error_tail(&self) -> String {
        self.errors
            .lock()
            .map(|e| {
                e.iter()
                    .rev()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
    pub fn terminate(&self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
fn resolve_program(command: &str) -> Result<std::path::PathBuf, String> {
    #[cfg(windows)]
    {
        let path = std::path::Path::new(command);
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !extension.is_empty() && !matches!(extension.as_str(), "exe" | "com") {
            return Err(
                "本机 MCP 请选择 .exe 可执行程序；脚本作为参数传给 node.exe 或 python.exe。".into(),
            );
        }
        let file = if extension.is_empty() {
            path.with_extension("exe")
        } else {
            path.to_owned()
        };
        if path.components().count() > 1 || path.is_absolute() {
            return file
                .canonicalize()
                .map_err(|e| format!("找不到 MCP 可执行程序：{e}"));
        }
        let mut locations = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            locations.push(cwd);
        }
        if let Some(paths) = std::env::var_os("PATH") {
            locations.extend(std::env::split_paths(&paths));
        }
        for folder in locations {
            let candidate = folder.join(&file);
            if candidate.is_file() {
                return candidate.canonicalize().map_err(|e| e.to_string());
            }
        }
        Err("找不到可执行程序。Windows 请指定 node.exe / python.exe 的完整路径；不会自动使用 .cmd 启动器。".into())
    }
    #[cfg(not(windows))]
    {
        Ok(std::path::PathBuf::from(command))
    }
}
impl Drop for StdioConnection {
    fn drop(&mut self) {
        self.terminate();
    }
}
fn send(input: &mut ChildStdin, message: &Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(message).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    input
        .write_all(&bytes)
        .and_then(|_| input.flush())
        .map_err(|e| format!("写入 MCP 进程失败：{e}"))
}

pub fn parse_desktop_config(
    text: &str,
) -> Result<Vec<(String, String, Vec<String>, HashMap<String, String>)>, String> {
    let json: Value = serde_json::from_str(text).map_err(|e| format!("配置 JSON 无效：{e}"))?;
    let servers = json["mcpServers"]
        .as_object()
        .ok_or("配置需要 mcpServers 对象。")?;
    let mut result = Vec::new();
    for (name, config) in servers {
        let Some(command) = config["command"].as_str() else {
            continue;
        };
        let args = config
            .get("args")
            .map(|a| serde_json::from_value::<Vec<String>>(a.clone()))
            .transpose()
            .map_err(|_| format!("{name} 的 args 必须是字符串数组。"))?
            .unwrap_or_default();
        let env = config
            .get("env")
            .map(|v| serde_json::from_value::<HashMap<String, String>>(v.clone()))
            .transpose()
            .map_err(|_| format!("{name} 的 env 必须是字符串映射。"))?
            .unwrap_or_default();
        result.push((name.clone(), command.into(), args, env));
    }
    if result.is_empty() {
        return Err("配置中没有 command 类型的 stdio 服务。".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_config_preserves_argument_boundaries() {
        let cfg=parse_desktop_config(r#"{"mcpServers":{"local":{"command":"node.exe","args":["C:\\Program Files\\server.js","--flag"],"env":{"TOKEN":"test"}}}}"#).unwrap();
        assert_eq!(cfg[0].2[0], "C:\\Program Files\\server.js");
        assert_eq!(cfg[0].3["TOKEN"], "test");
        assert!(
            parse_desktop_config(r#"{"mcpServers":{"bad":{"command":"x","args":"--bad"}}}"#)
                .is_err()
        );
    }
    #[test]
    fn stdio_initializes_calls_and_terminates_on_timeout() {
        let executable = if cfg!(windows) { "node.exe" } else { "node" };
        if Command::new(executable).arg("--version").output().is_err() {
            return;
        }
        let script = r#"const rl=require('node:readline').createInterface({input:process.stdin});rl.on('line',s=>{const q=JSON.parse(s);if(q.id===undefined||q.method==='hang')return;let result={};if(q.method==='initialize')result={protocolVersion:'2025-03-26',capabilities:{tools:{}}};if(q.method==='tools/list')result={tools:[{name:'echo',inputSchema:{type:'object',properties:{text:{type:'string'}}}}]};if(q.method==='tools/call')result={content:[{type:'text',text:q.params.arguments.text}]};process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:q.id,result})+'\n');});"#;
        let (connection, tools) =
            StdioConnection::connect(executable, &["-e".into(), script.into()], &HashMap::new())
                .unwrap();
        assert_eq!(tools[0]["name"], "echo");
        let result = connection
            .request(
                "tools/call",
                json!({"name":"echo","arguments":{"text":"round trip"}}),
                Duration::from_secs(3),
            )
            .unwrap();
        assert_eq!(result["content"][0]["text"], "round trip");
        assert!(connection
            .request("hang", json!({}), Duration::from_millis(100))
            .unwrap_err()
            .contains("超时"));
        assert!(connection
            .child
            .lock()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_some());
    }
}
