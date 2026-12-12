//! Isolated WebView2 session coordinator for Douyin authentication and same-origin API bridging.

pub mod bridge;
pub mod transport_adapter;
pub mod window;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bilibili_crawler_core::CancelToken;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, Url};
use tokio::sync::{Mutex as AsyncMutex, Notify};

use crate::backend::EventSink;
use bridge::DomStatusProbe;
use window::{
    has_douyin_auth_cookie, is_login_url, is_same_origin_api_ready_url, is_verification_url,
    DOUYIN_WINDOW_LABEL,
};

const INITIAL_LOAD_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
const WATCHER_POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// Lifecycle and authentication state of the isolated `"douyin-session"` WebView2 window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DouyinSessionStatus {
    Closed,
    Opening,
    AwaitingLogin,
    Ready,
    AwaitingVerification,
    Error,
}

/// Serializable snapshot of the current Douyin WebView2 session state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinSessionSnapshot {
    pub status: DouyinSessionStatus,
    pub logged_in: bool,
    pub window_open: bool,
    pub message: String,
}

/// Typed failure returned by [`DouyinSessionCoordinator::fetch_same_origin_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DouyinBridgeError {
    WindowClosed,
    NotReady(String),
    LoginRequired,
    VerificationRequired,
    Timeout,
    Cancelled,
    NavigationChanged,
    EvalFailed(String),
    PayloadInvalid(String),
}

impl fmt::Display for DouyinBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowClosed => write!(f, "抖音登录窗口未打开或已关闭"),
            Self::NotReady(msg) => write!(f, "抖音会话未就绪: {msg}"),
            Self::LoginRequired => write!(f, "需要完成抖音网页登录"),
            Self::VerificationRequired => write!(f, "需要在抖音窗口中完成安全验证"),
            Self::Timeout => write!(f, "抖音页面请求超时"),
            Self::Cancelled => write!(f, "抖音请求已取消"),
            Self::NavigationChanged => write!(f, "抖音页面已发生跳转，请重试"),
            Self::EvalFailed(msg) => write!(f, "抖音页面桥接执行失败: {msg}"),
            Self::PayloadInvalid(msg) => write!(f, "抖音页面桥接响应格式无效: {msg}"),
        }
    }
}

impl std::error::Error for DouyinBridgeError {}

#[derive(Debug, Clone)]
struct SessionState {
    status: DouyinSessionStatus,
    logged_in: bool,
    window_open: bool,
    message: String,
    last_url: Option<String>,
    page_loaded: bool,
    shut_down: bool,
}

impl SessionState {
    fn new() -> Self {
        Self {
            status: DouyinSessionStatus::Closed,
            logged_in: false,
            window_open: false,
            message: "抖音会话未打开".to_string(),
            last_url: None,
            page_loaded: false,
            shut_down: false,
        }
    }

    fn snapshot(&self) -> DouyinSessionSnapshot {
        DouyinSessionSnapshot {
            status: self.status,
            logged_in: self.logged_in,
            window_open: self.window_open,
            message: self.message.clone(),
        }
    }
}

pub(crate) struct SessionInner {
    state: Mutex<SessionState>,
    generation: AtomicU64,
    next_req_id: AtomicU64,
    watcher_active: AtomicBool,
    notify: Notify,
    open_mutex: AsyncMutex<()>,
}

impl SessionInner {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(SessionState::new()),
            generation: AtomicU64::new(1),
            next_req_id: AtomicU64::new(1),
            watcher_active: AtomicBool::new(false),
            notify: Notify::new(),
            open_mutex: AsyncMutex::new(()),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub(crate) fn next_request_id(&self) -> String {
        let seq = self.next_req_id.fetch_add(1, Ordering::SeqCst);
        format!("r{seq}")
    }

    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }

    pub(crate) fn is_window_open(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window_open
    }

    pub(crate) fn is_shut_down(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shut_down
    }

    pub(crate) fn is_page_loaded(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .page_loaded
    }

    pub(crate) fn snapshot(&self) -> DouyinSessionSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }

    pub(crate) fn last_url(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_url
            .clone()
    }

    pub(crate) fn mark_window_opening(&self) -> (bool, DouyinSessionSnapshot) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = st.snapshot();
        st.status = DouyinSessionStatus::Opening;
        st.logged_in = false;
        st.window_open = true;
        st.page_loaded = false;
        st.last_url = None;
        st.message = "正在打开抖音登录窗口...".to_string();
        let new = st.snapshot();
        drop(st);
        self.notify.notify_waiters();
        (old != new, new)
    }

    pub(crate) fn mark_window_error(&self, err_msg: String) -> (bool, DouyinSessionSnapshot) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old = st.snapshot();
        st.status = DouyinSessionStatus::Error;
        st.logged_in = false;
        st.window_open = false;
        st.page_loaded = false;
        st.message = err_msg;
        let new = st.snapshot();
        drop(st);
        self.notify.notify_waiters();
        (old != new, new)
    }

    pub(crate) fn mark_window_closed(&self, message: &str) -> (bool, DouyinSessionSnapshot) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let was_open = st.window_open || st.status != DouyinSessionStatus::Closed;
        st.status = DouyinSessionStatus::Closed;
        st.logged_in = false;
        st.window_open = false;
        st.page_loaded = false;
        st.last_url = None;
        st.message = message.to_string();
        let snapshot = st.snapshot();
        drop(st);
        self.notify.notify_waiters();
        (was_open, snapshot)
    }

    pub(crate) fn mark_shut_down(&self) -> (bool, bool, DouyinSessionSnapshot) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let already_shut_down = st.shut_down;
        let was_open = st.window_open || st.status != DouyinSessionStatus::Closed;
        st.shut_down = true;
        st.status = DouyinSessionStatus::Closed;
        st.logged_in = false;
        st.window_open = false;
        st.page_loaded = false;
        st.last_url = None;
        st.message = "抖音会话已关闭".to_string();
        let snapshot = st.snapshot();
        drop(st);
        self.notify.notify_waiters();
        (already_shut_down, was_open, snapshot)
    }

    pub(crate) fn on_page_load(&self, url: &str, event: PageLoadEvent) {
        match event {
            PageLoadEvent::Started => {
                self.generation.fetch_add(1, Ordering::SeqCst);
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.last_url = Some(url.to_string());
                st.page_loaded = false;
            }
            PageLoadEvent::Finished => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.last_url = Some(url.to_string());
                st.page_loaded = true;
            }
        }
        self.notify.notify_waiters();
    }

    fn apply_evaluated_snapshot(
        &self,
        new_snapshot: DouyinSessionSnapshot,
        url_hint: Option<String>,
    ) -> (bool, DouyinSessionSnapshot) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.shut_down || !st.window_open {
            return (false, st.snapshot());
        }
        let old = st.snapshot();
        st.status = new_snapshot.status;
        st.logged_in = new_snapshot.logged_in;
        st.window_open = new_snapshot.window_open;
        st.message = new_snapshot.message;
        if let Some(url) = url_hint {
            st.last_url = Some(url);
        }
        let current = st.snapshot();
        (old != current, current)
    }
}

/// Pure-Rust evaluation of the Douyin session status from window/URL/cookie/DOM signals.
pub fn evaluate_session_snapshot(
    window_open: bool,
    page_loaded: bool,
    current_url: Option<&str>,
    has_auth_cookie: bool,
    probe: Option<&DomStatusProbe>,
) -> DouyinSessionSnapshot {
    if !window_open {
        return DouyinSessionSnapshot {
            status: DouyinSessionStatus::Closed,
            logged_in: false,
            window_open: false,
            message: "抖音登录窗口未打开".to_string(),
        };
    }

    let parsed_url = current_url.and_then(|raw| Url::parse(raw).ok());
    let verify_by_url = parsed_url.as_ref().is_some_and(is_verification_url);
    let verify_by_dom = probe.is_some_and(|p| p.has_captcha);

    if verify_by_url || verify_by_dom {
        return DouyinSessionSnapshot {
            status: DouyinSessionStatus::AwaitingVerification,
            logged_in: false,
            window_open: true,
            message: "请在抖音窗口中完成安全验证".to_string(),
        };
    }

    let login_by_url = parsed_url.as_ref().is_some_and(is_login_url);
    if login_by_url {
        return DouyinSessionSnapshot {
            status: DouyinSessionStatus::AwaitingLogin,
            logged_in: false,
            window_open: true,
            message: "请在抖音窗口中扫码或登录账号".to_string(),
        };
    }

    let dom_ready = probe.is_some_and(|p| p.has_user_signals && !p.has_login_prompt);
    if has_auth_cookie || dom_ready {
        return DouyinSessionSnapshot {
            status: DouyinSessionStatus::Ready,
            logged_in: true,
            window_open: true,
            message: "抖音网页会话已就绪".to_string(),
        };
    }

    let probe_loaded = probe.is_some_and(|p| matches!(p.ready_state.as_str(), "interactive" | "complete"));
    if !page_loaded && !probe_loaded {
        return DouyinSessionSnapshot {
            status: DouyinSessionStatus::Opening,
            logged_in: false,
            window_open: true,
            message: "正在加载抖音页面...".to_string(),
        };
    }

    DouyinSessionSnapshot {
        status: DouyinSessionStatus::AwaitingLogin,
        logged_in: false,
        window_open: true,
        message: "请在抖音窗口中扫码或登录账号".to_string(),
    }
}

/// Coordinates the isolated `"douyin-session"` WebView2 window and same-origin JS bridge.
#[derive(Clone)]
pub struct DouyinSessionCoordinator {
    app: AppHandle,
    profile_dir: PathBuf,
    sink: Arc<dyn EventSink>,
    inner: Arc<SessionInner>,
}

impl DouyinSessionCoordinator {
    /// Construct a coordinator bound to the Tauri `AppHandle`, WebView2 profile directory, and event sink.
    pub fn new(app: AppHandle, profile_dir: PathBuf, sink: Arc<dyn EventSink>) -> Self {
        Self {
            app,
            profile_dir,
            sink,
            inner: Arc::new(SessionInner::new()),
        }
    }

    /// Create or focus the `"douyin-session"` window off the UI thread and wait for initial status check.
    pub async fn open_session(&self) -> Result<DouyinSessionSnapshot, String> {
        let _guard = self.inner.open_mutex.lock().await;

        if self.inner.is_shut_down() {
            return Err("应用正在关闭，无法打开抖音登录窗口".to_string());
        }

        if let Some(win) = self.app.get_webview_window(DOUYIN_WINDOW_LABEL) {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            })
            .await;

            let snapshot = self.check_status().await;
            self.maybe_spawn_watcher(&snapshot);
            return Ok(snapshot);
        }

        let (changed, opening_snapshot) = self.inner.mark_window_opening();
        if changed {
            self.emit_session_event(&opening_snapshot);
        }

        let app = self.app.clone();
        let profile_dir = self.profile_dir.clone();
        let inner_for_load = Arc::clone(&self.inner);
        let create_result = tokio::task::spawn_blocking(move || {
            window::create_douyin_window(&app, &profile_dir, move |url, event| {
                inner_for_load.on_page_load(url, event);
            })
        })
        .await
        .map_err(|err| format!("创建抖音窗口任务失败: {err}"))?;

        if let Err(err) = create_result {
            let (err_changed, err_snapshot) = self.inner.mark_window_error(err.clone());
            if err_changed {
                self.emit_session_event(&err_snapshot);
            }
            return Err(err);
        }

        self.wait_for_initial_load(INITIAL_LOAD_WAIT_TIMEOUT).await;

        let snapshot = self.check_status().await;
        self.maybe_spawn_watcher(&snapshot);
        Ok(snapshot)
    }

    /// Programmatically close the `"douyin-session"` window and reset coordinator state.
    pub async fn close_session(&self) -> Result<(), String> {
        if let Some(win) = self.app.get_webview_window(DOUYIN_WINDOW_LABEL) {
            win.close()
                .map_err(|err| format!("关闭抖音登录窗口失败: {err}"))?;
        }
        self.handle_window_closed();
        Ok(())
    }

    /// Inspect live window state, cookies, and DOM probe to refresh and return the session snapshot.
    pub async fn check_status(&self) -> DouyinSessionSnapshot {
        if self.inner.is_shut_down() {
            return self.inner.snapshot();
        }

        let Some(win) = self.app.get_webview_window(DOUYIN_WINDOW_LABEL) else {
            let (changed, closed_snap) = self.inner.mark_window_closed("抖音登录窗口未打开");
            if changed {
                self.emit_session_event(&closed_snap);
            }
            return closed_snap;
        };

        let last_url = self.inner.last_url();
        let page_loaded = self.inner.is_page_loaded();

        let win_for_blocking = win.clone();
        let (live_url, has_auth_cookie) = tokio::task::spawn_blocking(move || {
            let url = win_for_blocking.url().ok().map(|u| u.to_string());
            let authed = has_douyin_auth_cookie(&win_for_blocking);
            (url, authed)
        })
        .await
        .unwrap_or((None, false));

        let effective_url = live_url.or(last_url);
        let probe = bridge::probe_dom_status(&win, &self.inner).await.ok();

        let evaluated = evaluate_session_snapshot(
            true,
            page_loaded,
            effective_url.as_deref(),
            has_auth_cookie,
            probe.as_ref(),
        );

        let (changed, applied) = self
            .inner
            .apply_evaluated_snapshot(evaluated, effective_url);
        if changed {
            self.emit_session_event(&applied);
        }
        applied
    }

    /// Update coordinator state when `"douyin-session"` is closed by the user or OS.
    pub fn handle_window_closed(&self) {
        let (was_open, snapshot) = self.inner.mark_window_closed("抖音登录窗口已关闭");
        if was_open {
            self.emit_session_event(&snapshot);
        }
    }

    /// Shut down the coordinator on application exit, closing `"douyin-session"` if still open.
    pub fn shutdown(&self) {
        let (already_shut_down, was_open, snapshot) = self.inner.mark_shut_down();
        if !already_shut_down {
            if let Some(win) = self.app.get_webview_window(DOUYIN_WINDOW_LABEL) {
                let _ = win.close();
            }
            if was_open {
                self.emit_session_event(&snapshot);
            }
        }
    }

    /// Fetch a same-origin Douyin web endpoint via `fetch(path_and_query, { credentials: "include" })`
    /// inside `"douyin-session"`, returning `(http_status, raw_body_text)` with zero JS float truncation.
    pub async fn fetch_same_origin_text(
        &self,
        path_and_query: &str,
        cancel: &CancelToken,
    ) -> Result<(u16, String), DouyinBridgeError> {
        if cancel.is_cancelled() {
            return Err(DouyinBridgeError::Cancelled);
        }
        bridge::validate_same_origin_path_and_query(path_and_query)?;

        if self.inner.is_shut_down() {
            return Err(DouyinBridgeError::WindowClosed);
        }

        let Some(win) = self.app.get_webview_window(DOUYIN_WINDOW_LABEL) else {
            self.handle_window_closed();
            return Err(DouyinBridgeError::WindowClosed);
        };

        let current = self.inner.snapshot();
        let snapshot = if current.status == DouyinSessionStatus::Ready && current.logged_in {
            current
        } else {
            self.check_status().await
        };

        match snapshot.status {
            DouyinSessionStatus::Ready if snapshot.logged_in => {}
            DouyinSessionStatus::Closed => return Err(DouyinBridgeError::WindowClosed),
            DouyinSessionStatus::AwaitingVerification => {
                return Err(DouyinBridgeError::VerificationRequired);
            }
            DouyinSessionStatus::AwaitingLogin => return Err(DouyinBridgeError::LoginRequired),
            DouyinSessionStatus::Opening | DouyinSessionStatus::Error => {
                return Err(DouyinBridgeError::NotReady(snapshot.message));
            }
            DouyinSessionStatus::Ready => return Err(DouyinBridgeError::LoginRequired),
        }

        let win_for_url = win.clone();
        let current_url = tokio::task::spawn_blocking(move || win_for_url.url())
            .await
            .map_err(|err| DouyinBridgeError::NotReady(format!("读取抖音窗口地址任务失败: {err}")))?
            .map_err(|err| {
                DouyinBridgeError::NotReady(format!("无法读取抖音窗口当前地址: {err}"))
            })?;
        if is_verification_url(&current_url) {
            return Err(DouyinBridgeError::VerificationRequired);
        }
        if is_login_url(&current_url) {
            return Err(DouyinBridgeError::LoginRequired);
        }
        if !is_same_origin_api_ready_url(&current_url) {
            return Err(DouyinBridgeError::NotReady(format!(
                "当前页面不在抖音主站同源域: {}",
                current_url.as_str()
            )));
        }

        bridge::fetch_same_origin_text_on_window(&win, &self.inner, path_and_query, cancel).await
    }

    fn emit_session_event(&self, snapshot: &DouyinSessionSnapshot) {
        self.sink.emit(json!({
            "kind": "event",
            "event": "douyin.session",
            "status": snapshot.status,
            "logged_in": snapshot.logged_in,
            "window_open": snapshot.window_open,
            "message": snapshot.message,
        }));
    }

    async fn wait_for_initial_load(&self, timeout: Duration) {
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);

        loop {
            if self.inner.is_shut_down()
                || !self.inner.is_window_open()
                || self.inner.is_page_loaded()
            {
                return;
            }

            let notified = self.inner.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if self.inner.is_shut_down()
                || !self.inner.is_window_open()
                || self.inner.is_page_loaded()
            {
                return;
            }

            tokio::select! {
                biased;
                _ = notified => {}
                _ = &mut deadline => return,
            }
        }
    }

    fn maybe_spawn_watcher(&self, snapshot: &DouyinSessionSnapshot) {
        if !snapshot.window_open
            || !matches!(
                snapshot.status,
                DouyinSessionStatus::Opening
                    | DouyinSessionStatus::AwaitingLogin
                    | DouyinSessionStatus::AwaitingVerification
            )
        {
            return;
        }
        if self
            .inner
            .watcher_active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let coordinator = self.clone();
        tokio::spawn(async move {
            struct WatcherReset(Arc<SessionInner>);
            impl Drop for WatcherReset {
                fn drop(&mut self) {
                    self.0.watcher_active.store(false, Ordering::SeqCst);
                }
            }
            let _reset = WatcherReset(Arc::clone(&coordinator.inner));

            loop {
                if coordinator.inner.is_shut_down() || !coordinator.inner.is_window_open() {
                    break;
                }

                let notified = coordinator.inner.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                if coordinator.inner.is_shut_down() || !coordinator.inner.is_window_open() {
                    break;
                }

                tokio::select! {
                    biased;
                    _ = notified => {}
                    _ = tokio::time::sleep(WATCHER_POLL_INTERVAL) => {}
                }

                if coordinator.inner.is_shut_down() || !coordinator.inner.is_window_open() {
                    break;
                }

                let snap = coordinator.check_status().await;
                if matches!(
                    snap.status,
                    DouyinSessionStatus::Closed | DouyinSessionStatus::Ready
                ) {
                    break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_status_serializes_as_expected_snake_case() {
        for (status, expected) in [
            (DouyinSessionStatus::Closed, r#""closed""#),
            (DouyinSessionStatus::Opening, r#""opening""#),
            (DouyinSessionStatus::AwaitingLogin, r#""awaiting_login""#),
            (DouyinSessionStatus::Ready, r#""ready""#),
            (
                DouyinSessionStatus::AwaitingVerification,
                r#""awaiting_verification""#,
            ),
            (DouyinSessionStatus::Error, r#""error""#),
        ] {
            assert_eq!(serde_json::to_string(&status).unwrap(), expected);
        }
    }

    #[test]
    fn session_state_evaluation_transitions_cleanly() {
        let closed = evaluate_session_snapshot(false, false, None, false, None);
        assert_eq!(closed.status, DouyinSessionStatus::Closed);
        assert!(!closed.window_open);
        assert!(!closed.logged_in);

        let opening = evaluate_session_snapshot(
            true,
            false,
            Some("https://www.douyin.com/"),
            false,
            None,
        );
        assert_eq!(opening.status, DouyinSessionStatus::Opening);
        assert!(opening.window_open);
        assert!(!opening.logged_in);

        let awaiting_login = evaluate_session_snapshot(
            true,
            true,
            Some("https://www.douyin.com/"),
            false,
            None,
        );
        assert_eq!(awaiting_login.status, DouyinSessionStatus::AwaitingLogin);
        assert!(awaiting_login.window_open);
        assert!(!awaiting_login.logged_in);

        let awaiting_sso = evaluate_session_snapshot(
            true,
            true,
            Some("https://sso.douyin.com/login"),
            true,
            None,
        );
        assert_eq!(awaiting_sso.status, DouyinSessionStatus::AwaitingLogin);
        assert!(!awaiting_sso.logged_in);

        let verify_host = evaluate_session_snapshot(
            true,
            true,
            Some("https://verify.snssdk.com/captcha"),
            true,
            None,
        );
        assert_eq!(
            verify_host.status,
            DouyinSessionStatus::AwaitingVerification
        );
        assert!(!verify_host.logged_in);

        let captcha_dom = DomStatusProbe {
            ready_state: "complete".into(),
            href: "https://www.douyin.com/".into(),
            has_captcha: true,
            has_login_prompt: false,
            has_user_signals: true,
        };
        let verify_dom = evaluate_session_snapshot(
            true,
            true,
            Some("https://www.douyin.com/"),
            true,
            Some(&captcha_dom),
        );
        assert_eq!(verify_dom.status, DouyinSessionStatus::AwaitingVerification);

        let ready = evaluate_session_snapshot(
            true,
            true,
            Some("https://www.douyin.com/"),
            true,
            Some(&DomStatusProbe {
                ready_state: "complete".into(),
                href: "https://www.douyin.com/".into(),
                has_captcha: false,
                has_login_prompt: false,
                has_user_signals: false,
            }),
        );
        assert_eq!(ready.status, DouyinSessionStatus::Ready);
        assert!(ready.logged_in);
        assert!(ready.window_open);
    }

    #[test]
    fn session_inner_generation_and_lifecycle_transitions_are_consistent() {
        let inner = SessionInner::new();
        assert_eq!(inner.snapshot().status, DouyinSessionStatus::Closed);
        let g0 = inner.generation();

        let (changed, opening) = inner.mark_window_opening();
        assert!(changed);
        assert_eq!(opening.status, DouyinSessionStatus::Opening);
        assert!(opening.window_open);
        assert!(inner.generation() > g0);

        let g1 = inner.generation();
        inner.on_page_load("https://www.douyin.com/", PageLoadEvent::Started);
        assert!(inner.generation() > g1);
        assert!(!inner.is_page_loaded());

        let g2 = inner.generation();
        inner.on_page_load("https://www.douyin.com/", PageLoadEvent::Finished);
        assert_eq!(inner.generation(), g2);
        assert!(inner.is_page_loaded());

        let (was_open, closed) = inner.mark_window_closed("抖音登录窗口已关闭");
        assert!(was_open);
        assert_eq!(closed.status, DouyinSessionStatus::Closed);
        assert!(!closed.window_open);
        assert!(inner.generation() > g2);

        // Idempotent second close
        let (was_open_again, _) = inner.mark_window_closed("抖音登录窗口已关闭");
        assert!(!was_open_again);

        let (already_shut, _, _) = inner.mark_shut_down();
        assert!(!already_shut);
        assert!(inner.is_shut_down());
        let (already_shut2, _, _) = inner.mark_shut_down();
        assert!(already_shut2);
    }
}
