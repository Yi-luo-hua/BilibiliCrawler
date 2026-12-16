# BilibiliCrawler v4.1.0 本地发布与验证记录

- **目标版本**：`4.1.0`
- **发布分支**：`feat/douyin-adaptation`
- **发布准备提交**：`09cee070845fc9ca4fb39d92182d325a71bd7814`（`09cee07`）
- **状态**：**2026-12-16 本地打包与验证完成（尚未合并推送至 `main` / 打 tag / 发布 GitHub Release）**

## 构建前与打包检查

以下检查均在发布准备提交 `09cee07` 之上以离线锁定模式执行（后续仅追加本发布记录文件，未改动任何代码或安装包输入）：

| 检查项 | 命令 | 结果 |
| :--- | :--- | :--- |
| Workspace 元数据 | `cargo metadata --locked --no-deps --offline` | 通过（全部 5 个 crate 版本均为 `4.1.0`） |
| Rust 全量测试 | `cargo test --workspace --locked --offline` | **148 passed, 0 failed, 0 ignored** |
| Clippy 静态检查 | `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 通过（0 warnings） |
| 前端类型检查 | `corepack pnpm --dir desktop typecheck` | 通过（`tsc --noEmit` 零错误） |
| 前端单元测试 | `corepack pnpm --dir desktop test:unit` | **53 passed, 0 failed, 0 skipped** |
| 离线打包构建 | `CARGO_NET_OFFLINE=true npm_config_prefer_offline=true powershell -ExecutionPolicy Bypass -File scripts\build_installer.ps1` | 通过（复用本地缓存 NSIS v3.11，`schema: 2`，`python_sidecar_bundled: false`） |

### Rust 分 crate 测试明细（共 148 项）

- `bilibili_crawler_analysis`：`analysis_tests` 30 passed
- `bilibili_crawler_cli`：lib unit 10 passed + `cli_mcp_e2e` 8 passed
- `bilibili_crawler_core`：lib unit 1 passed + `core_suite` 26 passed + `douyin_core` 13 passed
- `bilibili_crawler_service`：lib unit 3 passed + `platform_integration` 2 passed + `service_suite` 11 passed
- `bilibilicrawler_desktop`：lib unit 15 passed + bin unit 11 passed + `desktop_rpc` 16 passed + `platform_security` 2 passed

## 独立 CLI / MCP 隔离冒烟测试

测试对象：`target\release\bundle\nsis\bilibili-crawler.exe`（在临时隔离 `LOCALAPPDATA` / `APPDATA` / `USERPROFILE` 目录且未设置 `BILIBILI_COOKIE` 环境下执行，测试后清理临时目录）：

- `bilibili-crawler.exe --version`：退出码 `0`，输出 `bilibili-crawler 4.1.0`。
- `bilibili-crawler.exe doctor`：在无 LLM 凭据的隔离环境中按预期返回诊断退出码 `1`（`"ok": false`, `"error_code": "NO_CREDENTIALS"`, `"version": "4.1.0"`, `"mcp.version": "4.1.0"`, `"bilibili_login.configured": false`），且未在临时目录创建任何文件或目录。
- `bilibili-crawler.exe mcp`（管道发送 `initialize` `2025-06-18` + `notifications/initialized` + `tools/list`）：退出码 `0`，返回 `serverInfo = bilibili-crawler 4.1.0` 及全部 7 个工具定义（`crawl_and_analyze`、`crawl_comments`、`analyze_run`、`get_task_status`、`stop_task`、`list_runs`、`delete_run`）。

## 本地构建产物明细

| 产物路径 | 大小 (Bytes) | 版本信息 | SHA-256 |
| :--- | ---: | :--- | :--- |
| `target\release\bundle\nsis\BilibiliCrawler-Setup-4.1.0-x64.exe` | 5,013,543 | File/Prod `4.1.0` | `34c9952e29e26736afbf62620a1595a04ecb2fb1bf07f5402262966ef832ce73` |
| `target\release\bundle\nsis\BilibiliCrawler-Setup-4.1.0-x64.exe.sha256` | 102 | — | `9e85aca6f394c34d4e009557c94f719b37c0dfd475ff7010dd4dec3925542842` |
| `target\release\bundle\nsis\bilibili-crawler.exe` | 6,192,128 | CLI `--version` `4.1.0` | `1c9963e9d43f4fdac43aee12ba6fcba1ed4f100a29ca02a34ba736f417029c6d` |
| `target\release\bundle\nsis\bilibili-crawler.exe.sha256` | 87 | — | `e975a07204ff971327e6ab374c7dff99fcdc3ec9204b2a9562655bce9eb8c1f6` |
| `target\release\bundle\nsis\installer-payload-manifest.json` | 638 | Manifest `schema: 2`, `4.1.0` | `2f8fc216f6605fc151086c031e29db165987c81dea75fec74c0ff900b05512ed` |
| `target\release\bilibilicrawler_desktop.exe` | 9,821,696 | File/Prod `4.1.0` | `0e81507bf675f0fdbd9b06eaee9d3a3cddeb1bbdbfa559762dddfc684ec6beaf` |

## 验证范围边界说明

- 本机 Rust 工具链未安装 `rustfmt` 组件，未执行 `cargo fmt --all -- --check`。
- 上述自动化校验与本地打包未在真实桌面 GUI 中重新执行交互式 NSIS 安装测试或外网直播/抖音账号实时爬取（抖音实时爬取此前已在开发自测阶段验证），待用户确认后再执行 `main` 合并、打 `v4.1.0` tag 与 GitHub Release 上传发布。
