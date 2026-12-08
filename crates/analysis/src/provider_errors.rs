//! Safe provider failure classification. Never reflect remote error text.
//!
//! Full parity with `bilibili_crawler/processor/provider_errors.py`.

use std::collections::HashSet;
use std::error::Error as StdError;
use std::fmt;
use std::io;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};

use crate::types::ErrorCode;

/// Analysis pipeline error carrying a machine-readable `code` and safe message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisError {
    pub code: String,
    pub message: String,
    pub cancelled: bool,
}

impl AnalysisError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            cancelled: false,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ANALYSIS_FAILED, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::CANCELLED.to_string(),
            message: message.into(),
            cancelled: true,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for AnalysisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for AnalysisError {}

/// Classified LLM provider failure with retry and compatibility-fallback guidance.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderError {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
    pub retry_after: Option<f64>,
    pub drop_response_format: bool,
    pub drop_temperature: bool,
}

impl ProviderError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
            retry_after: None,
            drop_response_format: false,
            drop_temperature: false,
        }
    }

    pub fn with_retryable(mut self, retryable: bool, retry_after: Option<f64>) -> Self {
        self.retryable = retryable;
        self.retry_after = retry_after;
        self
    }

    pub fn with_compatibility(
        mut self,
        drop_response_format: bool,
        drop_temperature: bool,
    ) -> Self {
        self.drop_response_format = drop_response_format;
        self.drop_temperature = drop_temperature;
        self
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for ProviderError {}

/// Parse an HTTP `Retry-After` header (delta-seconds or IMF-fixdate / RFC 2822).
pub fn retry_after_seconds(value: Option<&str>) -> Option<f64> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<f64>() {
        return seconds.is_finite().then(|| seconds.max(0.0));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        let delta = (dt.with_timezone(&Utc) - Utc::now()).num_milliseconds() as f64 / 1000.0;
        return delta.is_finite().then(|| delta.max(0.0));
    }
    None
}

fn safe_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_.:-]{0,39}$").expect("valid safe token regex"))
}

fn format_rejected_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"response_format['"]?\s+(?:is\s+)?(?:not supported|unsupported|not recognized)|(?:unsupported|unrecognized|unknown)\s+(?:parameter\s*:?\s*)?['"]?response_format\b"#,
        )
        .expect("valid response_format regex")
    })
}

/// Return a provider-supplied identifier only when it cannot carry payload.
pub fn safe_token(value: Option<&Value>) -> String {
    let Some(Value::String(text)) = value else {
        return String::new();
    };
    let token = text.trim().to_ascii_lowercase();
    if safe_token_regex().is_match(&token) {
        token
    } else {
        String::new()
    }
}

/// Name what the provider refused (`code`, `param`, `status`) without reflecting remote free text.
pub fn error_detail(error: &Map<String, Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let code = {
        let primary = safe_token(error.get("code"));
        if !primary.is_empty() {
            primary
        } else {
            safe_token(error.get("type"))
        }
    };
    if !code.is_empty() {
        parts.push(format!("code={code}"));
    }
    let param = safe_token(error.get("param"));
    if !param.is_empty() {
        parts.push(format!("param={param}"));
    }
    let state = safe_token(error.get("status"));
    if !state.is_empty() && state != code {
        parts.push(format!("status={state}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("（{}）", parts.join("，"))
    }
}

/// Classify a non-2xx HTTP response from an OpenAI-compatible provider.
///
/// Exact parity with `classify_http_error` in `provider_errors.py`.
pub fn classify_http_error(
    status: u16,
    body_bytes: &[u8],
    retry_after_header: Option<&str>,
) -> ProviderError {
    // Auth status wins over all attacker-controlled fields in the body.
    if matches!(status, 401 | 403) {
        return ProviderError::new(
            ErrorCode::LLM_AUTH,
            format!("LLM 鉴权或访问权限失败（HTTP {status}），请检查 API Key 与服务权限。"),
        );
    }

    let body: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
    let empty_map = Map::new();
    let error = body
        .as_object()
        .and_then(|obj| obj.get("error"))
        .and_then(|v| v.as_object())
        .unwrap_or(&empty_map);

    let mut codes: HashSet<String> = HashSet::new();
    for field in ["code", "type"] {
        if let Some(Value::String(s)) = error.get(field) {
            codes.insert(s.to_ascii_lowercase());
        }
    }
    let param = match error.get("param") {
        Some(Value::String(s)) => s.to_ascii_lowercase(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string().to_ascii_lowercase(),
    };

    if status == 429 {
        let quota = codes.contains("insufficient_quota")
            || codes.contains("billing_hard_limit_reached")
            || codes.contains("quota_exceeded");
        let msg = if quota {
            "LLM 额度不足，请检查账户额度。"
        } else {
            "LLM 请求受限（HTTP 429），请稍后重试。"
        };
        return ProviderError::new(ErrorCode::LLM_RATE_LIMIT, msg)
            .with_retryable(!quota, retry_after_seconds(retry_after_header));
    }

    if matches!(status, 400 | 404 | 422)
        && (param == "model"
            || codes.contains("model_not_found")
            || codes.contains("invalid_model")
            || codes.contains("model_not_supported"))
    {
        return ProviderError::new(
            ErrorCode::LLM_MODEL,
            "LLM 模型配置不可用，请核对模型名称及访问权限。",
        );
    }

    if matches!(status, 400 | 422) {
        let message = error
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let unsupported = codes.contains("unsupported_parameter")
            || codes.contains("unsupported_value")
            || codes.contains("not_supported");
        let format_rejected = (param.is_empty() || param == "response_format")
            && ((param == "response_format" && unsupported)
                || format_rejected_regex().is_match(&message));
        let temperature_rejected = param == "temperature";
        return ProviderError::new(
            ErrorCode::LLM_REQUEST_INVALID,
            format!(
                "LLM 请求配置不被接受（HTTP {status}），请核对服务支持的参数。{}",
                error_detail(error)
            ),
        )
        .with_compatibility(format_rejected, temperature_rejected);
    }

    if matches!(status, 404 | 405) || (300..400).contains(&status) {
        return ProviderError::new(
            ErrorCode::LLM_ENDPOINT,
            format!("LLM 端点或路由不可用（HTTP {status}），请核对 base_url 与模型配置。"),
        );
    }

    if matches!(status, 500 | 502 | 503 | 504) {
        return ProviderError::new(
            ErrorCode::LLM_UNAVAILABLE,
            format!("LLM 服务暂时不可用（HTTP {status}），请稍后重试。"),
        )
        .with_retryable(true, retry_after_seconds(retry_after_header));
    }

    if status == 408 {
        return ProviderError::new(
            ErrorCode::LLM_TIMEOUT,
            "LLM 请求超时（HTTP 408）；可能已处理，为避免重复计费不自动重放。",
        );
    }

    ProviderError::new(
        ErrorCode::LLM_REQUEST_INVALID,
        format!("LLM 请求失败（HTTP {status}），请检查服务配置。"),
    )
}

/// Abstract transport failure kind for deterministic testing and classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportErrorKind {
    Tls,
    ConnectTimeout,
    ReadTimeout,
    InvalidRequest,
    Network,
}

/// Classify a transport failure kind without ever touching error strings.
pub fn classify_transport_kind(kind: TransportErrorKind) -> ProviderError {
    match kind {
        TransportErrorKind::Tls => ProviderError::new(
            ErrorCode::LLM_TLS,
            "LLM TLS 连接失败，请检查证书、系统时间或代理；不要关闭证书验证。",
        ),
        TransportErrorKind::ConnectTimeout => ProviderError::new(
            ErrorCode::LLM_TIMEOUT,
            "LLM 连接超时，请检查网络或稍后重试。",
        )
        .with_retryable(true, None),
        TransportErrorKind::ReadTimeout => ProviderError::new(
            ErrorCode::LLM_TIMEOUT,
            "LLM 响应超时；可能已处理，为避免重复计费不自动重放。",
        ),
        TransportErrorKind::InvalidRequest => ProviderError::new(
            ErrorCode::LLM_REQUEST_INVALID,
            "LLM 地址或请求头配置无效，请检查配置。",
        ),
        TransportErrorKind::Network => ProviderError::new(
            ErrorCode::LLM_NETWORK,
            "LLM 网络连接失败；可能已发送请求，请检查网络后再决定是否重试。",
        ),
    }
}

/// Classify a `reqwest::Error` by inspecting error types only (never error text).
pub fn classify_transport_error(error: &reqwest::Error) -> ProviderError {
    if contains_tls_error(error) {
        return classify_transport_kind(TransportErrorKind::Tls);
    }
    if error.is_builder() {
        return classify_transport_kind(TransportErrorKind::InvalidRequest);
    }
    let timed_out = error.is_timeout() || contains_io_timeout(error);
    if timed_out {
        if error.is_connect() {
            return classify_transport_kind(TransportErrorKind::ConnectTimeout);
        }
        return classify_transport_kind(TransportErrorKind::ReadTimeout);
    }
    classify_transport_kind(TransportErrorKind::Network)
}

fn contains_tls_error(error: &(dyn StdError + 'static)) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(err) = current {
        if err.downcast_ref::<native_tls::Error>().is_some() {
            return true;
        }
        if let Some(io_err) = err.downcast_ref::<io::Error>() {
            if let Some(inner) = io_err.get_ref() {
                if inner.downcast_ref::<native_tls::Error>().is_some() {
                    return true;
                }
            }
        }
        current = err.source();
    }
    false
}

fn contains_io_timeout(error: &(dyn StdError + 'static)) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(err) = current {
        if let Some(io_err) = err.downcast_ref::<io::Error>() {
            if io_err.kind() == io::ErrorKind::TimedOut {
                return true;
            }
        }
        current = err.source();
    }
    false
}
