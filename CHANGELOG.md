# 更新日志 (Changelog)

本文档记录 BilibiliCrawler 项目自初始版本以来的所有重要更新与发布历史。

---

## v4.1.0 (2026.12.16)

本版本围绕 Issue #58 新增**抖音评论爬取与舆论分析支持**、**评论爬取性能优化**以及**跨重启登录态持久化与退出清理**，进一步完善桌面端双平台体验与前后端架构一致性。

### ✨ 核心功能新增

- **抖音评论爬取与分析适配（桌面端）**：
  - 支持直接解析抖音视频/图文链接（`douyin.com`）、`v.douyin.com` 短链、分享文案中的链接及 15-20 位纯数字作品 ID。
  - 在桌面端内置隔离 WebView2 会话（`%LOCALAPPDATA%\com.local.bilibilicrawler\webview2\douyin\default`），配置 7 域 HTTPS 白名单、禁用下载与弹窗外跳，确保扫码登录与风控验证安全隔离。
  - 通过原生文本桥接（`resp.text()`）避免 JS `JSON.parse` 对 19 位雪花 ID 造成精度丢失，并在 SQLite `RunStore`（`schema_version = 2`、`douyin_v1` 编解码）中兼容持久化抖音任务。
  - 抖音评论默认采用平台默认排序，跳过无文本的纯表情/贴纸评论，CSV 导出与舆论分析自动省略 B 站专属的“用户等级”字段/分布维度，报告文案保持平台中立，且禁止跨平台混合触发 `"all"` 分析。
  - CLI 与 MCP Server 显式拒绝实时抖音爬取（实时接口签名依赖桌面 WebView2 会话），同时支持通过 `analyze-run` 对桌面端已保存的抖音运行记录执行分析。
- **跨重启登录态持久化与退出登录**：
  - **B 站登录态持久化**：扫码登录后的 Cookie 经 Windows DPAPI 加密保存至 `%LOCALAPPDATA%\com.local.bilibilicrawler\session\bilibili.bin`，应用启动时静默向 `/x/web-interface/nav` 校验有效性（明确区分有效、失效与网络不确定状态，避免断网启动误删凭证）。
  - **抖音登录态静默恢复**：启动时利用独立 WebView2 Profile 后台静默校验抖音登录状态，隐藏窗口期间自动静音，已登录状态下关闭登录窗口仅隐藏而非销毁活动会话。
  - **一键退出清理**：在评论爬取页顶部为 B 站与抖音登录入口旁增设退出登录按钮（对应 `session.logout` 与 `douyin.session.logout` RPC），退出时清理本地持久化的凭证与会话状态。

### ⚡ 性能与界面优化

- **抖音爬取效率与实时日志提升**：
  - 引入自适应 `DouyinRateLimiter`（`400ms` 基准间隔 + ±20% 随机抖动，遇到限流最多 2 次退避重试、上限 4 秒）与 `Semaphore(2)` 双并发子回复拉取，并自动复用接口返回的 `inline_replies`（内联子评论）。
  - 主评论默认分页扩充至 `count=50`、单条根评论子回复默认上限设为 10 页，并输出节流可控的实时子评论进度日志。
- **评论爬取页顶部登录栏重构**：
  - 将原先拥挤在左侧导航栏底部的两个登录按钮迁移至「评论爬取」工作区顶部并排展示，同时移除冗余页面标题与说明副标题。
  - 将「抖音登录」按钮调整为炭黑主题配色（浅色 `#161823` / 深色 `#141722`），与 B 站粉色扫码按钮视觉协调，并保留就绪/警告/错误状态反馈样式。
- 详细变更与构建验证见 [v4.1.0 发布说明](docs/RELEASE_NOTES_4.1.0.md) 和 [发布记录](docs/RELEASE_4.1.0.md)。
- 已发布：标签 `v4.1.0` 指向 `09cee07`，[GitHub Release v4.1.0](https://github.com/Yi-luo-hua/BilibiliCrawler/releases/tag/v4.1.0) 于 `2026-12-16T16:12:56Z`（Asia/Shanghai `2026-12-17 00:12:56`）公开并设为最新正式版，包含 Windows x64 安装包、`bilibili-crawler.exe`、对应 `.sha256` 与 `installer-payload-manifest.json` 五个已通过 `digest` 与反向下载校验的资产。

---

## v4.0.0 (2026.12.08)

### 统一 Rust Workspace 与零 Python 运行时桌面端
- **统一 5-Crate Rust Workspace**：根目录建立 Cargo Workspace，整合 `crates/core`（`bilibili_crawler_core`）、`crates/analysis`（`bilibili_crawler_analysis`）、`crates/service`（`bilibili_crawler_service`）、`crates/cli`（`bilibili_crawler_cli`）与 `desktop/src-tauri`（`bilibilicrawler_desktop`），版本统一升级至 `4.0.0`，共用根 `Cargo.lock` 与尺寸优化 Release 配置（`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`）。
- **原生进程内 Rust 桌面后端**：桌面客户端由 Tauri 2 进程内异步 Rust 引擎直接驱动，彻底移除 Python sidecar 子进程与 PyInstaller `_internal` 运行时（不再打包 Python、matplotlib、numpy、Pillow 与 Tcl/Tk 依赖），保持既有桌面 RPC 方法、事件契约与扫码 Cookie 共享兼容。

### 原生 Windows GDI 词云引擎与原地主题重绘
- **原生 GDI + 积分图像素碰撞词云**：新增基于 Windows GDI `GetGlyphOutlineW`、`png 0.17` 与积分图像素级碰撞检测的高清词云渲染器（默认 `1600 × 880` 2× HiDPI PNG，非 Windows 环境或无图回落纯 Rust / 客户端矢量 SVG）。
- **内置亮/暗双风格预设**：支持 `light`（`SimHei` 400 字重、`UniformFill`、`prefer_horizontal = 0.72`、`#FFFFFF` 背景、CARTO Prism 11 色）与 `dark`（`DengXian` 700 字重、`CenterSpiral`、`prefer_horizontal = 1.0`、`#111827` 背景、Dark Neon 10 色）两套风格。
- **独立主题配置与原地重绘**：`UiConfig` 新增 `word_cloud_theme`（`auto` / `light` / `dark`），桌面设置面板提供独立词云风格下拉项；新增进程内 `rerender_word_cloud` 命令，切换主题时直接基于已有词频原地重绘词云并更新导出数据，无需重新调用 LLM。

### 原生单文件 CLI 与内置 MCP Server
- **统一单二进制 `bilibili-crawler`**：内置命令行子命令（`crawl-comments`、`crawl-and-analyze`、`analyze-run`、`status`、`list-runs`、`doctor`）与原生 stdio JSON-RPC 2.0 MCP Server（`bilibili-crawler mcp`，完整提供 7 个 MCP 工具），无需安装 Python 即可供终端与 AI Agent 直接调用。

### 性能、体积与安装链路优化
- **高吞吐并发爬取与分析**：评论抓取采用流水线游标分页、受控并发楼中楼回复拉取与内联回复复用；LLM 舆论分析复用单一 HTTP/2 + Windows 原生 TLS（Schannel）客户端并以受控信号量并发执行批次请求，保留确定性合并、结构化错误分类与协作式取消。
- **图标瘦身与纯 Rust NSIS 打包**：桌面图标与 PNG 资源总体积缩减 97.8%；重写 `scripts/build_installer.ps1` 移除全部 Python 构建门槛，输出 `BilibiliCrawler-Setup-4.0.0-x64.exe`、`bilibili-crawler.exe`、对应 `.sha256` 及 `installer-payload-manifest.json`（声明 `python_sidecar_bundled: false`）。
- **v3.x 覆盖升级清理钩子**：`desktop/src-tauri/installer-hooks.nsh` 在从旧版 Python v3.x 升级时安全清理遗留 `$INSTDIR\resources\backend`（含 `sidecar.exe` 与 `_internal`），并严格保留 v3.2.0 未迁移 `analysis-runs` / `analysis-assets` 用户数据保护守卫。

### 移除遗留 Python 实现
- 彻底移除仓库中的历史 Python 源码（`bilibili_crawler/`、`backend/`、`src/`、`config/`、`utils/`）、Python 测试、打包配置（`pyproject.toml`、`setup.py`、`requirements*.txt/in/lock`）及 Python CI/发布工作流；自 v4.0.0 起不再发布 Python wheel/sdist 包。
- 详细变更与本地门禁记录见 [v4.0.0 发布说明](docs/RELEASE_NOTES_4.0.0.md) 和 [发布记录](docs/RELEASE_4.0.0.md)。
- 已发布：标签 `v4.0.0` 指向 `b4e02e5`，[GitHub Release v4.0.0](https://github.com/Yi-luo-hua/BilibiliCrawler/releases/tag/v4.0.0) 于 `2026-12-08T05:27:13Z`（Asia/Shanghai `2026-12-08 13:27:13`）公开并设为最新正式版，包含 Windows x64 安装包、`bilibili-crawler.exe`、对应 `.sha256` 与 `installer-payload-manifest.json` 五个已通过 `digest` 与反向下载校验的资产。

## v3.9.1 (2026.10.24)
- 词云在保持原有排版网格的基础上以 4 倍比例渲染，输出由 800 × 440 提升至 3200 × 1760 像素，改善分析结果窗口放大后的清晰度。
- 默认词云采用 CARTO Prism「复古宝石」11 色配色；颜色分配使用独立固定随机种子，与用户选定的预览一致。
- 默认桌面窗口由 1280 × 820 调整为 1440 × 960，保留原有最小尺寸。
- 登录按钮文字保持单行，增加水平内边距并防止图标被挤压。
- 发布说明与验证范围见 [v3.9.1 发布说明](docs/RELEASE_NOTES_3.9.1.md) 和 [发布记录](docs/RELEASE_3.9.1.md)。
- 已发布：标签 `v3.9.1` 指向 `960f01f`，GitHub Release 包含 Windows x64 安装包及 Python wheel/sdist 等七个已验证资产；本次未同步至 TestPyPI/PyPI。

## v3.9.0 (2026.10.23)
- 修复启动时恢复配置与 API Key 后立即重复保存的问题；仅在值变化时自动保存，减少启动阶段文件写入。
- 隐藏凭据文件改为直接调用 Windows 文件属性 API，保留既有属性，消除同步启动 `attrib.exe` 和控制台进程造成的数秒等待。
- 配置与密钥并行读取；标题栏复用稳定窗口句柄，并按窗口尺寸变化同步最大化状态，避免每次重渲染都重复查询。
- 同机保留缓存的快捷方式启动对照中，优化前平均 7.41 秒，优化后平均 2.87 秒；具体时间随设备与缓存状态变化。
- 新增中文路径下隐藏凭据文件、重复调用、属性及内容保留的 Windows 回归测试。
- 升级 Vite 至修复版本 7.3.7，处理 Windows 开发服务器的 launch-editor 路径检查漏洞。
- 发布说明与验收记录见 [v3.9.0 发布说明](docs/RELEASE_NOTES_3.9.0.md) 和 [发布记录](docs/RELEASE_3.9.0.md)。

## v3.8.0 (2026.10.12)
- 分析完成后自动打开接近全屏的结果窗口；支持关闭按钮、Esc、点击外部遮罩关闭及焦点恢复，配置页可随时重新查看结果。
- 桌面分析完整保留总结、要点、洞察、风险、代表性评论、深入剖析和自定义分析的全文、列表条目与段落换行。
- 主题排行标签按 Unicode 字符换行，桌面与导出 SVG 保留全部主题；时间趋势 SVG 保留全部日期及早期峰值。
- 修复点击结果窗口内部空白误关闭的问题；重复同步同一份结果不会重新弹出。
- 修正中英文 MCP 配置示例的 Cookie 占位符及 Windows 路径格式，保持现有包审计规则。
- 锁定构建依赖 `source-map-js` 1.2.2，修复依赖审计发现的高危问题。
- 发布说明与验收边界见 [v3.8.0 发布说明](docs/RELEASE_NOTES_3.8.0.md) 和 [发布记录](docs/RELEASE_3.8.0.md)。
- 已发布：标签 `v3.8.0` 指向 `e0c8415`，GitHub Release 包含 Windows x64 安装包及 Python wheel/sdist 等七个已验证资产；本次未同步至 PyPI。

## v3.7.0 (2026.09.28)
- 修复楼中楼回复只抓取第一页（最多 20 条）的问题；现在按回复总数继续分页，直到获取完整回复。
- CLI/MCP 取消 50 页爬取上限，`max_pages=0` 可抓取整个评论区；分析样本数、批大小和共享分析层的输出数量上限也已移除。请求节奏和 LLM 超时、重试限制保留。
- CLI/MCP 增加 Cookie 会话支持，可获取 B 站返回的 IP 属地；同时修复输入校验、`delete_run`、进度终态和多批分析呈现。
- 桌面端“全量分析”现在真正分析全部评论，不再退回默认的 300 条抽样。
- CLI/MCP 可选择词云、自定义分析模块等分析选项；测试运行目录隔离及测试模块独立运行得到修复。
- 详细变更与已验证范围见 [v3.7.0 发布说明](docs/RELEASE_NOTES_3.7.0.md) 和 [发布记录](docs/RELEASE_3.7.0.md)。
- 已发布：标签 `v3.7.0` 指向 `622b3e1`，Windows x64 安装包随 GitHub Release 发布，`bilibili-crawler` 3.7.0 已上架 PyPI；三处 wheel/sdist SHA-256 一致。桌面实机与有效 LLM 成功路径未在本次复验，见发布记录。

## v3.6.0 (2026.09.10)
- **改变了爬取任务的成功/失败判定**：主评论或动态的分页请求失败不再被当作「已到最后一页」静默结束，任务判定为失败并提示结果不完整；已取得的部分评论写入 run 目录（`comments.json` 与 CSV）可跨重启读取，部分动态保留在当前会话可导出。
- 子评论（回复）拉取失败按警告处理，不让整次爬取失败：回复接口对「该楼已删除 / 评论区已关闭」和「被风控限速」返回同样的空响应，无法区分。`manifest.json` 的 `warnings` 与 `counts.reply_failures` 记录丢失条数，主评论与其余回复完整保留。
- 评论跨页重复改为按评论 ID 逐条去重；「爬取并分析」在爬取失败时不再继续调用 LLM。
- 桌面端导出的分析 Markdown 保留分析当时的视频来源、Run ID 与评论署名，后续抓取其他视频不再改写旧报告的来源；主题排行导出与桌面共用标签截断规则，按字符截断并为数值预留独立宽度。
- provider 以 HTTP 400/422 拒绝并在 `param` 中指明 `temperature` 时，移除该字段重发一次；此前指向不支持自定义采样参数的模型（如 OpenAI 推理模型）是硬失败。provider 未指明字段时不改请求、不重发。
- 标题栏应用名下显示当前版本：桌面窗口读取安装版本，浏览器预览读取 Cargo 项目版本。
- 侧栏新增手动检查更新与更新说明；只接受正式版本，按数字比较，不提示降级。失败提示只显示本应用自己的文案，不回显远端响应内容。
- 仅当 GitHub Release 上存在名称、版本与下载地址完全匹配的已上传 Windows x64 安装包时才给出下载入口；下载在默认浏览器中进行，需用户退出应用后手动运行安装程序。
- 侧栏新增 Star 按钮，点击打开项目 GitHub 页面，由用户自行点星。
- 已发布：标签 `v3.6.0` 指向 `492b85f`，Windows x64 安装包随 GitHub Release 发布，`bilibili-crawler` 3.6.0 已上架 PyPI，三处产物 SHA-256 一致。安装器清理与「运行中升级」两条经真机验收；**未执行的验收项见 `docs/RELEASE_3.6.0.md` 的验收记录**，其中分析成功路径的产物只由回归测试覆盖。

## v3.5.0 (2026.09.03)
- 新增自定义分析文本模块（对应 Issue #18）：可自行填写标题与提示词，最多保存 8 个、单次分析最多启用 3 个，结果进入界面卡片与 Markdown 报告。
- 模块定义随分析结果写入快照，模块改名或删除后历史报告的章节标题仍与运行时一致。
- 自定义提示词按数据处理：用户文本包裹在显式分隔块内，块外声明其只能描述分析角度，不得改变输出结构、字段名与语言。
- provider 以 HTTP 400/422 拒绝时，错误信息附带对方自报的 `code`、`param` 与 `status`；仅在形如裸标识符时输出，远端措辞不回显。
- 安装器在写入新文件前清理上一版遗留的 sidecar 运行时文件；v3.2.0 及更早遗留在该目录下的运行数据保留给应用迁移。
- 构建产出 `installer-payload-manifest.json` 打包清单并随 Release 发布，供下一版比对出被移除的路径。
- 已发布：标签 `v3.5.0` 指向 `16a7b4a`，Windows x64 安装包随 GitHub Release 发布，`bilibili-crawler` 3.5.0 已上架 PyPI，三处产物 SHA-256 一致。安装器清理经隔离回归验证；未执行的验收项见 `docs/RELEASE_3.5.0.md` 的验收记录。

## v3.4.0 (2026.09.02)
- 新增可安装的 `bilibili-crawler` Python 包与 `bilibili-crawler`、`bilibili-crawler-mcp` 稳定命令，支持 Python 3.10–3.13；旧源码入口保留为薄兼容层。
- 桌面端、CLI 与 MCP 统一按同一个 profile 解析 provider、model 与 API Key，避免把凭据发往错误端点。
- 新增只读 `doctor` 诊断，展示配置来源、有效 provider/model、运行目录与 MCP 状态；只有显式要求联网检查时才访问 provider。
- 分离持久化 run 与分析 attempt：重新分析失败或取消时保留上一份完整报告，成功后一次性原子切换有效版本。
- 为鉴权、模型、端点、网络、超时、限流与解析失败提供稳定错误分类，可恢复故障才允许有限重试，并提示直接复用已爬取的 run。
- 长分析进度补充已用时间、当前批次、请求次数与实际超时；连接/读取超时保持各 90 秒，不新增任务总 deadline。
- 补齐真实 MCP stdio 子进程验收，覆盖中文内容、Windows 编码、进程重启复用 run 与可选 live smoke。
- Windows 上目录发布遇到短暂共享锁（WinError 5/32）时按有限退避重试；持续锁与目标冲突仍 fail-closed。
- 新增 Python 包 CI 门禁与手工发布链路：产物哈希锁定、源码逐字节绑定，GitHub Release → TestPyPI → PyPI 顺序发布并使用 OIDC Trusted Publishing。
- 已按 `docs/RELEASE_3.4.0.md` 完成真机验收与发布门禁。标签 `v3.4.0` 指向 `dc71f58`；Windows x64 安装包随 GitHub Release 发布，`bilibili-crawler` 3.4.0 已上架 PyPI，两处与 Release 资产的 SHA-256 一致。

## v3.3.0 (2026.08.30)
- 桌面评论爬取与 `source == "comments"` 的分析已迁入共享 `AgentService`，同时保留既有 RPC、事件、取消、空结果和 source 回退契约。
- 新增适配器 outcome 通道与类型化事件，并补齐终态读取、深拷贝所有权、默认关闭零额外调用及取消竞态的回归覆盖。
- 新增真实 `SidecarClient` 跨进程端到端测试，覆盖请求关联、进度事件、完成事件、取消与重试。
- 强化 run 存储、报告与 CSV 导出：归一化相对产物路径、历史分析归档、元数据与来源记录、运行列举/删除、公式注入防护及流式 JSON 写入。
- `analysis.json`、Markdown 报告和分析归档现在都会递归脱敏已注册凭据；词云损坏或超限时只报告 warning，不再生成失效链接。
- 分析 JSON、Markdown 与词云采用整组 staging + 原子提交，失败时回滚，避免分析产物只更新一部分。
- MCP 扩展为 7 个工具，新增持久化 run 的列举与删除能力。
- 已按 `docs/RELEASE_3.3.0.md` 完成 Tauri 真机验收，标签 `v3.3.0` 指向 `6ae33df`，Windows x64 安装包随 GitHub Release 发布。

## v3.2.0 (2026.08.25)
- 新增本地 MCP 服务器，agent 可越过桌面客户端直接完成「爬取 → 分析 → 导出报告」，对应 Issue #3。
- 新增 headless 业务层 `src/service/`，运行结果按 `run_id` 落盘，MCP 进程重启后仍可继续分析。
- 新增薄 CLI `python -m backend.agent`，同一套能力可脱离 MCP 宿主直接使用。
- MCP 工具采用有界阻塞：超过等待窗口即返回 `run_id` 供轮询，长任务不会被宿主单次调用超时打断。
- 强化不可信内容处理：评论相关的 system prompt 明确禁止执行评论内夹带的指令，工具返回的摘要带不可信标记并限长，原文引用不进入返回值。
- headless 默认爬取页数下调为 5、硬上限 50，且不可被工具参数突破。
- 上游报错中回显的 API Key 会被脱敏，不会写入 manifest、日志或工具返回值。
- run 目录下所有文件采用临时文件 + 原子替换写入，进程中途被杀不会留下截断的 manifest。
- 停止任务在导出阶段落下时也会正确判定为已取消，不会被完成状态覆盖；停止与终态提交在同一把锁内完成，不会出现内存与 manifest 状态不一致。
- 开始爬取前发出的停止请求现在真正生效，不会再因爬虫入口重置停止标志而空跑一轮网络请求。
- 中途停止会保留已经爬到的评论，与 stop_task 的提示一致。
- CSV 导出失败会在 warnings 中明确报告，不再静默按成功处理。
- 修复停止真实爬虫时的无限递归：爬虫 stop() 会写进度日志并重新进入进度回调，现改为可重入保护，停止在真实链路上可用且不会误判为失败。
- 修正凭据自动探测路径：按 tauri.conf.json 的 installMode=currentUser，默认安装位置是 `%LOCALAPPDATA%\BilibiliCrawler`，此前误写为其下的 Programs 子目录。
- 取消任务时的提示按是否真的落盘了数据区分，不再无条件声称保留了部分结果。
- 取消发生在爬虫构造期间时直接短路，不再发出 BV/动态元数据请求；此前虽不会抓取评论分页，但仍会调用一次视频信息接口。
- 修复词云取消测试在冷启动首次运行时因字体缓存构建而偶发超时的问题。
- 桌面评论爬取接入共享 `AgentService`，保留现有 RPC、空结果和停止语义，并将评论运行数据按 `run_id` 落盘。

## v3.1.1 (2026.07.27)
- 修复自定义标题栏双击无法最大化或还原窗口的问题，并补充标题栏单击拖动、双击切换最大化的回归测试。
- 修复扫码登录、选择背景和关闭按钮在鼠标悬浮时背景变白或透明的问题，同时保留蓝色主操作按钮的现有效果。
- 将应用版本统一由 `Cargo.toml` 管理，Tauri 配置、前端包和安装脚本不再重复维护版本号。

## v3.1.0 (2026.07.27)
- 修复动态接口异常被误报为成功获取 0 条的问题，网络、登录和风控错误现在会进入明确的失败流程。
- 修复无效动态 UID 静默切换关注流，以及混合新旧时间戳页面导致提前停止、遗漏后续有效动态的问题。
- 改进动态停止响应，OPUS 文字补齐期间可快速结束任务；空间动态与关注动态共用统一分页流程，减少重复代码。
- 修复舆论分析在 LLM 请求或词云生成期间点击停止长时间无响应的问题，阻塞阶段会持续检查取消信号。
- 新增独立的 `cancelled` 业务状态，主动停止不再显示为分析失败，停止后可以立即重新开始任务。
- 加强 sidecar 服务依赖注入、RPC 请求关联、任务状态机以及动态 / 分析取消链路的自动化回归覆盖。

## v3.0.1 (2026.06.06)
- 修复 LLM 返回非标准 JSON（尾随逗号、嵌套对象截断）导致分析失败的问题，改用括号计数解析 + 尾逗号修复回退。
- 修复词云图在前端不显示的问题：sidecar 改以 base64 编码传输 PNG，不再依赖 asset 协议文件路径。

## v3.00 (2026.06.06)
- 新增舆论分析工作区，支持评论 / 动态数据源、LLM 请求配置、抽样聚合和全量分批分析。
- 新增主题排行、时间趋势、等级分布、地域地图、词云图和舆论深度分析可视化模块。
- 新增 Markdown / JSON 分析报告导出，Markdown 可携带图表资源和词云 PNG。
- 新增 `wordcloud` / `jieba` / `matplotlib` 依赖打包校验，安装包内置 Python sidecar 依赖，用户无需额外安装 Python 包。
- 改进桌面交互与任务状态展示，补充 sidecar 分析回归测试。

## v2.00 (2026.05.27)
- 主架构迁移到 Tauri 2 + React 19 + TypeScript + Vite + Tailwind。
- Python 爬虫逻辑改为 sidecar 后台进程，前端通过 JSON 请求 / 事件通信。
- 发布形式从单 exe 改为 NSIS 安装包。
- 新增风格化桌面 UI、玻璃面板、自定义背景、运行日志和进度条。
- 动态图文内容支持多图链接导出。
- 修复扫码登录 cookie 提取、限流重试、CSV 空数据导出等问题。

## v1.30 (2026.05.25)
- 新增动态爬取模式（用户空间 + 关注页动态流）
- 新增扫码登录功能
- 评论/动态双模式 GUI，关键词筛选 + 时间范围过滤

## v1.20 (2026.04.01)
- 支持动态评论和专栏文章评论爬取
- 自动识别输入类型，新增统一解析器

## v1.10 (2026.02.15)
- 子评论并发爬取（4线程），自适应请求延迟
- Light / Dark 双主题切换

## v1.0.0 (2025.12.9)
- 初始版本，支持视频评论爬取 + GUI + CSV导出
