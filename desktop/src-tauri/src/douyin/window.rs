//! Isolated WebView2 window management and strict navigation security for Douyin sessions.

use std::fs;
use std::path::Path;

use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// Label of the isolated external WebView2 session window used for Douyin login and same-origin API bridge calls.
pub const DOUYIN_WINDOW_LABEL: &str = "douyin-session";

/// Initial URL loaded inside the Douyin WebView2 window.
pub const DOUYIN_HOME_URL: &str = "https://www.douyin.com/";

/// Exact HTTPS host allowlist for navigation inside `"douyin-session"`.
pub const DOUYIN_ALLOWED_HOSTS: &[&str] = &[
    "www.douyin.com",
    "sso.douyin.com",
    "login.douyin.com",
    "verify.snssdk.com",
    "rmc.bytedance.com",
    "v.douyin.com",
    "m.douyin.com",
];

const DOUYIN_AUTH_COOKIE_NAMES: &[&str] = &[
    "sessionid",
    "sessionid_ss",
    "sid_tt",
    "uid_tt",
    "sid_guard",
    "uid_tt_ss",
];

/// Enforce strict HTTPS + default port 443 + no credentials + exact host allowlist.
pub fn is_allowed_douyin_nav_url(url: &Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    if url.port_or_known_default() != Some(443) {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    matches!(
        url.host_str(),
        Some(host) if DOUYIN_ALLOWED_HOSTS.contains(&host)
    )
}

/// Return `true` when `url` points to a known verification/captcha host or path.
pub fn is_verification_url(url: &Url) -> bool {
    if matches!(
        url.host_str(),
        Some("verify.snssdk.com" | "rmc.bytedance.com")
    ) {
        return true;
    }
    let path = url.path().to_ascii_lowercase();
    path.contains("/verify") || path.contains("/captcha") || path.contains("/baxia")
}

/// Return `true` when `url` points to a dedicated Douyin login host or path.
pub fn is_login_url(url: &Url) -> bool {
    if matches!(url.host_str(), Some("sso.douyin.com" | "login.douyin.com")) {
        return true;
    }
    let path = url.path().to_ascii_lowercase();
    path.starts_with("/login") || path.starts_with("/passport")
}

/// Return `true` when the window is currently on the main `https://www.douyin.com` origin
/// and not redirected to a login or verification challenge page.
pub fn is_same_origin_api_ready_url(url: &Url) -> bool {
    is_allowed_douyin_nav_url(url)
        && url.host_str() == Some("www.douyin.com")
        && !is_verification_url(url)
        && !is_login_url(url)
}

/// Check WebView2's cookie jar for authenticated Douyin session cookies without exposing values.
pub fn has_douyin_auth_cookie(win: &WebviewWindow) -> bool {
    let Ok(home_url) = Url::parse(DOUYIN_HOME_URL) else {
        return false;
    };
    let Ok(cookies) = win.cookies_for_url(home_url) else {
        return false;
    };
    cookies.iter().any(|cookie| {
        DOUYIN_AUTH_COOKIE_NAMES.contains(&cookie.name()) && !cookie.value().trim().is_empty()
    })
}

/// Return `true` when the isolated WebView2 profile has persisted cookies and has not been logged out.
pub fn has_persisted_profile(profile_dir: &Path) -> bool {
    if profile_dir.join(".logged_out").is_file() {
        return false;
    }
    let eb_default = profile_dir.join("EBWebView").join("Default");
    eb_default.join("Network").join("Cookies").is_file() || eb_default.join("Cookies").is_file()
}

/// Record an explicit logout or expired session marker so startup avoids silently restoring stale cookies.
pub fn mark_profile_logged_out(profile_dir: &Path) {
    if fs::create_dir_all(profile_dir).is_ok() {
        let _ = fs::write(profile_dir.join(".logged_out"), b"1");
    }
}

/// Clear the logged-out marker when the user intentionally opens the Douyin session window.
pub fn clear_profile_logged_out(profile_dir: &Path) {
    let _ = fs::remove_file(profile_dir.join(".logged_out"));
}

/// Synchronize background media mute/pause state inside the `"douyin-session"` page.
pub fn sync_window_media_mute(win: &WebviewWindow, hidden: bool) {
    let script = if hidden {
        r#"(function(){try{window.__bc_hidden=true;document.querySelectorAll("video,audio").forEach(function(m){try{m.muted=true;m.pause();}catch(e){}});}catch(e){}})();"#
    } else {
        r#"(function(){try{window.__bc_hidden=false;}catch(e){}})();"#
    };
    let _ = win.eval(script);
}

/// Create the `"douyin-session"` WebView2 window with an isolated `data_directory` and strict navigation locks.
///
/// Must be called from a blocking worker thread rather than inside a synchronous Tauri UI command
/// so `WebviewWindowBuilder::build()` can synchronize with the event loop without deadlocking.
pub fn create_douyin_window<F>(
    app: &AppHandle,
    profile_dir: &Path,
    visible: bool,
    on_page_load: F,
) -> Result<WebviewWindow, String>
where
    F: Fn(&str, PageLoadEvent) + Send + Sync + 'static,
{
    fs::create_dir_all(profile_dir)
        .map_err(|err| format!("创建抖音 WebView2 配置目录失败: {err}"))?;
    let initial_url =
        Url::parse(DOUYIN_HOME_URL).map_err(|err| format!("无效抖音入口地址: {err}"))?;
    let init_script = format!(
        r#"(function(){{
  try {{
    window.__bc_hidden = {hidden_init};
    document.addEventListener("play", function(ev) {{
      if (window.__bc_hidden) {{
        var target = ev && ev.target;
        if (target && typeof target.pause === "function") {{
          try {{ target.muted = true; target.pause(); }} catch (e) {{}}
        }}
      }}
    }}, true);
  }} catch (e) {{}}
}})();"#,
        hidden_init = if visible { "false" } else { "true" }
    );

    WebviewWindowBuilder::new(
        app,
        DOUYIN_WINDOW_LABEL,
        WebviewUrl::External(initial_url),
    )
    .title("抖音网页登录")
    .inner_size(1120.0, 760.0)
    .min_inner_size(760.0, 560.0)
    .visible(visible)
    .data_directory(profile_dir.to_path_buf())
    .initialization_script(&init_script)
    .on_navigation(is_allowed_douyin_nav_url)
    .on_new_window(|_url, _features| NewWindowResponse::Deny)
    .on_download(|_webview, _event| false)
    .on_page_load(move |_window, payload| {
        on_page_load(payload.url().as_str(), payload.event());
    })
    .build()
    .map_err(|err| format!("打开抖音 WebView2 窗口失败: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_accepts_exact_https_douyin_hosts() {
        for raw in [
            "https://www.douyin.com/",
            "https://www.douyin.com:443/video/7401234567890123456",
            "https://sso.douyin.com/login",
            "https://login.douyin.com/",
            "https://verify.snssdk.com/captcha",
            "https://rmc.bytedance.com/verify",
            "https://v.douyin.com/iRNB5B2/",
            "https://m.douyin.com/share/video/123",
            "https://WWW.DOUYIN.COM/discover",
        ] {
            let url = Url::parse(raw).expect("valid test URL");
            assert!(is_allowed_douyin_nav_url(&url), "expected allow for {raw}");
        }
    }

    #[test]
    fn allowlist_rejects_spoofed_insecure_local_and_userinfo_urls() {
        for raw in [
            "https://notdouyin.com/",
            "https://evil.www.douyin.com/",
            "https://www.douyin.com.evil.com/",
            "https://sub.douyin.com/",
            "https://www.douyin.com./",
            "https://www.douyin.com:8443/",
            "http://www.douyin.com/",
            "tauri://localhost/index.html",
            "http://127.0.0.1:1420/",
            "https://127.0.0.1/",
            "https://localhost/",
            "https://user@www.douyin.com/",
            "https://user:pass@www.douyin.com/",
            "https://:pass@www.douyin.com/",
            "about:blank",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
        ] {
            let url = Url::parse(raw).expect("valid test URL");
            assert!(
                !is_allowed_douyin_nav_url(&url),
                "expected reject for {raw}"
            );
        }
    }

    #[test]
    fn url_classifiers_separate_verify_login_and_api_ready_pages() {
        let verify_host = Url::parse("https://verify.snssdk.com/captcha").unwrap();
        assert!(is_verification_url(&verify_host));
        assert!(!is_same_origin_api_ready_url(&verify_host));

        let login_host = Url::parse("https://sso.douyin.com/").unwrap();
        assert!(is_login_url(&login_host));
        assert!(!is_same_origin_api_ready_url(&login_host));

        // Normal video URL with verifyFp tracking query param must NOT false-positive as verification.
        let ready_video =
            Url::parse("https://www.douyin.com/video/7401234567890123456?verifyFp=verify_abc")
                .unwrap();
        assert!(!is_verification_url(&ready_video));
        assert!(!is_login_url(&ready_video));
        assert!(is_same_origin_api_ready_url(&ready_video));
    }
}
