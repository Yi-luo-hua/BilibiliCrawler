# v4.0.0 发布记录

> 状态：**2026-12-08 已公开发布至 GitHub Release**。发布说明见 [RELEASE_NOTES_4.0.0.md](RELEASE_NOTES_4.0.0.md)，下载见 [GitHub Release v4.0.0](https://github.com/Yi-luo-hua/BilibiliCrawler/releases/tag/v4.0.0)。

## 范围与产物

- 基线 v3.9.1，完成统一 5-Crate Rust Workspace 重构（`bilibili_crawler_core`、`bilibili_crawler_analysis`、`bilibili_crawler_service`、`bilibili_crawler_cli`、`bilibilicrawler_desktop`），五个 crate 统一版本为 `4.0.0` 并共享根 `Cargo.lock`。
- 桌面端由 Tauri 2 进程内异步 Rust 引擎驱动，彻底移除 Python sidecar 子进程、PyInstaller `_internal` 运行时及仓库内全部遗留 Python 源码、测试与打包配置（零 `.py` 追踪文件）。
- 新增原生 Windows GDI（`GetGlyphOutlineW`）+ 积分图像素碰撞 + `png 0.17` 词云引擎，内置 `light`（`SimHei` 400 / `UniformFill` / `0.72` / `#FFFFFF` / CARTO Prism 11 色）与 `dark`（`DengXian` 700 / `CenterSpiral` / `1.0` / `#111827` / Dark Neon 10 色）两套预设，并支持 `UiConfig.word_cloud_theme`（`auto` / `light` / `dark`）与免重跑 LLM 的 `rerender_word_cloud` 原地重绘。
- `scripts/build_installer.ps1` 构建五个 Windows x64 发布资产：`BilibiliCrawler-Setup-4.0.0-x64.exe`、`.sha256`、`bilibili-crawler.exe`、`.sha256` 及 `installer-payload-manifest.json`（`schema: 2`，声明 `python_sidecar_bundled: false`）。
- 自 v4.0.0 起不再构建或发布 Python wheel/sdist 包。

## 发布门禁

| 检查 | 结果 |
|---|---|
| 工作区元数据与锁文件 | `cargo metadata --locked --no-deps --offline` 通过；五个 workspace crate（`bilibili_crawler_core`、`bilibili_crawler_analysis`、`bilibili_crawler_service`、`bilibili_crawler_cli`、`bilibilicrawler_desktop`）版本均统一为 `4.0.0`。 |
| Rust 测试与静态检查 | `cargo test --workspace --offline --locked` 全部通过（**105/105**：`core` 26、`analysis` 26、`service` 3+10、`cli` 9+7、`desktop` 10+14）；`cargo clippy --workspace --all-targets --offline --locked -- -D warnings` 0 警告通过。 |
| 桌面前端检查与构建 | `corepack pnpm --dir desktop typecheck` 通过；`corepack pnpm --dir desktop test:unit` **47/47** 通过；`corepack pnpm --dir desktop build` 生产构建通过。 |
| 纯 Rust NSIS 安装包与 CLI 产物 | `scripts/build_installer.ps1` 使用本地已校验 Tauri NSIS v3.11 工具链一次构建完成；桌面主程序 `bilibilicrawler_desktop.exe` 的 `ProductVersion` / `FileVersion` 均为 `4.0.0`；安装包体积由 v3.9.1 的 53,645,549 字节降至 **4,944,172 字节**（约 4.72 MiB，缩减 90.78%）；`installer-payload-manifest.json` 声明 `version: "4.0.0"`、`python_sidecar_bundled: false` 且与磁盘文件大小及 SHA-256 一致。 |
| 原生 CLI 与 MCP 实机冒烟 | 构建产物 `target/release/bundle/nsis/bilibili-crawler.exe --version` 输出 `bilibili-crawler 4.0.0`；隔离环境只读 `doctor` 返回 `ok: true`、`version: "4.0.0"`、`mcp.installed: true`、`mcp.version: "4.0.0"`，不创建运行目录且不回显密钥；管道调用 `mcp` 的 `initialize`（`protocolVersion: 2025-06-18`、`serverInfo: bilibili-crawler 4.0.0`）与 `tools/list` 完整返回 7 个工具（`crawl_and_analyze`、`crawl_comments`、`analyze_run`、`get_task_status`、`stop_task`、`list_runs`、`delete_run`）。 |
| 资产与更新发现 | 草稿阶段逐一上传全部五个资产并校验大小与 GitHub asset `digest`，公开后经 `releases/tags/v4.0.0` 与匿名 `releases/latest` 复核并完成公网反向下载：五个资产的字节数、GitHub `digest` 与反向下载 SHA-256 均与本地构建产物完全一致。公开后 `releases/latest` 返回 `v4.0.0`、`draft=false`、`prerelease=false`，安装包资产名为 `BilibiliCrawler-Setup-4.0.0-x64.exe`（匹配桌面端自动更新检查规则）。 |

## 发布证据

- 实际构建提交与 annotated tag `v4.0.0` 的目标：`b4e02e5fabdc2395d13231ac84f007301bb75583`（`release: prepare v4.0.0 unified pure-Rust architecture`，tag 对象 `f199443ff9f899e5c827bc6442116b0566fb7ddb`），属于 `main` 历史。本记录在公开发布后以文档提交补齐，标签保持在实际构建提交。
- Windows 安装包 `BilibiliCrawler-Setup-4.0.0-x64.exe`：`4,944,172` 字节，SHA-256 `860904cea7dcdaa6113c035752bb0a6af30258d93ea86f495c9283b416ab576a`（校验文件 `BilibiliCrawler-Setup-4.0.0-x64.exe.sha256`：`102` 字节，SHA-256 `58a4d7d89a26059a1539b76df659c50892001236489d5ef3f9865e361fcfc721`）。
- 原生单文件 CLI + MCP `bilibili-crawler.exe`：`6,162,432` 字节，SHA-256 `3f49672da42a464eba3c4d4b5e20a73b19570891af4c840659cda0da545e0ddf`（校验文件 `bilibili-crawler.exe.sha256`：`87` 字节，SHA-256 `8efb7822351fbf6e1bdf3482029facf8f5b9fc98912197997bc6734d1175edfb`）。
- 打包清单 `installer-payload-manifest.json`：`638` 字节，SHA-256 `fa2d25cf93a4c968375112524239c941f5e1cbf8857c527f3516d99705f78a91`（含桌面主程序 `bilibilicrawler_desktop.exe`：`9,654,272` 字节，SHA-256 `9a78dd64fcc559d2f891bbc4b9c6ec251c6462c3c29a8330551aa76a60ef56e9`）。
- GitHub Release（`id=473275685`，[v4.0.0](https://github.com/Yi-luo-hua/BilibiliCrawler/releases/tag/v4.0.0)）于 **2026-12-08 13:27:13（Asia/Shanghai，UTC `2026-12-08T05:27:13Z`）**公开，设为正式最新版本（`latest`），包含 Windows x64 安装包、安装包 SHA-256、原生单文件 CLI + MCP、CLI SHA-256 与 `installer-payload-manifest.json` 五个资产，全部通过 GitHub `digest` 与公网反向下载 SHA-256 核验。

## 验收边界

本次构建验证不覆盖本机既有用户安装目录，不使用真实 B 站 Cookie 或付费 LLM 凭据执行在线爬取、分析与外部导出；这些线上路径不能由本地离线回归测试、安装包构建与 CLI/MCP 冒烟替代。历史分析结果中的旧词云图片不会自动重写（可在桌面端通过原地重绘生成新风格词云）。Windows 安装包与 CLI 可执行文件均未进行代码签名。

自 v4.0.0 起不再构建或向 TestPyPI/PyPI 发布 Python 包；历史 Python 包版本仍以既有公开索引记录为准。
