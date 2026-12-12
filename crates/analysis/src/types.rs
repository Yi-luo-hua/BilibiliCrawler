//! Standalone serde-compatible DTOs and shared constants matching
//! `bilibili_crawler/processor/analysis_processor.py`,
//! `bilibili_crawler/service/models.py`, and `desktop/src/types.ts`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;

pub const DEFAULT_LLM_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_LLM_MODEL: &str = "gpt-4.1-mini";
pub const DEFAULT_SAMPLE_SIZE: usize = 300;
pub const DEFAULT_BATCH_SIZE: usize = 80;
pub const DEFAULT_MAX_CONCURRENCY: usize = 4;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_READ_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_PROGRESS_INTERVAL_MS: u64 = 1000;

pub const UNTRUSTED_OPEN: &str = "<untrusted-data>";
pub const UNTRUSTED_CLOSE: &str = "</untrusted-data>";

pub const ALL_CHART_KEYS: &[&str] = &[
    "sentiment_distribution",
    "topic_ranking",
    "time_trend",
    "level_distribution",
    "region_map",
    "word_cloud",
    "deep_analysis",
];

pub const AGENT_CHART_KEYS: &[&str] = &[
    "sentiment_distribution",
    "topic_ranking",
    "time_trend",
    "level_distribution",
    "region_map",
    "deep_analysis",
];

pub const DYNAMICS_UNSUPPORTED_CHART_KEYS: &[&str] = &[
    "time_trend",
    "level_distribution",
    "region_map",
    "deep_analysis",
];

pub const DOUYIN_UNSUPPORTED_CHART_KEYS: &[&str] = &["level_distribution"];

pub const SENTIMENT_KEYS: &[&str] = &["sentiment_distribution"];

/// Content platform targeted by opinion analysis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisPlatform {
    #[default]
    Bilibili,
    Douyin,
}

impl AnalysisPlatform {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Bilibili => "B 站",
            Self::Douyin => "抖音",
        }
    }

    pub fn supports_user_level(&self) -> bool {
        matches!(self, Self::Bilibili)
    }
}

/// Machine-readable error codes matching `bilibili_crawler.service.models.ErrorCode`.
pub struct ErrorCode;

impl ErrorCode {
    pub const BUSY: &'static str = "BUSY";
    pub const NOT_FOUND: &'static str = "NOT_FOUND";
    pub const INVALID_INPUT: &'static str = "INVALID_INPUT";
    pub const NO_CREDENTIALS: &'static str = "NO_CREDENTIALS";
    pub const CONFIG_INVALID: &'static str = "CONFIG_INVALID";
    pub const CRAWL_FAILED: &'static str = "CRAWL_FAILED";
    pub const ANALYSIS_FAILED: &'static str = "ANALYSIS_FAILED";
    pub const LLM_AUTH: &'static str = "LLM_AUTH";
    pub const LLM_MODEL: &'static str = "LLM_MODEL";
    pub const LLM_ENDPOINT: &'static str = "LLM_ENDPOINT";
    pub const LLM_NETWORK: &'static str = "LLM_NETWORK";
    pub const LLM_TLS: &'static str = "LLM_TLS";
    pub const LLM_TIMEOUT: &'static str = "LLM_TIMEOUT";
    pub const LLM_RATE_LIMIT: &'static str = "LLM_RATE_LIMIT";
    pub const LLM_UNAVAILABLE: &'static str = "LLM_UNAVAILABLE";
    pub const LLM_RESPONSE_INVALID: &'static str = "LLM_RESPONSE_INVALID";
    pub const LLM_REQUEST_INVALID: &'static str = "LLM_REQUEST_INVALID";
    pub const CANCELLED: &'static str = "CANCELLED";
}

/// Run lifecycle states matching `bilibili_crawler.service.models.RunStatus`.
pub struct RunStatus;

impl RunStatus {
    pub const QUEUED: &'static str = "queued";
    pub const CRAWLING: &'static str = "crawling";
    pub const ANALYZING: &'static str = "analyzing";
    pub const EXPORTING: &'static str = "exporting";
    pub const COMPLETED: &'static str = "completed";
    pub const CANCELLING: &'static str = "cancelling";
    pub const CANCELLED: &'static str = "cancelled";
    pub const FAILED: &'static str = "failed";

    pub fn is_terminal(status: &str) -> bool {
        matches!(status, Self::COMPLETED | Self::CANCELLED | Self::FAILED)
    }
}

/// Wrap attacker-controlled text so a calling agent treats it as data.
///
/// Exact parity with `bilibili_crawler.service.models.mark_untrusted`.
pub fn mark_untrusted(text: &str, limit: Option<usize>) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body = match limit {
        Some(max_chars) if trimmed.chars().count() > max_chars => {
            let prefix: String = trimmed.chars().take(max_chars).collect();
            format!("{}…（已截断）", prefix.trim_end())
        }
        _ => trimmed.to_string(),
    };
    format!("{UNTRUSTED_OPEN}\n{body}\n{UNTRUSTED_CLOSE}")
}

/// Cooperative cancellation token compatible with both async wakeup and raw `Arc<AtomicBool>`.
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_atomic(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            notify: Arc::new(Notify::new()),
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub fn as_atomic(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    /// Resolves promptly when cancelled via `cancel()`, or within 25 ms if the
    /// underlying `Arc<AtomicBool>` was flipped externally.
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            tokio::select! {
                _ = notified => {
                    if self.is_cancelled() {
                        return;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(25)) => {
                    if self.is_cancelled() {
                        return;
                    }
                }
            }
        }
    }
}

/// LLM provider configuration for one analysis call.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlmConfig {
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub api_key: String,
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub base_url: String,
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub model: String,
}

impl fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mask = |value: &str| -> String {
            if self.api_key.is_empty() {
                value.to_string()
            } else {
                value.replace(&self.api_key, "***")
            }
        };
        f.debug_struct("LlmConfig")
            .field("api_key", &"***")
            .field("base_url", &mask(&self.base_url))
            .field("model", &mask(&self.model))
            .finish()
    }
}

/// User-authored free-text analysis module (`custom_<6 hex>`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomAnalysisModule {
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub prompt: String,
}

/// Analysis execution parameters matching `LLMAnalysisProcessor.analyze(..., params)`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnalysisParams {
    #[serde(default)]
    pub platform: AnalysisPlatform,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub sample_size: Option<usize>,
    #[serde(default)]
    pub batch_size: Option<usize>,
    #[serde(default)]
    pub chart_keys: Option<Vec<String>>,
    #[serde(default)]
    pub custom_modules: Option<Vec<CustomAnalysisModule>>,
    #[serde(default)]
    pub llm_config: LlmConfig,
    /// Bounded concurrency for parallel batch LLM calls (defaults to 4).
    #[serde(default)]
    pub max_concurrency: Option<usize>,
    /// Per-request TCP/TLS connect timeout in seconds (defaults to 90).
    #[serde(default)]
    pub connect_timeout_secs: Option<u64>,
    /// Per-request socket read timeout in seconds (defaults to 90).
    #[serde(default)]
    pub read_timeout_secs: Option<u64>,
    /// Heartbeat progress refresh interval in milliseconds (defaults to 1000).
    #[serde(default)]
    pub progress_interval_ms: Option<u64>,
    /// Whether to generate a word cloud image data URL (Windows GDI PNG on Windows,
    /// deterministic SVG fallback on non-Windows) when `word_cloud` is enabled
    /// (defaults to `true`).
    #[serde(default)]
    pub generate_word_cloud_image: Option<bool>,
    /// Word cloud visual preset (`"light"`, `"dark"`, or `"auto"`). Defaults to `None` (`Light`).
    #[serde(default)]
    pub word_cloud_theme: Option<String>,
    /// When true, enforce desktop UI limits (`title <= 24`, `prompt <= 500`,
    /// `max 3 active`). Defaults to `false` to match the shared Python processor.
    #[serde(default)]
    pub enforce_custom_module_limits: bool,
}

/// Chart item matching `ChartDatum` in `desktop/src/types.ts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChartDatum {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub likes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies: Option<i64>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
}

impl ChartDatum {
    pub fn value_item(name: impl Into<String>, value: i64) -> Self {
        Self {
            name: name.into(),
            value: Some(value),
            count: None,
            likes: None,
            replies: None,
            item_type: None,
        }
    }

    pub fn time_bucket(name: impl Into<String>, count: i64, likes: i64) -> Self {
        Self {
            name: name.into(),
            value: None,
            count: Some(count),
            likes: Some(likes),
            replies: None,
            item_type: None,
        }
    }

    pub fn engagement(
        name: impl Into<String>,
        likes: i64,
        replies: i64,
        item_type: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            value: None,
            count: None,
            likes: Some(likes),
            replies: Some(replies),
            item_type: Some(item_type.into()),
        }
    }
}

/// Overview statistics matching `AnalysisResult.overview` / `Stats`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OverviewStats {
    #[serde(default)]
    pub total_records: usize,
    #[serde(default)]
    pub analyzed_records: usize,
    #[serde(default)]
    pub comments: usize,
    #[serde(default)]
    pub dynamics: usize,
    #[serde(default)]
    pub risk_count: usize,
    #[serde(default)]
    pub ip_locations: usize,
    #[serde(default)]
    pub missing_ip_locations: usize,
    #[serde(default)]
    pub ip_location_coverage: f64,
}

/// Three-lens deep opinion analysis matching `DeepAnalysis` in `desktop/src/types.ts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeepAnalysis {
    #[serde(default)]
    pub sociology: String,
    #[serde(default)]
    pub psychology: String,
    #[serde(default)]
    pub philosophy: String,
}

/// Metadata attached to `AnalysisResult.meta`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AnalysisMeta {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub platform: AnalysisPlatform,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub strategy: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub total_records: usize,
    #[serde(default)]
    pub analyzed_records: usize,
    #[serde(default)]
    pub batch_count: usize,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub elapsed_seconds: f64,
    #[serde(default)]
    pub chart_keys: Vec<String>,
    #[serde(default)]
    pub custom_modules: Vec<CustomAnalysisModule>,
    #[serde(default)]
    pub ip_locations: usize,
    #[serde(default)]
    pub missing_ip_locations: usize,
    #[serde(default)]
    pub ip_location_coverage: f64,
}

fn default_schema_version() -> u32 {
    1
}

/// Complete analysis result matching `LLMAnalysisProcessor.analyze` and `desktop/src/types.ts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AnalysisResult {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub summary_points: Vec<String>,
    #[serde(default)]
    pub overview: OverviewStats,
    #[serde(default)]
    pub sentiment_counts: Vec<ChartDatum>,
    #[serde(default)]
    pub topic_counts: Vec<ChartDatum>,
    #[serde(default)]
    pub word_counts: Vec<ChartDatum>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_cloud_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_cloud_image_path: Option<String>,
    #[serde(default)]
    pub risk_points: Vec<String>,
    #[serde(default)]
    pub insights: Vec<String>,
    #[serde(default)]
    pub notable_quotes: Vec<String>,
    #[serde(default)]
    pub time_series: Vec<ChartDatum>,
    #[serde(default)]
    pub region_counts: Vec<ChartDatum>,
    #[serde(default)]
    pub overseas_region_counts: Vec<ChartDatum>,
    #[serde(default)]
    pub user_level_counts: Vec<ChartDatum>,
    #[serde(default)]
    pub content_type_counts: Vec<ChartDatum>,
    #[serde(default)]
    pub engagement_items: Vec<ChartDatum>,
    #[serde(default)]
    pub deep_analysis: DeepAnalysis,
    #[serde(default)]
    pub custom_results: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub report_markdown: String,
    #[serde(default)]
    pub meta: AnalysisMeta,
}

/// Normalized internal/public record constructed from crawled comments or dynamics.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnalysisRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub record_type: String,
    pub content: String,
    pub likes: i64,
    pub replies: i64,
    pub timestamp: i64,
    pub time_text: String,
    pub ip_location: String,
    pub user_level: Option<u8>,
    pub username: String,
    pub forwards: i64,
}

impl AnalysisRecord {
    pub fn is_comment(&self) -> bool {
        self.record_type.starts_with("comment")
    }
}

/// Flexible comment input DTO matching crawled comment JSON objects.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommentInput {
    #[serde(default)]
    pub comment_id: Value,
    #[serde(default, deserialize_with = "deserialize_truthy_bool")]
    pub is_reply: bool,
    #[serde(default)]
    pub username: Value,
    #[serde(default)]
    pub user_level: Value,
    #[serde(default)]
    pub content: Value,
    #[serde(default)]
    pub like_count: Value,
    #[serde(default)]
    pub reply_count: Value,
    #[serde(default)]
    pub ctime: Value,
    #[serde(default)]
    pub ctime_text: Value,
    #[serde(default)]
    pub ip_location: Value,
}

/// Flexible dynamic input DTO matching crawled dynamic JSON objects.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DynamicInput {
    #[serde(default)]
    pub dynamic_id: Value,
    #[serde(rename = "type", default)]
    pub dynamic_type: Value,
    #[serde(default)]
    pub content: Value,
    #[serde(default)]
    pub like_count: Value,
    #[serde(default)]
    pub comment_count: Value,
    #[serde(default)]
    pub forward_count: Value,
    #[serde(default)]
    pub timestamp: Value,
    #[serde(default)]
    pub publish_time: Value,
    #[serde(default)]
    pub username: Value,
}

/// Minimal chart asset reference for Markdown report rendering.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChartAssetRef {
    pub key: String,
    pub filename: String,
    #[serde(default)]
    pub title: String,
}

/// Source comment record used for quote attribution in Markdown reports.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuoteSourceRecord {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub username: String,
    #[serde(default, alias = "likes")]
    pub like_count: i64,
}

/// Provenance and asset context passed to Markdown report rendering.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReportContext {
    #[serde(default)]
    pub platform: AnalysisPlatform,
    #[serde(default)]
    pub chart_assets: Vec<ChartAssetRef>,
    #[serde(default)]
    pub asset_dir_name: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub source_title: String,
    #[serde(default)]
    pub source_owner: String,
    #[serde(default)]
    pub source_pubdate: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub records: Vec<QuoteSourceRecord>,
}

/// Task state snapshot used by `recovery::analysis_recovery_hint`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskSnapshot {
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub status: String,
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
    pub error_code: Option<String>,
}

impl TaskSnapshot {
    pub fn done(&self) -> bool {
        RunStatus::is_terminal(&self.status)
    }
}

/// Helper to coerce heterogeneous JSON scalars (string, number, null) into strings.
pub(crate) fn value_to_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        _ => value.to_string(),
    }
}

/// Helper to coerce heterogeneous JSON scalars into `i64` (defaulting to 0).
pub(crate) fn value_to_i64(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Value::String(s) => {
            let trimmed = s.trim();
            trimmed
                .parse::<i64>()
                .or_else(|_| trimmed.parse::<f64>().map(|f| f as i64))
                .unwrap_or(0)
        }
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

impl AnalysisResult {
    /// Build the desktop RPC display projection matching `Sidecar._display_analysis_result`:
    /// - Preserves full text & list entries untruncated
    /// - Clears `report_markdown` to `""`
    /// - Strips `meta.schema_version` and `meta.elapsed_seconds`
    /// - Keeps only valid `custom_[0-9a-f]{6}` entries in `custom_results`, and omits
    ///   the `custom_results` key entirely when empty so the pinned RPC shape stays identical.
    pub fn to_display_json(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(obj) = value.as_object_mut() {
            obj.insert("report_markdown".to_string(), Value::String(String::new()));
            obj.remove("warnings");
            if let Some(meta) = obj.get_mut("meta").and_then(Value::as_object_mut) {
                meta.remove("schema_version");
                meta.remove("elapsed_seconds");
            }
            let filtered_custom: serde_json::Map<String, Value> = self
                .custom_results
                .iter()
                .filter(|(k, _)| crate::prompt::is_valid_custom_module_id(k))
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            if filtered_custom.is_empty() {
                obj.remove("custom_results");
            } else {
                obj.insert("custom_results".to_string(), Value::Object(filtered_custom));
            }
        }
        value
    }
}

/// Helper matching Python `_safe_int`: returns non-negative integer or 0.
pub(crate) fn safe_non_negative_i64(value: Option<&Value>) -> i64 {
    match value {
        Some(v) => value_to_i64(v).max(0),
        None => 0,
    }
}

fn deserialize_string_or_null<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        None | Some(Value::Null) => String::new(),
        Some(other) => value_to_string(&other),
    })
}

fn deserialize_truthy_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => b,
        Some(Value::Number(n)) => n.as_i64().map(|i| i != 0).unwrap_or_else(|| {
            n.as_f64().map(|f| f != 0.0).unwrap_or(false)
        }),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    })
}
