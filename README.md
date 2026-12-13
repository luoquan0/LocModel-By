# LocModel Studio 3.8.0

独立开发的 Windows 本地 AI 工作台。详见[功能与配置](app/README.md)和[升级记录及待验证功能](app/UPGRADE.md)。

## Windows 重装后恢复开发

安装 Git、Rustup 和 MinGW-w64，确保 `gcc` 和 `ld` 在 PATH 中。在 PowerShell 执行以下命令。

```powershell
git clone https://github.com/luoquan0/LocModel-By.git
cd LocModel-By/app
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo test --locked --all-targets
cargo build --release --locked
.\target\release\locmodel.exe
```

首次构建需联网下载依赖。当前代码在 `app/src`，原型在 `app/backups/2.1.0`。推理引擎、模型、个人配置和聊天数据需另行安装或恢复。重装前请退出程序，单独备份偏好设置显示的数据目录和外部模型文件。

![工作台](app/validation/overview.png)
