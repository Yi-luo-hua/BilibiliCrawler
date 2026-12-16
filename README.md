<div align="center">

<img src="./assets/app_logo.png" alt="BilibiliCrawler Logo" width="250" />

# BilibiliCrawler

**面向用户与 AI Agent 的 B 站 / 抖音评论、B 站动态爬取与 LLM 舆论深度分析工具**

[![GitHub Downloads](https://img.shields.io/github/downloads/Yi-luo-hua/BilibiliCrawler/total)](https://github.com/Yi-luo-hua/BilibiliCrawler/releases)
[![GitHub Repo stars](https://img.shields.io/github/stars/Yi-luo-hua/BilibiliCrawler?style=social)](https://github.com/Yi-luo-hua/BilibiliCrawler/stargazers)
[![GitHub Code License](https://img.shields.io/github/license/Yi-luo-hua/BilibiliCrawler)](LICENSE)
[![GitHub last commit](https://img.shields.io/github/last-commit/Yi-luo-hua/BilibiliCrawler)](https://github.com/Yi-luo-hua/BilibiliCrawler/commits/main)
[![GitHub pull request](https://img.shields.io/badge/PRs-welcome-blue)](https://github.com/Yi-luo-hua/BilibiliCrawler/pulls)
[![Release](https://img.shields.io/github/v/release/Yi-luo-hua/BilibiliCrawler)](https://github.com/Yi-luo-hua/BilibiliCrawler/releases)

<p align="center">
  <a href="README_EN.md">English</a> | <b>简体中文</b>
</p>

[下载客户端 (Windows)](https://github.com/Yi-luo-hua/BilibiliCrawler/releases) • [MCP 接入指南](docs/MCP.md) • [开发计划与架构](docs/FORWARD_PLAN.md) • [更新日志](CHANGELOG.md)

</div>

本项目先后使用Cursor,Trae,Warp,antigravity,Claude Code,Codex完成。  
如果有帮助的话，麻烦点个star⭐️谢谢喵！  
如果使用过程中遇到Bug或有新增功能需求请提Issue谢谢喵！

---

## 📖 目录

- [✨ 核心特性](#-核心特性)
- [⚖️ 使用形态与能力对照](#️-使用形态与能力对照)
- [🚀 快速上手](#-快速上手)
  - [方式一：桌面客户端（推荐普通用户，免 Python 环境）](#方式一桌面客户端推荐普通用户免-python-环境)
  - [方式二：MCP 协议接入（推荐 AI Agent）](#方式二mcp-协议接入推荐-ai-agent)
  - [方式三：命令行 CLI 爬取与分析](#方式三命令行-cli-爬取与分析)
- [🖥️ 桌面端功能指引](#️-桌面端功能指引)
- [📊 数据导出与运行归档](#-数据导出与运行归档)
- [🛠️ 源码开发与构建](#️-源码开发与构建)
- [📁 核心项目结构](#-核心项目结构)
- [📝 版本更新亮点](#-版本更新亮点)
- [📄 许可证与免责声明](#-许可证与免责声明)

---

## ✨ 核心特性

- **统一纯 Rust 原生架构**：桌面客户端采用 **Tauri 2 + 进程内异步 Rust 后端 + React 19 + TypeScript + TailwindCSS**，彻底移除 Python sidecar 子进程与 PyInstaller 运行时（零 Python、matplotlib、numpy、Pillow、Tcl/Tk 打包负担），同时提供单文件原生 `bilibili-crawler` CLI 与内置 MCP Server。
- **双平台评论高速抓取**：支持 B 站（视频 BV/AV、动态、专栏文章；流水线分页、受控并发楼中楼回复、内联回复复用与 HTTP/2 + Windows Schannel TLS，`max_pages=0` 完整爬完）与抖音（桌面端隔离 WebView2 会话支持视频/图文链接、`v.douyin.com` 短链与分享文案，400ms 自适应节流+随机抖动、双并发子回复、内联回复复用与实时进度日志）。
- **跨重启登录态持久化**：B 站扫码 Cookie 通过 Windows DPAPI 加密落盘并在启动时静默校验，抖音借助独立 WebView2 Profile 后台静默恢复会话并静音隐藏，评论爬取页顶部支持随时退出登录并清理本地会话。
- **动态与关注流爬取**：支持指定用户 UID 空间动态，或通过 App 扫码登录（零依赖 SVG 二维码渲染）抓取个人关注页动态流。
- **并发分批 LLM 舆论洞察**：对接兼容 OpenAI 格式的大语言模型（支持自定义 Base URL、模型名与 Key），通过并发分批请求与统一 HTTP/2 连接池加速抽样聚合与全量分批分析，输出情绪占比、主题排行、社会学/心理学深度透视与自定义分析视角。
- **原生 GDI 高清词云与可视化呈现**：情绪分布环形图、主题排行条形图、时间热度趋势、用户等级分布、全国/海外地域地图热力图；内置 Windows 原生 GDI（`GetGlyphOutlineW` + 积分图像素碰撞）高清 PNG 词云引擎，提供 `light`（SimHei + CARTO Prism 11 色）、`dark`（DengXian + Dark Neon 10 色）与 `auto` 跟随界面主题，支持切换风格后原地瞬间重绘而无需重新调用 LLM（无 PNG 时自动回落矢量 SVG）；桌面图标 PNG 资源压缩瘦身 97.8%。
- **原生内置 MCP (Model Context Protocol)**：原生 Rust 可执行文件通过 `bilibili-crawler mcp` 直接提供 stdio JSON-RPC 2.0 MCP 服务，AI Agent（Claude Desktop、Antigravity、Cursor、Cline 等）无需启动桌面端或 Python 环境即可直接调用爬取与分析工具。
- **严密的安全设计**：LLM 凭据全程内存保密与自动脱敏、绝不落盘进报告与日志；抓取的评论内容自动封装安全标记 `<untrusted-data>`，防止 Prompt 注入攻击；CSV 导出内置防公式注入保护。

---

## ⚖️ 使用形态与能力对照

本项目提供桌面端与原生命令行/MCP 两套使用形态，请根据场景选择：

| 功能模块 | 桌面客户端 (GUI) | 命令行 (CLI) | MCP Server (AI Agent) |
| :--- | :---: | :---: | :---: |
| **B 站视频 / 动态 / 专栏评论爬取** | ✅ (支持主评论+楼中楼) | ✅ | ✅ |
| **抖音视频 / 图文评论爬取** | ✅ (隔离 WebView2 + 主/子评论) | ⚠️ (仅支持分析已持久化的抖音任务) | ⚠️ (仅 `analyze-run` 分析已持久化任务) |
| **用户空间动态 / 关注流动态** | ✅ (含 B 站扫码登录) | ❌ | ❌ |
| **IP 属地解析** | ✅ (B 站扫码 / 抖音页面登录) | ✅ (B 站配置 `BILIBILI_COOKIE`) | ✅ (B 站配置 `BILIBILI_COOKIE`) |
| **LLM 舆论分析** | ✅ (并发抽样 / 全量分批) | ✅ | ✅ |
| **自定义分析视角 (Prompt)** | ✅ | ✅ | ✅ |
| **交互式图表展示** | ✅ (Recharts + 地图) | ❌ | ❌ |
| **高清词云图生成 (PNG / SVG)** | ✅ (原生 GDI PNG 双主题 + 原地重绘 / SVG 回落) | ✅ (原生 GDI PNG / SVG) | ✅ (原生 GDI PNG / SVG) |
| **报告导出格式** | CSV / Markdown / JSON | CSV / Markdown / JSON | 结构化 ToolResult / 相对文件路径 |
| **运行依赖环境** | 仅 Windows 10/11 x64<br>(**原生 Rust，免 Python**) | 原生单文件 `bilibili-crawler` (**免 Python**) | 原生 `bilibili-crawler mcp` (**免 Python**) |

---

## 🚀 快速上手

### 方式一：桌面客户端（推荐普通用户，免 Python 环境）

1. 前往 [GitHub Releases](https://github.com/Yi-luo-hua/BilibiliCrawler/releases) 下载最新的 Windows 安装包（如 `BilibiliCrawler-Setup-4.1.0-x64.exe`）。
2. 双击安装后直接从桌面或开始菜单启动即可，**纯 Rust 原生进程内后端，无需预装 Python、Node.js 或任何运行库**。从旧版 v3.x 覆盖升级时，安装器会自动安全清理遗留的旧 Python sidecar 文件并保护历史运行数据。
3. 界面展示：

<div align="center">
  <img src="docs/image/ScreenShot_2026-07-20_145934_010.png" alt="原始界面" width="48%" />
  <img src="docs/image/ScreenShot_2026-07-20_150142_079.png" alt="自定义背景界面" width="48%" />
</div>

---

### 方式二：MCP 协议接入（推荐 AI Agent）

推荐直接使用零依赖的原生 Rust 单文件 `bilibili-crawler`（内置 `mcp` 子命令），无需配置 Python 虚拟环境：

#### 1. 获取或编译原生二进制
```powershell
# 从源码编译统一 CLI + MCP 可执行文件（或直接从 Release 获取 bilibili-crawler.exe）
cargo build --release --locked -p bilibili_crawler_cli

# 验证运行环境与凭据发现（严格只读）
.\target\release\bilibili-crawler.exe doctor
```

#### 2. 配置到 MCP 客户端
以 Claude Desktop、Cursor 或 Antigravity 为例，在配置文件中的 `mcpServers` 节点添加：

```json
{
  "mcpServers": {
    "bilibili-crawler": {
      "command": "C:/path/to/bilibili-crawler.exe",
      "args": ["mcp"],
      "env": {
        "BILIBILI_LLM_BASE_URL": "https://api.openai.com/v1",
        "BILIBILI_LLM_MODEL": "gpt-4o-mini",
        "BILIBILI_LLM_API_KEY": "sk-...",
        "BILIBILI_COOKIE": "SESSDATA=<your_sessdata>; bili_jct=<your_jct>"
      }
    }
  }
}
```

> **提示**：
> - **LLM 凭据**：仅分析类工具需要；纯爬取无需配置。若本机已在桌面端配置过 LLM，MCP 会自动发现并复用，无需在配置中明文写 Key。
> - **BILIBILI_COOKIE**：可选配置。配置后 B 站返回评论的 IP 属地；留空则匿名爬取（属地字段为空）。
> - 完整工具清单（`crawl_and_analyze`、`crawl_comments`、`analyze_run`、`get_task_status`、`stop_task`、`list_runs`、`delete_run`）及调用说明详见 [docs/MCP.md](docs/MCP.md)。

---

### 方式三：命令行 CLI 爬取与分析

无需启动界面，单条命令即可完成爬取与分析：

```powershell
# 1. 基础爬取：只爬取视频前 5 页评论（保存为 JSON / CSV，不调用 LLM）
bilibili-crawler crawl-comments "BV1GJ411x7h7" --max-pages 5

# 2. 深度爬取并结合 LLM 分析（爬完整个评论区，支持自定义分析视角）
# 注：LLM 凭据会自动读取桌面端已配置项，或通过环境变量设置 (BILIBILI_LLM_API_KEY / BASE_URL / MODEL)
bilibili-crawler crawl-and-analyze "BV1GJ411x7h7" `
  --max-pages 0 `
  --strategy sample `
  --sample-size 500 `
  --custom-module "争议焦点=请分析评论区争议最激烈的分歧点是什么"

# 3. 对已有运行目录 (run_id) 重新进行不同维度的 LLM 分析
bilibili-crawler analyze-run "20260928-120000-video-BV1GJ411x7h7" `
  --charts "sentiment_distribution,deep_analysis"
```

---

## 🖥️ 桌面端功能指引

### 1. 评论爬取
- **目标支持**：支持 B 站（视频链接、BV/AV 号、`t.bilibili.com/...` 动态链接、`cv...` 专栏链接）与抖音（视频/图文链接、`v.douyin.com` 短链、分享文案或纯数字作品 ID）。
- **参数控制**：可按需配置最大页数（`0` 为无限制爬完）、排序方式（B 站支持最新/最热，抖音保持平台默认排序）及是否抓取楼中楼/子评论。
- **登录与会话复用**：点击工作区顶部的「B 站扫码登录」或黑色「抖音登录」即可绑定会话以获取 IP 归属地与完整评论数据；登录后凭证将自动本地安全保存并在下次启动时静默恢复，右侧提供一键退出按钮。

### 2. 动态爬取
- **空间动态**：输入目标 UP 主的 UID 或个人空间链接。
- **关注页动态**：目标输入留空，扫码登录后直接抓取您账号的关注流更新。
- **筛选过滤**：支持设置关键词过滤、发布时间范围（如最近 24 小时、最近 7 天）与最大抓取页数。

### 3. 舆论分析
- **模型配置**：兼容 OpenAI API 格式，填入服务商 Base URL、模型名称与 API Key。
- **分析策略**：支持「抽样聚合」（快速提炼）与「全量分批」（宏观全貌统计）。
- **模块勾选**：自由开关情绪分布、主题排行、时间趋势、等级分布、地域地图、深度分析、词云图及自定义视角。
- **报告导出**：一键导出 Markdown 格式（附带溯源信息与内嵌词云）或 JSON 结构化数据。

### 4. 界面个性化
- 支持浅色 / 暗色两套界面主题，并可在设置中独立配置词云风格（`跟随界面` / `亮色经典` / `暗色霓虹`），切换词云主题时支持直接原地重绘已有结果，无需重新运行 LLM 分析。
- 支持选取本地任意图片作为窗口壁纸，支持自由调节透明度与背景毛玻璃模糊强度。

---

## 📊 数据导出与运行归档

### 运行数据存储 (`run_id`)
每次爬取或分析都会在本地生成隔离的运行目录（包含 `manifest.json`、`comments.json`、`comments.csv`、`analysis.json` 等）：
- 优先存储位置：`<项目目录>\analysis-runs\<run_id>\`
- 生产回落位置：`%LOCALAPPDATA%\BilibiliCrawler\analysis-runs\<run_id>\`

### 导出字段对照
- **B 站评论 CSV 字段**：`评论 ID`、`根评论 ID`、`是否为回复`、`用户名`、`用户等级`、`评论内容`、`点赞数`、`回复数`、`发布时间`、`IP 归属地`、`父评论 ID`、`用户 ID`。
- **抖音评论 CSV 字段**：`评论 ID`、`根评论 ID`、`是否为回复`、`用户名`、`评论内容`、`点赞数`、`回复数`、`发布时间`、`IP 归属地`、`父评论 ID`、`用户 ID`（抖音接口不含 B 站用户等级字段）。
  *(以 `=,+,-,@` 开头的文本会自动增加单引号前缀，避免 Excel 公式注入)*
- **动态 CSV 字段**：`动态 ID`、`用户名`、`类型`、`内容`、`发布时间`、`点赞数`、`评论数`、`转发数`。

---

## 🛠️ 源码开发与构建

### 开发环境要求
- **操作系统**：Windows 10/11 x64
- **Rust**：Stable MSVC 工具链（统一后端、CLI、MCP 与桌面宿主）
- **Node.js**：20+（使用 `corepack pnpm@10.28.0` 构建桌面前端）
- **无需 Python**：桌面端本地开发、纯 Rust CLI/MCP 编译与 Windows NSIS 安装包构建均不再依赖 Python 运行时。

### 1. 本地依赖安装与运行
```powershell
# 1. 安装桌面前端依赖
corepack prepare pnpm@10.28.0 --activate
corepack pnpm --dir desktop install --frozen-lockfile

# 2. 启动桌面开发模式（Tauri + 原生进程内 Rust 后端热重载）
corepack pnpm --dir desktop tauri dev

# 3. 编译原生 CLI + MCP 二进制
cargo build --release --locked -p bilibili_crawler_cli
```

### 2. 自动化测试与静态检查
```powershell
# Rust Workspace 单元测试、集成测试与 Clippy 严格检查
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings

# 前端类型检查与单元测试
corepack pnpm --dir desktop typecheck
corepack pnpm --dir desktop test:unit
```

### 3. 构建纯 Rust Windows 安装包
```powershell
# 纯 PowerShell + Rust + pnpm 一键构建（零 Python 依赖）
# 默认同时构建 NSIS 桌面安装包与 bilibili-crawler.exe（可用 -BuildCli:$false 仅构桌面端）
powershell -ExecutionPolicy Bypass -File scripts\build_installer.ps1
```
产物将输出至工作区构建目录 `target\release\bundle\nsis\`，包含：
- `BilibiliCrawler-Setup-<version>-x64.exe` 与 `.sha256` 校验文件
- `bilibili-crawler.exe` 与 `.sha256`（构建 CLI 时输出）
- `installer-payload-manifest.json`（记录体积、哈希并断言 `python_sidecar_bundled: false`）

---

## 📁 核心项目结构

```text
BilibiliCrawler/
├─ Cargo.toml              # 根 Cargo Workspace 与 Release 体积优化配置
├─ crates/                 # 统一纯 Rust 核心工作区
│  ├─ core/                # bilibili_crawler_core：HTTP/2+Schannel API、并发爬虫、CSV、RunStore v2、凭据与迁移
│  ├─ analysis/            # bilibili_crawler_analysis：并发分批 LLM 分析、jieba-rs 分词、原生 GDI PNG / SVG 词云与报告
│  ├─ service/             # bilibili_crawler_service：AgentService 编排、取消保护与 attempt 隔离
│  └─ cli/                 # bilibili_crawler_cli：统一原生 CLI 与内置 stdio MCP Server (bilibili-crawler)
├─ desktop/                # Tauri 2 + React 19 桌面应用源码
│  ├─ src/                 # 前端界面、组件、零依赖 SVG 词云/二维码与状态机
│  └─ src-tauri/           # 原生进程内 Rust 后端桥接、Tauri 配置与 NSIS 升级清理钩子
├─ docs/                   # 专项设计文档、MCP 规范与发布记录
├─ scripts/                # 纯 Rust NSIS 安装包构建脚本 (`build_installer.ps1`)
└─ CHANGELOG.md            # 完整历史版本更新日志
```

---

## 📝 版本更新亮点

### 🚀 v4.1.0：抖音评论适配、抓爬提速与登录态持久化
- **抖音评论抓取与分析**：基于隔离 WebView2 会话与白名单控制支持抖音视频/图文链接、`v.douyin.com` 短链及分享文案，原生保留 19 位雪花 ID 精度并自动跳过纯表情/贴纸评论；分析报告与导出对不同平台字段做差异化兼容。
- **爬取性能优化与界面整理**：引入 `DouyinRateLimiter`（400ms±20% 抖动与退避重试）、双并发子回复拉取与内联回复复用；将登录入口上移至评论爬取页顶部，抖音登录按钮焕新为炭黑配色。
- **跨重启登录态复用**：B 站扫码 Cookie 采用 Windows DPAPI 加密持久化存储并在启动时静默校验；抖音借助独立 WebView2 Profile 后台静默恢复会话，支持一键退出清理。
- 详细变更和构建验证见 [发布说明](docs/RELEASE_NOTES_4.1.0.md) 与 [发布记录](docs/RELEASE_4.1.0.md)。

### 🚀 v4.0.0：统一纯 Rust 架构与原生 GDI 词云
- **零 Python 桌面端与统一 Workspace**：5-Crate 纯 Rust 工作区与进程内异步 Rust 后端彻底取代 PyInstaller Python sidecar，同步清理仓库历史 Python 实现与打包链路；安装器升级钩子自动安全清理旧版 `resources/backend` 残留并保护 v3.2.0 历史数据。
- **原生 GDI 高清词云与双主题原地重绘**：基于 Windows GDI `GetGlyphOutlineW` + 积分图碰撞与 `png 0.17` 渲染 `light` / `dark` 双风格高清 PNG 词云，支持 `auto` / `light` / `dark` 独立配置与免重跑 LLM 的原地重绘。
- **原生统一 CLI + MCP**：单文件 `bilibili-crawler` 同时提供命令行工具与内置 stdio MCP Server（`bilibili-crawler mcp`，7 个工具）。
- **端到端性能与资源瘦身**：并发分批 LLM 分析、HTTP/2 + Windows 原生 TLS（Schannel）、流水线并发评论/回复爬取与内联回复复用、桌面 PNG 图标压缩 `-97.8%`。
- 详细变更和构建验证见 [发布说明](docs/RELEASE_NOTES_4.0.0.md) 与 [发布记录](docs/RELEASE_4.0.0.md)。

### 🌟 v3.9.1 (上一代 Python 混合架构基线)
- **高清词云**：新生成词云由 800 × 440 提升至 3200 × 1760 像素，放大查看更清晰。
- **复古宝石配色**：默认采用 Prism 冷暖配色，固定随机种子使相同词频的呈现可复现。
- **桌面布局**：默认窗口调整为 1440 × 960，登录按钮文字保持单行，图标不再被挤压。
- 详细变更和验证范围见 [发布说明](docs/RELEASE_NOTES_3.9.1.md) 与 [发布记录](docs/RELEASE_3.9.1.md)。

👉 **[点击查阅完整历史更新日志 (v1.0.0 ~ v4.1.0) »](CHANGELOG.md)**

---

## 📄 许可证与免责声明

### 许可证
本项目采用 [MIT License](LICENSE) 开源。

### 免责声明
本项目仅供学习和研究使用。请使用者严格遵守 B 站、抖音等目标平台的相关开发者协议、服务条款及相关法律法规。
