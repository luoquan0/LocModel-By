//! Skill packages are copied as inert files; neither imports nor archives run code.
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const FILE_CAP: u64 = 64 * 1024 * 1024;
const ARCHIVE_CAP: u64 = 32 * 1024 * 1024;

fn temporary(root: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let canonical = root.canonicalize().map_err(|e| e.to_string())?;
    let path = canonical.join(format!(
        ".archive-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir(&path).map_err(|e| e.to_string())?;
    Ok(path)
}
fn cleanup(root: &Path, folder: &Path) {
    if let (Ok(root), Ok(folder)) = (root.canonicalize(), folder.canonicalize()) {
        if folder.parent() == Some(root.as_path())
            && folder
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with(".archive-"))
        {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}
pub fn import_zip(path: &Path, skills: &Path) -> Result<Vec<PathBuf>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > ARCHIVE_CAP {
        return Err("技能 ZIP 超过 32 MiB。".into());
    }
    import_bytes(
        std::fs::read(path).map_err(|e| e.to_string())?,
        skills,
        None,
    )
}
fn import_bytes(
    bytes: Vec<u8>,
    skills: &Path,
    subpath: Option<&str>,
) -> Result<Vec<PathBuf>, String> {
    // Separate staging parent avoids confusing safe directory imports with the destination library.
    let staging_root = skills.parent().unwrap_or(skills).join("skill-imports");
    let staging = temporary(&staging_root)?;
    let result = (|| {
        extract_zip(&bytes, &staging)?;
        let search = if let Some(sub) = subpath {
            let mut roots = std::fs::read_dir(&staging)
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .map(|e| e.path());
            let base = roots.next().ok_or("仓库归档为空。")?;
            if roots.next().is_some() {
                return Err("仓库归档顶层结构不受支持。".into());
            }
            let selected = base.join(sub);
            if !selected.is_dir() {
                return Err(format!("仓库内没有目录 {sub}"));
            }
            selected
        } else {
            staging.clone()
        };
        let mut dirs = Vec::new();
        collect_skill_dirs(&search, &mut dirs, 0)?;
        if dirs.is_empty() {
            return Err("归档中没有 SKILL.md。请选择包含技能说明的包。".into());
        }
        let mut imported = Vec::new();
        for dir in dirs {
            match super::backend::import_skill(&dir, skills) {
                Ok(path) => imported.push(path),
                Err(e) => {
                    for path in &imported {
                        let _ = super::backend::remove_skill(skills, path);
                    }
                    return Err(e);
                }
            }
        }
        Ok(imported)
    })();
    cleanup(&staging_root, &staging);
    result
}
fn collect_skill_dirs(path: &Path, out: &mut Vec<PathBuf>, depth: usize) -> Result<(), String> {
    if depth > 12 {
        return Err("技能包目录层级超过 12。".into());
    }
    if path.join("SKILL.md").is_file() {
        out.push(path.to_owned());
        return Ok(());
    }
    for entry in std::fs::read_dir(path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            collect_skill_dirs(&entry.path(), out, depth + 1)?;
        }
    }
    Ok(())
}
fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|c| match c {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
                !name.contains(':')
                    && !name.ends_with(['.', ' '])
                    && !matches!(
                        stem.as_str(),
                        "CON"
                            | "PRN"
                            | "AUX"
                            | "NUL"
                            | "COM1"
                            | "COM2"
                            | "COM3"
                            | "COM4"
                            | "COM5"
                            | "COM6"
                            | "COM7"
                            | "COM8"
                            | "COM9"
                            | "LPT1"
                            | "LPT2"
                            | "LPT3"
                            | "LPT4"
                            | "LPT5"
                            | "LPT6"
                            | "LPT7"
                            | "LPT8"
                            | "LPT9"
                    )
            }
            _ => false,
        })
}
fn extract_zip(bytes: &[u8], root: &Path) -> Result<(), String> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("ZIP 无效：{e}"))?;
    if archive.len() > 1000 {
        return Err("技能归档超过 1000 个条目。".into());
    }
    let mut total = 0u64;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        if file.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            continue;
        }
        let path = file.enclosed_name().ok_or("归档包含越界路径。")?;
        if !safe_relative(&path) {
            return Err("归档包含不安全或不兼容的文件名。".into());
        }
        total = total.checked_add(file.size()).ok_or("归档大小溢出。")?;
        if total > FILE_CAP || file.size() > FILE_CAP {
            return Err("解压后的技能包超过 64 MiB。".into());
        }
        if file.compressed_size() > 0 && file.size() / file.compressed_size() > 1000 {
            return Err("归档压缩比例异常。".into());
        }
        let target = root.join(path);
        if file.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut output = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&target)
            .map_err(|e| format!("归档包含重复文件或无法写入：{e}"))?;
        let actual = std::io::copy(&mut file.by_ref().take(FILE_CAP + 1), &mut output)
            .map_err(|e| e.to_string())?;
        if actual > file.size() || actual > FILE_CAP {
            return Err("归档实际展开大小超过声明。".into());
        }
        output.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn github_source(
    url: &str,
) -> Result<(String, String, Option<String>, Option<String>), String> {
    let url = reqwest::Url::parse(url.trim()).map_err(|_| "GitHub 仓库地址无效。")?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("请输入公开 github.com 仓库的 HTTPS 地址。".into());
    }
    let parts: Vec<_> = url
        .path_segments()
        .ok_or("仓库地址路径无效。")?
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 {
        return Err("地址需要包含 owner/repository。".into());
    }
    let owner = parts[0];
    let repo = parts[1].trim_end_matches(".git");
    if ![owner, repo].iter().all(|s| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    }) {
        return Err("仓库名称无效。".into());
    }
    if parts.len() == 2 {
        return Ok((owner.into(), repo.into(), None, None));
    }
    if parts.len() < 4 || parts[2] != "tree" {
        return Err("支持仓库主页或 /tree/分支/技能目录 地址。".into());
    }
    let branch = parts[3];
    if branch.contains('%') || branch == ".." {
        return Err("请使用不含斜杠的分支链接，或填写仓库主页导入默认分支。".into());
    }
    let sub = parts[4..].join("/");
    if !sub.is_empty() && (!safe_relative(Path::new(&sub)) || sub.contains('%')) {
        return Err("技能子目录路径无效。".into());
    }
    Ok((
        owner.into(),
        repo.into(),
        Some(branch.into()),
        if sub.is_empty() { None } else { Some(sub) },
    ))
}
pub fn import_github(url: &str, skills: &Path) -> Result<Vec<PathBuf>, String> {
    let (owner, repo, branch, subpath) = github_source(url)?;
    let api = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .user_agent(concat!("LocModel-Studio/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() > 5 {
                return attempt.error("too many redirects");
            }
            if attempt.url().scheme() == "https"
                && matches!(
                    attempt.url().host_str(),
                    Some("api.github.com" | "github.com" | "codeload.github.com")
                )
            {
                attempt.follow()
            } else {
                attempt.error("unexpected archive redirect")
            }
        }))
        .build()
        .map_err(|e| e.to_string())?;
    let branch = if let Some(branch) = branch {
        branch
    } else {
        let response = api
            .get(format!("https://api.github.com/repos/{owner}/{repo}"))
            .send()
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("无法读取公开仓库：HTTP {}", response.status()));
        }
        response
            .json::<serde_json::Value>()
            .map_err(|e| e.to_string())?["default_branch"]
            .as_str()
            .ok_or("仓库没有默认分支。")?
            .to_owned()
    };
    let mut archive_url = reqwest::Url::parse(&format!(
        "https://api.github.com/repos/{owner}/{repo}/zipball/"
    ))
    .unwrap();
    archive_url
        .path_segments_mut()
        .map_err(|_| "归档地址无效。")?
        .pop_if_empty()
        .push(&branch);
    let response = api
        .get(archive_url)
        .send()
        .map_err(|e| format!("下载 GitHub 归档失败：{e}"))?;
    if !response.status().is_success() {
        return Err(format!("下载归档失败：HTTP {}", response.status()));
    }
    if response.content_length().unwrap_or(0) > ARCHIVE_CAP {
        return Err("仓库归档超过 32 MiB，请导入单个技能文件夹。".into());
    }
    let mut bytes = Vec::new();
    response
        .take(ARCHIVE_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > ARCHIVE_CAP {
        return Err("仓库归档超过 32 MiB。".into());
    }
    import_bytes(bytes, skills, subpath.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn github_import_only_accepts_supported_public_sources() {
        let (o, r, b, p) =
            github_source("https://github.com/example/skills/tree/main/skills/demo").unwrap();
        assert_eq!((o.as_str(), r.as_str()), ("example", "skills"));
        assert_eq!(b.as_deref(), Some("main"));
        assert_eq!(p.as_deref(), Some("skills/demo"));
        assert!(github_source("https://example.com/archive.zip").is_err());
        assert!(github_source("file:///tmp/archive.zip").is_err());
    }
    #[test]
    fn zip_rejects_traversal_and_extracts_inert_skill() {
        let tmp = std::env::temp_dir().join(format!(
            "locmodel-zip-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("../outside.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"bad").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        assert!(extract_zip(&bytes, &tmp).is_err());
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("demo/SKILL.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"# Test skill").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        extract_zip(&bytes, &tmp).unwrap();
        assert!(tmp.join("demo/SKILL.md").is_file());
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
