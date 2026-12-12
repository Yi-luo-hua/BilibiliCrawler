//! Same-origin WebView2 JS fetch bridge using `eval` + `eval_with_callback`.
//!
//! Uses `window.__bc_bridge[reqId]` with raw `await resp.text()` (never `JSON.parse` in JS)
//! so 19-digit snowflake IDs are never truncated to IEEE-754 doubles, avoiding `wry` IPC collisions
//! (`window.chrome.webview.postMessage`), loopback HTTP servers, or navigation URL hacks.

use std::sync::Mutex;
use std::time::Duration;

use bilibili_crawler_core::CancelToken;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Url, WebviewWindow};

use super::{DouyinBridgeError, SessionInner};

pub const DEFAULT_BRIDGE_EVAL_TIMEOUT: Duration = Duration::from_secs(4);
pub const DEFAULT_BRIDGE_FETCH_TIMEOUT: Duration = Duration::from_secs(25);
pub const DEFAULT_BRIDGE_POLL_INTERVAL: Duration = Duration::from_millis(40);
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Decoded state of `window.__bc_bridge[reqId]` returned by `eval_with_callback`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgePollEnvelope {
    Pending,
    Missing,
    Completed { status: u16, text: String },
    Failed(String),
}

/// Lightweight DOM/page state snapshot collected inside the Douyin WebView2 window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomStatusProbe {
    #[serde(default)]
    pub ready_state: String,
    #[serde(default)]
    pub href: String,
    #[serde(default)]
    pub has_captcha: bool,
    #[serde(default)]
    pub has_login_prompt: bool,
    #[serde(default)]
    pub has_user_signals: bool,
}

/// Validate that `path_and_query` is strictly a relative same-origin path starting with `/`.
pub fn validate_same_origin_path_and_query(
    path_and_query: &str,
) -> Result<(), DouyinBridgeError> {
    if path_and_query.is_empty()
        || !path_and_query.starts_with('/')
        || path_and_query.starts_with("//")
        || path_and_query.contains('\\')
        || path_and_query.chars().any(|ch| ch.is_ascii_control())
    {
        return Err(DouyinBridgeError::PayloadInvalid(format!(
            "invalid same-origin path_and_query: {path_and_query:?}"
        )));
    }
    let joined = format!("https://www.douyin.com{path_and_query}");
    let parsed = Url::parse(&joined).map_err(|err| {
        DouyinBridgeError::PayloadInvalid(format!("invalid same-origin path_and_query: {err}"))
    })?;
    if parsed.scheme() != "https"
        || parsed.port_or_known_default() != Some(443)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str() != Some("www.douyin.com")
    {
        return Err(DouyinBridgeError::PayloadInvalid(
            "path_and_query escapes same-origin host".into(),
        ));
    }
    Ok(())
}

/// Build the JS snippet that starts an in-page `fetch(path_and_query, { credentials: "include" })`
/// and stores `{ done, status, text, error }` under `window.__bc_bridge[reqId]` using raw `resp.text()`.
pub fn build_fetch_start_script(
    req_id: &str,
    path_and_query: &str,
) -> Result<String, DouyinBridgeError> {
    validate_same_origin_path_and_query(path_and_query)?;
    let req_id_json = serde_json::to_string(req_id)
        .map_err(|err| DouyinBridgeError::PayloadInvalid(err.to_string()))?;
    let url_json = serde_json::to_string(path_and_query)
        .map_err(|err| DouyinBridgeError::PayloadInvalid(err.to_string()))?;

    Ok(format!(
        r#"(function() {{
  try {{
    var root = window.__bc_bridge || (window.__bc_bridge = Object.create(null));
    var id = {req_id_json};
    var url = {url_json};
    root[id] = {{ done: false, status: 0, text: "", error: null }};
    fetch(url, {{ credentials: "include" }})
      .then(async function(resp) {{
        var text = await resp.text();
        if (window.__bc_bridge && window.__bc_bridge[id]) {{
          window.__bc_bridge[id] = {{
            done: true,
            status: resp.status,
            text: text,
            error: null
          }};
        }}
      }})
      .catch(function(err) {{
        if (window.__bc_bridge && window.__bc_bridge[id]) {{
          window.__bc_bridge[id] = {{
            done: true,
            status: 0,
            text: "",
            error: String(err && err.message ? err.message : err)
          }};
        }}
      }});
  }} catch (e) {{}}
}})();"#
    ))
}

/// Build the JS expression polled via `eval_with_callback` to harvest & clean up `window.__bc_bridge[reqId]`.
pub fn build_fetch_poll_script(req_id: &str) -> Result<String, DouyinBridgeError> {
    let req_id_json = serde_json::to_string(req_id)
        .map_err(|err| DouyinBridgeError::PayloadInvalid(err.to_string()))?;

    Ok(format!(
        r#"(function() {{
  try {{
    var root = window.__bc_bridge;
    var id = {req_id_json};
    if (!root || !Object.prototype.hasOwnProperty.call(root, id)) {{
      return {{ missing: true }};
    }}
    var entry = root[id];
    if (!entry) {{
      return {{ missing: true }};
    }}
    if (!entry.done) {{
      return {{ done: false }};
    }}
    delete root[id];
    return {{
      done: true,
      status: Number(entry.status || 0),
      text: typeof entry.text === "string" ? entry.text : "",
      error: entry.error ? String(entry.error) : null
    }};
  }} catch (e) {{
    return {{
      done: true,
      status: 0,
      text: "",
      error: String(e && e.message ? e.message : e)
    }};
  }}
}})()"#
    ))
}

/// Build a best-effort JS cleanup snippet for `window.__bc_bridge[reqId]` on cancel/timeout.
pub fn build_fetch_cleanup_script(req_id: &str) -> Result<String, DouyinBridgeError> {
    let req_id_json = serde_json::to_string(req_id)
        .map_err(|err| DouyinBridgeError::PayloadInvalid(err.to_string()))?;
    Ok(format!(
        "(function(){{try{{if(window.__bc_bridge){{delete window.__bc_bridge[{req_id_json}];}}}}catch(e){{}}}})();"
    ))
}

/// Build the lightweight DOM probe script used to inspect login/captcha state in WebView2.
pub fn build_status_probe_script() -> &'static str {
    r##"(function() {
  try {
    var hasVisible = function(sel) {
      var nodes = document.querySelectorAll(sel);
      for (var i = 0; i < nodes.length; i++) {
        var el = nodes[i];
        var rect = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
        var style = window.getComputedStyle ? window.getComputedStyle(el) : null;
        var visible = (!style || (style.display !== "none" && style.visibility !== "hidden"))
          && (!rect || (rect.width > 0 && rect.height > 0));
        if (visible) return true;
      }
      return false;
    };
    var hasCaptcha = hasVisible(
      "#captcha_container, .captcha_verify_container, [class*='captcha-verify'], [id*='verify-bar'], iframe[src*='verify.snssdk.com'], iframe[src*='rmc.bytedance.com']"
    );
    var hasLoginPrompt = hasVisible(
      "#login-pannel, [class*='login-guide'], [class*='login-modal'], [data-e2e='login-guide']"
    );
    var hasUserSignals = Boolean(
      document.querySelector("[data-e2e='user-info'], [data-e2e='header-avatar'], [class*='avatar-link']")
    );
    return {
      ready_state: String(document.readyState || ""),
      href: String(window.location && window.location.href ? window.location.href : ""),
      has_captcha: Boolean(hasCaptcha),
      has_login_prompt: Boolean(hasLoginPrompt),
      has_user_signals: Boolean(hasUserSignals)
    };
  } catch (e) {
    return {
      ready_state: "",
      href: "",
      has_captcha: false,
      has_login_prompt: false,
      has_user_signals: false
    };
  }
})()"##
}

fn parse_callback_json_value(raw: &str) -> Result<Value, DouyinBridgeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DouyinBridgeError::EvalFailed(
            "empty eval callback result".into(),
        ));
    }
    if trimmed == "null" {
        return Err(DouyinBridgeError::PayloadInvalid(
            "unexpected null eval payload".into(),
        ));
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| DouyinBridgeError::PayloadInvalid(format!("invalid JSON envelope: {err}")))?;
    match value {
        Value::String(inner) => serde_json::from_str(&inner).map_err(|err| {
            DouyinBridgeError::PayloadInvalid(format!("invalid nested JSON envelope: {err}"))
        }),
        other => Ok(other),
    }
}

/// Decode the JSON string produced by WebView2 `ExecuteScriptWithResult` for `build_fetch_poll_script`.
pub fn decode_bridge_poll_payload(raw: &str) -> Result<BridgePollEnvelope, DouyinBridgeError> {
    let value = parse_callback_json_value(raw)?;
    let obj = value.as_object().ok_or_else(|| {
        DouyinBridgeError::PayloadInvalid("bridge poll payload must be a JSON object".into())
    })?;

    if obj.get("missing").and_then(Value::as_bool) == Some(true) {
        return Ok(BridgePollEnvelope::Missing);
    }

    match obj.get("done").and_then(Value::as_bool) {
        Some(false) => return Ok(BridgePollEnvelope::Pending),
        Some(true) => {}
        None => {
            return Err(DouyinBridgeError::PayloadInvalid(
                "bridge poll payload missing boolean `done`".into(),
            ))
        }
    }

    if let Some(err_msg) = obj
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(BridgePollEnvelope::Failed(err_msg.to_string()));
    }

    let status_u64 = obj.get("status").and_then(Value::as_u64).ok_or_else(|| {
        DouyinBridgeError::PayloadInvalid("completed bridge payload missing numeric `status`".into())
    })?;
    let status = u16::try_from(status_u64).ok().filter(|&s| (100..=599).contains(&s)).ok_or_else(|| {
        DouyinBridgeError::PayloadInvalid(format!("invalid HTTP status in bridge payload: {status_u64}"))
    })?;

    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DouyinBridgeError::PayloadInvalid("completed bridge payload missing string `text`".into())
        })?
        .to_string();

    Ok(BridgePollEnvelope::Completed { status, text })
}

/// Decode the JSON string produced by WebView2 `ExecuteScriptWithResult` for `build_status_probe_script`.
pub fn decode_dom_status_probe(raw: &str) -> Result<DomStatusProbe, DouyinBridgeError> {
    let value = parse_callback_json_value(raw)?;
    serde_json::from_value(value)
        .map_err(|err| DouyinBridgeError::PayloadInvalid(format!("invalid status probe: {err}")))
}

/// Evaluate a JS expression using `eval_with_callback` and await its JSON string result with
/// bounded timeout, generation guard, window-close awareness, and `CancelToken` cancellation.
pub(crate) async fn eval_with_callback_async(
    win: &WebviewWindow,
    script: String,
    timeout: Duration,
    expected_gen: u64,
    inner: &SessionInner,
    cancel: &CancelToken,
) -> Result<String, DouyinBridgeError> {
    if cancel.is_cancelled() {
        return Err(DouyinBridgeError::Cancelled);
    }
    if !inner.is_window_open() {
        return Err(DouyinBridgeError::WindowClosed);
    }
    if inner.generation() != expected_gen {
        return Err(DouyinBridgeError::NavigationChanged);
    }

    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let tx_slot = Mutex::new(Some(tx));
    win.eval_with_callback(script, move |result| {
        if let Ok(mut guard) = tx_slot.lock() {
            if let Some(sender) = guard.take() {
                let _ = sender.send(result);
            }
        }
    })
    .map_err(|err| DouyinBridgeError::EvalFailed(err.to_string()))?;

    await_eval_outcome(rx, timeout, expected_gen, inner, cancel).await
}

async fn await_eval_outcome(
    rx: tokio::sync::oneshot::Receiver<String>,
    timeout: Duration,
    expected_gen: u64,
    inner: &SessionInner,
    cancel: &CancelToken,
) -> Result<String, DouyinBridgeError> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    tokio::pin!(rx);

    loop {
        if cancel.is_cancelled() {
            return Err(DouyinBridgeError::Cancelled);
        }
        if !inner.is_window_open() {
            return Err(DouyinBridgeError::WindowClosed);
        }
        if inner.generation() != expected_gen {
            return Err(DouyinBridgeError::NavigationChanged);
        }

        let notified = inner.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if !inner.is_window_open() {
            return Err(DouyinBridgeError::WindowClosed);
        }
        if inner.generation() != expected_gen {
            return Err(DouyinBridgeError::NavigationChanged);
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DouyinBridgeError::Cancelled),
            res = &mut rx => {
                if !inner.is_window_open() {
                    return Err(DouyinBridgeError::WindowClosed);
                }
                if inner.generation() != expected_gen {
                    return Err(DouyinBridgeError::NavigationChanged);
                }
                return res.map_err(|_| DouyinBridgeError::EvalFailed("eval callback dropped".into()));
            }
            _ = notified => {}
            _ = &mut deadline => return Err(DouyinBridgeError::Timeout),
        }
    }
}

/// Sleep for `delay` while waking immediately on `CancelToken`, window closure, or generation change.
async fn wait_poll_slice(
    delay: Duration,
    expected_gen: u64,
    inner: &SessionInner,
    cancel: &CancelToken,
) -> Result<(), DouyinBridgeError> {
    if cancel.is_cancelled() {
        return Err(DouyinBridgeError::Cancelled);
    }
    if !inner.is_window_open() {
        return Err(DouyinBridgeError::WindowClosed);
    }
    if inner.generation() != expected_gen {
        return Err(DouyinBridgeError::NavigationChanged);
    }

    let notified = inner.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    if !inner.is_window_open() {
        return Err(DouyinBridgeError::WindowClosed);
    }
    if inner.generation() != expected_gen {
        return Err(DouyinBridgeError::NavigationChanged);
    }

    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(DouyinBridgeError::Cancelled),
        _ = notified => {
            if !inner.is_window_open() {
                Err(DouyinBridgeError::WindowClosed)
            } else if inner.generation() != expected_gen {
                Err(DouyinBridgeError::NavigationChanged)
            } else {
                Ok(())
            }
        }
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

/// Probe lightweight DOM login/captcha status inside the live Douyin WebView2 window.
pub(crate) async fn probe_dom_status(
    win: &WebviewWindow,
    inner: &SessionInner,
) -> Result<DomStatusProbe, DouyinBridgeError> {
    let expected_gen = inner.generation();
    let cancel = CancelToken::new();
    let raw = eval_with_callback_async(
        win,
        build_status_probe_script().to_string(),
        DEFAULT_PROBE_TIMEOUT,
        expected_gen,
        inner,
        &cancel,
    )
    .await?;
    decode_dom_status_probe(&raw)
}

/// Execute a same-origin `fetch(path_and_query, { credentials: "include" })` inside the live
/// Douyin WebView2 window and harvest its raw `resp.text()` body without JS `JSON.parse`.
pub(crate) async fn fetch_same_origin_text_on_window(
    win: &WebviewWindow,
    inner: &SessionInner,
    path_and_query: &str,
    cancel: &CancelToken,
) -> Result<(u16, String), DouyinBridgeError> {
    validate_same_origin_path_and_query(path_and_query)?;
    if cancel.is_cancelled() {
        return Err(DouyinBridgeError::Cancelled);
    }
    if !inner.is_window_open() {
        return Err(DouyinBridgeError::WindowClosed);
    }

    let expected_gen = inner.generation();
    let req_id = inner.next_request_id();
    let start_script = build_fetch_start_script(&req_id, path_and_query)?;
    let poll_script = build_fetch_poll_script(&req_id)?;
    let cleanup_script = build_fetch_cleanup_script(&req_id)?;

    win.eval(start_script)
        .map_err(|err| DouyinBridgeError::EvalFailed(err.to_string()))?;

    let deadline = tokio::time::Instant::now() + DEFAULT_BRIDGE_FETCH_TIMEOUT;
    let mut missing_retries: u8 = 0;

    let result = loop {
        if cancel.is_cancelled() {
            break Err(DouyinBridgeError::Cancelled);
        }
        if !inner.is_window_open() {
            break Err(DouyinBridgeError::WindowClosed);
        }
        if inner.generation() != expected_gen {
            break Err(DouyinBridgeError::NavigationChanged);
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break Err(DouyinBridgeError::Timeout);
        }

        let eval_timeout = remaining.min(DEFAULT_BRIDGE_EVAL_TIMEOUT);
        let raw = match eval_with_callback_async(
            win,
            poll_script.clone(),
            eval_timeout,
            expected_gen,
            inner,
            cancel,
        )
        .await
        {
            Ok(raw) => raw,
            Err(err) => break Err(err),
        };

        match decode_bridge_poll_payload(&raw) {
            Ok(BridgePollEnvelope::Completed { status, text }) => {
                if !inner.is_window_open() {
                    break Err(DouyinBridgeError::WindowClosed);
                }
                if inner.generation() != expected_gen {
                    break Err(DouyinBridgeError::NavigationChanged);
                }
                break Ok((status, text));
            }
            Ok(BridgePollEnvelope::Failed(msg)) => {
                break Err(DouyinBridgeError::EvalFailed(format!("fetch failed: {msg}")));
            }
            Ok(BridgePollEnvelope::Missing) => {
                missing_retries += 1;
                if missing_retries > 2 {
                    break Err(DouyinBridgeError::NavigationChanged);
                }
            }
            Ok(BridgePollEnvelope::Pending) => {
                missing_retries = 0;
            }
            Err(err) => break Err(err),
        }

        let slice = remaining.min(DEFAULT_BRIDGE_POLL_INTERVAL);
        if let Err(err) = wait_poll_slice(slice, expected_gen, inner, cancel).await {
            break Err(err);
        }
    };

    if result.is_err() && inner.is_window_open() && inner.generation() == expected_gen {
        let _ = win.eval(cleanup_script);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tauri::webview::PageLoadEvent;

    #[test]
    fn validates_same_origin_paths_strictly() {
        assert!(validate_same_origin_path_and_query("/aweme/v1/web/comment/list/?aweme_id=123").is_ok());
        assert!(validate_same_origin_path_and_query("/@handle").is_ok());
        assert!(validate_same_origin_path_and_query("/").is_ok());

        for bad in [
            "",
            "aweme/v1/web/comment/list/",
            "https://www.douyin.com/aweme/v1/web/comment/list/",
            "//evil.com/steal",
            "/\\evil.com/steal",
            "@evil.com/steal",
            "https://www.douyin.com@evil.com/steal",
            "/aweme\r\nHost: evil.com",
            "/aweme\0test",
        ] {
            assert!(
                validate_same_origin_path_and_query(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn start_script_uses_raw_resp_text_and_never_parses_json_in_js() {
        let script = build_fetch_start_script(
            "r1",
            "/aweme/v1/web/comment/list/?aweme_id=7401234567890123456",
        )
        .unwrap();
        assert!(script.contains("await resp.text()"));
        assert!(script.contains("window.__bc_bridge"));
        assert!(script.contains(r#"credentials: "include""#));
        assert!(!script.contains("JSON.parse"));
        assert!(!script.contains("postMessage"));
    }

    #[test]
    fn decode_bridge_poll_preserves_19_digit_snowflake_ids_verbatim() {
        let raw_douyin_json = r#"{"status_code":0,"comments":[{"cid":"7401234567890123456","reply_id":7401234567890123457,"text":"测试评论"}]}"#;
        let direct_envelope = serde_json::json!({
            "done": true,
            "status": 200,
            "text": raw_douyin_json,
            "error": null
        })
        .to_string();

        let decoded = decode_bridge_poll_payload(&direct_envelope).unwrap();
        assert_eq!(
            decoded,
            BridgePollEnvelope::Completed {
                status: 200,
                text: raw_douyin_json.to_string(),
            }
        );

        // Also verify double-encoded string wrapping (if eval returned JSON.stringify(...)).
        let double_encoded = serde_json::to_string(&direct_envelope).unwrap();
        let decoded_nested = decode_bridge_poll_payload(&double_encoded).unwrap();
        assert_eq!(decoded_nested, decoded);
    }

    #[test]
    fn decode_bridge_poll_handles_pending_missing_error_and_invalid_payloads() {
        assert_eq!(
            decode_bridge_poll_payload(r#"{"done":false}"#).unwrap(),
            BridgePollEnvelope::Pending
        );
        assert_eq!(
            decode_bridge_poll_payload(r#"{"missing":true}"#).unwrap(),
            BridgePollEnvelope::Missing
        );
        assert_eq!(
            decode_bridge_poll_payload(r#"{"done":true,"status":0,"text":"","error":"Failed to fetch"}"#).unwrap(),
            BridgePollEnvelope::Failed("Failed to fetch".to_string())
        );

        assert!(matches!(
            decode_bridge_poll_payload(""),
            Err(DouyinBridgeError::EvalFailed(_))
        ));
        assert!(matches!(
            decode_bridge_poll_payload("null"),
            Err(DouyinBridgeError::PayloadInvalid(_))
        ));
        assert!(matches!(
            decode_bridge_poll_payload(r#"{"done":true,"status":0,"text":"","error":null}"#),
            Err(DouyinBridgeError::PayloadInvalid(_))
        ));
    }

    #[tokio::test]
    async fn await_eval_outcome_cancels_on_generation_mismatch_cancel_and_window_close() {
        let inner = Arc::new(SessionInner::new());
        inner.mark_window_opening();
        let gen = inner.generation();

        // 1. Navigation generation bump -> NavigationChanged
        let (_tx1, rx1) = tokio::sync::oneshot::channel::<String>();
        let cancel1 = CancelToken::new();
        let inner1 = Arc::clone(&inner);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            inner1.on_page_load("https://www.douyin.com/next", PageLoadEvent::Started);
        });
        let err1 = await_eval_outcome(rx1, Duration::from_secs(2), gen, &inner, &cancel1)
            .await
            .unwrap_err();
        assert_eq!(err1, DouyinBridgeError::NavigationChanged);

        // 2. CancelToken -> Cancelled
        let gen2 = inner.generation();
        let (_tx2, rx2) = tokio::sync::oneshot::channel::<String>();
        let cancel2 = CancelToken::new();
        let cancel2_clone = cancel2.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            cancel2_clone.cancel();
        });
        let err2 = await_eval_outcome(rx2, Duration::from_secs(2), gen2, &inner, &cancel2)
            .await
            .unwrap_err();
        assert_eq!(err2, DouyinBridgeError::Cancelled);

        // 3. Window closed -> WindowClosed
        let gen3 = inner.generation();
        let (_tx3, rx3) = tokio::sync::oneshot::channel::<String>();
        let cancel3 = CancelToken::new();
        let inner3 = Arc::clone(&inner);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            let _ = inner3.mark_window_closed("closed");
        });
        let err3 = await_eval_outcome(rx3, Duration::from_secs(2), gen3, &inner, &cancel3)
            .await
            .unwrap_err();
        assert_eq!(err3, DouyinBridgeError::WindowClosed);
    }
}
