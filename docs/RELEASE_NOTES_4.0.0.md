# BilibiliCrawler v4.0.0

v4.0.0 是一次面向架构与体验的大版本更新：全面转向统一纯 Rust 核心与零 Python 运行时桌面端，引入原生 Windows GDI 高清双主题词云与原地重绘，并提供原生单文件 CLI 与内置 MCP Server。

## 统一纯 Rust 架构与零 Python 运行时

- 根目录统一为 5-Crate Cargo Workspace（`core`、`analysis`、`service`、`cli`、`desktop/src-tauri`），全部组件版本号统一为 `4.0.0`。
- 桌面端由 Tauri 2 进程内异步 Rust 后端直接驱动，彻底移除 Python sidecar 子进程与 PyInstaller `_internal` 运行时（不再打包 Python、matplotlib、numpy、Pillow 与 Tcl/Tk 依赖），安装包体积大幅缩减，并保持既有桌面交互、配置与扫码登录 Cookie 共享兼容。
- 彻底移除仓库内的历史 Python 实现、测试与打包配置；自 v4.0.0 起不再发布 Python wheel/sdist 包。

## 原生 GDI 高清词云、双主题与原地重绘

- Windows 端新增基于原生 GDI（`GetGlyphOutlineW`）、积分图像素级碰撞检测与 `png 0.17` 的高清 PNG 词云引擎（默认 `1600 × 880` 2× HiDPI，非 Windows 或无图时自动回落矢量 SVG）。
- 内置两套词云风格预设：
  - `light`（亮色经典）：`SimHei` 400 字重、`UniformFill`、`prefer_horizontal = 0.72`、`#FFFFFF` 背景、CARTO Prism 11 色配色。
  - `dark`（暗色霓虹）：`DengXian` 700 字重、`CenterSpiral`、`prefer_horizontal = 1.0`、`#111827` 背景、Dark Neon 10 色配色。
- 设置面板新增独立的词云风格选项（`auto` 跟随界面 / `light` / `dark`），持久化至 `UiConfig.word_cloud_theme`；切换词云风格时通过进程内 `rerender_word_cloud` 直接基于既有词频原地重绘词云并同步导出内容，无需重新调用 LLM。

## 原生单文件 CLI 与内置 MCP Server

- 新增独立单文件可执行程序 `bilibili-crawler.exe`，开箱提供 `crawl-comments`、`crawl-and-analyze`、`analyze-run`、`status`、`list-runs`、`doctor` 命令行能力。
- 内置 stdio JSON-RPC 2.0 MCP Server（`bilibili-crawler mcp`），完整覆盖 7 个 MCP 工具（`crawl_and_analyze`、`crawl_comments`、`analyze_run`、`get_task_status`、`stop_task`、`list_runs`、`delete_run`），AI Agent 无需安装 Python 环境即可直接接入。

## 性能与构建链路优化

- 评论抓取采用流水线游标分页、受控并发楼中楼回复拉取与内联回复复用；全链路使用单一 `reqwest` 连接池、HTTP/2 与 Windows 原生 TLS（Schannel）。
- LLM 舆论分析采用受控并发分批执行与确定性结果合并，保留结构化错误分类、受限重试与协作式取消。
- 桌面图标与 PNG 资源总体积缩减 97.8%；重写纯 PowerShell + Rust NSIS 构建脚本 `scripts/build_installer.ps1`。

## 升级说明

- 从旧版 Python v3.x 覆盖升级时，安装器会自动安全清理旧安装目录中遗留的 `resources/backend`（含 `sidecar.exe` 与 `_internal`），并严格保留 v3.2.0 及更早版本未迁移 `analysis-runs` / `analysis-assets` 用户数据的保护守卫。
- 升级前请先退出正在运行的 BilibiliCrawler，再运行 v4.0.0 安装包。

## 下载与验证

GitHub Release 提供以下已校验资产（版本统一为 `4.0.0`）：

- `BilibiliCrawler-Setup-4.0.0-x64.exe` 与 `BilibiliCrawler-Setup-4.0.0-x64.exe.sha256`（Windows x64 NSIS 桌面安装包）
- `bilibili-crawler.exe` 与 `bilibili-crawler.exe.sha256`（Windows x64 原生单文件 CLI + MCP Server）
- `installer-payload-manifest.json`（构建产物字节数、SHA-256 与 `python_sidecar_bundled: false` 校验清单）

构建、测试和验证范围记录在 [v4.0.0 发布记录](https://github.com/Yi-luo-hua/BilibiliCrawler/blob/main/docs/RELEASE_4.0.0.md)。Windows 安装包未签名。
