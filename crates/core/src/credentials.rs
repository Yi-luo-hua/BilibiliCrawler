//! LLM credential and Bilibili cookie resolution plus global secret scrubbing.

use crate::models::{ErrorCode, ServiceError, DEFAULT_LLM_BASE_URL, DEFAULT_LLM_MODEL};
use crate::paths::{detect_repo_root, expand_user, user_config_dir};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};
use url::Url;

pub const ENV_API_KEY: &str = "BILIBILI_LLM_API_KEY";
pub const ENV_BASE_URL: &str = "BILIBILI_LLM_BASE_URL";
pub const ENV_MODEL: &str = "BILIBILI_LLM_MODEL";
pub const ENV_CREDENTIALS_FILE: &str = "BILIBILI_AGENT_CREDENTIALS";
pub const ENV_COOKIE: &str = "BILIBILI_COOKIE";
pub const ENV_DOUYIN_COOKIE: &str = "DOUYIN_COOKIE";

pub const PRODUCT_NAME: &str = "BilibiliCrawler";
pub const REDACTED: &str = "***";

/// Session-bearing cookie names whose values must be scrubbed from logs/manifests.
pub const COOKIE_SECRET_NAMES: &[&str] = &[
    "SESSDATA",
    "bili_jct",
    "sid",
    "sessionid",
    "sessionid_ss",
    "ttwid",
    "passport_csrf_token",
    "odin_tt",
];

static KNOWN_SECRETS: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Register a secret string so [`scrub`] redacts it before it reaches logs or manifests.
pub fn register_secret(value: &str) {
    let trimmed = value.trim();
    // Short values would scrub harmless substrings out of unrelated messages.
    if trimmed.chars().count() >= 8 {
        if let Ok(mut guard) = KNOWN_SECRETS.write() {
            guard.insert(trimmed.to_string());
        }
    }
}

/// Register the session-bearing values (`SESSDATA`, `bili_jct`, `sid`) inside a Cookie header.
pub fn register_cookie_secrets(cookie: &str) {
    for (name, value) in parse_cookie_header(cookie) {
        if COOKIE_SECRET_NAMES.contains(&name.as_str()) {
            register_secret(&value);
        }
    }
}

/// Register secrets currently visible in environment variables.
pub fn register_env_secrets() {
    if let Ok(api_key) = env::var(ENV_API_KEY) {
        register_secret(&api_key);
    }
    if let Ok(cookie) = env::var(ENV_COOKIE) {
        register_cookie_secrets(&cookie);
    }
    if let Ok(douyin_cookie) = env::var(ENV_DOUYIN_COOKIE) {
        register_cookie_secrets(&douyin_cookie);
    }
}

/// Replace any registered credential occurring in `text` with [`REDACTED`].
pub fn scrub(text: &str) -> String {
    register_env_secrets();
    if text.is_empty() {
        return String::new();
    }
    let mut secrets: Vec<String> = match KNOWN_SECRETS.read() {
        Ok(guard) => guard.iter().cloned().collect(),
        Err(_) => return text.to_string(),
    };
    if secrets.is_empty() {
        return text.to_string();
    }
    // Replace longer secrets first so overlapping substrings don't leak trailing bytes.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut rendered = text.to_string();
    for secret in secrets {
        if rendered.contains(&secret) {
            rendered = rendered.replace(&secret, REDACTED);
        }
    }
    rendered
}

/// Recursively scrub registered secrets from all strings and object keys in a JSON value.
pub fn scrub_json_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(scrub(s)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_json_value).collect()),
        Value::Object(map) => {
            let mut clean = Map::with_capacity(map.len());
            for (k, v) in map {
                clean.insert(scrub(k), scrub_json_value(v));
            }
            Value::Object(clean)
        }
        other => other.clone(),
    }
}

/// Parse a `k=v; k=v` cookie header, preserving `=` characters inside values.
pub fn parse_cookie_header(cookie: &str) -> BTreeMap<String, String> {
    let mut pairs = BTreeMap::new();
    for chunk in cookie.split(';') {
        if let Some((raw_name, raw_value)) = chunk.trim().split_once('=') {
            let name = raw_name.trim();
            if !name.is_empty() {
                pairs.insert(name.to_string(), raw_value.trim().to_string());
            }
        }
    }
    pairs
}

/// Resolve the Bilibili cookie header: explicit flag wins over `BILIBILI_COOKIE`.
pub fn resolve_bilibili_cookie(explicit: &str) -> String {
    let explicit_trimmed = explicit.trim();
    let cookie = if !explicit_trimmed.is_empty() {
        explicit_trimmed.to_string()
    } else {
        env::var(ENV_COOKIE)
            .ok()
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    if !cookie.is_empty() {
        register_cookie_secrets(&cookie);
    }
    cookie
}

/// Resolve the Douyin cookie header: explicit flag wins over `DOUYIN_COOKIE`.
pub fn resolve_douyin_cookie(explicit: &str) -> String {
    let explicit_trimmed = explicit.trim();
    let cookie = if !explicit_trimmed.is_empty() {
        explicit_trimmed.to_string()
    } else {
        env::var(ENV_DOUYIN_COOKIE)
            .ok()
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    if !cookie.is_empty() {
        register_cookie_secrets(&cookie);
    }
    cookie
}

/// Non-secret diagnostic summary of a Bilibili cookie string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieStatus {
    pub configured: bool,
    pub has_sessdata: bool,
    pub names: Vec<String>,
}

/// Describe a cookie for diagnostics without revealing any of its values.
pub fn cookie_status(cookie: &str) -> CookieStatus {
    let pairs = parse_cookie_header(cookie);
    let has_sessdata = pairs
        .get("SESSDATA")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let names = pairs.keys().cloned().collect();
    CookieStatus {
        configured: !cookie.trim().is_empty(),
        has_sessdata,
        names,
    }
}

/// LLM API key plus endpoint settings. `Debug` and `Display` always redact `api_key`.
#[derive(Clone, PartialEq, Eq)]
pub struct LlmCredentials {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub source: String,
}

impl LlmCredentials {
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        let api_key = api_key.into();
        register_secret(&api_key);
        Self {
            api_key,
            base_url: base_url.into(),
            model: model.into(),
            source: source.into(),
        }
    }

    fn safe_field(&self, value: &str) -> String {
        let scrubbed = scrub(value);
        if self.api_key.is_empty() {
            scrubbed
        } else {
            scrubbed.replace(&self.api_key, REDACTED)
        }
    }

    /// Build credentials from an RPC-shaped `{api_key, base_url, model}` JSON object.
    pub fn from_config(config: &Value, source: &str) -> Result<Self, ServiceError> {
        let map = config.as_object().ok_or_else(|| {
            ServiceError::new(ErrorCode::InvalidInput, "llm_config must be a JSON object")
        })?;
        let get_str = |key: &str| -> String {
            match map.get(key) {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string().trim().to_string(),
            }
        };
        Ok(Self::new(
            get_str("api_key"),
            get_str("base_url"),
            get_str("model"),
            source,
        ))
    }

    /// Serialize into `{api_key, base_url, model}` matching Python `to_llm_config`.
    pub fn to_llm_config(&self) -> Value {
        json!({
            "api_key": self.api_key,
            "base_url": self.base_url,
            "model": self.model,
        })
    }
}

impl fmt::Debug for LlmCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "LlmCredentials(api_key='***', base_url={:?}, model={:?}, source={:?})",
            self.safe_field(&self.base_url),
            self.safe_field(&self.model),
            self.safe_field(&self.source),
        )
    }
}

impl fmt::Display for LlmCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Resolved credentials and non-secret field provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmProfile {
    pub credentials: LlmCredentials,
    pub field_sources: BTreeMap<String, String>,
}

impl LlmProfile {
    /// Non-secret diagnostic fields safe to serialize into doctor/status output.
    pub fn diagnostic_fields(&self) -> Value {
        let credential_source = self
            .field_sources
            .get("api_key")
            .cloned()
            .unwrap_or_default();
        json!({
            "credential_source": credential_source,
            "base_url": self.credentials.safe_field(&self.credentials.base_url),
            "model": self.credentials.safe_field(&self.credentials.model),
            "field_sources": self.field_sources,
        })
    }
}

fn config_error(location: &str, detail: &str) -> ServiceError {
    ServiceError::new(
        ErrorCode::ConfigInvalid,
        format!("LLM 配置错误（{location}）：{detail}"),
    )
}

/// JSON value deserializer that fails closed on duplicate object keys at any nesting depth.
struct UniqueJsonValue(Value);

impl<'de> Deserialize<'de> for UniqueJsonValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct UniqueVisitor;

        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueJsonValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any valid JSON value with unique object keys")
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
                Ok(UniqueJsonValue(
                    serde_json::Number::from_f64(v)
                        .map(Value::Number)
                        .unwrap_or(Value::Null),
                ))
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
                A: SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element::<UniqueJsonValue>()? {
                    items.push(elem.0);
                }
                Ok(UniqueJsonValue(Value::Array(items)))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut obj = Map::new();
                while let Some((key, val)) = map.next_entry::<String, UniqueJsonValue>()? {
                    if obj.contains_key(&key) {
                        return Err(de::Error::custom("duplicate JSON field"));
                    }
                    obj.insert(key, val.0);
                }
                Ok(UniqueJsonValue(Value::Object(obj)))
            }
        }

        deserializer.deserialize_any(UniqueVisitor)
    }
}

fn read_profile_file(
    path: &Path,
    label: &str,
    required: bool,
) -> Result<Map<String, Value>, ServiceError> {
    let raw_bytes = match fs::read(path) {
        Ok(bytes) => bytes,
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
    let text = std::str::from_utf8(&raw_bytes).map_err(|_| {
        config_error(label, "无法读取 UTF-8 文件；请检查文件权限与编码。")
    })?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let parsed: UniqueJsonValue = serde_json::from_str(text).map_err(|_| {
        config_error(label, "JSON 损坏或存在重复字段；请修正配置。")
    })?;
    match parsed.0 {
        Value::Object(map) => Ok(map),
        _ => Err(config_error(label, "顶层必须是 JSON 对象。")),
    }
}

fn check_clean_string(value: &str, field: &str, label: &str) -> Result<String, ServiceError> {
    if value.chars().any(|c| (c as u32) < 32 || (c as u32) == 127) {
        return Err(config_error(label, &format!("{field} 不得包含控制字符。")));
    }
    Ok(value.trim().to_string())
}

fn profile_string(
    payload: &Map<String, Value>,
    field: &str,
    label: &str,
) -> Result<String, ServiceError> {
    match payload.get(field) {
        None => Ok(String::new()),
        Some(Value::String(s)) => check_clean_string(s, field, label),
        Some(_) => Err(config_error(label, &format!("{field} 必须是字符串。"))),
    }
}

/// Validate that a base URL is a clean HTTP(S) URL without userinfo, query, fragment, or whitespace.
pub fn validate_base_url(value: &str) -> Result<String, ServiceError> {
    let invalid = || {
        config_error(
            "base_url",
            "请使用完整 HTTP(S) 地址，不要在地址中放用户名、密码、查询参数或片段。",
        )
    };
    if value.chars().any(char::is_whitespace) {
        return Err(invalid());
    }
    let parsed = Url::parse(value).map_err(|_| invalid())?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(invalid());
    }
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(invalid());
    }
    // Reject even an empty `@` authority marker such as `https://@example.com/v1`.
    if let Some(after_scheme) = value.split_once("://").map(|(_, rest)| rest) {
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('@') {
            return Err(invalid());
        }
    }
    Ok(value.trim_end_matches('/').to_string())
}

fn installed_credential_paths() -> Vec<PathBuf> {
    let rel = Path::new("user-data")
        .join("config")
        .join("credentials.json");
    let mut paths = Vec::new();
    for var in ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)"] {
        if let Ok(root) = env::var(var) {
            let trimmed = root.trim();
            if !trimmed.is_empty() {
                paths.push(Path::new(trimmed).join(PRODUCT_NAME).join(&rel));
            }
        }
    }
    paths
}

/// Ordered candidate `credentials.json` paths matching desktop installer discovery order.
pub fn credential_file_candidates() -> Result<Vec<PathBuf>, ServiceError> {
    if let Ok(explicit) = env::var(ENV_CREDENTIALS_FILE) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(vec![expand_user(trimmed)]);
        }
    }
    let mut candidates = Vec::new();
    if let Some(repo_root) = detect_repo_root() {
        candidates.push(
            repo_root
                .join(".install-test")
                .join("user-data")
                .join("config")
                .join("credentials.json"),
        );
        candidates.extend(installed_credential_paths());
        candidates.push(user_config_dir().join("credentials.json"));
    } else {
        candidates.push(user_config_dir().join("credentials.json"));
        candidates.extend(installed_credential_paths());
    }
    Ok(candidates)
}

/// Resolve credentials using caller-provided environment lookup and optional candidate list.
pub fn resolve_llm_profile_with<F>(
    env_get: F,
    candidates_override: Option<&[PathBuf]>,
) -> Result<LlmProfile, ServiceError>
where
    F: Fn(&str) -> Option<String>,
{
    let env_vars = [
        ("api_key", ENV_API_KEY),
        ("base_url", ENV_BASE_URL),
        ("model", ENV_MODEL),
    ];

    let mut api_key = String::new();
    let mut base_url = String::new();
    let mut model = String::new();
    let mut sources: BTreeMap<String, String> = BTreeMap::new();

    for (field, var_name) in env_vars {
        let raw = env_get(var_name).unwrap_or_default();
        if !raw.trim().is_empty() {
            let cleaned = check_clean_string(&raw, var_name, "环境变量")?;
            match field {
                "api_key" => api_key = cleaned,
                "base_url" => base_url = cleaned,
                "model" => model = cleaned,
                _ => {}
            }
            sources.insert(field.to_string(), "env".to_string());
        }
    }
    register_secret(&api_key);

    let explicit_env = env_get(ENV_CREDENTIALS_FILE)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let explicit = !explicit_env.is_empty();

    if api_key.is_empty() || base_url.is_empty() || model.is_empty() {
        let candidates: Vec<PathBuf> = if let Some(slice) = candidates_override {
            slice.to_vec()
        } else if explicit {
            vec![expand_user(&explicit_env)]
        } else {
            credential_file_candidates()?
        };

        for candidate in candidates {
            let label = if explicit {
                "显式 credentials.json"
            } else {
                "自动发现 credentials.json"
            };
            let payload = read_profile_file(&candidate, label, explicit)?;
            if let Some(Value::String(raw_key)) = payload.get("api_key") {
                register_secret(raw_key);
            }
            let file_key = if api_key.is_empty() {
                profile_string(&payload, "api_key", label)?
            } else {
                payload
                    .get("api_key")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let ui_path = candidate.with_file_name("ui.json");
            let has_profile_presence = !payload.is_empty() || ui_path.is_file();
            let env_key_has_profile = !api_key.is_empty() && has_profile_presence;
            if !explicit && file_key.is_empty() && !env_key_has_profile {
                continue;
            }
            if api_key.is_empty() && !file_key.is_empty() {
                api_key = file_key;
                sources.insert(
                    "api_key".to_string(),
                    if explicit {
                        "explicit_file"
                    } else {
                        "discovered_file"
                    }
                    .to_string(),
                );
            }
            let ui = if base_url.is_empty() || model.is_empty() {
                read_profile_file(&ui_path, "相邻 ui.json", false)?
            } else {
                Map::new()
            };

            // base_url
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
                        &format!("credentials.json 与 ui.json 冲突；请统一配置或设置 {ENV_BASE_URL}。"),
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

            // model
            if model.is_empty() {
                let stored = profile_string(&payload, "model", label)?;
                let desktop = profile_string(&ui, "llm_model", "相邻 ui.json")?;
                if !stored.is_empty() && !desktop.is_empty() && stored != desktop {
                    return Err(config_error(
                        "model",
                        &format!("credentials.json 与 ui.json 冲突；请统一配置或设置 {ENV_MODEL}。"),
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
            // Never mix endpoint/model from another installation.
            break;
        }
    }

    if api_key.is_empty() {
        return Err(ServiceError::new(
            ErrorCode::NoCredentials,
            "缺少 LLM API Key。请设置 BILIBILI_LLM_API_KEY，或检查 BILIBILI_AGENT_CREDENTIALS 指向的 credentials.json（安装版位于 <安装目录>/user-data/config/credentials.json）。",
        ));
    }
    if api_key.chars().any(|c| (c as u32) > 0xFF) {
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

    base_url = validate_base_url(&base_url)?;
    let cred_source = if sources.get("api_key").map(String::as_str) == Some("env") {
        "env"
    } else {
        "file:credentials.json"
    };
    let credentials = LlmCredentials::new(api_key, base_url, model, cred_source);
    Ok(LlmProfile {
        credentials,
        field_sources: sources,
    })
}

/// Resolve LLM profile using process environment and platform discovery candidates.
pub fn resolve_llm_profile() -> Result<LlmProfile, ServiceError> {
    resolve_llm_profile_with(|name| env::var(name).ok(), None)
}

/// Shared resolver for CLI/MCP; desktop request credentials remain explicit.
pub fn resolve_llm_credentials() -> Result<LlmCredentials, ServiceError> {
    resolve_llm_profile().map(|profile| profile.credentials)
}

/// Return true if valid LLM credentials can be resolved.
pub fn has_llm_credentials() -> bool {
    resolve_llm_credentials().is_ok()
}
