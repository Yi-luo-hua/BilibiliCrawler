# BilibiliCrawler v4.1.0 Release Notes

BilibiliCrawler v4.1.0 新增**抖音评论爬取与舆论分析支持**、**抖音抓爬性能优化与实时日志**以及**跨重启登录态持久化与退出清理**，进一步打通桌面端双平台评论采集与分析工作流。

## 核心亮点

### 1. 抖音评论爬取与舆论分析（Issue #58）

- **多格式目标自动识别**：直接支持抖音视频/图文链接（`douyin.com`）、`v.douyin.com` 短链自动跳转解析、移动端/桌面端分享文案提取以及 15–20 位纯数字作品 ID（`aweme_id`）。
- **隔离且受限的 WebView2 会话**：
  - 独立持久化目录 `%LOCALAPPDATA%\com.local.bilibilicrawler\webview2\douyin\default`，不与系统浏览器或 B 站 Cookie 混用。
  - 配置 7 域 HTTPS 白名单（`www.douyin.com`、`sso.douyin.com`、`login.douyin.com`、`verify.snssdk.com`、`rmc.bytedance.com`、`v.douyin.com`、`m.douyin.com`），禁止弹窗外跳（`NewWindowResponse::Deny`）与文件下载，并校验主窗口桥接来源。
- **精度与数据兼容**：
  - 通过原始响应文本（`resp.text()`）回传接口数据，规避 JavaScript `JSON.parse` 对 19 位雪花 ID 的精度截断。
  - SQLite `RunStore` 升级至 `schema_version = 2`（兼容 `douyin_v1` 编解码），跳过无文本的纯表情/贴纸评论；抖音导出 CSV 自动省略 B 站专属的“用户等级”列，分析管线同步剔除等级分布维度并保持中立报告文案（禁止混用 `"all"` 跨平台聚合分析）。
- **CLI / MCP 边界清晰**：命令行与 MCP Server 对实时抖音爬取请求返回明确引导（实时抓取依赖桌面端 WebView2 会话），同时允许通过 `analyze-run` 对桌面端已保存的抖音任务执行分析与报表生成。

### 2. 抖音抓取速度与实时日志优化

- **自适应节流与退避重试**：内置 `DouyinRateLimiter`，采用 `400ms` 基准间隔叠加 ±20% 随机抖动；触发风控限流（`RateLimited`）时自动执行最多 2 次指数退避（单次上限 4 秒）。
- **并发子回复与内联复用**：主评论分页默认扩大至 `count=50`，子评论采用 `Semaphore(2)` 受控双并发拉取（单条根评论默认上限 10 页），优先复用主评论内联返回的子回复，并按节流频率推送清晰的实时进度日志。

### 3. 跨重启登录态复用与退出清理

- **B 站凭证 DPAPI 加密持久化**：B 站扫码登录成功后的 Cookie 经 Windows DPAPI 加密保存于 `%LOCALAPPDATA%\com.local.bilibilicrawler\session\bilibili.bin`；启动时静默请求 `/x/web-interface/nav` 校验状态，并将网络异常（`Indeterminate`）与明确失效（`Invalid`）区分处理，避免离线启动误清凭证。
- **抖音会话静默恢复**：启动时在后台隐藏的独立 WebView2 窗口中静默验证抖音登录态；隐藏期间自动静音页面媒体，已登录状态下点击关闭窗口将改为隐藏以保护活动会话。
- **顶部快捷退出**：B 站与抖音登录栏旁均提供紧凑退出按钮（`session.logout` / `douyin.session.logout`），可随时清除本地会话与加密凭证。

### 4. 评论爬取页排版优化

- 将 B 站与抖音登录入口从拥挤的左侧导航栏移至「评论爬取」工作区顶部并排放置，移除多余的标题与副标题说明，扩大操作区空间。
- 将「抖音登录」按钮更新为炭黑配色（浅色 `#161823` / 深色 `#141722`），与 B 站粉色扫码按钮视觉协调。

## 打包产物与运行提示

- **Windows 安装包**：`BilibiliCrawler-Setup-4.1.0-x64.exe`（NSIS 安装向导，`currentUser` 安装模式）
- **独立 CLI / MCP 二进制**：`bilibili-crawler.exe`（支持 `--version`、`doctor`、`mcp` 及已持久化抖音任务分析；实时抖音抓取请使用桌面端）
- **系统要求**：Windows x64 + WebView2 运行时
