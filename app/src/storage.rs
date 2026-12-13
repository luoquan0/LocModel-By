use serde::{de::DeserializeOwned, Serialize};
use std::path::{Path, PathBuf};

pub fn data_dir() -> PathBuf {
    let base = base_dir();
    let location = base.join("data-location.json");
    if let Ok(dir) = load::<PathBuf>(&location) {
        if dir.is_absolute()
            && dir.join("settings.json").is_file()
            && dir.join("conversations.json").is_file()
        {
            return dir;
        }
    }
    base
}
pub fn base_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("LOCMODEL_DATA_DIR") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    if let Some(dir) = &exe {
        if dir.join("portable.txt").is_file() {
            return dir.join("LocModelData");
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(dir) = std::env::var_os("APPDATA") {
        return PathBuf::from(dir).join("LocModelStudio");
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(dir).join("LocModelStudio");
    }
    if let Some(dir) = std::env::var_os("HOME") {
        return PathBuf::from(dir).join(".local/share/LocModelStudio");
    }
    exe.unwrap_or_else(|| PathBuf::from("."))
        .join("LocModelData")
}

pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T, String> {
    if !path.exists() {
        return Ok(T::default());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("读取 {}：{e}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| format!("配置文件 {} 无法读取；原文件已保留：{e}", path.display()))
}

pub fn save<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let bak = path.with_extension("json.bak");
    {
        let mut file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    if path.exists() {
        std::fs::copy(path, &bak).map_err(|e| format!("配置备份失败：{e}"))?;
    }
    // MoveFileEx performs replace-existing atomically on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        }
        let from: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0x1 | 0x8) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    #[cfg(not(windows))]
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn id() -> String {
    format!(
        "{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    )
}

pub fn open_path(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("路径不存在：{}", path.display()));
    }
    #[cfg(windows)]
    let result = std::process::Command::new("explorer.exe").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open").arg(path).spawn();
    result.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_retains_previous_json() {
        let dir = std::env::temp_dir().join(format!("locmodel-storage-{}", id()));
        let path = dir.join("settings.json");
        save(&path, &vec![1, 2]).unwrap();
        save(&path, &vec![3, 4]).unwrap();
        assert_eq!(load::<Vec<i32>>(&path).unwrap(), vec![3, 4]);
        assert_eq!(
            load::<Vec<i32>>(&path.with_extension("json.bak")).unwrap(),
            vec![1, 2]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn corrupt_config_is_not_silently_defaulted() {
        let path = std::env::temp_dir().join(format!("locmodel-corrupt-{}.json", id()));
        std::fs::write(&path, b"broken").unwrap();
        assert!(load::<Vec<i32>>(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::remove_file(path).unwrap();
    }
}
