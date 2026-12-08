//! Thin CLI over `AgentService` matching `bilibili_crawler/agent.py`.
//!
//! Zero external arg-parser dependencies to keep the native release binary tiny
//! and offline-friendly while preserving 100% flag, output, and exit-code parity.

use std::io::Write;
use std::time::Duration;

use bilibili_crawler_analysis::CustomAnalysisModule;
use bilibili_crawler_core::credentials::{register_cookie_secrets, scrub, scrub_json_value};
use bilibili_crawler_core::models::{
    mark_untrusted, ErrorCode, RunStatus, ServiceError, TaskSnapshot, MAX_PAGES_DEFAULT,
    SAMPLE_SIZE_DEFAULT,
};
use bilibili_crawler_service::{
    AgentService, AnalyzeRequest, CrawlAndAnalyzeRequest, CrawlRequest,
};
use serde_json::{json, Map, Value};

use crate::doctor::{run_doctor, to_pretty_json_ascii_safe};
use crate::mcp;
use crate::recovery::analysis_recovery_hint;
use crate::{build_default_service, PROGRAM_NAME, VERSION};

const DEFAULT_LIST_RUNS_LIMIT: usize = 20;

/// Crawl flags shared by `crawl-comments` and `crawl-and-analyze`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrawlFlags {
    pub url: String,
    pub max_pages: i64,
    pub no_replies: bool,
    pub sort_mode: i64,
    pub cookie: String,
}

impl Default for CrawlFlags {
    fn default() -> Self {
        Self {
            url: String::new(),
            max_pages: MAX_PAGES_DEFAULT,
            no_replies: false,
            sort_mode: 3,
            cookie: String::new(),
        }
    }
}

/// Analysis flags shared by `crawl-and-analyze` and `analyze-run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisFlags {
    pub sample_size: i64,
    pub strategy: String,
    pub batch_size: Option<i64>,
    pub charts: String,
    pub custom_modules: Vec<String>,
}

impl Default for AnalysisFlags {
    fn default() -> Self {
        Self {
            sample_size: SAMPLE_SIZE_DEFAULT as i64,
            strategy: "sample".to_string(),
            batch_size: None,
            charts: String::new(),
            custom_modules: Vec::new(),
        }
    }
}

/// Parsed flags for `doctor`.
#[derive(Debug, Clone, PartialEq)]
pub struct DoctorFlags {
    pub check_provider: bool,
    pub timeout: f64,
}

impl Default for DoctorFlags {
    fn default() -> Self {
        Self {
            check_provider: false,
            timeout: 10.0,
        }
    }
}

/// Parsed flags for `status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusFlags {
    pub task_id: String,
    pub run_id: String,
}

/// Supported CLI subcommands.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Mcp,
    ListRuns,
    Doctor(DoctorFlags),
    Status(StatusFlags),
    CrawlComments(CrawlFlags),
    CrawlAndAnalyze {
        crawl: CrawlFlags,
        analysis: AnalysisFlags,
    },
    AnalyzeRun {
        run_id: String,
        analysis: AnalysisFlags,
    },
}

/// Top-level parsed CLI outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum CliAction {
    Version,
    Help(String),
    Run(Command),
}

/// Usage/argument parsing error (exits with status code 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliParseError {
    pub message: String,
}

impl CliParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Parsed and validated analysis kwargs matching `agent._analysis_kwargs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAnalysisOptions {
    pub sample_size: Option<usize>,
    pub strategy: String,
    pub batch_size: Option<usize>,
    pub chart_keys: Option<Vec<String>>,
    pub custom_modules: Option<Vec<CustomAnalysisModule>>,
}

/// Parse analysis flags into service parameters, validating `--custom-module 标题=提示`.
pub fn parse_analysis_options(flags: &AnalysisFlags) -> Result<ParsedAnalysisOptions, ServiceError> {
    let charts: Vec<String> = flags
        .charts
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();

    let mut modules = Vec::new();
    for raw in &flags.custom_modules {
        let Some((title, prompt)) = raw.split_once('=') else {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("--custom-module 需要写成 标题=提示：{raw:?}"),
            ));
        };
        let title_trimmed = title.trim();
        let prompt_trimmed = prompt.trim();
        if title_trimmed.is_empty() || prompt_trimmed.is_empty() {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("--custom-module 需要写成 标题=提示：{raw:?}"),
            ));
        }
        modules.push(CustomAnalysisModule {
            id: String::new(),
            title: title_trimmed.to_string(),
            prompt: prompt_trimmed.to_string(),
        });
    }

    let sample_size = if flags.sample_size > 0 {
        Some(flags.sample_size as usize)
    } else {
        None
    };
    let batch_size = flags
        .batch_size
        .map(|n| if n > 0 { n as usize } else { 0 });

    Ok(ParsedAnalysisOptions {
        sample_size,
        strategy: flags.strategy.clone(),
        batch_size,
        chart_keys: if charts.is_empty() {
            None
        } else {
            Some(charts)
        },
        custom_modules: if modules.is_empty() {
            None
        } else {
            Some(modules)
        },
    })
}

/// Render top-level CLI help text.
pub fn top_level_help() -> String {
    format!(
        "\
用法: {PROGRAM_NAME} [--version] [-h | --help] <子命令> [参数...]

B 站评论爬取与 LLM 舆情分析原生 CLI / MCP 工具（v{VERSION}）。
stdout 仅输出纯 JSON（或 MCP JSON-RPC），进度与日志统一输出到 stderr。

子命令:
  crawl-and-analyze <url>   爬取评论并执行 LLM 舆情分析
  crawl-comments <url>      只爬取评论并落盘为 JSON 和 CSV
  analyze-run <run_id>      对已有 run 重新执行 LLM 分析
  status                    查询任务状态与产物路径
  list-runs                 列出本机已有的 run_id
  doctor                    只读检查 LLM 配置、运行目录与 Cookie（不显示 Key）
  mcp                       以 stdio 方式启动原生 MCP JSON-RPC 2.0 服务器

全局选项:
  --version                 输出版本号并退出
  -h, --help                显示帮助信息并退出

使用 `{PROGRAM_NAME} <子命令> --help` 查看各子命令详细参数。"
    )
}

/// Render subcommand-specific CLI help text.
pub fn subcommand_help(subcommand: &str) -> String {
    match subcommand {
        "mcp" => format!(
            "\
用法: {PROGRAM_NAME} mcp [-h | --help]

以 stdio 方式启动原生 MCP JSON-RPC 2.0 服务器。
所有 JSON-RPC 帧经由 stdin/stdout 传输，日志写入 stderr。"
        ),
        "list-runs" => format!(
            "\
用法: {PROGRAM_NAME} list-runs [-h | --help]

列出本机已有的 run_id 及运行目录根路径，输出 JSON: {{\"runs\": [...], \"root\": \"...\"}}。"
        ),
        "doctor" => format!(
            "\
用法: {PROGRAM_NAME} doctor [--check-provider] [--timeout SEC] [-h | --help]

只读检查 LLM 配置、运行目录权限估计与 Cookie 状态；绝不创建目录、不试写文件、不显示 Key。

选项:
  --check-provider          显式请求 GET /models 连通性检查，不发送分析内容
  --timeout SEC             连通性检查连接/读取超时，0–60 秒（默认 10）
  -h, --help                显示帮助信息"
        ),
        "status" => format!(
            "\
用法: {PROGRAM_NAME} status [--task-id ID] [--run-id ID] [-h | --help]

查询任务状态、进度、计数与产物路径。

选项:
  --task-id ID              本进程内的任务标识
  --run-id ID               持久化运行标识
  -h, --help                显示帮助信息"
        ),
        "crawl-comments" => format!(
            "\
用法: {PROGRAM_NAME} crawl-comments <url> [选项]

只爬取评论并落盘为 JSON 和 CSV，不做 LLM 分析。

参数:
  <url>                     视频链接 / BV 号 / AV 号 / 动态链接 / 专栏链接

选项:
  --max-pages N             主评论页数，每页 30 条（默认 {MAX_PAGES_DEFAULT}）；0 表示爬完整个评论区。楼中楼回复全部爬取、不计页数
  --no-replies              不爬取楼中楼回复
  --sort-mode 2|3           3=按时间（默认），2=按热度
  --cookie STR              B 站 Cookie（形如 'SESSDATA=...; bili_jct=...'）；不传则读环境变量 BILIBILI_COOKIE
  -h, --help                显示帮助信息"
        ),
        "crawl-and-analyze" => format!(
            "\
用法: {PROGRAM_NAME} crawl-and-analyze <url> [爬取选项] [分析选项]

爬取评论并执行 LLM 舆情分析。

参数:
  <url>                     视频链接 / BV 号 / AV 号 / 动态链接 / 专栏链接

爬取选项:
  --max-pages N             主评论页数，每页 30 条（默认 {MAX_PAGES_DEFAULT}）；0 表示爬完整个评论区
  --no-replies              不爬取楼中楼回复
  --sort-mode 2|3           3=按时间（默认），2=按热度
  --cookie STR              B 站 Cookie；不传则读环境变量 BILIBILI_COOKIE

分析选项:
  --sample-size N           抽样分析的评论条数（默认 {SAMPLE_SIZE_DEFAULT}），不设上限；超过 2000 会提醒耗时和费用
  --strategy MODE           sample=抽样（默认），all/full=全量（忽略 --sample-size）
  --batch-size N            每次 LLM 请求的评论条数（默认 80）
  --charts CSV              逗号分隔的分析模块；不传则用默认 6 个。可选：sentiment_distribution, topic_ranking, time_trend, level_distribution, region_map, word_cloud, deep_analysis
  --custom-module 标题=提示  自定义分析视角，可重复，例如 --custom-module \"传播路径=分析争议如何扩散\"
  -h, --help                显示帮助信息"
        ),
        "analyze-run" => format!(
            "\
用法: {PROGRAM_NAME} analyze-run <run_id> [分析选项]

对已有 run 重新执行 LLM 分析。

参数:
  <run_id>                  持久化运行标识（形如 20260825-203015-1a2b3c4d）

分析选项:
  --sample-size N           抽样分析的评论条数（默认 {SAMPLE_SIZE_DEFAULT}），不设上限
  --strategy MODE           sample=抽样（默认），all/full=全量（忽略 --sample-size）
  --batch-size N            每次 LLM 请求的评论条数（默认 80）
  --charts CSV              逗号分隔的分析模块；不传则用默认 6 个
  --custom-module 标题=提示  自定义分析视角，可重复
  -h, --help                显示帮助信息"
        ),
        _ => top_level_help(),
    }
}

/// Split `--flag=value` into `("--flag", Some("value"))`.
fn split_long_flag(token: &str) -> (&str, Option<&str>) {
    if token.starts_with("--") {
        if let Some((name, val)) = token.split_once('=') {
            return (name, Some(val));
        }
    }
    (token, None)
}

fn next_flag_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    rest: &'a [String],
    idx: &mut usize,
) -> Result<&'a str, CliParseError> {
    if let Some(val) = inline {
        return Ok(val);
    }
    if *idx < rest.len() {
        let val = rest[*idx].as_str();
        *idx += 1;
        return Ok(val);
    }
    Err(CliParseError::new(format!("选项 {flag} 需要一个参数值。")))
}

fn parse_i64_value(flag: &str, raw: &str) -> Result<i64, CliParseError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| CliParseError::new(format!("选项 {flag} 需要整数值，收到: {raw:?}")))
}

fn parse_f64_value(flag: &str, raw: &str) -> Result<f64, CliParseError> {
    raw.trim()
        .parse::<f64>()
        .map_err(|_| CliParseError::new(format!("选项 {flag} 需要数值，收到: {raw:?}")))
}

/// Parse command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, CliParseError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let items: Vec<String> = args.into_iter().map(Into::into).collect();
    if items.is_empty() {
        return Err(CliParseError::new(format!(
            "缺少子命令。使用 `{PROGRAM_NAME} --help` 查看帮助。"
        )));
    }

    match items[0].as_str() {
        "--version" => return Ok(CliAction::Version),
        "-h" | "--help" => return Ok(CliAction::Help(top_level_help())),
        _ => {}
    }

    let sub = items[0].as_str();
    let rest = &items[1..];

    match sub {
        "mcp" => {
            if rest.iter().any(|t| matches!(t.as_str(), "-h" | "--help")) {
                return Ok(CliAction::Help(subcommand_help("mcp")));
            }
            if let Some(other) = rest.first() {
                return Err(CliParseError::new(format!(
                    "子命令 `mcp` 不接受未知参数: {other}"
                )));
            }
            Ok(CliAction::Run(Command::Mcp))
        }
        "list-runs" => {
            if rest.iter().any(|t| matches!(t.as_str(), "-h" | "--help")) {
                return Ok(CliAction::Help(subcommand_help("list-runs")));
            }
            if let Some(other) = rest.first() {
                return Err(CliParseError::new(format!(
                    "子命令 `list-runs` 不接受未知参数: {other}"
                )));
            }
            Ok(CliAction::Run(Command::ListRuns))
        }
        "doctor" => parse_doctor(rest),
        "status" => parse_status(rest),
        "crawl-comments" => parse_crawl_comments(rest),
        "crawl-and-analyze" => parse_crawl_and_analyze(rest),
        "analyze-run" => parse_analyze_run(rest),
        other => Err(CliParseError::new(format!(
            "未知子命令: {other:?}。可用子命令: crawl-and-analyze, crawl-comments, analyze-run, status, list-runs, doctor, mcp"
        ))),
    }
}

fn parse_doctor(rest: &[String]) -> Result<CliAction, CliParseError> {
    let mut flags = DoctorFlags::default();
    let mut idx = 0;
    while idx < rest.len() {
        let token = &rest[idx];
        idx += 1;
        let (name, inline) = split_long_flag(token);
        match name {
            "-h" | "--help" if inline.is_none() => {
                return Ok(CliAction::Help(subcommand_help("doctor")));
            }
            "--check-provider" if inline.is_none() => {
                flags.check_provider = true;
            }
            "--timeout" => {
                let raw = next_flag_value("--timeout", inline, rest, &mut idx)?;
                flags.timeout = parse_f64_value("--timeout", raw)?;
            }
            _ => {
                return Err(CliParseError::new(format!(
                    "子命令 `doctor` 不接受未知参数: {token}"
                )));
            }
        }
    }
    Ok(CliAction::Run(Command::Doctor(flags)))
}

fn parse_status(rest: &[String]) -> Result<CliAction, CliParseError> {
    let mut flags = StatusFlags::default();
    let mut idx = 0;
    while idx < rest.len() {
        let token = &rest[idx];
        idx += 1;
        let (name, inline) = split_long_flag(token);
        match name {
            "-h" | "--help" if inline.is_none() => {
                return Ok(CliAction::Help(subcommand_help("status")));
            }
            "--task-id" => {
                flags.task_id = next_flag_value("--task-id", inline, rest, &mut idx)?.to_string();
            }
            "--run-id" => {
                flags.run_id = next_flag_value("--run-id", inline, rest, &mut idx)?.to_string();
            }
            _ => {
                return Err(CliParseError::new(format!(
                    "子命令 `status` 不接受未知参数: {token}"
                )));
            }
        }
    }
    Ok(CliAction::Run(Command::Status(flags)))
}

fn try_parse_crawl_flag(
    name: &str,
    inline: Option<&str>,
    rest: &[String],
    idx: &mut usize,
    crawl: &mut CrawlFlags,
) -> Result<bool, CliParseError> {
    match name {
        "--max-pages" => {
            let raw = next_flag_value("--max-pages", inline, rest, idx)?;
            crawl.max_pages = parse_i64_value("--max-pages", raw)?;
            Ok(true)
        }
        "--no-replies" if inline.is_none() => {
            crawl.no_replies = true;
            Ok(true)
        }
        "--sort-mode" => {
            let raw = next_flag_value("--sort-mode", inline, rest, idx)?;
            crawl.sort_mode = parse_i64_value("--sort-mode", raw)?;
            Ok(true)
        }
        "--cookie" => {
            crawl.cookie = next_flag_value("--cookie", inline, rest, idx)?.to_string();
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn try_parse_analysis_flag(
    name: &str,
    inline: Option<&str>,
    rest: &[String],
    idx: &mut usize,
    analysis: &mut AnalysisFlags,
) -> Result<bool, CliParseError> {
    match name {
        "--sample-size" => {
            let raw = next_flag_value("--sample-size", inline, rest, idx)?;
            analysis.sample_size = parse_i64_value("--sample-size", raw)?;
            Ok(true)
        }
        "--strategy" => {
            let raw = next_flag_value("--strategy", inline, rest, idx)?;
            match raw {
                "sample" | "all" | "full" => analysis.strategy = raw.to_string(),
                other => {
                    return Err(CliParseError::new(format!(
                        "--strategy 仅支持 sample、all 或 full，收到: {other:?}"
                    )));
                }
            }
            Ok(true)
        }
        "--batch-size" => {
            let raw = next_flag_value("--batch-size", inline, rest, idx)?;
            analysis.batch_size = Some(parse_i64_value("--batch-size", raw)?);
            Ok(true)
        }
        "--charts" => {
            analysis.charts = next_flag_value("--charts", inline, rest, idx)?.to_string();
            Ok(true)
        }
        "--custom-module" => {
            let raw = next_flag_value("--custom-module", inline, rest, idx)?;
            analysis.custom_modules.push(raw.to_string());
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn parse_crawl_comments(rest: &[String]) -> Result<CliAction, CliParseError> {
    let mut crawl = CrawlFlags::default();
    let mut positional: Option<String> = None;
    let mut after_double_dash = false;
    let mut idx = 0;

    while idx < rest.len() {
        let token = &rest[idx];
        idx += 1;
        if !after_double_dash {
            if token == "--" {
                after_double_dash = true;
                continue;
            }
            let (name, inline) = split_long_flag(token);
            if matches!(name, "-h" | "--help") && inline.is_none() {
                return Ok(CliAction::Help(subcommand_help("crawl-comments")));
            }
            if try_parse_crawl_flag(name, inline, rest, &mut idx, &mut crawl)? {
                continue;
            }
            if token.starts_with('-') {
                return Err(CliParseError::new(format!(
                    "子命令 `crawl-comments` 不接受未知参数: {token}"
                )));
            }
        }
        if positional.is_none() {
            positional = Some(token.clone());
        } else {
            return Err(CliParseError::new(format!(
                "子命令 `crawl-comments` 多余的位置参数: {token}"
            )));
        }
    }

    let Some(url) = positional else {
        return Err(CliParseError::new(
            "子命令 `crawl-comments` 缺少必填参数 <url>。",
        ));
    };
    crawl.url = url;
    Ok(CliAction::Run(Command::CrawlComments(crawl)))
}

fn parse_crawl_and_analyze(rest: &[String]) -> Result<CliAction, CliParseError> {
    let mut crawl = CrawlFlags::default();
    let mut analysis = AnalysisFlags::default();
    let mut positional: Option<String> = None;
    let mut after_double_dash = false;
    let mut idx = 0;

    while idx < rest.len() {
        let token = &rest[idx];
        idx += 1;
        if !after_double_dash {
            if token == "--" {
                after_double_dash = true;
                continue;
            }
            let (name, inline) = split_long_flag(token);
            if matches!(name, "-h" | "--help") && inline.is_none() {
                return Ok(CliAction::Help(subcommand_help("crawl-and-analyze")));
            }
            if try_parse_crawl_flag(name, inline, rest, &mut idx, &mut crawl)? {
                continue;
            }
            if try_parse_analysis_flag(name, inline, rest, &mut idx, &mut analysis)? {
                continue;
            }
            if token.starts_with('-') {
                return Err(CliParseError::new(format!(
                    "子命令 `crawl-and-analyze` 不接受未知参数: {token}"
                )));
            }
        }
        if positional.is_none() {
            positional = Some(token.clone());
        } else {
            return Err(CliParseError::new(format!(
                "子命令 `crawl-and-analyze` 多余的位置参数: {token}"
            )));
        }
    }

    let Some(url) = positional else {
        return Err(CliParseError::new(
            "子命令 `crawl-and-analyze` 缺少必填参数 <url>。",
        ));
    };
    crawl.url = url;
    Ok(CliAction::Run(Command::CrawlAndAnalyze { crawl, analysis }))
}

fn parse_analyze_run(rest: &[String]) -> Result<CliAction, CliParseError> {
    let mut analysis = AnalysisFlags::default();
    let mut positional: Option<String> = None;
    let mut after_double_dash = false;
    let mut idx = 0;

    while idx < rest.len() {
        let token = &rest[idx];
        idx += 1;
        if !after_double_dash {
            if token == "--" {
                after_double_dash = true;
                continue;
            }
            let (name, inline) = split_long_flag(token);
            if matches!(name, "-h" | "--help") && inline.is_none() {
                return Ok(CliAction::Help(subcommand_help("analyze-run")));
            }
            if try_parse_analysis_flag(name, inline, rest, &mut idx, &mut analysis)? {
                continue;
            }
            if token.starts_with('-') {
                return Err(CliParseError::new(format!(
                    "子命令 `analyze-run` 不接受未知参数: {token}"
                )));
            }
        }
        if positional.is_none() {
            positional = Some(token.clone());
        } else {
            return Err(CliParseError::new(format!(
                "子命令 `analyze-run` 多余的位置参数: {token}"
            )));
        }
    }

    let Some(run_id) = positional else {
        return Err(CliParseError::new(
            "子命令 `analyze-run` 缺少必填参数 <run_id>。",
        ));
    };
    Ok(CliAction::Run(Command::AnalyzeRun { run_id, analysis }))
}

/// Render a `TaskSnapshot` for CLI stdout with `<untrusted-data>` summary wrapping and recovery hint.
pub fn snapshot_payload(snapshot: &TaskSnapshot) -> Value {
    let mut val = snapshot.to_value();
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "summary".to_string(),
            Value::String(mark_untrusted(&snapshot.summary, None)),
        );
        let recovery = analysis_recovery_hint(snapshot, true);
        if !recovery.is_empty() {
            obj.insert("next_step".to_string(), Value::String(recovery));
        }
    }
    val
}

/// Render a `ServiceError` as CLI JSON payload (`{ok: false, error_code, error, ...context}`).
pub fn service_error_payload(exc: &ServiceError) -> Value {
    let mut map = Map::new();
    map.insert("ok".to_string(), Value::Bool(false));
    map.insert(
        "error_code".to_string(),
        Value::String(exc.code.as_str().to_string()),
    );
    map.insert("error".to_string(), Value::String(scrub(&exc.message)));
    for (k, v) in &exc.context {
        if !matches!(k.as_str(), "ok" | "error_code" | "error") {
            map.insert(k.clone(), scrub_json_value(v));
        }
    }
    Value::Object(map)
}

fn write_json(stdout: &mut impl Write, payload: &Value, ascii_safe: bool) {
    let text = if ascii_safe {
        to_pretty_json_ascii_safe(payload)
    } else {
        serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_string())
    };
    let _ = writeln!(stdout, "{text}");
    let _ = stdout.flush();
}

async fn run_blocking_task(
    service: &AgentService,
    started: TaskSnapshot,
    stderr: &mut impl Write,
) -> Result<TaskSnapshot, ServiceError> {
    let task_id = started.task_id.clone();
    loop {
        for (percent, message) in service.drain_progress(&task_id) {
            let _ = writeln!(stderr, "[{percent:3}%] {}", scrub(&message));
            let _ = stderr.flush();
        }
        let current = service.wait(&task_id, Duration::from_millis(250)).await?;
        if current.done() {
            // Ensure background manifest persistence & slot release finish before returning.
            let _ = service
                .wait_until_finished(&task_id, Duration::from_secs(10))
                .await;
            for (percent, message) in service.drain_progress(&task_id) {
                let _ = writeln!(stderr, "[{percent:3}%] {}", scrub(&message));
                let _ = stderr.flush();
            }
            return service.get_status(Some(&task_id), None).or(Ok(current));
        }
    }
}

/// Execute parsed CLI arguments with injectable IO streams and optional pre-built `AgentService`.
pub async fn run_cli_with_io<I, S>(
    args: I,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    injected_service: Option<AgentService>,
) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let action = match parse_args(args) {
        Ok(act) => act,
        Err(err) => {
            let _ = writeln!(stderr, "{PROGRAM_NAME}: {}", err.message);
            let _ = stderr.flush();
            return 2;
        }
    };

    match action {
        CliAction::Version => {
            let _ = writeln!(stdout, "{PROGRAM_NAME} {VERSION}");
            let _ = stdout.flush();
            0
        }
        CliAction::Help(text) => {
            let _ = writeln!(stdout, "{text}");
            let _ = stdout.flush();
            0
        }
        CliAction::Run(cmd) => execute_command(cmd, stdout, stderr, injected_service).await,
    }
}

async fn execute_command(
    cmd: Command,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    injected_service: Option<AgentService>,
) -> i32 {
    match cmd {
        Command::Doctor(flags) => {
            // Strictly read-only: NEVER construct AgentService or RunStore!
            let payload = run_doctor(flags.check_provider, flags.timeout).await;
            write_json(stdout, &payload, true);
            return if payload.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            };
        }
        Command::Mcp => {
            return match mcp::run_stdio_server(injected_service).await {
                Ok(()) => 0,
                Err(err) => {
                    let _ = writeln!(stderr, "MCP 服务器运行出错: {}", scrub(&err.to_string()));
                    1
                }
            };
        }
        _ => {}
    }

    let cookie = match &cmd {
        Command::CrawlComments(c) => c.cookie.as_str(),
        Command::CrawlAndAnalyze { crawl, .. } => crawl.cookie.as_str(),
        _ => "",
    };
    if !cookie.is_empty() {
        register_cookie_secrets(cookie);
    }

    let service = match injected_service {
        Some(svc) => svc,
        None => match build_default_service(cookie) {
            Ok(svc) => svc,
            Err(exc) => {
                write_json(stdout, &service_error_payload(&exc), false);
                return 1;
            }
        },
    };

    let started = match cmd {
        Command::ListRuns => {
            let payload = json!({
                "runs": service.store().list_runs(DEFAULT_LIST_RUNS_LIMIT),
                "root": service.store().root().to_string_lossy(),
            });
            write_json(stdout, &payload, false);
            return 0;
        }
        Command::Status(flags) => {
            let task_id = (!flags.task_id.is_empty()).then_some(flags.task_id.as_str());
            let run_id = (!flags.run_id.is_empty()).then_some(flags.run_id.as_str());
            return match service.get_status(task_id, run_id) {
                Ok(snapshot) => {
                    write_json(stdout, &snapshot_payload(&snapshot), false);
                    0
                }
                Err(exc) => {
                    write_json(stdout, &service_error_payload(&exc), false);
                    1
                }
            };
        }
        Command::CrawlComments(crawl) => {
            let req = CrawlRequest::new(crawl.url)
                .with_max_pages(crawl.max_pages)
                .with_include_replies(!crawl.no_replies)
                .with_sort_mode(crawl.sort_mode);
            service.start_crawl(req)
        }
        Command::CrawlAndAnalyze { crawl, analysis } => {
            match parse_analysis_options(&analysis) {
                Ok(opts) => {
                    let mut req = CrawlAndAnalyzeRequest::new(crawl.url)
                        .with_max_pages(crawl.max_pages)
                        .with_include_replies(!crawl.no_replies)
                        .with_sort_mode(crawl.sort_mode)
                        .with_strategy(opts.strategy);
                    if let Some(n) = opts.sample_size {
                        req = req.with_sample_size(n);
                    }
                    if let Some(b) = opts.batch_size {
                        req = req.with_batch_size(b);
                    }
                    if let Some(keys) = opts.chart_keys {
                        req = req.with_chart_keys(keys);
                    }
                    if let Some(mods) = opts.custom_modules {
                        req = req.with_custom_modules(mods);
                    }
                    service.start_crawl_and_analyze(req)
                }
                Err(exc) => Err(exc),
            }
        }
        Command::AnalyzeRun { run_id, analysis } => match parse_analysis_options(&analysis) {
            Ok(opts) => {
                let mut req = AnalyzeRequest::new(run_id).with_strategy(opts.strategy);
                if let Some(n) = opts.sample_size {
                    req = req.with_sample_size(n);
                }
                if let Some(b) = opts.batch_size {
                    req = req.with_batch_size(b);
                }
                if let Some(keys) = opts.chart_keys {
                    req = req.with_chart_keys(keys);
                }
                if let Some(mods) = opts.custom_modules {
                    req = req.with_custom_modules(mods);
                }
                service.start_analyze(req)
            }
            Err(exc) => Err(exc),
        },
        Command::Doctor(_) | Command::Mcp => unreachable!(),
    };

    let started = match started {
        Ok(snap) => snap,
        Err(exc) => {
            write_json(stdout, &service_error_payload(&exc), false);
            return 1;
        }
    };

    match run_blocking_task(&service, started, stderr).await {
        Ok(final_snap) => {
            write_json(stdout, &snapshot_payload(&final_snap), false);
            if final_snap.status == RunStatus::Completed {
                0
            } else {
                1
            }
        }
        Err(exc) => {
            write_json(stdout, &service_error_payload(&exc), false);
            1
        }
    }
}

/// Production CLI entrypoint writing directly to process `stdout` and `stderr`.
pub async fn run_cli<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    run_cli_with_io(args, &mut stdout, &mut stderr, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_version_and_help() {
        assert_eq!(parse_args(["--version"]).unwrap(), CliAction::Version);
        assert!(matches!(parse_args(["--help"]).unwrap(), CliAction::Help(_)));
        assert!(matches!(parse_args(["-h"]).unwrap(), CliAction::Help(_)));
        assert!(matches!(
            parse_args(["doctor", "--help"]).unwrap(),
            CliAction::Help(_)
        ));
    }

    #[test]
    fn parse_negative_timeout_as_value_not_flag() {
        let act = parse_args(["doctor", "--check-provider", "--timeout", "-1"]).unwrap();
        assert_eq!(
            act,
            CliAction::Run(Command::Doctor(DoctorFlags {
                check_provider: true,
                timeout: -1.0,
            }))
        );
    }

    #[test]
    fn parse_crawl_and_analyze_flags_full_parity() {
        let act = parse_args([
            "crawl-and-analyze",
            "BV1xx411c7mD",
            "--max-pages",
            "0",
            "--no-replies",
            "--sort-mode=2",
            "--strategy",
            "full",
            "--sample-size",
            "5000",
            "--batch-size",
            "40",
            "--charts",
            "word_cloud, topic_ranking",
            "--custom-module",
            "传播路径=分析争议如何扩散",
            "--custom-module=价格敏感=关注定价反馈",
        ])
        .unwrap();

        match act {
            CliAction::Run(Command::CrawlAndAnalyze { crawl, analysis }) => {
                assert_eq!(crawl.url, "BV1xx411c7mD");
                assert_eq!(crawl.max_pages, 0);
                assert!(crawl.no_replies);
                assert_eq!(crawl.sort_mode, 2);
                let opts = parse_analysis_options(&analysis).unwrap();
                assert_eq!(opts.sample_size, Some(5000));
                assert_eq!(opts.strategy, "full");
                assert_eq!(opts.batch_size, Some(40));
                assert_eq!(
                    opts.chart_keys,
                    Some(vec!["word_cloud".to_string(), "topic_ranking".to_string()])
                );
                let mods = opts.custom_modules.unwrap();
                assert_eq!(mods.len(), 2);
                assert_eq!(mods[0].title, "传播路径");
                assert_eq!(mods[0].prompt, "分析争议如何扩散");
                assert_eq!(mods[1].title, "价格敏感");
                assert_eq!(mods[1].prompt, "关注定价反馈");
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn malformed_custom_module_returns_invalid_input() {
        let flags = AnalysisFlags {
            custom_modules: vec!["只有标题".to_string()],
            ..AnalysisFlags::default()
        };
        let err = parse_analysis_options(&flags).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
    }

    #[test]
    fn unknown_strategy_or_missing_url_is_parse_error() {
        assert!(parse_args(["analyze-run", "20260101-000000-abcdef01", "--strategy", "bad"]).is_err());
        assert!(parse_args(["crawl-comments"]).is_err());
        assert!(parse_args::<[&str; 0], &str>([]).is_err());
    }
}
