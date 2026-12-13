//! Run: cargo run --example verify_engine -- <llama-server.exe> <test.gguf>
use locmodel::engine::{
    spawn_chat, ChatConfig, ChatEvent, EngineConfig, EngineManager, EngineState,
};
use serde_json::json;
use std::time::{Duration, Instant};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return Err("Expected engine path and GGUF model path".into());
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| e.to_string())?
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    let config = EngineConfig {
        executable: args[1].clone(),
        model: args[2].clone(),
        port,
        ctx_size: 512,
        gpu_layers: 0,
        threads: 2,
        flash_attn: false,
        auto_restart: false,
        startup_timeout_secs: 45,
        extra_args: vec!["--chat-template".into(), "chatml".into()],
        ..Default::default()
    };
    let mut manager = EngineManager::new();
    manager.start(config)?;
    let started = Instant::now();
    loop {
        manager.poll();
        if manager.is_ready() {
            break;
        }
        if let EngineState::Failed(e) = &manager.state {
            return Err(format!("{e}\n{}", manager.logs.join("\n")));
        }
        if started.elapsed() > Duration::from_secs(50) {
            return Err(format!("Startup timeout\n{}", manager.logs.join("\n")));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let task = spawn_chat(
        ChatConfig {
            base_url: manager.base_url(),
            model: "test-model".into(),
            temperature: 0.0,
            max_tokens: 24,
            enable_thinking: false,
            ..Default::default()
        },
        vec![json!({"role":"user","content":"Once upon a time"})],
    );
    let mut text = String::new();
    let mut usage = None;
    let mut done = false;
    for _ in 0..100 {
        match task.rx.recv_timeout(Duration::from_millis(500)) {
            Ok(ChatEvent::Delta(s)) => text.push_str(&s),
            Ok(ChatEvent::Usage(u)) => usage = Some(u),
            Ok(ChatEvent::Done) => {
                done = true;
                break;
            }
            Ok(ChatEvent::Error(e)) => return Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
    }
    if !done || text.is_empty() {
        return Err("No completed real token stream".into());
    }
    let usage = usage.ok_or("Server did not provide actual token usage")?;
    if usage.completion_tokens == 0 {
        return Err("Server returned zero output tokens".into());
    }
    let load = manager.load_ms;
    manager.stop();
    manager.poll();
    if !matches!(manager.state, EngineState::Stopped) {
        return Err("Engine failed to stop".into());
    }
    let stopped = std::net::TcpListener::bind(("127.0.0.1", port)).is_ok();
    if !stopped {
        return Err("Engine process still holds listening port".into());
    }
    println!("{}",serde_json::to_string_pretty(&json!({"verified":true,"model":args[2],"engine":args[1],"load_ms":load,"usage":usage,"output":text,"stream_completed":done,"port_released_after_stop":stopped,"note":"Tiny synthetic test model verifies execution, not answer quality or production-model performance."})).unwrap());
    Ok(())
}
