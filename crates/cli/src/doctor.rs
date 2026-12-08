//! Strictly read-only `doctor` diagnostics and ASCII-safe JSON formatting.
//!
//! Guarantees:
//! - Never instantiates `RunStore::new()`, never creates directories, never runs write probes,
//!   and never migrates legacy output directories.
//! - Uses `bilibili_crawler_core::credentials::resolve_llm_profile()` and
//!   `bilibili_crawler_core::paths::candidate_bases()` so diagnostic results match runtime resolution.
//! - Scrubs both long registered secrets and exact short API keys from every string value
//!   without altering JSON object keys.
//! - Formats output with `\uXXXX` ASCII escapes (`ensure_ascii=True` parity) for legacy Windows GBK consoles.

use std::env;

use bilibili_crawler_analysis::diagnostics::{
    check_provider, inspect_runs_directory, login_status, ProviderDiagnostic,
};
use bilibili_crawler_core::credentials::{
    register_env_secrets, resolve_llm_profile, scrub, ENV_COOKIE, REDACTED,
};
use bilibili_crawler_core::paths::{candidate_bases, RUNS_DIR_ENV};
use serde_json::{json, Map, Value};

use crate::VERSION;

/// Validate `doctor --timeout` (`0 < timeout <= 60`, finite).
pub fn validate_timeout(timeout: f64) -> Result<f64, Value> {
    if !timeout.is_finite() || timeout <= 0.0 || timeout > 60.0 {
        return Err(json!({
            "ok": false,
            "error_code": "INVALID_INPUT",
            "error": "--timeout 必须大于 0 且不超过 60 秒。",
        }));
    }
    Ok(timeout)
}

/// Recursively scrub string values (never object keys) with registered secrets and exact API key.
fn scrub_diagnostic_values(value: &Value, exact_api_key: Option<&str>) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), scrub_diagnostic_values(v, exact_api_key));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| scrub_diagnostic_values(v, exact_api_key))
                .collect(),
        ),
        Value::String(text) => {
            let mut rendered = scrub(text);
            if let Some(key) = exact_api_key {
                if !key.is_empty() && rendered.contains(key) {
                    rendered = rendered.replace(key, REDACTED);
                }
            }
            Value::String(rendered)
        }
        other => other.clone(),
    }
}

/// Run read-only diagnostics matching `bilibili_crawler/service/diagnostics.py`.
///
/// Never creates directories, writes probe files, migrates legacy data, or sends LLM prompts.
pub async fn run_doctor(check_provider_flag: bool, timeout: f64) -> Value {
    if let Err(err_payload) = validate_timeout(timeout) {
        return err_payload;
    }

    register_env_secrets();

    let runs_override = env::var(RUNS_DIR_ENV).ok();
    let bases = candidate_bases();
    let runs = inspect_runs_directory(runs_override.as_deref(), &bases);

    let cookie_raw = env::var(ENV_COOKIE).unwrap_or_default();
    let bilibili_login = login_status(&cookie_raw);

    let mut ok = runs.writable_hint;
    let mut exact_key: Option<String> = None;

    let (profile_json, resolved_profile) = match resolve_llm_profile() {
        Ok(prof) => {
            exact_key = Some(prof.credentials.api_key.clone());
            let mut map = match prof.diagnostic_fields() {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            map.insert("ok".to_string(), Value::Bool(true));
            (Value::Object(map), Some(prof))
        }
        Err(err) => {
            ok = false;
            (
                json!({
                    "ok": false,
                    "error_code": err.code.as_str(),
                    "error": scrub(&err.message),
                }),
                None,
            )
        }
    };

    let provider_json = if check_provider_flag {
        if let Some(ref prof) = resolved_profile {
            let result = check_provider(
                &prof.credentials.base_url,
                &prof.credentials.api_key,
                timeout,
            )
            .await;
            if let ProviderDiagnostic::Checked { ok: prov_ok, .. } = &result {
                ok = ok && *prov_ok;
            }
            serde_json::to_value(result).unwrap_or_else(|_| json!({"checked": false}))
        } else {
            json!({"checked": false})
        }
    } else {
        json!({"checked": false})
    };

    let payload = json!({
        "ok": ok,
        "version": VERSION,
        "mcp": {
            "installed": true,
            "version": VERSION,
            "note": "内置原生 Rust MCP stdio 服务器；无需安装 Python 或额外 SDK。",
        },
        "runs": serde_json::to_value(&runs).unwrap_or(Value::Null),
        "bilibili_login": serde_json::to_value(&bilibili_login).unwrap_or(Value::Null),
        "profile": profile_json,
        "provider": provider_json,
    });

    scrub_diagnostic_values(&payload, exact_key.as_deref())
}

/// Serialize `value` as pretty-printed JSON with all non-ASCII characters escaped as `\uXXXX`.
///
/// Equivalent to Python's `json.dumps(payload, ensure_ascii=True, indent=2)`.
pub fn to_pretty_json_ascii_safe(value: &Value) -> String {
    let raw = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string());
    escape_non_ascii_json(&raw)
}

fn escape_non_ascii_json(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let code = ch as u32;
        if code <= 0x7F {
            out.push(ch);
        } else if code <= 0xFFFF {
            use std::fmt::Write;
            let _ = write!(out, "\\u{code:04x}");
        } else {
            use std::fmt::Write;
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_safe_json_escapes_cjk_and_surrogate_pairs_roundtrip() {
        let val = json!({
            "ok": true,
            "model": "中文模型",
            "emoji": "🚀",
            "ascii": "plain-123"
        });
        let encoded = to_pretty_json_ascii_safe(&val);
        assert!(encoded.is_ascii(), "encoded must be pure ASCII: {encoded}");
        assert!(encoded.contains("\\u4e2d\\u6587"));
        assert!(encoded.contains("\\ud83d\\ude80"));
        let decoded: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, val);
    }

    #[test]
    fn short_key_scrub_preserves_json_schema_keys() {
        let val = json!({
            "ok": true,
            "profile": {
                "ok": true,
                "model": "model-ok",
            }
        });
        let scrubbed = scrub_diagnostic_values(&val, Some("ok"));
        assert_eq!(scrubbed["ok"], Value::Bool(true));
        assert_eq!(scrubbed["profile"]["ok"], Value::Bool(true));
        assert_eq!(scrubbed["profile"]["model"], Value::String("model-***".to_string()));
    }
}
