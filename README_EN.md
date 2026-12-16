<div align="center">

<img src="./assets/app_logo.png" alt="BilibiliCrawler Logo" width="250" />

# BilibiliCrawler

**A Bilibili & Douyin comment, Bilibili dynamic post crawler, and LLM sentiment & public opinion analysis tool for both users and AI Agents.**

[![GitHub Downloads](https://img.shields.io/github/downloads/Yi-luo-hua/BilibiliCrawler/total)](https://github.com/Yi-luo-hua/BilibiliCrawler/releases)
[![GitHub Repo stars](https://img.shields.io/github/stars/Yi-luo-hua/BilibiliCrawler?style=social)](https://github.com/Yi-luo-hua/BilibiliCrawler/stargazers)
[![GitHub Code License](https://img.shields.io/github/license/Yi-luo-hua/BilibiliCrawler)](LICENSE)
[![GitHub last commit](https://img.shields.io/github/last-commit/Yi-luo-hua/BilibiliCrawler)](https://github.com/Yi-luo-hua/BilibiliCrawler/commits/main)
[![GitHub pull request](https://img.shields.io/badge/PRs-welcome-blue)](https://github.com/Yi-luo-hua/BilibiliCrawler/pulls)
[![Release](https://img.shields.io/github/v/release/Yi-luo-hua/BilibiliCrawler)](https://github.com/Yi-luo-hua/BilibiliCrawler/releases)

<p align="center">
  <b>English</b> | <a href="README.md">简体中文</a>
</p>

[Download Desktop App (Windows)](https://github.com/Yi-luo-hua/BilibiliCrawler/releases) • [MCP Guide](docs/MCP.md) • [Roadmap & Architecture](docs/FORWARD_PLAN.md) • [Changelog](CHANGELOG.md)

</div>

This project was built successively using Cursor, Trae, Warp, antigravity, Claude Code, and Codex.  
If this project helps you, please consider giving it a star ⭐️!  
If you encounter any bugs or have feature requests, feel free to open an Issue!

---

## 📖 Table of Contents

- [✨ Key Features](#-key-features)
- [⚖️ Usage Modes & Feature Matrix](#️-usage-modes--feature-matrix)
- [🚀 Quick Start](#-quick-start)
  - [Option 1: Desktop Application (Recommended for general users, No Python needed)](#option-1-desktop-application-recommended-for-general-users-no-python-needed)
  - [Option 2: MCP Protocol Integration (Recommended for AI Agents)](#option-2-mcp-protocol-integration-recommended-for-ai-agents)
  - [Option 3: Command-Line CLI](#option-3-command-line-cli)
- [🖥️ Desktop Guide](#️-desktop-guide)
- [📊 Data Export & Run Storage](#-data-export--run-storage)
- [🛠️ Development & Building](#️-development--building)
- [📁 Project Structure](#-project-structure)
- [📝 Release Highlights](#-release-highlights)
- [📄 License & Disclaimer](#-license--disclaimer)

---

## ✨ Key Features

- **Unified Pure-Rust Native Architecture**: The desktop app runs on **Tauri 2 + an in-process async Rust backend + React 19 + TypeScript + TailwindCSS**, completely eliminating the Python sidecar subprocess and PyInstaller runtime (zero Python, matplotlib, numpy, Pillow, or Tcl/Tk packaging bloat), alongside a single-binary native `bilibili-crawler` CLI and built-in MCP server.
- **High-Throughput Dual-Platform Comment Crawling**: Full support for Bilibili videos (BV/AV), dynamic posts, and column articles (pipelined cursor pagination, bounded sub-reply concurrency, inline reply reuse, HTTP/2 + Windows Schannel TLS, unlimited crawl with `max_pages=0`), plus Douyin desktop support (video/note links, `v.douyin.com` short links, share snippets, adaptive 400ms±20% jittered pacing, 2-worker sub-reply fetching, inline reuse, and live logs).
- **Persistent Login Sessions Across Restarts**: Bilibili QR cookies are encrypted via Windows DPAPI and silently verified on startup; Douyin leverages an isolated persistent WebView2 profile with silent muted restoration and explicit one-click logout controls.
- **Dynamic Posts & Following Feed**: Crawl dynamic posts from any user space via UID, or log in via Bilibili App QR code (zero-dependency SVG QR rendering) to fetch your personal following feed.
- **Concurrent Batched LLM Sentiment & Opinion Analysis**: Integrates with OpenAI-compatible LLMs (custom Base URL, Model name, and API Key) using a shared HTTP/2 + native TLS client and bounded concurrent batch execution for faster sample aggregation and full-batch analysis, generating sentiment breakdowns, topic rankings, sociological/psychological perspectives, and custom prompt angles.
- **Native GDI HiDPI Word Clouds & Visualizations**: Interactive sentiment donut charts, topic ranking bar charts, regional China/overseas heatmaps, timeline trends, user level distributions, and a native Windows GDI (`GetGlyphOutlineW` + integral-image pixel collision) HiDPI PNG word cloud renderer with `light` (SimHei / CARTO Prism 11), `dark` (DengXian / Dark Neon 10), and `auto` themes plus instant in-place re-render without re-running the LLM (with SVG fallback) and desktop PNG icons reduced by 97.8%.
- **Built-In Native MCP (Model Context Protocol) Server**: Run `bilibili-crawler mcp` from the single native Rust binary to expose a stdio JSON-RPC 2.0 MCP server with zero Python runtime required. AI Agents (Claude Desktop, Cursor, Antigravity, Cline, etc.) can invoke all 7 crawling and analysis tools directly.
- **Security-First Architecture**: LLM keys are held in memory only and scrubbed from reports and logs. Crawled comments are wrapped in `<untrusted-data>` tags to defend against prompt injection. CSV exports include Excel formula injection protection.

---

## ⚖️ Usage Modes & Feature Matrix

BilibiliCrawler provides a native desktop GUI and a unified headless CLI / MCP server:

| Feature / Capability | Desktop GUI | CLI | MCP Server (AI Agent) |
| :--- | :---: | :---: | :---: |
| **Bilibili Video / Dynamic / Article Comments** | ✅ (Full + Nested Replies) | ✅ | ✅ |
| **Douyin Video / Note Comments** | ✅ (Isolated WebView2 + Sub-Replies) | ⚠️ (Analyze persisted Douyin runs only) | ⚠️ (`analyze-run` on persisted runs only) |
| **User Space & Following Feed Dynamics** | ✅ (Includes QR Code Login) | ❌ | ❌ |
| **IP Location Parsing** | ✅ (Bilibili QR / Douyin Web Login) | ✅ (Bilibili `BILIBILI_COOKIE`) | ✅ (Bilibili `BILIBILI_COOKIE`) |
| **LLM Sentiment Analysis** | ✅ (Concurrent Sample / Full) | ✅ | ✅ |
| **Custom Analysis Angles (Prompt)** | ✅ | ✅ | ✅ |
| **Interactive Visual Charts** | ✅ (Recharts + Maps) | ❌ | ❌ |
| **HiDPI Word Cloud Generation (PNG / SVG)** | ✅ (Native GDI PNG light/dark + in-place re-render / SVG fallback) | ✅ (Native GDI PNG / SVG) | ✅ (Native GDI PNG / SVG) |
| **Report Export Formats** | CSV / Markdown / JSON | CSV / Markdown / JSON | Structured ToolResult / Relative file paths |
| **Runtime Environment** | Windows 10/11 x64<br>(**Pure Rust, No Python**) | Native `bilibili-crawler` binary (**No Python**) | Native `bilibili-crawler mcp` (**No Python**) |

---

## 🚀 Quick Start

### Option 1: Desktop Application (Recommended for general users, No Python needed)

1. Go to [GitHub Releases](https://github.com/Yi-luo-hua/BilibiliCrawler/releases) and download the latest Windows installer (e.g. `BilibiliCrawler-Setup-4.1.0-x64.exe`).
2. Double-click to install and launch from the Start menu or desktop shortcut. **Powered by an in-process Rust backend—no Python, Node.js, or runtime libraries required**. Upgrading in place from legacy Python v3.x builds automatically cleans up obsolete `resources/backend` sidecar files while preserving historical user data.
3. Interface Preview:

<div align="center">
  <img src="docs/image/ScreenShot_2026-07-20_145934_010.png" alt="Default UI" width="48%" />
  <img src="docs/image/ScreenShot_2026-07-20_150142_079.png" alt="Custom Wallpaper UI" width="48%" />
</div>

---

### Option 2: MCP Protocol Integration (Recommended for AI Agents)

Use the standalone native Rust `bilibili-crawler` binary (`mcp` subcommand) with zero Python setup:

#### 1. Build or Download the Native Binary
```powershell
# Build the unified CLI + MCP binary from source (or download bilibili-crawler.exe from Releases)
cargo build --release --locked -p bilibili_crawler_cli

# Verify local environment and credential discovery (strictly read-only)
.\target\release\bilibili-crawler.exe doctor
```

#### 2. Configure MCP Host
Add the following to your MCP client configuration (e.g., Claude Desktop's `claude_desktop_config.json`, Cursor, or Antigravity):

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

> **Notes**:
> - **LLM Credentials**: Only required for analysis tools. If you have already configured LLM credentials in the desktop app, the MCP server will automatically discover and reuse them—no need to enter plaintext keys in the JSON config.
> - **BILIBILI_COOKIE**: Optional. Enables Bilibili to return comment IP locations. If omitted, comments are crawled anonymously (IP locations remain empty).
> - For full tool specifications (`crawl_and_analyze`, `crawl_comments`, `analyze_run`, `get_task_status`, `stop_task`, `list_runs`, `delete_run`), see [docs/MCP.md](docs/MCP.md).

---

### Option 3: Command-Line CLI

Run crawling and analysis directly from your terminal:

```powershell
# 1. Basic Crawling: Crawl first 5 pages of video comments (Saved as JSON / CSV, no LLM cost)
bilibili-crawler crawl-comments "BV1GJ411x7h7" --max-pages 5

# 2. Deep Crawling with LLM Analysis (Crawl entire comment section with custom prompts)
# Note: LLM credentials are automatically loaded from desktop config or environment variables:
bilibili-crawler crawl-and-analyze "BV1GJ411x7h7" `
  --max-pages 0 `
  --strategy sample `
  --sample-size 500 `
  --custom-module "Controversies=Analyze the core points of disagreement in the comments"

# 3. Re-analyze an existing run directory (run_id) with specific modules
bilibili-crawler analyze-run "20260928-120000-video-BV1GJ411x7h7" `
  --charts "sentiment_distribution,deep_analysis"
```

---

## 🖥️ Desktop Guide

### 1. Comment Crawling
- **Supported Targets**: Supports Bilibili (video URLs, BV/AV IDs, `t.bilibili.com/...` dynamic links, `cv...` article links) and Douyin (video/note/modal URLs, `v.douyin.com` short links, share snippets, or numeric aweme IDs).
- **Controls**: Set max pages (`0` for unlimited complete crawl), sort order (Newest / Hottest on Bilibili; platform default on Douyin), and toggle sub-comment (replies) extraction.
- **Sessions & Persistence**: Use the top login bar in the Comments workspace ("Bilibili QR Login" and dark-charcoal "Douyin Login") to bind sessions for IP locations and Douyin access. Sessions persist securely across restarts with silent startup validation and dedicated logout buttons.

### 2. Dynamic Posts Crawling
- **User Space**: Enter target UP's UID or space URL.
- **Following Feed**: Leave the target field empty, scan QR code to log in, and crawl your personal following stream.
- **Filters**: Filter by keywords, publish timeframe (e.g. past 24 hours, past 7 days), and maximum page count.

### 3. Public Opinion Analysis
- **Model Settings**: OpenAI-compatible format. Enter Provider Base URL, Model name, and API Key.
- **Strategy**: Choose between "Sample Aggregation" (fast summary) and "Full Batch" (comprehensive statistics).
- **Modules**: Freely toggle Sentiment, Topics, Timeline, User Levels, Geographic Map, Deep Sociology/Psychology Analysis, Word Cloud, and Custom Prompt modules.
- **Export Reports**: One-click export to Markdown (with origin metadata and embedded word clouds) or JSON.

### 4. UI Customization
- Supports Light and Dark interface modes, plus an independent Settings dropdown for word cloud themes (`auto`, `light`, or `dark`) with instant in-place re-rendering of existing results without re-running the LLM.
- Choose any local image as your window wallpaper with customizable opacity and acrylic blur strength.

---

## 📊 Data Export & Run Storage

### Run Directory Storage (`run_id`)
Each crawl or analysis generates an isolated run directory containing `manifest.json`, `comments.json`, `comments.csv`, `analysis.json`, etc.:
- Primary directory: `<repo-root>\analysis-runs\<run_id>\`
- Production fallback: `%LOCALAPPDATA%\BilibiliCrawler\analysis-runs\<run_id>\`

### Exported Fields
- **Bilibili Comment CSV**: `Comment ID`, `Root ID`, `Is Reply`, `Username`, `User Level`, `Content`, `Like Count`, `Reply Count`, `Time`, `IP Location`, `Parent ID`, `User ID`.  
- **Douyin Comment CSV**: `Comment ID`, `Root ID`, `Is Reply`, `Username`, `Content`, `Like Count`, `Reply Count`, `Time`, `IP Location`, `Parent ID`, `User ID` *(Douyin does not provide user levels)*.  
  *(Cells beginning with `=`, `+`, `-`, or `@` are automatically prefixed with a single quote to prevent Excel formula injection).*
- **Dynamics CSV**: `Dynamic ID`, `Username`, `Type`, `Content`, `Publish Time`, `Like Count`, `Comment Count`, `Forward Count`.

---

## 🛠️ Development & Building

### Requirements
- **OS**: Windows 10/11 x64
- **Rust**: Stable MSVC toolchain (unified backend, CLI, MCP server, and desktop host)
- **Node.js**: 20+ (with `corepack pnpm@10.28.0` for the desktop frontend)
- **Zero Python Required**: Local desktop development, native CLI/MCP compilation, and Windows NSIS installer packaging require no Python installation.

### 1. Install & Run Locally
```powershell
# 1. Install desktop frontend dependencies
corepack prepare pnpm@10.28.0 --activate
corepack pnpm --dir desktop install --frozen-lockfile

# 2. Start development server (Tauri + in-process Rust backend with Hot Reloading)
corepack pnpm --dir desktop tauri dev

# 3. Build native CLI + MCP binary
cargo build --release --locked -p bilibili_crawler_cli
```

### 2. Automated Tests & Lints
```powershell
# Rust workspace unit/integration tests and Clippy checks
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings

# Frontend typecheck & unit tests
corepack pnpm --dir desktop typecheck
corepack pnpm --dir desktop test:unit
```

### 3. Build Pure-Rust Windows Installer
```powershell
# Self-contained PowerShell + Rust + pnpm build (zero Python required)
# Builds both the NSIS desktop installer and bilibili-crawler.exe by default (pass -BuildCli:$false for desktop only)
powershell -ExecutionPolicy Bypass -File scripts\build_installer.ps1
```
Release outputs are placed in the workspace target directory `target\release\bundle\nsis\`:
- `BilibiliCrawler-Setup-<version>-x64.exe` and `.sha256`
- `bilibili-crawler.exe` and `.sha256` (when CLI build is enabled)
- `installer-payload-manifest.json` (recording sizes, SHA-256 hashes, and asserting `python_sidecar_bundled: false`)

---

## 📁 Project Structure

```text
BilibiliCrawler/
├─ Cargo.toml              # Root Cargo workspace & size-optimized release profile
├─ crates/                 # Unified pure-Rust workspace crates
│  ├─ core/                # bilibili_crawler_core: HTTP/2+Schannel API, pipelined crawlers, CSV, RunStore v2, credentials & migration
│  ├─ analysis/            # bilibili_crawler_analysis: concurrent batched LLM analysis, jieba-rs, native GDI PNG / SVG word clouds & reports
│  ├─ service/             # bilibili_crawler_service: AgentService orchestration, cancellation & schema v2 attempt isolation
│  └─ cli/                 # bilibili_crawler_cli: unified native CLI & built-in stdio MCP server (bilibili-crawler)
├─ desktop/                # Tauri 2 + React 19 desktop application
│  ├─ src/                 # React UI, components, zero-dep SVG word cloud/QR & state machines
│  └─ src-tauri/           # In-process Rust desktop backend bridge, Tauri config & NSIS upgrade cleanup hooks
├─ docs/                   # Technical specs, MCP documentation & release notes
├─ scripts/                # Pure-Rust NSIS installer build script (`build_installer.ps1`)
└─ CHANGELOG.md            # Comprehensive release changelog
```

---

## 📝 Release Highlights

### 🚀 v4.1.0: Douyin Comment Support, Faster Crawling & Persistent Sessions
- **Douyin Comment Crawling & Analysis**: Isolated WebView2 session with strict HTTPS allowlist supporting video/note links, `v.douyin.com` short links, and share snippets; exact 19-digit snowflake ID handling, sticker-only comment filtering, and platform-aware CSV/analysis output.
- **Performance & UI Polish**: `DouyinRateLimiter` (`400ms` ±20% jitter with backoff retries), `Semaphore(2)` sub-reply workers, inline reply reuse, and a cleaner top login bar with dark-charcoal Douyin styling.
- **Persistent Login & Logout**: Windows DPAPI encrypted Bilibili cookie persistence with silent startup verification, silent muted Douyin session restoration, and one-click logout cleanup.
- See the [release notes](docs/RELEASE_NOTES_4.1.0.md) and [release record](docs/RELEASE_4.1.0.md) for details and verification.

### 🚀 v4.0.0: Unified Pure-Rust Architecture & Native GDI Word Clouds
- **Zero-Python Desktop & Unified 5-Crate Workspace**: In-process async Rust backend replaces the PyInstaller Python sidecar and removes all legacy Python source, tests, and packaging; NSIS pre-install hooks safely clean legacy `resources/backend` residue on upgrade from v3.x while preserving the v3.2.0 unmigrated user-data guard.
- **Native Windows GDI Word Clouds & In-Place Re-Render**: High-DPI PNG word cloud renderer (`GetGlyphOutlineW` + integral-image collision + `png 0.17`) supporting `light` / `dark` / `auto` themes in Settings and instant in-place re-render without re-running the LLM.
- **Unified Native CLI + MCP Server**: Single `bilibili-crawler` executable providing both CLI commands and a built-in stdio JSON-RPC 2.0 MCP server (`bilibili-crawler mcp`, 7 tools).
- **End-to-End Performance & Asset Optimization**: Concurrent batched LLM analysis, HTTP/2 + Windows native TLS (Schannel), pipelined comment/reply crawling with inline reply reuse, and compressed desktop PNG icons (-97.8% total PNG size).
- See the [release notes](docs/RELEASE_NOTES_4.0.0.md) and [release record](docs/RELEASE_4.0.0.md) for details and verification.

### 🌟 v3.9.1 (Legacy Python Hybrid Baseline)
- **Sharper Word Clouds**: Newly generated images increase from 800 × 440 to 3200 × 1760 pixels for clearer enlarged views.
- **Prism Colors**: A warm-and-cool categorical palette replaces the previous gradient, with fixed random seeds for reproducible rendering.
- **Desktop Layout**: The default window is now 1440 × 960. Login labels stay on one line and their icons retain their width.
- See the [release notes](docs/RELEASE_NOTES_3.9.1.md) and [release record](docs/RELEASE_3.9.1.md) for changes and validation scope.

👉 **[View Full Historical Changelog (v1.0.0 ~ v4.1.0) »](CHANGELOG.md)**

---

## 📄 License & Disclaimer

### License
This project is open-sourced under the [MIT License](LICENSE).

### Disclaimer
This project is for educational and research purposes only. Users must strictly comply with Bilibili's, Douyin's, and other target platforms' developer agreements, terms of service, and applicable laws and regulations.
