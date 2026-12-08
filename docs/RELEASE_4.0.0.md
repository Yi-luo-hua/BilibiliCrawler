# v4.0.0 发布记录

> 状态：**候选版本已构建并通过本地门禁，待打 tag v4.0.0 与发布 GitHub Release**。发布说明见 [RELEASE_NOTES_4.0.0.md](RELEASE_NOTES_4.0.0.md)。

## 范围与产物

- 基线 v3.9.1，完成统一 5-Crate Rust Workspace 重构（`bilibili_crawler_core`、`bilibili_crawler_analysis`、`bilibili_crawler_service`、`bilibili_crawler_cli`、`bilibilicrawler_desktop`），五个 crate 统一版本为 `4.0.0` 并共享根 `Cargo.lock`。
- 桌面端由 Tauri 2 进程内异步 Rust 引擎驱动，彻底移除 Python sidecar 子进程、PyInstaller `_internal` 运行时及仓库内全部遗留 Python 源码、测试与打包配置。
- 新增原生 Windows GDI（`GetGlyphOutlineW`）+ 积分图像素碰撞 + `png 0.17` 词云引擎（`light` / `dark` 双风格预设、`UiConfig.word_cloud_theme`、`rerender_word_cloud` 原地重绘）。
- `scripts/build_installer.ps1` 构建五个 Windows x64 发布资产：`BilibiliCrawler-Setup-4.0.0-x64.exe`、`.sha256`、`bilibili-crawler.exe`、`.sha256` 及 `installer-payload-manifest.json`（声明 `python_sidecar_bundled: false`）。
- 自 v4.0.0 起不再构建或发布 Python wheel/sdist 包。

## 发布门禁

| 检查 | 结果 |
|---|---|
| 工作区元数据与锁文件 | 待构建完成后记录。 |
| Rust 测试与静态检查 | 待构建完成后记录。 |
| 桌面前端检查与构建 | 待构建完成后记录。 |
| 纯 Rust NSIS 安装包与 CLI 产物 | 待构建完成后记录。 |
| 原生 CLI 与 MCP 实机冒烟 | 待构建完成后记录。 |

## 发布证据

- 候选构建提交：待提交并完成本地构建后记录。
- 产物明细（字节数与 SHA-256）：待 `scripts/build_installer.ps1` 构建完成后记录。

## 验收边界

本次构建验证不覆盖本机既有用户安装目录，不使用真实 B 站 Cookie 或付费 LLM 凭据执行在线爬取、分析与外部导出；这些线上路径不能由本地离线回归测试、安装包构建与 CLI/MCP 冒烟替代。历史分析结果中的旧词云图片不会自动重写（可在桌面端通过原地重绘生成新风格词云）。Windows 安装包与 CLI 可执行文件均未进行代码签名。

本次尚未创建并推送 `v4.0.0` Git tag，也尚未创建或公开 GitHub Release；待最终复核后执行打标与发布。
