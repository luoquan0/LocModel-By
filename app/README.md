# LocModel Studio 3.8.0

LocModel Studio 是用 Rust / egui 编写的独立本地 AI 桌面工作台，面向 Windows，集中管理模型、真实推理、对话、知识资料、Agent 工具以及图像与视频服务。它从原有 2.1.0 模拟原型重建而来，使用自己的程序、配置与数据目录。

**本项目是独立实现，不是官方 LocModel 软件，也不代表官方账号、订阅或加速服务。版本号用于本次交付，不意味着官方功能逐项等价。** 升级范围见 [UPGRADE.md](UPGRADE.md)，原始源码与清单保存在 源码工程的 `backups/2.1.0/`。

## 启动与首次配置

双击交付目录中的 `LocModel-Studio.exe`。运行成品不需要安装 Rust；本地对话需要另行准备推理引擎与模型，外部 API 对话需要填写服务配置。

### 使用本地模型

1. 打开「下载中心」，查询并安装官方 llama.cpp Windows CPU、CUDA 或 Vulkan 引擎。也可在「推理引擎」直接选择已有的 `llama-server.exe`。引擎应与其配套 DLL 保持在同一安装目录；CUDA 版本还需相应运行库与可用驱动。
2. 打开「模型库」，导入本地 `.gguf` / `.gguf_file` 文件，或搜索 Hugging Face 仓库并下载 GGUF。分片模型需先备齐同一版本的全部分片，再选择第一片。
3. 在「推理引擎」检查引擎、模型路径和上下文等参数。纯 CPU 运行时将 GPU 层数设为 `0`。点击启动，等待健康检查就绪；启动失败时先查看该页日志。
4. 进入对话页，使用本地连接发送消息。图片理解需要兼容的视觉模型及匹配的 `mmproj`；工具调用和思考输出也取决于模型与引擎支持。

大型模型不随程序附带。硬件页给出的适配提示是基于文件大小和可用内存的粗略估算，实际占用还受上下文、KV 缓存与 GPU 分配影响。

### 使用外部 API

1. 在「服务连接」选择 OpenAI 兼容 Chat Completions、Responses 或 Anthropic Messages 协议。
2. 填写服务 URL、模型 ID 和 API Key，测试连接；服务支持时可获取模型列表。
3. 在对话中启用外部 API 连接。API Key 仅保存在本次运行的内存中，重启后需要重新填写。

### 配置图像和视频服务

- A1111：先启动已安装模型的服务并启用 `--api`，再连接本机默认地址 `http://127.0.0.1:7860`。文生图、图生图与 LoRA 能力由服务端决定。
- ComfyUI：先准备节点、模型与工作流，再连接默认地址 `http://127.0.0.1:8188`。优先导入 API 格式工作流；程序也能转换部分常见前端工作流 JSON，遇到未知自定义节点会提示缺失条件。
- 兼容图像 API：填写对应服务配置后使用。视频和口型生成依赖外部工作流及其模型，本程序不附带完整生成环境。

本地创作可配置 sd-cli 与 Krea 2 Turbo、MOSS-Image，或配置 H3 Vulkan 生成有声视频。请先准备匹配的可执行文件、运行库和模型权重。批量出图上限为 20 张。

## 从 2.1 原型到当前实现

| 项目 | 原 2.1 模拟原型 | Studio 3.8.0 |
| --- | --- | --- |
| 模型加载 | 读取文件、模拟状态 | 启动真实 `llama-server`，检查健康状态并展示日志 |
| 文本生成 | 固定词表模拟输出与速度 | 本地引擎或外部 API 流式回答，展示实际返回的用量与时序 |
| 模型与下载 | 主要为静态说明 | GGUF 导入、目录扫描、仓库搜索、下载与引擎安装 |
| 工具与媒体 | 主要为界面原型 | Agent 工具、MCP、Skills、A1111 和 ComfyUI 连接 |
| 数据与桌面体验 | 临时设置 | 保存对话与配置，提供托盘、单实例和退出清理 |

## 功能与边界

| 功能 | 已实现 | 使用条件或边界 |
| --- | --- | --- |
| 对话 | 流式输出、历史、附件、思考内容、上下文压缩 | 压缩后保留原始历史；协议与模型兼容性影响附件、工具和思考输出 |
| 推理引擎 | 启停、健康检查、日志、崩溃反馈；GPU 层数、线程、上下文、KV 缓存、MoE、视觉和草稿模型参数 | 需兼容的 llama.cpp、硬件与模型；高级参数并非任意组合均可运行 |
| 模型管理 | GGUF 文件头检查、导入、递归扫描、去重 | 导入保留原文件位置，不自动复制；扫描设有深度和数量上限，并跳过链接目录 |
| 下载中心 | Hugging Face 搜索与文件列表、固定版本下载、三个并发任务、进度与速度、暂停和续传 | 可靠续传取决于服务端的 Range 与文件校验信息；条件不足时重新下载 |
| 文件完整性 | 对可取得的 HF LFS SHA256、GitHub 文件摘要进行校验 | 没有来源摘要的直链不能证明完整性；完成文件不会静默覆盖 |
| 引擎安装 | 官方 CPU / CUDA / Vulkan ZIP、版本选择、独立安装目录、CUDA 运行库安装 | 不同版本的 DLL 不会静默相互覆盖；网络与驱动仍需可用 |
| 模型转换 | 后台运行 HF / safetensors 到 GGUF 转换并支持取消 | 用户提供 Python、匹配的官方转换脚本、依赖及完整模型目录；支持 f16、bf16、f32、q8_0、auto 输出 |
| 硬件信息 | CPU、内存和可识别 GPU 信息；通过 `nvidia-smi` 获取 NVIDIA 显存 | 无法可靠读取的显存不编造数值；适配提示不等于性能保证 |
| 知识库 | 文本、PDF 文字层、DOCX、PPTX、XLSX / XLS / XLSB / ODS 提取，切片与关键词检索 | 单文件上限 32 MB；没有 OCR 或 embedding 语义向量检索；移除索引不删除原文件 |
| Agent | 列目录、读写和搜索文件、文本修改、HTTP 读取、经批准执行命令或下载文件 | 文件工具限制在工作目录内；命令最长运行 120 秒，以当前用户权限执行，不构成完整操作系统沙箱 |
| 项目记忆 | 工作目录内的 `AGENTS.md` | 覆盖前备份到 `.locmodel-backups`；文件写入默认审批，可显式启用自动写入，命令和 MCP 等仍需审批 |
| MCP | HTTP、stdio，导入桌面 JSON 配置 | 需要可用的 MCP 服务；令牌与环境变量仅保存在内存 |
| Skills | 从目录、ZIP、公开 GitHub 仓库导入并启用 | 作为 Agent 参考内容，不代表任意脚本会自动运行 |
| 图像与视频 | A1111、兼容图像 API、ComfyUI 工作流与参数编辑 | 实际生成由本地引擎或外部服务执行；节点、模型、环境和工作流须自行准备 |
| 作品库 | 保存、收藏、标签、导出与音视频播放 | 音视频通过本机回环 HTTP 服务和随机令牌在浏览器播放，支持 Range；编码兼容性由浏览器决定 |
| 定时任务 | 应用运行或驻留托盘期间执行，结果写入对话，可配置授权 Webhook | 休眠错过的任务恢复后只补一次；不执行 Agent 命令，不是 Windows 后台服务 |
| 桌面体验 | 浅色 / 深色、字号、Windows 单实例、系统托盘、退出清理 | 关闭窗口后的行为取决于托盘设置；停止后台任务需完整退出应用 |

## 数据目录与备份

以下是首次启动时的数据目录选择顺序：

1. 环境变量 `LOCMODEL_DATA_DIR` 指定的路径。
2. 可执行文件旁存在 `portable.txt` 时，使用同目录下的 `LocModelData`。
3. Windows 默认使用 `%APPDATA%\LocModelStudio`。

在「偏好设置 → 打开数据文件夹」查看当前实际目录。变更环境变量或便携模式不会自动迁移旧数据。

常见数据文件包括 `settings.json`、`conversations.json`、`model-hub.json`、`knowledge.json`、`agent.json`、`tasks.json`、`integrations.json` 和 `artifacts.json`。模型、下载缓存、引擎、作品和技能分别位于 `models/`、`downloads/`、`engines/`、`artifacts/`、`skills/` 等子目录。JSON 保存使用临时文件与备份机制；备份文件不能代替整目录备份。

备份时先从托盘或程序中**完整退出**，再复制整个数据目录。导入时保留在原位置的模型和资料、Agent 工作目录及其中的 `AGENTS.md` 也应另行备份。恢复时先退出程序，再恢复到当前选用的数据目录；若模型或资料位置变更，需重新指定路径。

API、Hugging Face 和 MCP 的令牌不持久保存；定时任务的 **Webhook URL 会保存在 `tasks.json`**。对话、配置和作品也可能包含个人内容，复制或分享数据目录前应检查其中内容。

## 源码构建

源码位于本目录的 `src/`，主要模块为 `main.rs` / `ui.rs`（桌面界面）、`engine.rs`（推理）、`models.rs`（模型与下载）、`agent.rs`（工具执行）、`knowledge.rs`（资料检索）、`integrations.rs` 及其子模块（外部服务）、`tasks.rs`（定时任务）和 `storage.rs`（持久化）。

需要 Rust 与可用的 MinGW GNU 链接器。`rust-toolchain.toml` 固定选择 `stable-x86_64-pc-windows-gnu` 工具链；首次构建需要获取相关 crates。进入 `app` 目录后执行：

```powershell
cargo build --release --locked
cargo test --locked
```

编译输出是 `target/release/locmodel.exe`，交付包将其命名为 `LocModel-Studio.exe`。发布目标是 Windows；源码中的其他平台分支未完成同等交付验证。

配置读取检查可使用：

```powershell
.\target\release\locmodel.exe --smoke-test
```

该检查不加载模型，也不能证明真实推理成功。真实引擎验证使用：

```powershell
cargo run --example verify_engine -- <llama-server.exe路径> <测试GGUF路径>
```

## 已完成验证

本次交付验证记录于 2026 年 12 月 13 日：

- 自动测试 **76 项通过，0 失败**：69 项库测试与 7 项应用测试。覆盖下载续传与取消、摘要校验、路径冲突、ZIP 提取、配置备份、Agent 命令超时、协议处理、工作流转换、媒体服务及定时任务等。记录见 [validation/tests-380.log](validation/tests-380.log)。
- 使用官方 llama.cpp `b12774` CPU 引擎与 `stories260K.gguf` 执行真实推理：模型加载 404 ms，返回 24 个 completion tokens，流式输出完成，停止后端口释放。详细结果见 [validation/engine-380.json](validation/engine-380.json)。
- 测试引擎包已核对 GitHub 官方文件摘要。因本机无法连接 Hugging Face 官方域名，微型模型通过镜像下载并核对镜像仓库 LFS SHA256；来源、路径和摘要见 [validation/runtime/SOURCES.json](validation/runtime/SOURCES.json)。
- 已保存总览、对话、引擎、模型、知识库、媒体、工作流、连接和设置页面截图，位于 [validation/](validation/)。

`stories260K.gguf` 是微型执行验证模型，只用于确认引擎加载、真实输出与清理流程。它的输出质量和速度不代表实际聊天模型，也不能用来推断大型模型或 GPU 性能。图像与视频服务的自动化验证使用本地 HTTP 测试服务，尚未完成完整生成模型的端到端验证。

## 明确限制

本交付不提供官方账号与订阅加速服务、不包含一键安装完整唇形生成环境、不具备完整电脑控制，也没有 embedding 语义向量知识库或 OCR。外部服务可能因协议差异、网络、权限、模型或自定义节点而需要进一步配置。文档列出的能力是当前实现范围，不承诺覆盖官方 LocModel 的所有功能。

