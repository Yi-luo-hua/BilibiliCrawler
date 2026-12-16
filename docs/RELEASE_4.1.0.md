# BilibiliCrawler v4.1.0 本地发布与验证记录

- **目标版本**：`4.1.0`
- **发布分支**：`feat/douyin-adaptation`
- **状态**：**2026-12-16 本地发布准备中（待合并推送与公开发布至 GitHub Release）**

## 准备就绪状态

1. Rust workspace 全部 5 个 crate（`bilibili_crawler_core`、`bilibili_crawler_analysis`、`bilibili_crawler_service`、`bilibili_crawler_cli`、`bilibilicrawler_desktop`）版本号及 `Cargo.lock` 已统一更新为 `4.1.0`。
2. `crates/cli/tests/cli_mcp_e2e.rs` 中全部 `4.1.0` 版本断言、`CHANGELOG.md`、`README.md`、`README_EN.md` 与 [docs/RELEASE_NOTES_4.1.0.md](RELEASE_NOTES_4.1.0.md) 已同步更新。
3. 待提交本准备变更后执行全量测试、Clippy 检查、前端校验、NSIS 安装包与 CLI 构建以及隔离烟雾验证，并回填实测构建元数据。

## 验证汇总

*待发布准备提交后执行并补充实际输出。*

## 本地构建产物明细

*待执行 `scripts/build_installer.ps1` 后补充实际字节大小、版本信息与 SHA-256 校验值。*
