//! Read-only `doctor` diagnostics and optional `GET /models` connectivity probe.
//!
//! Full parity with `bilibili_crawler/service/diagnostics.py` and the credential
//! validation rules in `bilibili_crawler/service/credentials.py`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{HeaderValue, AUTHORIZATION};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use url::Url;

use crate::provider_errors::AnalysisError;
use crate::types::{ErrorCode, DEFAULT_LLM_BASE_URL, DEFAULT_LLM_MODEL};

pub const ENV_API_KEY: &str = "BILIBILI_LLM_API_KEY";
pub const ENV_BASE_URL: &str = "BILIBILI_LLM_BASE_URL";
pub const ENV_MODEL: &str = "BILIBILI_LLM_MODEL";
pub const ENV_CREDENTIALS_FILE: &str = "BILIBILI_AGENT_CREDENTIALS";
pub const ENV_COOKIE: &str = "BILIBILI_COOKIE";
pub const RUNS_DIR_ENV: &str = "BILIBILI_AGENT_RUNS_DIR";
pub const RUNS_DIR_NAME: &str = "analysis-runs";
pub const PRODUCT_DIR_NAME: &str = "BilibiliCrawler";
pub const REDACTED: &str = "***";

const COOKIE_SECRET_NAMES: &[&str] = &["SESSDATA", "bili_jct", "sid"];

/// Options for running `diagnose()`.
#[derive(Debug, Clone)]
pub struct DiagnoseOptions {
    pub check_provider: bool,
    pub timeout_secs: f64,
    pub version: Option<String>,
    pub env_override: Option<BTreeMap<String, String>>,
    pub candidate_bases_override: Option<Vec<PathBuf>>,
    pub mcp_installed: bool,
    pub mcp_version: Option<String>,
}

impl Default for DiagnoseOptions {
    fn default() -> Self {
        Self {
            check_provider: false,
            timeout_secs: 10.0,
            version: None,
            env_override: None,
            candidate_bases_override: None,
            mcp_installed: true,
            mcp_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }
    }
}

/// Resolved LLM credentials (never printed in plain text).
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedLlmCredentials {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub source: String,
}

impl fmt::Debug for ResolvedLlmCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mask = |v: &str| {
            if self.api_key.is_empty() {
                v.to_string()
            } else {
                v.replace(&self.api_key, REDACTED)
            }
        };
        f.debug_struct("ResolvedLlmCredentials")
            .field("api_key", &REDACTED)
            .field("base_url", &mask(&self.base_url))
            .field("model", &mask(&self.model))
            .field("source", &mask(&self.source))
            .finish()
    }
}

/// Resolved LLM profile with non-secret provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLlmProfile {
    pub credentials: ResolvedLlmCredentials,
    pub field_sources: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpDiagnostic {
    pub installed: bool,
    pub version: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunsDirectoryDiagnostic {
    pub path: String,
    pub writable_hint: bool,
    pub check: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BilibiliLoginDiagnostic {
    pub configured: bool,
    pub has_sessdata: bool,
    pub names: Vec<String>,
    pub source: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileDiagnostic {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_sources: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ProviderDiagnostic {
    Unchecked {
        checked: bool,
    },
    Checked {
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        http_status: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub mcp: McpDiagnostic,
    pub runs: RunsDirectoryDiagnostic,
    pub bilibili_login: BilibiliLoginDiagnostic,
    pub profile: ProfileDiagnostic,
    pub provider: ProviderDiagnostic,
}

/// Scrub all known secrets (char length >= 8) plus an optional explicit secret (any non-empty length).
pub fn scrub_text(input: &str, secrets: &[String], extra_exact_secret: Option<&str>) -> String {
    let mut rendered = input.to_string();
    for secret in secrets {
        let trimmed = secret.trim();
        if trimmed.chars().count() >= 8 && rendered.contains(trimmed) {
            rendered = rendered.replace(trimmed, REDACTED);
        }
    }
    if let Some(exact) = extra_exact_secret {
        if !exact.is_empty() && rendered.contains(exact) {
            rendered = rendered.replace(exact, REDACTED);
        }
    }
    rendered
}

/// Parse a `k=v; k=v` Cookie header without revealing values.
pub fn parse_cookie_header(cookie: &str) -> BTreeMap<String, String> {
    let mut pairs = BTreeMap::new();
    for chunk in cookie.split(';') {
        if let Some((name, value)) = chunk.trim().split_once('=') {
            let clean_name = name.trim();
            if !clean_name.is_empty() {
                pairs.insert(clean_name.to_string(), value.trim().to_string());
            }
        }
    }
    pairs
}

/// Compute offline Bilibili login cookie diagnostics matching `diagnostics._login_status`.
pub fn login_status(cookie: &str) -> BilibiliLoginDiagnostic {
    let trimmed = cookie.trim();
    let pairs = parse_cookie_header(trimmed);
    let configured = !trimmed.is_empty();
    let has_sessdata = pairs
        .get("SESSDATA")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let names: Vec<String> = pairs.keys().cloned().collect();

    let note = if !configured {
        format!(
            "未配置 Cookie，将匿名爬取；评论 IP 属地会全部为空，地域分布没有数据。设置环境变量 {ENV_COOKIE} 或使用 --cookie 可获取属地。"
        )
    } else if !has_sessdata {
        format!(
            "{ENV_COOKIE} 已设置但缺少 SESSDATA：Cookie 仍会随请求发送，但 B 站不会当作已登录，评论 IP 属地依旧为空；请复制完整的 Cookie 头。"
        )
    } else {
        "已配置 Cookie；本检查不联网，不代表会话仍然有效。".to_string()
    };

    BilibiliLoginDiagnostic {
        configured,
        has_sessdata,
        names,
        source: ENV_COOKIE.to_string(),
        note,
    }
}

/// Read-only permission estimation for the runs directory (never creates directories or files).
pub fn inspect_runs_directory(
    override_env: Option<&str>,
    candidate_bases: &[PathBuf],
) -> RunsDirectoryDiagnostic {
    let mut result = RunsDirectoryDiagnostic {
        path: String::new(),
        writable_hint: false,
        check: "permissions_only".to_string(),
        note: "只读权限估计，未创建目录或试写文件；Windows ACL 与实际可写性仍须运行时确认。"
            .to_string(),
    };

    let override_trimmed = override_env.unwrap_or("").trim();
    let candidates: Vec<PathBuf> = if !override_trimmed.is_empty() {
        vec![expand_tilde(override_trimmed)]
    } else {
        candidate_bases
            .iter()
            .map(|base| base.join(RUNS_DIR_NAME))
            .collect()
    };

    for candidate in candidates {
        let abs = absolutize_path(&candidate);
        result.path = abs.to_string_lossy().into_owned();

        let mut parent = abs.as_path();
        while !parent.exists() {
            match parent.parent() {
                Some(p) if p != parent => parent = p,
                _ => break,
            }
        }
        result.writable_hint = is_dir_writable_hint(parent);
        if result.writable_hint {
            break;
        }
    }

    result
}

fn is_dir_writable_hint(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    match fs::metadata(path) {
        Ok(meta) => !meta.permissions().readonly(),
        Err(_) => false,
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    } else if raw == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    }
    PathBuf::from(raw)
}

fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Default candidate base directories matching `bilibili_crawler/service/paths.py`.
pub fn default_candidate_bases(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut bases = Vec::new();
    if cfg!(windows) {
        if let Some(local) = env
            .get("LOCALAPPDATA")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let p = PathBuf::from(local);
            if p.is_absolute() {
                bases.push(p.join(PRODUCT_DIR_NAME));
            }
        }
        if let Some(home) = home_dir() {
            let fallback = home.join("AppData").join("Local").join(PRODUCT_DIR_NAME);
            if !bases.contains(&fallback) {
                bases.push(fallback);
            }
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = home_dir() {
            bases.push(
                home.join("Library")
                    .join("Application Support")
                    .join(PRODUCT_DIR_NAME),
            );
        }
    } else {
        if let Some(xdg) = env
            .get("XDG_DATA_HOME")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let p = PathBuf::from(xdg);
            if p.is_absolute() {
                bases.push(p.join("bilibili-crawler"));
            }
        }
        if bases.is_empty() {
            if let Some(home) = home_dir() {
                bases.push(home.join(".local").join("share").join("bilibili-crawler"));
            }
        }
    }
    bases
}

fn default_credential_candidates(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    if let Some(explicit) = env
        .get(ENV_CREDENTIALS_FILE)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return vec![expand_tilde(explicit)];
    }

    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        let dev = cwd
            .join(".install-test")
            .join("user-data")
            .join("config")
            .join("credentials.json");
        candidates.push(dev);
    }

    for var in ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)"] {
        if let Some(root) = env.get(var).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            candidates.push(
                PathBuf::from(root)
                    .join(PRODUCT_DIR_NAME)
                    .join("user-data")
                    .join("config")
                    .join("credentials.json"),
            );
        }
    }

    if let Some(base) = default_candidate_bases(env).into_iter().next() {
        candidates.push(base.join("config").join("credentials.json"));
    }

    candidates
}

fn config_error(location: &str, detail: &str) -> AnalysisError {
    AnalysisError::new(
        ErrorCode::CONFIG_INVALID,
        format!("LLM 配置错误（{location}）：{detail}"),
    )
}

struct UniqueJsonValue(Value);

impl<'de> Deserialize<'de> for UniqueJsonValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct UniqueValueVisitor;

        impl<'de> Visitor<'de> for UniqueValueVisitor {
            type Value = UniqueJsonValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value without duplicate object keys")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::Bool(v)))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::from(v)))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::from(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::String(v.to_string())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::String(v)))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::Null))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(UniqueJsonValue(Value::Null))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element::<UniqueJsonValue>()? {
                    items.push(elem.0);
                }
                Ok(UniqueJsonValue(Value::Array(items)))
            }

            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut map = Map::new();
                while let Some((key, value)) = access.next_entry::<String, UniqueJsonValue>()? {
                    if map.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate JSON field"));
                    }
                    map.insert(key, value.0);
                }
                Ok(UniqueJsonValue(Value::Object(map)))
            }
        }

        deserializer.deserialize_any(UniqueValueVisitor)
    }
}

fn read_profile_file(
    path: &Path,
    label: &str,
    required: bool,
) -> Result<Map<String, Value>, AnalysisError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if required {
                return Err(config_error(
                    label,
                    "文件不存在；请检查 BILIBILI_AGENT_CREDENTIALS。",
                ));
            }
            return Ok(Map::new());
        }
        Err(_) => {
            return Err(config_error(
                label,
                "无法读取 UTF-8 文件；请检查文件权限与编码。",
            ));
        }
    };

    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let unique: UniqueJsonValue = serde_json::from_str(clean)
        .map_err(|_| config_error(label, "JSON 损坏或存在重复字段；请修正配置。"))?;
    match unique.0 {
        Value::Object(map) => Ok(map),
        _ => Err(config_error(label, "顶层必须是 JSON 对象。")),
    }
}

fn profile_string(
    payload: &Map<String, Value>,
    field: &str,
    label: &str,
) -> Result<String, AnalysisError> {
    let Some(value) = payload.get(field) else {
        return Ok(String::new());
    };
    let Some(text) = value.as_str() else {
        return Err(config_error(label, &format!("{field} 必须是字符串。")));
    };
    if text.chars().any(|c| (c as u32) < 32 || (c as u32) == 127) {
        return Err(config_error(label, &format!("{field} 不得包含控制字符。")));
    }
    Ok(text.trim().to_string())
}

fn env_profile_string(
    env: &BTreeMap<String, String>,
    variable: &str,
) -> Result<String, AnalysisError> {
    let Some(raw) = env.get(variable) else {
        return Ok(String::new());
    };
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    if raw.chars().any(|c| (c as u32) < 32 || (c as u32) == 127) {
        return Err(config_error(
            "环境变量",
            &format!("{variable} 不得包含控制字符。"),
        ));
    }
    Ok(raw.trim().to_string())
}

/// Strictly validate an LLM `base_url` matching `credentials._validate_base_url`.
pub fn validate_base_url(value: &str) -> Result<String, AnalysisError> {
    if value.chars().any(char::is_whitespace) {
        return Err(config_error(
            "base_url",
            "请使用完整 HTTP(S) 地址，不要在地址中放用户名、密码、查询参数或片段。",
        ));
    }
    let parsed = Url::parse(value).map_err(|_| {
        config_error(
            "base_url",
            "请使用完整 HTTP(S) 地址，不要在地址中放用户名、密码、查询参数或片段。",
        )
    })?;
    let valid = matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none();
    if !valid {
        return Err(config_error(
            "base_url",
            "请使用完整 HTTP(S) 地址，不要在地址中放用户名、密码、查询参数或片段。",
        ));
    }
    Ok(value.trim_end_matches('/').to_string())
}

/// Resolve LLM credentials and provenance from an environment snapshot and profile files.
pub fn resolve_llm_profile_with_env(
    env: &BTreeMap<String, String>,
    collected_secrets: &mut Vec<String>,
) -> Result<ResolvedLlmProfile, AnalysisError> {
    let mut api_key = env_profile_string(env, ENV_API_KEY)?;
    let mut base_url = env_profile_string(env, ENV_BASE_URL)?;
    let mut model = env_profile_string(env, ENV_MODEL)?;

    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    if !api_key.is_empty() {
        sources.insert("api_key".to_string(), "env".to_string());
        collected_secrets.push(api_key.clone());
    }
    if !base_url.is_empty() {
        sources.insert("base_url".to_string(), "env".to_string());
    }
    if !model.is_empty() {
        sources.insert("model".to_string(), "env".to_string());
    }

    let explicit = env
        .get(ENV_CREDENTIALS_FILE)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    if api_key.is_empty() || base_url.is_empty() || model.is_empty() {
        let candidates = default_credential_candidates(env);
        for candidate in candidates {
            let label = if explicit {
                "显式 credentials.json"
            } else {
                "自动发现 credentials.json"
            };
            let payload = read_profile_file(&candidate, label, explicit)?;
            if let Some(Value::String(raw_key)) = payload.get("api_key") {
                collected_secrets.push(raw_key.trim().to_string());
            }
            let file_key = if api_key.is_empty() {
                profile_string(&payload, "api_key", label)?
            } else {
                String::new()
            };
            let ui_path = candidate.with_file_name("ui.json");
            if !explicit
                && file_key.is_empty()
                && !(!api_key.is_empty() && (!payload.is_empty() || ui_path.is_file()))
            {
                continue;
            }
            if api_key.is_empty() && !file_key.is_empty() {
                api_key = file_key;
                sources.insert(
                    "api_key".to_string(),
                    if explicit {
                        "explicit_file".to_string()
                    } else {
                        "discovered_file".to_string()
                    },
                );
            }
            let ui = if base_url.is_empty() || model.is_empty() {
                read_profile_file(&ui_path, "相邻 ui.json", false)?
            } else {
                Map::new()
            };

            if base_url.is_empty() {
                let stored = profile_string(&payload, "base_url", label)?
                    .trim_end_matches('/')
                    .to_string();
                let desktop = profile_string(&ui, "llm_base_url", "相邻 ui.json")?
                    .trim_end_matches('/')
                    .to_string();
                if !stored.is_empty() && !desktop.is_empty() && stored != desktop {
                    return Err(config_error(
                        "base_url",
                        &format!(
                            "credentials.json 与 ui.json 冲突；请统一配置或设置 {ENV_BASE_URL}。"
                        ),
                    ));
                }
                if !desktop.is_empty() {
                    base_url = desktop;
                    sources.insert("base_url".to_string(), "ui_file".to_string());
                } else if !stored.is_empty() {
                    base_url = stored;
                    sources.insert("base_url".to_string(), "credentials_file".to_string());
                }
            }

            if model.is_empty() {
                let stored = profile_string(&payload, "model", label)?;
                let desktop = profile_string(&ui, "llm_model", "相邻 ui.json")?;
                if !stored.is_empty() && !desktop.is_empty() && stored != desktop {
                    return Err(config_error(
                        "model",
                        &format!(
                            "credentials.json 与 ui.json 冲突；请统一配置或设置 {ENV_MODEL}。"
                        ),
                    ));
                }
                if !desktop.is_empty() {
                    model = desktop;
                    sources.insert("model".to_string(), "ui_file".to_string());
                } else if !stored.is_empty() {
                    model = stored;
                    sources.insert("model".to_string(), "credentials_file".to_string());
                }
            }
            break;
        }
    }

    if api_key.is_empty() {
        return Err(AnalysisError::new(
            ErrorCode::NO_CREDENTIALS,
            "缺少 LLM API Key。请设置 BILIBILI_LLM_API_KEY，或检查 BILIBILI_AGENT_CREDENTIALS 指向的 credentials.json（安装版位于 <安装目录>/user-data/config/credentials.json）。",
        ));
    }

    if !api_key.chars().all(|c| (c as u32) <= 0xFF) {
        return Err(config_error(
            "api_key",
            "无法编码为 HTTP 请求头；请检查是否误填中文说明或损坏字符。",
        ));
    }

    if base_url.is_empty() {
        base_url = DEFAULT_LLM_BASE_URL.to_string();
        sources.insert("base_url".to_string(), "default".to_string());
    }
    if model.is_empty() {
        model = DEFAULT_LLM_MODEL.to_string();
        sources.insert("model".to_string(), "default".to_string());
    }

    let validated_base_url = validate_base_url(&base_url)?;
    let cred_source = if sources.get("api_key").map(String::as_str) == Some("env") {
        "env".to_string()
    } else {
        "file:credentials.json".to_string()
    };

    Ok(ResolvedLlmProfile {
        credentials: ResolvedLlmCredentials {
            api_key,
            base_url: validated_base_url,
            model,
            source: cred_source,
        },
        field_sources: sources,
    })
}

/// Optional read-only `GET /models` connectivity probe (never sends prompts or follows redirects).
pub async fn check_provider(
    base_url: &str,
    api_key: &str,
    timeout_secs: f64,
) -> ProviderDiagnostic {
    let bearer = match HeaderValue::from_str(&format!("Bearer {api_key}")) {
        Ok(val) => val,
        Err(_) => {
            return ProviderDiagnostic::Checked {
                ok: false,
                http_status: None,
                note: None,
                error_code: Some("CONFIG_INVALID".to_string()),
                error: Some("请求配置包含无法编码的字符；请检查 Key 和服务地址。".to_string()),
            };
        }
    };

    let timeout = Duration::from_secs_f64(timeout_secs.clamp(0.05, 60.0));
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return ProviderDiagnostic::Checked {
                ok: false,
                http_status: None,
                note: None,
                error_code: Some("PROVIDER_NETWORK".to_string()),
                error: Some("连接失败；请检查服务地址、网络与 TLS 证书。".to_string()),
            };
        }
    };

    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = match client.get(&url).header(AUTHORIZATION, bearer).send().await {
        Ok(resp) => resp,
        Err(err) if err.is_timeout() => {
            return ProviderDiagnostic::Checked {
                ok: false,
                http_status: None,
                note: None,
                error_code: Some("PROVIDER_TIMEOUT".to_string()),
                error: Some("连接或等待响应超时。".to_string()),
            };
        }
        Err(err) if err.is_builder() => {
            return ProviderDiagnostic::Checked {
                ok: false,
                http_status: None,
                note: None,
                error_code: Some("CONFIG_INVALID".to_string()),
                error: Some("请求配置包含无法编码的字符；请检查 Key 和服务地址。".to_string()),
            };
        }
        Err(_) => {
            return ProviderDiagnostic::Checked {
                ok: false,
                http_status: None,
                note: None,
                error_code: Some("PROVIDER_NETWORK".to_string()),
                error: Some("连接失败；请检查服务地址、网络与 TLS 证书。".to_string()),
            };
        }
    };

    let status = response.status().as_u16();
    // Deliberately drop response without reading body.
    drop(response);

    if (200..300).contains(&status) {
        ProviderDiagnostic::Checked {
            ok: true,
            http_status: Some(status),
            note: Some(
                "GET /models 可访问；未验证所选模型或 chat/completions，未发送分析内容。"
                    .to_string(),
            ),
            error_code: None,
            error: None,
        }
    } else if matches!(status, 401 | 403) {
        ProviderDiagnostic::Checked {
            ok: false,
            http_status: Some(status),
            note: None,
            error_code: Some("PROVIDER_AUTH".to_string()),
            error: Some("服务拒绝鉴权；请检查 Key 与访问权限。".to_string()),
        }
    } else if (300..400).contains(&status) {
        ProviderDiagnostic::Checked {
            ok: false,
            http_status: Some(status),
            note: None,
            error_code: Some("PROVIDER_REDIRECT".to_string()),
            error: Some("未跟随重定向；请直接配置最终服务地址。".to_string()),
        }
    } else {
        ProviderDiagnostic::Checked {
            ok: false,
            http_status: Some(status),
            note: None,
            error_code: Some("PROVIDER_HTTP".to_string()),
            error: Some(
                "模型列表检查失败；部分服务不支持 GET /models，这不等于分析接口不可用。"
                    .to_string(),
            ),
        }
    }
}

/// Run full read-only `doctor` diagnostics (with optional `GET /models` check).
pub async fn diagnose(options: &DiagnoseOptions) -> Result<DoctorReport, AnalysisError> {
    if !options.timeout_secs.is_finite()
        || options.timeout_secs <= 0.0
        || options.timeout_secs > 60.0
    {
        return Err(AnalysisError::new(
            ErrorCode::INVALID_INPUT,
            "timeout must be greater than 0 and at most 60 seconds",
        ));
    }

    let env: BTreeMap<String, String> = match &options.env_override {
        Some(map) => map.clone(),
        None => std::env::vars().collect(),
    };

    let mut secrets: Vec<String> = Vec::new();
    if let Some(env_key) = env.get(ENV_API_KEY) {
        secrets.push(env_key.trim().to_string());
    }
    let cookie_raw = env.get(ENV_COOKIE).map(String::as_str).unwrap_or("");
    for (name, val) in parse_cookie_header(cookie_raw) {
        if COOKIE_SECRET_NAMES.contains(&name.as_str()) {
            secrets.push(val);
        }
    }

    let candidate_bases = match &options.candidate_bases_override {
        Some(bases) => bases.clone(),
        None => default_candidate_bases(&env),
    };
    let runs = inspect_runs_directory(env.get(RUNS_DIR_ENV).map(String::as_str), &candidate_bases);
    let bilibili_login = login_status(cookie_raw);

    let mut ok = runs.writable_hint;
    let mut resolved_profile: Option<ResolvedLlmProfile> = None;

    let profile = match resolve_llm_profile_with_env(&env, &mut secrets) {
        Ok(prof) => {
            let diag = ProfileDiagnostic {
                ok: true,
                credential_source: prof.field_sources.get("api_key").cloned(),
                base_url: Some(prof.credentials.base_url.clone()),
                model: Some(prof.credentials.model.clone()),
                field_sources: Some(prof.field_sources.clone()),
                error_code: None,
                error: None,
            };
            resolved_profile = Some(prof);
            diag
        }
        Err(err) => {
            ok = false;
            ProfileDiagnostic {
                ok: false,
                credential_source: None,
                base_url: None,
                model: None,
                field_sources: None,
                error_code: Some(err.code),
                error: Some(err.message),
            }
        }
    };

    let provider = if options.check_provider {
        if let Some(prof) = &resolved_profile {
            let check = check_provider(
                &prof.credentials.base_url,
                &prof.credentials.api_key,
                options.timeout_secs,
            )
            .await;
            if let ProviderDiagnostic::Checked { ok: prov_ok, .. } = &check {
                ok = ok && *prov_ok;
            }
            check
        } else {
            ProviderDiagnostic::Unchecked { checked: false }
        }
    } else {
        ProviderDiagnostic::Unchecked { checked: false }
    };

    let exact_key = resolved_profile
        .as_ref()
        .map(|p| p.credentials.api_key.as_str());

    // Deduplicate secrets before scrubbing every string in the report.
    let unique_secrets: Vec<String> = secrets
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let scrub = |s: String| scrub_text(&s, &unique_secrets, exact_key);
    let scrub_opt = |opt: Option<String>| opt.map(scrub);

    let scrubbed_profile = ProfileDiagnostic {
        ok: profile.ok,
        credential_source: scrub_opt(profile.credential_source),
        base_url: scrub_opt(profile.base_url),
        model: scrub_opt(profile.model),
        field_sources: profile.field_sources.map(|m| {
            m.into_iter()
                .map(|(k, v)| (k, scrub(v)))
                .collect::<BTreeMap<_, _>>()
        }),
        error_code: scrub_opt(profile.error_code),
        error: scrub_opt(profile.error),
    };

    let scrubbed_provider = match provider {
        ProviderDiagnostic::Unchecked { checked } => ProviderDiagnostic::Unchecked { checked },
        ProviderDiagnostic::Checked {
            ok,
            http_status,
            note,
            error_code,
            error,
        } => ProviderDiagnostic::Checked {
            ok,
            http_status,
            note: scrub_opt(note),
            error_code: scrub_opt(error_code),
            error: scrub_opt(error),
        },
    };

    Ok(DoctorReport {
        ok,
        version: scrub(
            options
                .version
                .clone()
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
        ),
        mcp: McpDiagnostic {
            installed: options.mcp_installed,
            version: scrub_opt(options.mcp_version.clone()),
            note: scrub(
                "MCP 服务需要 bilibili-crawler[mcp]（源码可用 requirements-agent.txt）；普通 CLI 和本诊断不要求安装 SDK。"
                    .to_string(),
            ),
        },
        runs: RunsDirectoryDiagnostic {
            path: scrub(runs.path),
            writable_hint: runs.writable_hint,
            check: scrub(runs.check),
            note: scrub(runs.note),
        },
        bilibili_login: BilibiliLoginDiagnostic {
            configured: bilibili_login.configured,
            has_sessdata: bilibili_login.has_sessdata,
            names: bilibili_login.names.into_iter().map(scrub).collect(),
            source: scrub(bilibili_login.source),
            note: scrub(bilibili_login.note),
        },
        profile: scrubbed_profile,
        provider: scrubbed_provider,
    })
}
