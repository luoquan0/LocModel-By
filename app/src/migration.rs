use crate::storage;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

pub enum Progress {
    Copy(u64, u64, String),
    Done(Result<PathBuf, String>),
}
pub struct Migration {
    pub updates: mpsc::Receiver<Progress>,
    pub cancel: Arc<AtomicBool>,
    pub progress: (u64, u64, String),
    pub finished: Option<PathBuf>,
}
pub fn start(from: PathBuf, parent: PathBuf) -> Migration {
    let (tx, updates) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let result = copy(&from, &parent, &storage::base_dir(), &stop, &tx);
        let _ = tx.send(Progress::Done(result));
    });
    Migration {
        updates,
        cancel,
        progress: (0, 0, "正在核对目录…".into()),
        finished: None,
    }
}
fn collect(dir: &Path, files: &mut Vec<(PathBuf, u64)>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let p = entry.map_err(|e| e.to_string())?.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(format!("请先移出链接或目录联接 {}", p.display()));
            }
        }
        if meta.is_symlink() {
            return Err("不迁移符号链接".into());
        }
        if meta.is_dir() {
            collect(&p, files)?;
        } else if meta.is_file() {
            files.push((p, meta.len()));
        }
    }
    Ok(())
}
fn rebase(value: &mut serde_json::Value, old: &Path, new: &Path) {
    match value {
        serde_json::Value::Array(a) => {
            for v in a {
                rebase(v, old, new)
            }
        }
        serde_json::Value::Object(o) => {
            for (key, v) in o {
                if !matches!(
                    key.as_str(),
                    "prompt"
                        | "system_prompt"
                        | "last_result"
                        | "text"
                        | "chunks"
                        | "workflow"
                        | "title"
                        | "description"
                        | "content"
                ) {
                    rebase(v, old, new);
                }
            }
        }
        serde_json::Value::String(s) => {
            if let Ok(tail) = Path::new(s).strip_prefix(old) {
                *s = new.join(tail).display().to_string();
            }
        }
        _ => {}
    }
}
fn copy(
    from: &Path,
    parent: &Path,
    base: &Path,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<Progress>,
) -> Result<PathBuf, String> {
    let src = from.canonicalize().map_err(|e| e.to_string())?;
    let parent = parent.canonicalize().map_err(|e| e.to_string())?;
    if parent.starts_with(&src) {
        return Err("目标不能位于原数据目录中。".into());
    }
    let dest = parent.join("LocModelData");
    if dest.exists() {
        return Err("目标已含 LocModelData，请选择其他文件夹。".into());
    }
    let staging = parent.join(format!(".locmodel-migrate-{}", storage::id()));
    let mut files = vec![];
    collect(&src, &mut files)?;
    let total = files.iter().map(|(_, len)| len).sum::<u64>();
    let mut done = 0;
    let mut bytes = vec![0u8; 1024 * 1024];
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let stage = (|| -> Result<(), String> {
        let mut last = std::time::Instant::now();
        for (file, len) in files {
            let rel = file.strip_prefix(&src).map_err(|e| e.to_string())?;
            if rel.starts_with("data-location.json") || rel.starts_with("data-location.json.bak") {
                continue;
            }
            let target = staging.join(rel);
            fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
            let mut input = fs::File::open(&file).map_err(|e| e.to_string())?;
            let mut output = fs::File::create_new(&target).map_err(|e| e.to_string())?;
            let mut sha = Sha256::new();
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("迁移已取消，原数据保留。".into());
                }
                let n = input.read(&mut bytes).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                sha.update(&bytes[..n]);
                output.write_all(&bytes[..n]).map_err(|e| e.to_string())?;
                done += n as u64;
                if last.elapsed().as_millis() >= 120 {
                    let _ = tx.send(Progress::Copy(done, total, rel.display().to_string()));
                    last = std::time::Instant::now();
                }
            }
            output.sync_all().map_err(|e| e.to_string())?;
            drop(output);
            let mut verify = fs::File::open(&target).map_err(|e| e.to_string())?;
            let mut check = Sha256::new();
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("迁移已取消，原数据保留。".into());
                }
                let n = verify.read(&mut bytes).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                check.update(&bytes[..n]);
            }
            if sha.finalize() != check.finalize()
                || target.metadata().map_err(|e| e.to_string())?.len() != len
            {
                return Err(format!("校验失败 {}", rel.display()));
            }
            if matches!(
                rel.to_str(),
                Some(
                    "settings.json"
                        | "model-hub.json"
                        | "integrations.json"
                        | "agent.json"
                        | "knowledge.json"
                )
            ) {
                let mut data = storage::load::<serde_json::Value>(&target)?;
                rebase(&mut data, from, &dest);
                rebase(&mut data, &src, &dest);
                fs::write(
                    &target,
                    serde_json::to_vec_pretty(&data).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
            }
        }
        for name in ["settings.json", "conversations.json"] {
            let p = staging.join(name);
            if !p.is_file() || storage::load::<serde_json::Value>(&p)?.is_null() {
                return Err(format!("缺少有效的 {name}"));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消迁移。".into());
        }
        fs::rename(&staging, &dest).map_err(|e| e.to_string())
    })();
    if let Err(e) = stage {
        if staging.parent() == Some(&parent)
            && staging
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".locmodel-migrate-")
        {
            let _ = fs::remove_dir_all(&staging);
        }
        return Err(e);
    }
    storage::save(&base.join("data-location.json"), &dest)?;
    Ok(dest)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_and_rebases_without_changing_conversation_text() {
        let root = std::env::temp_dir().join(format!("locmodel-migrate-{}", storage::id()));
        let src = root.join("source");
        let target = root.join("target");
        fs::create_dir_all(&target).unwrap();
        let model = src.join("models/demo.gguf");
        fs::create_dir_all(model.parent().unwrap()).unwrap();
        fs::write(&model, b"example").unwrap();
        storage::save(
            &src.join("settings.json"),
            &serde_json::json!({"engine":{"model":model},"system_prompt":model}),
        )
        .unwrap();
        storage::save(
            &src.join("conversations.json"),
            &serde_json::json!([{"text":model}]),
        )
        .unwrap();
        let (tx, _rx) = mpsc::channel();
        assert!(copy(&src, &target, &src, &AtomicBool::new(true), &tx).is_err());
        assert!(!src.join("data-location.json").exists());
        let dest = copy(&src, &target, &src, &AtomicBool::new(false), &tx).unwrap();
        let prefs = storage::load::<serde_json::Value>(&dest.join("settings.json")).unwrap();
        assert_eq!(
            prefs["engine"]["model"],
            serde_json::json!(dest.join("models/demo.gguf"))
        );
        assert_eq!(prefs["system_prompt"], serde_json::json!(model));
        assert_eq!(
            fs::read(src.join("conversations.json")).unwrap(),
            fs::read(dest.join("conversations.json")).unwrap()
        );
        assert!(model.is_file() && dest.join("models/demo.gguf").is_file());
        assert!(copy(&src, &target, &src, &AtomicBool::new(false), &tx).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
