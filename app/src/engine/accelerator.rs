use super::*;
use std::process::Child;

pub(super) fn launch_error(e: std::io::Error) -> String {
    let hint = match e.raw_os_error() {
        Some(577 | 1260 | 4551) => "Windows 的签名或应用控制策略阻止了启动。请检查 Windows 安全中心保护历史，并使用上游签名发行包。",
        Some(126 | 127 | 193) => "请核对 Windows x64 架构、引擎运行库和显卡驱动，确保已完整解压。",
        Some(5) => "请检查程序路径的执行权限。",
        _ => "请检查运行日志和引擎路径。",
    };
    format!("启动失败，{hint} ({e})")
}

// Strata returns after starting its server. Tie descendant processes to our own
// Windows job instead of stopping someone else's server by name or global CLI state.
#[cfg(windows)]
struct Job(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl Job {
    fn attach(child: &Child) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let job = Self(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if job.0.is_null()
                || SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32,
                ) == 0
                || AssignProcessToJobObject(job.0, child.as_raw_handle()) == 0
            {
                return Err(format!(
                    "无法管理加速引擎进程，{}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(job)
        }
    }
}
#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn start(
    config: &EngineConfig,
    args: &[String],
    tx: &Sender<EngineEvent>,
) -> Result<Process, String> {
    let mut cmd = Command::new(&config.executable);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    quiet(&mut cmd);
    let mut p = Process(cmd.spawn().map_err(launch_error)?);
    if let Some(out) = p.0.stdout.take() {
        reader_log(out, tx.clone());
    }
    if let Some(err) = p.0.stderr.take() {
        reader_log(err, tx.clone());
    }
    Ok(p)
}
pub(super) fn run(
    cfg: EngineConfig,
    stop: Arc<AtomicBool>,
    tx: &Sender<EngineEvent>,
) -> Result<(), String> {
    #[cfg(not(windows))]
    if cfg.backend == Backend::Strata {
        return Err("此版本的 Strata 进程管理需要 Windows。".into());
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(750))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("{}/v1/models", cfg.base_url());
    let _ = tx.send(EngineEvent::Log(format!(
        "启动 {} · {}",
        cfg.backend.name(),
        cfg.model
    )));
    let started = Instant::now();
    let mut process = start(&cfg, &cfg.arguments(), tx)?;
    #[cfg(windows)]
    let _job = Job::attach(&process.0)?;
    let mut load: Option<Process> = None;
    let mut loaded = false;
    let mut ready = false;
    let mut misses = 0;
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if let Some(status) = process.0.try_wait().map_err(|e| e.to_string())? {
            if !status.success() || cfg.backend != Backend::Strata {
                return Err(format!(
                    "{} 已退出 ({status})。请检查对应运行库和模型，详见运行日志。",
                    cfg.backend.name()
                ));
            }
        }
        if let Some(p) = load.as_mut() {
            if let Some(status) = p.0.try_wait().map_err(|e| e.to_string())? {
                if !status.success() {
                    return Err(
                        "Magnitude 加载失败。请用 magnitude models list 核对已导入的模型 ID。"
                            .into(),
                    );
                }
                load = None;
                loaded = true;
            }
        }
        if Instant::now() >= next {
            let models = client
                .get(&url)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json::<Value>())
                .ok();
            let ids = models.as_ref().and_then(|v| v["data"].as_array());
            if !ready {
                let id = if cfg.backend == Backend::Magnitude {
                    if ids.is_some() && !loaded && load.is_none() {
                        load = Some(start(
                            &cfg,
                            &["models".into(), "load".into(), cfg.model.clone()],
                            tx,
                        )?);
                    }
                    (loaded && ids.is_some()).then(|| cfg.model.clone())
                } else {
                    ids.and_then(|v| v.first())
                        .and_then(|m| m["id"].as_str())
                        .map(String::from)
                };
                if let Some(id) = id {
                    let _ = tx.send(EngineEvent::ModelId(id));
                    let _ = tx.send(EngineEvent::Loaded(started.elapsed().as_millis()));
                    let _ = tx.send(EngineEvent::State(EngineState::Ready));
                    ready = true;
                } else if started.elapsed() > Duration::from_secs(cfg.startup_timeout_secs.max(10))
                {
                    return Err("加速引擎未就绪，请检查模型、运行库与本地 API 端口。".into());
                }
            } else if ids.is_none() {
                misses += 1;
                if misses >= 5 {
                    return Err("加速引擎连接中断，请检查运行日志。".into());
                }
            } else {
                misses = 0;
            }
            next = Instant::now() + Duration::from_millis(if ready { 4000 } else { 500 });
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
