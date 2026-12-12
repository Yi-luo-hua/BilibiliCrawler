//! Shared domain types, service models, caller policies, and error types.

use crate::platform::Platform;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

// --- Crawl and analysis defaults ------------------------------------------

pub const MAX_PAGES_DEFAULT: i64 = 5;
pub const MAX_PAGES_UNLIMITED: i64 = 0;
pub const SAMPLE_SIZE_DEFAULT: usize = 300;
pub const SAMPLE_SIZE_WARN_THRESHOLD: usize = 2000;
pub const WAIT_SECONDS_DEFAULT: u64 = 90;
pub const WAIT_SECONDS_CEILING: u64 = 600;

// --- Analysis defaults ----------------------------------------------------

pub const DEFAULT_LLM_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_LLM_MODEL: &str = "gpt-4.1-mini";

pub const AGENT_CHART_KEYS: &[&str] = &[
    "sentiment_distribution",
    "topic_ranking",
    "time_trend",
    "level_distribution",
    "region_map",
    "deep_analysis",
];

// --- Untrusted-content handling -------------------------------------------

pub const UNTRUSTED_OPEN: &str = "<untrusted-data>";
pub const UNTRUSTED_CLOSE: &str = "</untrusted-data>";

/// Run lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Crawling,
    Analyzing,
    Exporting,
    Completed,
    Cancelling,
    Cancelled,
    Failed,
}

impl RunStatus {
    pub const QUEUED: &'static str = "queued";
    pub const CRAWLING: &'static str = "crawling";
    pub const ANALYZING: &'static str = "analyzing";
    pub const EXPORTING: &'static str = "exporting";
    pub const COMPLETED: &'static str = "completed";
    pub const CANCELLING: &'static str = "cancelling";
    pub const CANCELLED: &'static str = "cancelled";
    pub const FAILED: &'static str = "failed";

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => Self::QUEUED,
            Self::Crawling => Self::CRAWLING,
            Self::Analyzing => Self::ANALYZING,
            Self::Exporting => Self::EXPORTING,
            Self::Completed => Self::COMPLETED,
            Self::Cancelling => Self::CANCELLING,
            Self::Cancelled => Self::CANCELLED,
            Self::Failed => Self::FAILED,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunStatus {
    type Err = ServiceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(Self::Queued),
            "crawling" => Ok(Self::Crawling),
            "analyzing" => Ok(Self::Analyzing),
            "exporting" => Ok(Self::Exporting),
            "completed" => Ok(Self::Completed),
            "cancelling" => Ok(Self::Cancelling),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            other => Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("unknown run status: {other}"),
            )),
        }
    }
}

/// Machine-readable service error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    Busy,
    NotFound,
    InvalidInput,
    NoCredentials,
    ConfigInvalid,
    CrawlFailed,
    AnalysisFailed,
    LlmAuth,
    LlmModel,
    LlmEndpoint,
    LlmNetwork,
    LlmTls,
    LlmTimeout,
    LlmRateLimit,
    LlmUnavailable,
    LlmResponseInvalid,
    LlmRequestInvalid,
    Cancelled,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Busy => "BUSY",
            Self::NotFound => "NOT_FOUND",
            Self::InvalidInput => "INVALID_INPUT",
            Self::NoCredentials => "NO_CREDENTIALS",
            Self::ConfigInvalid => "CONFIG_INVALID",
            Self::CrawlFailed => "CRAWL_FAILED",
            Self::AnalysisFailed => "ANALYSIS_FAILED",
            Self::LlmAuth => "LLM_AUTH",
            Self::LlmModel => "LLM_MODEL",
            Self::LlmEndpoint => "LLM_ENDPOINT",
            Self::LlmNetwork => "LLM_NETWORK",
            Self::LlmTls => "LLM_TLS",
            Self::LlmTimeout => "LLM_TIMEOUT",
            Self::LlmRateLimit => "LLM_RATE_LIMIT",
            Self::LlmUnavailable => "LLM_UNAVAILABLE",
            Self::LlmResponseInvalid => "LLM_RESPONSE_INVALID",
            Self::LlmRequestInvalid => "LLM_REQUEST_INVALID",
            Self::Cancelled => "CANCELLED",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Kind of service task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Crawl,
    Analyze,
    CrawlAndAnalyze,
}

impl TaskKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Crawl => "crawl",
            Self::Analyze => "analyze",
            Self::CrawlAndAnalyze => "crawl_and_analyze",
        }
    }
}

impl fmt::Display for TaskKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Business error carrying a machine-readable code and human message.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceError {
    pub code: ErrorCode,
    pub message: String,
    pub context: Map<String, Value>,
}

impl ServiceError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            context: Map::new(),
        }
    }

    pub fn with_context(mut self, key: impl Into<String>, value: Value) -> Self {
        self.context.insert(key.into(), value);
        self
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

/// Crawl error that preserves usable partial records collected from completed pages.
#[derive(Debug, Clone, PartialEq)]
pub struct CrawlError<T> {
    pub message: String,
    pub records: Vec<T>,
}

impl<T> CrawlError<T> {
    pub fn new(message: impl Into<String>, records: Vec<T>) -> Self {
        Self {
            message: message.into(),
            records,
        }
    }

    pub fn without_records(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            records: Vec::new(),
        }
    }
}

impl<T> fmt::Display for CrawlError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<T: fmt::Debug> std::error::Error for CrawlError<T> {}

/// Static behavior and limits belonging to a caller (never stores credentials).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerPolicy {
    max_pages_default: i64,
    max_pages_ceiling: Option<i64>,
    default_chart_keys: Option<Vec<String>>,
    empty_crawl_is_success: bool,
}

impl CallerPolicy {
    pub fn new(
        max_pages_default: i64,
        max_pages_ceiling: Option<i64>,
        default_chart_keys: Option<Vec<String>>,
        empty_crawl_is_success: bool,
    ) -> Result<Self, ServiceError> {
        if max_pages_default < 1 {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("max_pages_default must be >= 1, got {max_pages_default}"),
            ));
        }
        if let Some(ceiling) = max_pages_ceiling {
            if ceiling < 1 {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!("max_pages_ceiling must be >= 1, got {ceiling}"),
                ));
            }
            if ceiling < max_pages_default {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!(
                        "max_pages_ceiling must not be below max_pages_default: {ceiling} < {max_pages_default}"
                    ),
                ));
            }
        }
        if let Some(ref keys) = default_chart_keys {
            if keys.is_empty() {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    "default_chart_keys must be None or non-empty",
                ));
            }
        }
        Ok(Self {
            max_pages_default,
            max_pages_ceiling,
            default_chart_keys,
            empty_crawl_is_success,
        })
    }

    /// Default policy for CLI and MCP agents (`AGENT_POLICY`).
    pub fn agent() -> Self {
        Self {
            max_pages_default: MAX_PAGES_DEFAULT,
            max_pages_ceiling: None,
            default_chart_keys: Some(AGENT_CHART_KEYS.iter().map(|s| (*s).to_string()).collect()),
            empty_crawl_is_success: false,
        }
    }

    /// Desktop UI policy (`DESKTOP_POLICY`).
    pub fn desktop() -> Self {
        Self {
            max_pages_default: 100,
            max_pages_ceiling: None,
            default_chart_keys: None,
            empty_crawl_is_success: true,
        }
    }

    pub fn max_pages_default(&self) -> i64 {
        self.max_pages_default
    }

    pub fn max_pages_ceiling(&self) -> Option<i64> {
        self.max_pages_ceiling
    }

    pub fn default_chart_keys(&self) -> Option<&[String]> {
        self.default_chart_keys.as_deref()
    }

    pub fn empty_crawl_is_success(&self) -> bool {
        self.empty_crawl_is_success
    }

    /// Resolve a requested page count. Zero or negative means unlimited unless a ceiling is set.
    pub fn resolve_max_pages(&self, value: Option<i64>) -> i64 {
        let mut number = match value {
            Some(v) if v <= 0 => MAX_PAGES_UNLIMITED,
            Some(v) => v,
            None => self.max_pages_default,
        };
        if let Some(ceiling) = self.max_pages_ceiling {
            number = if number == MAX_PAGES_UNLIMITED {
                ceiling
            } else {
                number.min(ceiling)
            };
        }
        number
    }

    /// Resolve a dynamically typed JSON page count matching Python's `CallerPolicy.resolve_max_pages`.
    pub fn resolve_max_pages_value(&self, value: &Value) -> i64 {
        let parsed = match value {
            Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => None,
            Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Value::String(s) => s.trim().parse::<i64>().ok(),
        };
        self.resolve_max_pages(parsed)
    }

    /// Pick the chart set for one analysis run.
    pub fn resolve_chart_keys(&self, requested: Option<&[String]>) -> Option<Vec<String>> {
        if let Some(req) = requested {
            if !req.is_empty() {
                return Some(req.to_vec());
            }
        }
        self.default_chart_keys.clone()
    }
}

impl Default for CallerPolicy {
    fn default() -> Self {
        Self::agent()
    }
}

/// Typed progress event kinds for adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Log,
    AnalysisProgress,
}

/// One event emitted while a task is running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEvent {
    pub kind: EventKind,
    pub task_id: String,
    pub run_id: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub percent: Option<u8>,
}

/// Immutable view of a task's state, safe to hand to any adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub task_id: String,
    pub run_id: String,
    pub kind: TaskKind,
    pub status: RunStatus,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub percent: u8,
    #[serde(default)]
    pub counts: BTreeMap<String, i64>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub artifacts: BTreeMap<String, String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: Option<ErrorCode>,
}

impl TaskSnapshot {
    pub fn done(&self) -> bool {
        self.status.is_terminal()
    }

    /// Serialize to a JSON object including the computed `done` field (matching Python `to_dict`).
    pub fn to_value(&self) -> Value {
        let mut obj = match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        };
        obj.insert("done".to_string(), Value::Bool(self.done()));
        Value::Object(obj)
    }
}

/// Full outcome handed off to callers that need raw records, stats, and untouched analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskOutcome {
    pub task_id: String,
    pub run_id: String,
    pub comments: Vec<Comment>,
    pub stats: CommentStats,
    pub analysis: Option<Value>,
}

/// Wrap attacker-controlled text so a calling agent treats it as data.
pub fn mark_untrusted(text: &str, limit: Option<usize>) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body = match limit {
        Some(max_chars) if trimmed.chars().count() > max_chars => {
            let truncated: String = trimmed.chars().take(max_chars).collect();
            format!("{}…（已截断）", truncated.trim_end())
        }
        _ => trimmed.to_string(),
    };
    format!("{UNTRUSTED_OPEN}\n{body}\n{UNTRUSTED_CLOSE}")
}

fn deserialize_opt_string_or_int<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val: Option<Value> = Option::deserialize(deserializer)?;
    Ok(match val {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(other) => Some(other.to_string()),
    })
}

fn deserialize_opt_i64_flexible<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val: Option<Value> = Option::deserialize(deserializer)?;
    Ok(match val {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    })
}

/// Normalized Bilibili comment record matching the exact Python JSON/CSV schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    #[serde(default)]
    pub comment_id: i64,
    #[serde(default)]
    pub root_id: i64,
    #[serde(default, deserialize_with = "deserialize_opt_i64_flexible")]
    pub parent_id: Option<i64>,
    #[serde(default)]
    pub is_reply: bool,
    #[serde(default)]
    pub video_oid: i64,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_int")]
    pub user_id: Option<String>,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub user_level: i64,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub like_count: i64,
    #[serde(default)]
    pub reply_count: i64,
    #[serde(default)]
    pub ctime: i64,
    #[serde(default)]
    pub ctime_text: String,
    #[serde(default)]
    pub ip_location: String,
}

/// Normalized Bilibili dynamic record matching the exact Python JSON/CSV schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dynamic {
    #[serde(default)]
    pub dynamic_id: String,
    #[serde(rename = "type", default)]
    pub dynamic_type: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub timestamp: i64,
    #[serde(default)]
    pub publish_time: String,
    #[serde(default)]
    pub like_count: i64,
    #[serde(default)]
    pub comment_count: i64,
    #[serde(default)]
    pub forward_count: i64,
}

/// Best-effort target metadata captured while resolving a video OID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetInfo {
    #[serde(default)]
    pub bvid: String,
    #[serde(default)]
    pub aid: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub pubdate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_url: Option<String>,
}

/// Summary statistics computed over crawled comments.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CommentStats {
    pub total: usize,
    pub main_comments: usize,
    pub replies: usize,
    pub total_likes: i64,
    pub avg_likes: f64,
    pub total_replies: i64,
    pub ip_locations: usize,
    pub missing_ip_locations: usize,
    pub ip_location_coverage: f64,
}
