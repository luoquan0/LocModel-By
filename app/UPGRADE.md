# LocModel Studio 3.8.0 升级说明

2026 年 12 月 13 日交付。功能参考 [LocModel 更新日志](https://locmodel.com/changelog.html) 中 12 月 11 日的 3.8.0 版本。Studio 是独立实现，未接入官方订阅与国内专属加速服务。原 2.1.0 原型保存在源码工程的 `backups/2.1.0/`。

## 本次改动

- 重排工作台、侧栏与聊天输入区，统一 16 个页面的导航和明暗主题。对话可显示公式、搜索来源和输出截断提示。
- 支持五档思考设置、六个搜索引擎和失败回退。附件按上下文预算处理。
- 增加 Strata 和 Magnitude 引擎配置、切换与健康检查。增加 1M 上下文预设、MTP 配对与 KV 缓存估算。实际容量取决于模型和硬件。
- 接入 sd-cli 本地出图与 H3 Vulkan 有声视频。具体配置见 [使用说明](README.md)。
- Windows 删除模型可移至回收站。迁移前先备份数据，使用迁移功能复制并校验文件，切换目录后保留原数据。

## 验证范围

[发布构建](validation/build-380.log)成功，[76 项测试](validation/tests-380.log)通过。使用微型 GGUF 完成 [llama.cpp CPU 推理](validation/engine-380.json)。可查看[工作台](validation/overview.png)、[对话](validation/chat.png)和[深色界面](validation/dark.png)。

Strata、Magnitude、sd-cli 和 H3 尚未使用完整权重做 GPU 端到端验证。部分引擎需手动解压和配置运行库。六个搜索站点的实时可用性尚未逐个验证，回收站功能也未用用户模型实测。
