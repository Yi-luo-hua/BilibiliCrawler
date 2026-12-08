//! Native in-process async Rust desktop RPC backend replacing the Python sidecar subprocess.
//!
//! Preserves 100% parity with the Tauri `"sidecar-event"` protocol (`desktop/src/types.ts`):
//! - Responses: `{ "kind": "response", "id": ..., "ok": true|false, ... }`
//! - Broadcast events: `{ "kind": "event", "event": ..., ... }`
//! - All 10 RPC methods: `session.status`, `comments.start`, `dynamics.start`, `task.stop`,
//!   `qr.login.start`, `qr.login.cancel`, `export.csv`, `analysis.start`, `analysis.latest`,
//!   `analysis.export`.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use base64::Engine;
use bilibili_crawler_analysis::{
    AnalysisParams, AnalysisResult, CancelToken as AnalysisCancelToken, ChartAssetRef,
    CustomAnalysisModule, LlmConfig, ReportContext,
};
use bilibili_crawler_core::comment_crawler::{
    CancelToken as CrawlCancelToken, ProgressCallback as CrawlProgressCallback,
};
use bilibili_crawler_core::paths::{
    agent_runs_root, analysis_assets_root, migrate_legacy_output, ASSETS_DIR_NAME, RUNS_DIR_NAME,
};
use bilibili_crawler_core::{
    register_secret, render_qrcode_data_url, scrub, BilibiliApi, CallerPolicy, Comment,
    CommentStats, CrawlError, CsvExporter, Dynamic, DynamicCrawler, EventKind, LlmCredentials,
    RunStatus, RunStore, ServiceError, TaskEvent,
};
use bilibili_crawler_service::{
    comments_to_inputs, dynamics_to_inputs, AgentService, AnalysisBackend, AnalyzeRequest,
    CommentCrawlerBackend, CrawlRequest, DefaultAnalysisBackend, DefaultCommentCrawlerBackend,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

static RE_PAGE_NUM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"第\s*(\d+)\s*页").expect("page progress regex must compile"));
static RE_UNSAFE_FILENAME_CHAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[^A-Za-z0-9_.-]").expect("filename sanitization regex must compile")
});

const DEFAULT_QR_POLL_INTERVAL: Duration = Duration::from_secs(2);
const AGENT_WAIT_SLICE: Duration = Duration::from_secs(1);

/// Outbound protocol sink emitting JSON frames onto `"sidecar-event"`.
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, payload: Value);
}

/// Boxed `Send` future alias for pluggable async backend traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Result of a dynamic crawl (either full list or [`CrawlError`] carrying partial records).
pub type DynamicCrawlResult = Result<Vec<Dynamic>, CrawlError<Dynamic>>;

/// Result of one QR code login poll: `(status_code, optional_cookies)`.
pub type QrPollResult = (i64, Option<BTreeMap<String, String>>);

/// Pluggable async dynamic crawler backend (defaults to [`DynamicCrawler`]).
pub trait DynamicCrawlerBackend: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn crawl_user<'a>(
        &'a self,
        uid: i64,
        keyword: &'a str,
        max_pages: usize,
        start_ts: i64,
        end_ts: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> BoxFuture<'a, DynamicCrawlResult>;

    fn crawl_following<'a>(
        &'a self,
        keyword: &'a str,
        max_pages: usize,
        start_ts: i64,
        end_ts: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> BoxFuture<'a, DynamicCrawlResult>;
}

/// Default dynamic crawler backed by a shared [`BilibiliApi`].
pub struct DefaultDynamicCrawlerBackend {
    api: BilibiliApi,
}

impl DefaultDynamicCrawlerBackend {
    pub fn new(api: BilibiliApi) -> Self {
        Self { api }
    }
}

impl DynamicCrawlerBackend for DefaultDynamicCrawlerBackend {
    fn crawl_user<'a>(
        &'a self,
        uid: i64,
        keyword: &'a str,
        max_pages: usize,
        start_ts: i64,
        end_ts: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> BoxFuture<'a, DynamicCrawlResult> {
        Box::pin(async move {
            let crawler = DynamicCrawler::new(self.api.clone())
                .with_progress_callback(move |msg| progress(msg))
                .with_cancel_token(cancel);
            crawler
                .crawl_dynamics(uid, keyword, max_pages, start_ts, end_ts)
                .await
        })
    }

    fn crawl_following<'a>(
        &'a self,
        keyword: &'a str,
        max_pages: usize,
        start_ts: i64,
        end_ts: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> BoxFuture<'a, DynamicCrawlResult> {
        Box::pin(async move {
            let crawler = DynamicCrawler::new(self.api.clone())
                .with_progress_callback(move |msg| progress(msg))
                .with_cancel_token(cancel);
            crawler
                .crawl_following_feed(keyword, max_pages, start_ts, end_ts)
                .await
        })
    }
}

/// Pluggable async QR login backend (defaults to [`BilibiliApi`]).
pub trait QrLoginBackend: Send + Sync {
    fn generate_qrcode(&self) -> BoxFuture<'_, Option<(String, String)>>;

    fn poll_qrcode<'a>(&'a self, qrcode_key: &'a str) -> BoxFuture<'a, QrPollResult>;
}

/// Default QR login backend backed by [`BilibiliApi`].
pub struct DefaultQrLoginBackend {
    api: BilibiliApi,
}

impl DefaultQrLoginBackend {
    pub fn new(api: BilibiliApi) -> Self {
        Self { api }
    }
}

impl QrLoginBackend for DefaultQrLoginBackend {
    fn generate_qrcode(&self) -> BoxFuture<'_, Option<(String, String)>> {
        Box::pin(async move { self.api.generate_qrcode().await })
    }

    fn poll_qrcode<'a>(&'a self, qrcode_key: &'a str) -> BoxFuture<'a, QrPollResult> {
        Box::pin(async move { self.api.poll_qrcode(qrcode_key).await })
    }
}

/// Migrate legacy v3.2.0 PyInstaller sidecar outputs (`$INSTDIR\resources\backend\sidecar\_internal\analysis-{runs,assets}`)
/// into the active user storage roots without overwriting existing runs or failing on missing dirs.
pub fn migrate_legacy_install_outputs(exe_dir: Option<&Path>, resource_dir: Option<&Path>) {
    let runs_target = agent_runs_root();
    let assets_target = analysis_assets_root();
    migrate_legacy_install_outputs_into(exe_dir, resource_dir, &runs_target, &assets_target);
}

/// Testable variant of [`migrate_legacy_install_outputs`] with explicit destination roots.
pub fn migrate_legacy_install_outputs_into(
    exe_dir: Option<&Path>,
    resource_dir: Option<&Path>,
    runs_target: &Path,
    assets_target: &Path,
) {
    let mut legacy_roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        legacy_roots.push(
            dir.join("resources")
                .join("backend")
                .join("sidecar")
                .join("_internal"),
        );
    }
    if let Some(dir) = resource_dir {
        for candidate in [
            dir.join("resources")
                .join("backend")
                .join("sidecar")
                .join("_internal"),
            dir.join("backend").join("sidecar").join("_internal"),
        ] {
            if !legacy_roots.contains(&candidate) {
                legacy_roots.push(candidate);
            }
        }
    }

    for legacy_root in legacy_roots {
        let legacy_runs = legacy_root.join(RUNS_DIR_NAME);
        if legacy_runs.is_dir() {
            let _ = fs::create_dir_all(runs_target);
            migrate_legacy_output(&legacy_runs, runs_target);
        }
        let legacy_assets = legacy_root.join(ASSETS_DIR_NAME);
        if legacy_assets.is_dir() {
            let _ = fs::create_dir_all(assets_target);
            migrate_legacy_output(&legacy_assets, assets_target);
        }
    }
}

/// Lightweight event bridge shared with `AgentService`'s event callback without reference cycles.
struct EventBridge {
    sink: Arc<dyn EventSink>,
    comment_max_pages: AtomicI64,
}

impl EventBridge {
    fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            sink,
            comment_max_pages: AtomicI64::new(100),
        }
    }

    fn handle_agent_event(&self, event: TaskEvent) {
        match event.kind {
            EventKind::Log => {
                let max_pages = self.comment_max_pages.load(Ordering::SeqCst);
                emit_crawl_log_and_progress(self.sink.as_ref(), "comments", max_pages, &event.message);
            }
            EventKind::AnalysisProgress => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "analysis.progress",
                        "message": scrub(&event.message),
                        "percent": event.percent.unwrap_or(0),
                    }),
                );
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveMode {
    Comments,
    Dynamics,
    Analysis,
}

impl ActiveMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Comments => "comments",
            Self::Dynamics => "dynamics",
            Self::Analysis => "analysis",
        }
    }

    fn start_label(self) -> &'static str {
        match self {
            Self::Comments => "评论",
            Self::Dynamics => "动态",
            Self::Analysis => "分析",
        }
    }
}

enum ActiveTask {
    Comments {
        id: u64,
        agent_task_id: Option<String>,
        pending_cancel: bool,
    },
    Dynamics {
        id: u64,
        cancel: CrawlCancelToken,
    },
    Analysis {
        id: u64,
        agent_task_id: Option<String>,
        pending_cancel: bool,
        direct_cancel: AnalysisCancelToken,
    },
}

impl ActiveTask {
    fn id(&self) -> u64 {
        match self {
            Self::Comments { id, .. } | Self::Dynamics { id, .. } | Self::Analysis { id, .. } => {
                *id
            }
        }
    }
}

#[derive(Clone)]
struct StoredAnalysis {
    result: Arc<AnalysisResult>,
    report_context: ReportContext,
}

struct BackendMutableState {
    active_task: Option<ActiveTask>,
    qr_session: Option<(u64, CrawlCancelToken)>,
    last_comments: Arc<Vec<Comment>>,
    last_dynamics: Arc<Vec<Dynamic>>,
    last_comment_run_id: String,
    last_analysis: Option<StoredAnalysis>,
}

impl BackendMutableState {
    fn new() -> Self {
        Self {
            active_task: None,
            qr_session: None,
            last_comments: Arc::new(Vec::new()),
            last_dynamics: Arc::new(Vec::new()),
            last_comment_run_id: String::new(),
            last_analysis: None,
        }
    }
}

struct DesktopBackendInner {
    sink: Arc<dyn EventSink>,
    bridge: Arc<EventBridge>,
    runtime: tokio::runtime::Handle,
    api: BilibiliApi,
    agent_service: AgentService,
    dynamic_backend: Arc<dyn DynamicCrawlerBackend>,
    analysis_backend: Arc<dyn AnalysisBackend>,
    qr_backend: Arc<dyn QrLoginBackend>,
    qr_poll_interval: Duration,
    ready_emitted: AtomicBool,
    logged_in: AtomicBool,
    next_task_seq: AtomicU64,
    state: Mutex<BackendMutableState>,
}

/// RAII cleanup guard ensuring the active task slot is released strictly BEFORE emitting
/// `progress(status: "idle", percent: 100)`, even on unexpected early returns or panics.
struct TaskCompletionGuard {
    inner: Arc<DesktopBackendInner>,
    task_seq: u64,
    mode: ActiveMode,
}

impl Drop for TaskCompletionGuard {
    fn drop(&mut self) {
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.active_task.as_ref().is_some_and(|t| t.id() == self.task_seq) {
                st.active_task = None;
            }
        }
        emit_event(
            self.inner.sink.as_ref(),
            json!({
                "event": "progress",
                "status": "idle",
                "mode": self.mode.as_str(),
                "percent": 100,
            }),
        );
    }
}

/// RAII cleanup guard ensuring the QR login polling slot is always cleared on exit.
struct QrSlotGuard {
    inner: Arc<DesktopBackendInner>,
    qr_seq: u64,
}

impl Drop for QrSlotGuard {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if st
            .qr_session
            .as_ref()
            .is_some_and(|(seq, _)| *seq == self.qr_seq)
        {
            st.qr_session = None;
        }
    }
}

/// Builder for [`DesktopBackend`], supporting full dependency injection for automated tests.
pub struct DesktopBackendBuilder {
    sink: Arc<dyn EventSink>,
    runtime: tokio::runtime::Handle,
    api: Option<BilibiliApi>,
    store: Option<RunStore>,
    crawler_backend: Option<Arc<dyn CommentCrawlerBackend>>,
    dynamic_backend: Option<Arc<dyn DynamicCrawlerBackend>>,
    analysis_backend: Option<Arc<dyn AnalysisBackend>>,
    qr_backend: Option<Arc<dyn QrLoginBackend>>,
    qr_poll_interval: Duration,
    emit_ready_on_first_request: bool,
}

impl DesktopBackendBuilder {
    pub fn new(sink: Arc<dyn EventSink>, runtime: tokio::runtime::Handle) -> Self {
        Self {
            sink,
            runtime,
            api: None,
            store: None,
            crawler_backend: None,
            dynamic_backend: None,
            analysis_backend: None,
            qr_backend: None,
            qr_poll_interval: DEFAULT_QR_POLL_INTERVAL,
            emit_ready_on_first_request: true,
        }
    }

    pub fn api(mut self, api: BilibiliApi) -> Self {
        self.api = Some(api);
        self
    }

    pub fn store(mut self, store: RunStore) -> Self {
        self.store = Some(store);
        self
    }

    pub fn crawler_backend(mut self, backend: Arc<dyn CommentCrawlerBackend>) -> Self {
        self.crawler_backend = Some(backend);
        self
    }

    pub fn dynamic_backend(mut self, backend: Arc<dyn DynamicCrawlerBackend>) -> Self {
        self.dynamic_backend = Some(backend);
        self
    }

    pub fn analysis_backend(mut self, backend: Arc<dyn AnalysisBackend>) -> Self {
        self.analysis_backend = Some(backend);
        self
    }

    pub fn qr_backend(mut self, backend: Arc<dyn QrLoginBackend>) -> Self {
        self.qr_backend = Some(backend);
        self
    }

    pub fn qr_poll_interval(mut self, interval: Duration) -> Self {
        self.qr_poll_interval = interval;
        self
    }

    pub fn emit_ready_on_first_request(mut self, enabled: bool) -> Self {
        self.emit_ready_on_first_request = enabled;
        self
    }

    pub fn build(self) -> Result<DesktopBackend, ServiceError> {
        let api = self.api.unwrap_or_default();
        let bridge = Arc::new(EventBridge::new(Arc::clone(&self.sink)));

        let crawler_backend = self
            .crawler_backend
            .unwrap_or_else(|| Arc::new(DefaultCommentCrawlerBackend::new(api.clone())));
        let dynamic_backend = self
            .dynamic_backend
            .unwrap_or_else(|| Arc::new(DefaultDynamicCrawlerBackend::new(api.clone())));
        let analysis_backend = self
            .analysis_backend
            .unwrap_or_else(|| Arc::new(DefaultAnalysisBackend::default()));
        let qr_backend = self
            .qr_backend
            .unwrap_or_else(|| Arc::new(DefaultQrLoginBackend::new(api.clone())));

        let listener_bridge = Arc::clone(&bridge);
        let mut service_builder = AgentService::builder()
            .api(api.clone())
            .policy(CallerPolicy::desktop())
            .crawler_backend(crawler_backend)
            .analysis_backend(Arc::clone(&analysis_backend))
            .retain_outcome(true)
            .runtime_handle(self.runtime.clone())
            .events(move |event| listener_bridge.handle_agent_event(event));
        if let Some(store) = self.store {
            service_builder = service_builder.store(store);
        }
        let agent_service = service_builder.build()?;

        let inner = Arc::new(DesktopBackendInner {
            sink: self.sink,
            bridge,
            runtime: self.runtime.clone(),
            api,
            agent_service,
            dynamic_backend,
            analysis_backend,
            qr_backend,
            qr_poll_interval: self.qr_poll_interval,
            ready_emitted: AtomicBool::new(!self.emit_ready_on_first_request),
            logged_in: AtomicBool::new(false),
            next_task_seq: AtomicU64::new(1),
            state: Mutex::new(BackendMutableState::new()),
        });

        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let weak_inner: Weak<DesktopBackendInner> = Arc::downgrade(&inner);
        self.runtime.spawn(async move {
            while let Some(request) = rx.recv().await {
                let Some(backend) = weak_inner.upgrade() else {
                    break;
                };
                backend.handle_request(request);
            }
        });

        Ok(DesktopBackend { inner, tx })
    }
}

/// Native in-process desktop RPC backend managed inside Tauri application state.
///
/// Requests enqueued via [`DesktopBackend::dispatch`] are processed in strict FIFO order on the
/// background Tokio runtime without ever blocking the Tauri IPC thread.
pub struct DesktopBackend {
    inner: Arc<DesktopBackendInner>,
    tx: mpsc::UnboundedSender<Value>,
}

impl DesktopBackend {
    /// Create a production backend wired to real `BilibiliApi`, `RunStore`, `AgentService`,
    /// `DynamicCrawler`, and `LlmAnalysisProcessor`.
    pub fn new(
        sink: Arc<dyn EventSink>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, ServiceError> {
        Self::builder(sink, runtime).build()
    }

    /// Create a customizable [`DesktopBackendBuilder`].
    pub fn builder(
        sink: Arc<dyn EventSink>,
        runtime: tokio::runtime::Handle,
    ) -> DesktopBackendBuilder {
        DesktopBackendBuilder::new(sink, runtime)
    }

    /// Emit `ready` + startup log once if not already emitted.
    pub fn emit_ready_once(&self) {
        self.inner.emit_ready_once();
    }

    /// Non-blocking FIFO dispatch of an incoming JSON RPC request onto the Tokio runtime.
    pub fn dispatch(&self, request: Value) -> Result<(), String> {
        self.tx
            .send(request)
            .map_err(|_| "原生 Rust 后端通道已关闭".to_string())
    }

    /// Gracefully cancel any running crawl/analysis task and QR poll (called on window close).
    pub fn shutdown(&self) {
        self.inner.cancel_qr_poll();
        let _ = self.inner.stop_active_task();
    }

    /// Access the shared [`BilibiliApi`] client.
    pub fn api(&self) -> &BilibiliApi {
        &self.inner.api
    }

    /// Access the underlying [`AgentService`].
    pub fn agent_service(&self) -> &AgentService {
        &self.inner.agent_service
    }

    /// Whether QR login has established a logged-in session.
    pub fn is_logged_in(&self) -> bool {
        self.inner.logged_in.load(Ordering::SeqCst)
    }

    /// Whether any crawl or analysis task is currently active.
    pub fn is_task_running(&self) -> bool {
        self.inner.is_task_running()
    }

    /// Last persisted comment crawl `run_id` (empty if none yet).
    pub fn last_comment_run_id(&self) -> String {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_comment_run_id
            .clone()
    }

    /// Seed in-memory comments without a persisted `run_id` (for compatibility tests).
    pub fn seed_in_memory_comments(&self, comments: Vec<Comment>) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_comments = Arc::new(comments);
        st.last_comment_run_id.clear();
    }

    /// Seed in-memory dynamics (for compatibility tests).
    pub fn seed_in_memory_dynamics(&self, dynamics: Vec<Dynamic>) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_dynamics = Arc::new(dynamics);
    }

    /// Seed logged-in state (for tests exercising authenticated following feed without QR poll).
    pub fn set_logged_in(&self, logged_in: bool) {
        self.inner.logged_in.store(logged_in, Ordering::SeqCst);
    }
}

impl DesktopBackendInner {
    fn emit_ready_once(&self) {
        if !self.ready_emitted.swap(true, Ordering::SeqCst) {
            emit_event(self.sink.as_ref(), json!({ "event": "ready" }));
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "log",
                    "message": "原生 Rust 后端引擎已就绪",
                }),
            );
        }
    }

    fn is_task_running(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_task
            .is_some()
    }

    fn handle_request(self: &Arc<Self>, request: Value) {
        self.emit_ready_once();

        let request_id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = request
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let result: Result<(), String> = match method {
            "session.status" => {
                let logged_in = self.logged_in.load(Ordering::SeqCst);
                let task_running = self.is_task_running();
                emit_response(
                    self.sink.as_ref(),
                    &request_id,
                    true,
                    json!({
                        "logged_in": logged_in,
                        "task_running": task_running,
                    }),
                );
                Ok(())
            }
            "comments.start" => self.handle_comments_start(&request_id, params),
            "dynamics.start" => self.handle_dynamics_start(&request_id, params),
            "task.stop" => {
                let active_mode = self.stop_active_task();
                let is_analysis = active_mode == ActiveMode::Analysis;
                emit_response(self.sink.as_ref(), &request_id, true, json!({}));
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "log",
                        "message": if is_analysis {
                            "正在停止分析任务..."
                        } else {
                            "正在停止爬取任务..."
                        },
                    }),
                );
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "progress",
                        "status": "stopping",
                        "mode": active_mode.as_str(),
                        "percent": 0,
                    }),
                );
                Ok(())
            }
            "qr.login.start" => self.handle_qr_login_start(&request_id),
            "qr.login.cancel" => {
                self.cancel_qr_poll();
                emit_response(self.sink.as_ref(), &request_id, true, json!({}));
                Ok(())
            }
            "export.csv" => self.handle_export_csv(request_id.clone(), params),
            "analysis.start" => self.handle_analysis_start(&request_id, params),
            "analysis.latest" => self.handle_analysis_latest(&request_id),
            "analysis.export" => self.handle_analysis_export(request_id.clone(), params),
            other => Err(format!("未知请求方法: {other}")),
        };

        if let Err(err) = result {
            let safe_err = scrub(&err);
            log::error!("desktop RPC {method} failed: {safe_err}");
            emit_response(
                self.sink.as_ref(),
                &request_id,
                false,
                json!({ "error": safe_err }),
            );
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "error",
                    "message": safe_err,
                }),
            );
        }
    }

    // ------------------------------------------------------------------------
    //  comments.start
    // ------------------------------------------------------------------------

    fn handle_comments_start(
        self: &Arc<Self>,
        request_id: &Value,
        params: Map<String, Value>,
    ) -> Result<(), String> {
        let task_seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.active_task.is_some() {
                return Err("已有任务正在运行".to_string());
            }
            let seq = self.next_task_seq.fetch_add(1, Ordering::SeqCst);
            st.active_task = Some(ActiveTask::Comments {
                id: seq,
                agent_task_id: None,
                pending_cancel: false,
            });
            seq
        };

        // Emit start ack + running(0) + start log strictly BEFORE spawning the worker
        // so worker logs/errors can never overtake the start sequence.
        self.emit_task_started(request_id, ActiveMode::Comments);

        let inner = Arc::clone(self);
        self.runtime.spawn(async move {
            inner.run_comments(task_seq, params).await;
        });
        Ok(())
    }

    async fn run_comments(self: Arc<Self>, task_seq: u64, params: Map<String, Value>) {
        let _guard = TaskCompletionGuard {
            inner: Arc::clone(&self),
            task_seq,
            mode: ActiveMode::Comments,
        };

        let max_pages = param_i64(&params, "max_pages").unwrap_or(100);
        let include_replies = param_bool(&params, "include_replies").unwrap_or(true);
        let sort_mode = param_i64(&params, "sort_mode").unwrap_or(3);
        let target_input = param_string(&params, "input").unwrap_or_default();

        self.bridge
            .comment_max_pages
            .store(max_pages, Ordering::SeqCst);

        // If task.stop arrived before start_crawl even ran, finish cleanly with 0 comments
        // and zero HTTP requests.
        if self.is_pending_comment_cancel(task_seq) {
            let empty_stats = CommentStats::default();
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.last_comments = Arc::new(Vec::new());
            }
            emit_event(
                self.sink.as_ref(),
                json!({ "event": "stats", "mode": "comments", "stats": empty_stats }),
            );
            emit_event(
                self.sink.as_ref(),
                json!({ "event": "finished", "mode": "comments", "count": 0, "stats": empty_stats }),
            );
            return;
        }

        let crawl_req = CrawlRequest::new(target_input.clone())
            .with_max_pages(max_pages)
            .with_include_replies(include_replies)
            .with_sort_mode(sort_mode);

        let started = match self.agent_service.start_crawl(crawl_req) {
            Ok(snap) => snap,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "comments",
                        "message": scrub(&err.message),
                    }),
                );
                return;
            }
        };

        let should_stop = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ActiveTask::Comments {
                id,
                agent_task_id,
                pending_cancel,
            }) = st.active_task.as_mut()
            {
                if *id == task_seq {
                    *agent_task_id = Some(started.task_id.clone());
                    *pending_cancel
                } else {
                    false
                }
            } else {
                false
            }
        };

        if should_stop {
            let _ = self.agent_service.stop(&started.task_id);
        }

        // Wait until AgentService has completely finished persisting AND released its active slot.
        loop {
            match self
                .agent_service
                .wait_until_finished(&started.task_id, AGENT_WAIT_SLICE)
                .await
            {
                Ok(true) => break,
                Ok(false) => continue,
                Err(err) => {
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "error",
                            "mode": "comments",
                            "message": scrub(&err.message),
                        }),
                    );
                    return;
                }
            }
        }

        let snapshot = match self
            .agent_service
            .get_status(Some(&started.task_id), None)
        {
            Ok(snap) => snap,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "comments",
                        "message": scrub(&err.message),
                    }),
                );
                return;
            }
        };

        let outcome = self.agent_service.take_outcome(&started.task_id);

        if snapshot.status == RunStatus::Failed {
            if let Some(out) = outcome {
                if !out.comments.is_empty() {
                    let count = out.comments.len();
                    let stats = out.stats;
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.last_comments = out.comments;
                        st.last_comment_run_id = started.run_id.clone();
                    }
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "partial",
                            "mode": "comments",
                            "count": count,
                            "stats": stats,
                        }),
                    );
                }
            }
            let message = scrub(snapshot.error.as_deref().unwrap_or("评论任务失败"));
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "error",
                    "mode": "comments",
                    "message": message,
                }),
            );
            return;
        }

        let (comments_arc, stats) = match outcome {
            Some(out) => (out.comments, out.stats),
            None if snapshot.status == RunStatus::Cancelled => {
                (Arc::new(Vec::new()), CommentStats::default())
            }
            None => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "comments",
                        "message": "评论任务完成但结果不可用",
                    }),
                );
                return;
            }
        };

        let count = comments_arc.len();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_comments = comments_arc;
            st.last_comment_run_id = started.run_id;
        }

        for warning in &snapshot.warnings {
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "log",
                    "message": scrub(warning),
                }),
            );
        }

        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "stats",
                "mode": "comments",
                "stats": stats,
            }),
        );
        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "finished",
                "mode": "comments",
                "count": count,
                "stats": stats,
            }),
        );
    }

    fn is_pending_comment_cancel(&self, task_seq: u64) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(
            st.active_task,
            Some(ActiveTask::Comments {
                id,
                pending_cancel: true,
                ..
            }) if id == task_seq
        )
    }

    // ------------------------------------------------------------------------
    //  dynamics.start
    // ------------------------------------------------------------------------

    fn handle_dynamics_start(
        self: &Arc<Self>,
        request_id: &Value,
        params: Map<String, Value>,
    ) -> Result<(), String> {
        let uid = match params.get("uid") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => Some(
                n.as_i64()
                    .or_else(|| n.as_f64().map(|f| f as i64))
                    .ok_or_else(|| "无效的用户 UID".to_string())?,
            ),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(
                        trimmed
                            .parse::<i64>()
                            .map_err(|_| "无效的用户 UID".to_string())?,
                    )
                }
            }
            Some(_) => return Err("无效的用户 UID".to_string()),
        };

        if uid.is_none() && !self.logged_in.load(Ordering::SeqCst) {
            return Err("爬取关注页动态流需要先扫码登录".to_string());
        }

        let cancel = CrawlCancelToken::new();
        let task_seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.active_task.is_some() {
                return Err("已有任务正在运行".to_string());
            }
            let seq = self.next_task_seq.fetch_add(1, Ordering::SeqCst);
            st.active_task = Some(ActiveTask::Dynamics {
                id: seq,
                cancel: cancel.clone(),
            });
            seq
        };

        self.emit_task_started(request_id, ActiveMode::Dynamics);

        let inner = Arc::clone(self);
        self.runtime.spawn(async move {
            inner.run_dynamics(task_seq, uid, params, cancel).await;
        });
        Ok(())
    }

    async fn run_dynamics(
        self: Arc<Self>,
        task_seq: u64,
        uid: Option<i64>,
        params: Map<String, Value>,
        cancel: CrawlCancelToken,
    ) {
        let _guard = TaskCompletionGuard {
            inner: Arc::clone(&self),
            task_seq,
            mode: ActiveMode::Dynamics,
        };

        let max_pages_i64 = param_i64(&params, "max_pages").unwrap_or(20);
        let max_pages = max_pages_i64.max(0) as usize;
        let keyword = param_string(&params, "keyword").unwrap_or_default();
        let start_ts = param_i64(&params, "start_ts").unwrap_or(0);
        let end_ts = param_i64(&params, "end_ts").unwrap_or(0);

        let sink_for_cb = Arc::clone(&self.sink);
        let progress_cb: CrawlProgressCallback = Arc::new(move |msg: &str| {
            emit_crawl_log_and_progress(sink_for_cb.as_ref(), "dynamics", max_pages_i64, msg);
        });

        let result = match uid {
            None => {
                self.dynamic_backend
                    .crawl_following(&keyword, max_pages, start_ts, end_ts, progress_cb, cancel)
                    .await
            }
            Some(host_mid) => {
                self.dynamic_backend
                    .crawl_user(
                        host_mid,
                        &keyword,
                        max_pages,
                        start_ts,
                        end_ts,
                        progress_cb,
                        cancel,
                    )
                    .await
            }
        };

        match result {
            Ok(dynamics) => {
                let count = dynamics.len();
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.last_dynamics = Arc::new(dynamics);
                }
                let stats = json!({ "total": count });
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "stats",
                        "mode": "dynamics",
                        "stats": stats,
                    }),
                );
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "finished",
                        "mode": "dynamics",
                        "count": count,
                        "stats": stats,
                    }),
                );
            }
            Err(err) => {
                let count = err.records.len();
                let message = scrub(&err.message);
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.last_dynamics = Arc::new(err.records);
                }
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "partial",
                        "mode": "dynamics",
                        "count": count,
                        "stats": { "total": count },
                    }),
                );
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "dynamics",
                        "message": message,
                    }),
                );
            }
        }
    }

    // ------------------------------------------------------------------------
    //  task.stop
    // ------------------------------------------------------------------------

    fn stop_active_task(&self) -> ActiveMode {
        let mut agent_task_to_stop: Option<String> = None;
        let mut dynamic_cancel: Option<CrawlCancelToken> = None;
        let mut direct_analysis_cancel: Option<AnalysisCancelToken> = None;

        let active_mode = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match st.active_task.as_mut() {
                None => ActiveMode::Comments,
                Some(ActiveTask::Comments {
                    agent_task_id,
                    pending_cancel,
                    ..
                }) => {
                    if let Some(tid) = agent_task_id.clone() {
                        agent_task_to_stop = Some(tid);
                    } else {
                        *pending_cancel = true;
                    }
                    ActiveMode::Comments
                }
                Some(ActiveTask::Dynamics { cancel, .. }) => {
                    dynamic_cancel = Some(cancel.clone());
                    ActiveMode::Dynamics
                }
                Some(ActiveTask::Analysis {
                    agent_task_id,
                    pending_cancel,
                    direct_cancel,
                    ..
                }) => {
                    if let Some(tid) = agent_task_id.clone() {
                        agent_task_to_stop = Some(tid);
                    } else {
                        *pending_cancel = true;
                        direct_analysis_cancel = Some(direct_cancel.clone());
                    }
                    ActiveMode::Analysis
                }
            }
        };

        if let Some(tid) = agent_task_to_stop {
            let _ = self.agent_service.stop(&tid);
        }
        if let Some(cancel) = dynamic_cancel {
            cancel.cancel();
        }
        if let Some(cancel) = direct_analysis_cancel {
            cancel.cancel();
        }

        active_mode
    }

    // ------------------------------------------------------------------------
    //  qr.login.start / qr.login.cancel
    // ------------------------------------------------------------------------

    fn handle_qr_login_start(self: &Arc<Self>, request_id: &Value) -> Result<(), String> {
        let cancel = CrawlCancelToken::new();
        let qr_seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.qr_session.is_some() {
                return Err("扫码登录正在进行中".to_string());
            }
            let seq = self.next_task_seq.fetch_add(1, Ordering::SeqCst);
            st.qr_session = Some((seq, cancel.clone()));
            seq
        };

        emit_response(self.sink.as_ref(), request_id, true, json!({}));

        let inner = Arc::clone(self);
        self.runtime.spawn(async move {
            inner.run_qr_login(qr_seq, cancel).await;
        });
        Ok(())
    }

    async fn run_qr_login(self: Arc<Self>, qr_seq: u64, cancel: CrawlCancelToken) {
        let _guard = QrSlotGuard {
            inner: Arc::clone(&self),
            qr_seq,
        };

        let generated = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            res = self.qr_backend.generate_qrcode() => res,
        };

        let Some((qr_url, qrcode_key)) = generated else {
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "error",
                    "message": "获取二维码失败",
                }),
            );
            return;
        };

        if cancel.is_cancelled() {
            return;
        }

        let data_url = match render_qrcode_data_url(&qr_url) {
            Ok(url) => url,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "message": scrub(&err.message),
                    }),
                );
                return;
            }
        };

        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "qr",
                "image": data_url,
                "url": qr_url,
                "key": qrcode_key,
            }),
        );
        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "log",
                "message": "二维码已生成，请用哔哩哔哩客户端扫码",
            }),
        );

        while !cancel.is_cancelled() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(self.qr_poll_interval) => {}
            }

            if cancel.is_cancelled() {
                return;
            }

            let (code, cookies_opt) = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                res = self.qr_backend.poll_qrcode(&qrcode_key) => res,
            };

            if cancel.is_cancelled() {
                return;
            }

            match code {
                0 => {
                    let cookies = cookies_opt.unwrap_or_default();
                    let cookie_str = cookies
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("; ");
                    if !cookie_str.is_empty() {
                        // `AgentService` shares this `BilibiliApi` (`Arc<BilibiliApiInner>`), so
                        // updating `self.api` propagates the Cookie header to comment crawls while
                        // keeping `AgentService::cookie()` empty (preventing CLI-only
                        // `BILIBILI_COOKIE` warnings on desktop runs with unlocated comments).
                        self.api.set_cookie(&cookie_str);
                    }
                    self.logged_in.store(true, Ordering::SeqCst);
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "login.success",
                            "cookies": cookies,
                        }),
                    );
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "log",
                            "message": "扫码登录成功",
                        }),
                    );
                    return;
                }
                86090 => {
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "log",
                            "message": "已扫码，请在手机上确认登录",
                        }),
                    );
                }
                86038 => {
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "error",
                            "message": "二维码已过期",
                        }),
                    );
                    return;
                }
                86101 => {
                    // Waiting for scan.
                }
                other => {
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "log",
                            "message": format!("扫码状态: {other}"),
                        }),
                    );
                }
            }
        }
    }

    fn cancel_qr_poll(&self) {
        let session = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.qr_session.take()
        };
        if let Some((_, cancel)) = session {
            cancel.cancel();
        }
    }

    // ------------------------------------------------------------------------
    //  export.csv
    // ------------------------------------------------------------------------

    fn handle_export_csv(
        self: &Arc<Self>,
        request_id: Value,
        params: Map<String, Value>,
    ) -> Result<(), String> {
        let path = param_string(&params, "path")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "缺少导出路径".to_string())?;
        let kind = param_string(&params, "kind").unwrap_or_default();

        enum ExportSnapshot {
            Comments(Arc<Vec<Comment>>),
            Dynamics(Arc<Vec<Dynamic>>),
        }

        let snapshot = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match kind.as_str() {
                "comments" => ExportSnapshot::Comments(Arc::clone(&st.last_comments)),
                "dynamics" => ExportSnapshot::Dynamics(Arc::clone(&st.last_dynamics)),
                _ => return Err("未知导出类型".to_string()),
            }
        };

        let sink = Arc::clone(&self.sink);
        self.runtime.spawn(async move {
            let path_for_io = path.clone();
            let io_result = tokio::task::spawn_blocking(move || match snapshot {
                ExportSnapshot::Comments(comments) => {
                    CsvExporter::export_comments(&comments, &path_for_io, None, false)
                }
                ExportSnapshot::Dynamics(dynamics) => {
                    CsvExporter::export_dynamics(&dynamics, &path_for_io, None, false)
                }
            })
            .await;

            match io_result {
                Ok(Ok(true)) => {
                    emit_response(
                        sink.as_ref(),
                        &request_id,
                        true,
                        json!({ "path": path }),
                    );
                    emit_event(
                        sink.as_ref(),
                        json!({
                            "event": "log",
                            "message": format!("CSV 已导出: {path}"),
                        }),
                    );
                }
                _ => {
                    let message = "导出失败，没有可导出的数据或写入失败";
                    emit_response(
                        sink.as_ref(),
                        &request_id,
                        false,
                        json!({ "error": message }),
                    );
                    emit_event(
                        sink.as_ref(),
                        json!({
                            "event": "error",
                            "message": message,
                        }),
                    );
                }
            }
        });

        Ok(())
    }

    // ------------------------------------------------------------------------
    //  analysis.start
    // ------------------------------------------------------------------------

    fn handle_analysis_start(
        self: &Arc<Self>,
        request_id: &Value,
        params: Map<String, Value>,
    ) -> Result<(), String> {
        let direct_cancel = AnalysisCancelToken::new();
        let task_seq = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.active_task.is_some() {
                return Err("已有任务正在运行".to_string());
            }
            let seq = self.next_task_seq.fetch_add(1, Ordering::SeqCst);
            st.active_task = Some(ActiveTask::Analysis {
                id: seq,
                agent_task_id: None,
                pending_cancel: false,
                direct_cancel: direct_cancel.clone(),
            });
            seq
        };

        self.emit_task_started(request_id, ActiveMode::Analysis);

        let inner = Arc::clone(self);
        self.runtime.spawn(async move {
            inner.run_analysis(task_seq, params, direct_cancel).await;
        });
        Ok(())
    }

    async fn run_analysis(
        self: Arc<Self>,
        task_seq: u64,
        params: Map<String, Value>,
        direct_cancel: AnalysisCancelToken,
    ) {
        let _guard = TaskCompletionGuard {
            inner: Arc::clone(&self),
            task_seq,
            mode: ActiveMode::Analysis,
        };

        let (last_comment_run_id, last_comments, last_dynamics) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.last_comment_run_id.clone(),
                Arc::clone(&st.last_comments),
                Arc::clone(&st.last_dynamics),
            )
        };

        let source_param = param_string(&params, "source");
        if source_param.as_deref() == Some("comments") && !last_comment_run_id.is_empty() {
            self.run_comment_analysis(task_seq, &last_comment_run_id, &last_comments, params)
                .await;
        } else {
            self.run_direct_analysis(&last_comments, &last_dynamics, params, direct_cancel)
                .await;
        }
    }

    async fn run_comment_analysis(
        &self,
        task_seq: u64,
        run_id: &str,
        comments: &Arc<Vec<Comment>>,
        params: Map<String, Value>,
    ) {
        if self.is_pending_analysis_cancel(task_seq) {
            self.emit_analysis_cancelled("分析已被取消");
            return;
        }

        let credentials = match parse_llm_credentials(params.get("llm_config")) {
            Ok(creds) => creds,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "analysis",
                        "message": scrub(&err),
                    }),
                );
                return;
            }
        };

        let sample_size = param_usize(&params, "sample_size").unwrap_or(300);
        let strategy = param_string(&params, "strategy")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "sample".to_string());
        let batch_size = param_usize(&params, "batch_size");
        let chart_keys = param_string_list(&params, "chart_keys");
        let custom_modules = param_custom_modules(&params, "custom_modules");

        let mut req = AnalyzeRequest::new(run_id.to_string())
            .with_sample_size(sample_size)
            .with_strategy(strategy)
            .with_credentials(credentials)
            // Frontend renders the word cloud directly from `word_counts` via SVG.
            .with_generate_word_cloud_image(false);
        if let Some(bs) = batch_size {
            req = req.with_batch_size(bs);
        }
        if let Some(keys) = chart_keys {
            req = req.with_chart_keys(keys);
        }
        if let Some(mods) = custom_modules {
            req = req.with_custom_modules(mods);
        }

        let started = match self.agent_service.start_analyze(req) {
            Ok(snap) => snap,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "analysis",
                        "message": scrub(&err.message),
                    }),
                );
                return;
            }
        };

        let should_stop = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ActiveTask::Analysis {
                id,
                agent_task_id,
                pending_cancel,
                ..
            }) = st.active_task.as_mut()
            {
                if *id == task_seq {
                    *agent_task_id = Some(started.task_id.clone());
                    *pending_cancel
                } else {
                    false
                }
            } else {
                false
            }
        };

        if should_stop {
            let _ = self.agent_service.stop(&started.task_id);
        }

        // Wait strictly until AgentService finishes persisting AND releases its single-task slot.
        loop {
            match self
                .agent_service
                .wait_until_finished(&started.task_id, AGENT_WAIT_SLICE)
                .await
            {
                Ok(true) => break,
                Ok(false) => continue,
                Err(err) => {
                    emit_event(
                        self.sink.as_ref(),
                        json!({
                            "event": "error",
                            "mode": "analysis",
                            "message": scrub(&err.message),
                        }),
                    );
                    return;
                }
            }
        }

        let snapshot = match self
            .agent_service
            .get_status(Some(&started.task_id), None)
        {
            Ok(snap) => snap,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "analysis",
                        "message": scrub(&err.message),
                    }),
                );
                return;
            }
        };

        if snapshot.status == RunStatus::Cancelled {
            self.emit_analysis_cancelled("分析已被取消");
            return;
        }
        if snapshot.status == RunStatus::Failed {
            let message = scrub(snapshot.error.as_deref().unwrap_or("分析任务失败"));
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "error",
                    "mode": "analysis",
                    "message": message,
                }),
            );
            return;
        }

        let outcome = self.agent_service.take_outcome(&started.task_id);
        let Some(result_arc) = outcome.and_then(|o| o.analysis) else {
            emit_event(
                self.sink.as_ref(),
                json!({
                    "event": "error",
                    "mode": "analysis",
                    "message": "分析任务完成但结果不可用",
                }),
            );
            return;
        };

        // Snapshot analyzed run's provenance so later crawls cannot overwrite report metadata.
        let report_context = self.agent_service.report_context(run_id, comments);
        let display_result = result_arc.to_display_json();
        let analyzed_count = result_arc.meta.analyzed_records;
        let overview = result_arc.overview.clone();

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_analysis = Some(StoredAnalysis {
                result: result_arc,
                report_context,
            });
        }

        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "finished",
                "mode": "analysis",
                "count": analyzed_count,
                "stats": overview,
                "result": display_result,
            }),
        );
    }

    async fn run_direct_analysis(
        &self,
        comments: &Arc<Vec<Comment>>,
        dynamics: &Arc<Vec<Dynamic>>,
        params: Map<String, Value>,
        cancel: AnalysisCancelToken,
    ) {
        if cancel.is_cancelled() {
            self.emit_analysis_cancelled("分析已被取消");
            return;
        }

        let llm_config = match parse_llm_config(params.get("llm_config")) {
            Ok(cfg) => cfg,
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "analysis",
                        "message": scrub(&err),
                    }),
                );
                return;
            }
        };
        if !llm_config.api_key.is_empty() {
            register_secret(&llm_config.api_key);
        }

        let analysis_params = AnalysisParams {
            source: param_string(&params, "source"),
            strategy: param_string(&params, "strategy"),
            sample_size: param_usize(&params, "sample_size"),
            batch_size: param_usize(&params, "batch_size"),
            chart_keys: param_string_list(&params, "chart_keys"),
            custom_modules: param_custom_modules(&params, "custom_modules"),
            llm_config,
            generate_word_cloud_image: Some(false),
            enforce_custom_module_limits: false,
            ..AnalysisParams::default()
        };

        let comment_inputs = comments_to_inputs(comments);
        let dynamic_inputs = dynamics_to_inputs(dynamics);

        let sink_for_cb = Arc::clone(&self.sink);
        let progress_cb: bilibili_crawler_analysis::ProgressCallback =
            Arc::new(move |message: &str, percent: u8| {
                emit_event(
                    sink_for_cb.as_ref(),
                    json!({
                        "event": "analysis.progress",
                        "message": scrub(message),
                        "percent": percent,
                    }),
                );
            });

        let outcome = self
            .analysis_backend
            .analyze(
                &comment_inputs,
                &dynamic_inputs,
                &analysis_params,
                Some(progress_cb),
                cancel.clone(),
            )
            .await;

        match outcome {
            Ok(result) => {
                // Cancel-after-return race guard: if stop arrived right as analyze returned,
                // settle as cancelled and NEVER emit finished or overwrite last_analysis.
                if cancel.is_cancelled() {
                    self.emit_analysis_cancelled("分析已被取消");
                    return;
                }
                let result_arc = Arc::new(result);
                let display_result = result_arc.to_display_json();
                let analyzed_count = result_arc.meta.analyzed_records;
                let overview = result_arc.overview.clone();
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.last_analysis = Some(StoredAnalysis {
                        result: result_arc,
                        report_context: ReportContext::default(),
                    });
                }
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "finished",
                        "mode": "analysis",
                        "count": analyzed_count,
                        "stats": overview,
                        "result": display_result,
                    }),
                );
            }
            Err(err) if err.is_cancelled() => {
                let msg = if err.message.trim().is_empty() {
                    "分析已被取消"
                } else {
                    err.message.as_str()
                };
                self.emit_analysis_cancelled(msg);
            }
            Err(err) => {
                emit_event(
                    self.sink.as_ref(),
                    json!({
                        "event": "error",
                        "mode": "analysis",
                        "message": scrub(&err.message),
                    }),
                );
            }
        }
    }

    fn is_pending_analysis_cancel(&self, task_seq: u64) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        matches!(
            st.active_task,
            Some(ActiveTask::Analysis {
                id,
                pending_cancel: true,
                ..
            }) if id == task_seq
        )
    }

    fn emit_analysis_cancelled(&self, message: &str) {
        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "cancelled",
                "mode": "analysis",
                "message": scrub(message),
            }),
        );
        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "log",
                "message": "分析任务已取消",
            }),
        );
    }

    // ------------------------------------------------------------------------
    //  analysis.latest
    // ------------------------------------------------------------------------

    fn handle_analysis_latest(&self, request_id: &Value) -> Result<(), String> {
        let stored = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_analysis.clone()
        };
        let Some(stored) = stored else {
            return Err("暂无分析结果".to_string());
        };
        let display = stored.result.to_display_json();
        emit_response(
            self.sink.as_ref(),
            request_id,
            true,
            json!({ "result": display }),
        );
        Ok(())
    }

    // ------------------------------------------------------------------------
    //  analysis.export
    // ------------------------------------------------------------------------

    fn handle_analysis_export(
        self: &Arc<Self>,
        request_id: Value,
        params: Map<String, Value>,
    ) -> Result<(), String> {
        let stored = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_analysis.clone()
        }
        .ok_or_else(|| "没有可导出的分析结果".to_string())?;

        let path = param_string(&params, "path")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "缺少导出路径".to_string())?;

        let export_format = param_string(&params, "format")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "markdown".to_string());

        if export_format != "json" && export_format != "markdown" {
            return Err("未知分析导出格式".to_string());
        }

        let raw_assets = params.get("chart_assets").cloned();
        let sink = Arc::clone(&self.sink);
        let analysis_backend = Arc::clone(&self.analysis_backend);

        self.runtime.spawn(async move {
            let target_path = PathBuf::from(&path);
            let export_result = tokio::task::spawn_blocking(move || -> Result<String, String> {
                if let Some(parent) = target_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent)
                            .map_err(|err| format!("创建导出目录失败: {err}"))?;
                    }
                }

                if export_format == "json" {
                    let payload = serde_json::to_string_pretty(stored.result.as_ref())
                        .map_err(|err| format!("序列化分析结果失败: {err}"))?;
                    fs::write(&target_path, scrub(&payload))
                        .map_err(|err| format!("写入 JSON 报告失败: {err}"))?;
                } else {
                    let assets = parse_chart_assets(raw_assets.as_ref());
                    let stem = target_path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("report");
                    let asset_dir_name = format!("{stem}_assets");

                    if !assets.is_empty() {
                        let asset_dir = target_path.with_file_name(&asset_dir_name);
                        fs::create_dir_all(&asset_dir)
                            .map_err(|err| format!("创建图表资源目录失败: {err}"))?;
                        for asset in &assets {
                            let dest = asset_dir.join(&asset.filename);
                            match &asset.payload {
                                ChartAssetPayload::Svg(svg_text) => {
                                    fs::write(&dest, scrub(svg_text))
                                        .map_err(|err| format!("写入图表文件失败: {err}"))?;
                                }
                                ChartAssetPayload::Bytes(bytes) => {
                                    fs::write(&dest, bytes)
                                        .map_err(|err| format!("写入图表文件失败: {err}"))?;
                                }
                            }
                        }
                    }

                    let mut export_context = stored.report_context.clone();
                    export_context.chart_assets = assets
                        .iter()
                        .map(|a| ChartAssetRef {
                            key: a.key.clone(),
                            filename: a.filename.clone(),
                            title: a.title.clone(),
                        })
                        .collect();
                    export_context.asset_dir_name = if assets.is_empty() {
                        String::new()
                    } else {
                        asset_dir_name
                    };

                    let report = analysis_backend
                        .render_report(&stored.result, &export_context)
                        .unwrap_or_else(|| stored.result.report_markdown.clone());
                    fs::write(&target_path, scrub(&report))
                        .map_err(|err| format!("写入 Markdown 报告失败: {err}"))?;
                }

                Ok(target_path.to_string_lossy().to_string())
            })
            .await;

            match export_result {
                Ok(Ok(written_path)) => {
                    emit_response(
                        sink.as_ref(),
                        &request_id,
                        true,
                        json!({ "path": written_path }),
                    );
                    emit_event(
                        sink.as_ref(),
                        json!({
                            "event": "log",
                            "message": format!("分析报告已导出: {written_path}"),
                        }),
                    );
                }
                Ok(Err(err)) => {
                    let safe_err = scrub(&err);
                    emit_response(
                        sink.as_ref(),
                        &request_id,
                        false,
                        json!({ "error": safe_err }),
                    );
                    emit_event(
                        sink.as_ref(),
                        json!({
                            "event": "error",
                            "message": safe_err,
                        }),
                    );
                }
                Err(join_err) => {
                    let safe_err = scrub(&format!("导出任务异常中止: {join_err}"));
                    emit_response(
                        sink.as_ref(),
                        &request_id,
                        false,
                        json!({ "error": safe_err }),
                    );
                    emit_event(
                        sink.as_ref(),
                        json!({
                            "event": "error",
                            "message": safe_err,
                        }),
                    );
                }
            }
        });

        Ok(())
    }

    fn emit_task_started(&self, request_id: &Value, mode: ActiveMode) {
        emit_response(self.sink.as_ref(), request_id, true, json!({}));
        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "progress",
                "status": "running",
                "mode": mode.as_str(),
                "percent": 0,
            }),
        );
        emit_event(
            self.sink.as_ref(),
            json!({
                "event": "log",
                "message": format!("{}任务已启动", mode.start_label()),
            }),
        );
    }
}

// ============================================================================
//  Protocol & Parsing Helpers
// ============================================================================

fn emit_event(sink: &dyn EventSink, mut payload: Value) {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("kind".to_string(), Value::String("event".to_string()));
    }
    sink.emit(payload);
}

fn emit_response(sink: &dyn EventSink, request_id: &Value, ok: bool, mut extra: Value) {
    let mut map = match extra.as_object_mut() {
        Some(obj) => std::mem::take(obj),
        None => Map::new(),
    };
    map.insert("kind".to_string(), Value::String("response".to_string()));
    map.insert("id".to_string(), request_id.clone());
    map.insert("ok".to_string(), Value::Bool(ok));
    sink.emit(Value::Object(map));
}

fn emit_crawl_log_and_progress(sink: &dyn EventSink, mode: &str, max_pages: i64, message: &str) {
    let safe_msg = scrub(message);
    emit_event(sink, json!({ "event": "log", "message": safe_msg }));
    if max_pages <= 0 {
        return;
    }
    if let Some(caps) = RE_PAGE_NUM.captures(&safe_msg) {
        if let Some(page) = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok()) {
            let current_page = page.max(1);
            let percent = (((current_page as f64 / max_pages as f64) * 100.0) as i64).clamp(1, 99);
            emit_event(
                sink,
                json!({
                    "event": "progress",
                    "status": "running",
                    "mode": mode,
                    "percent": percent,
                }),
            );
        }
    }
}

fn parse_llm_credentials(value: Option<&Value>) -> Result<LlmCredentials, String> {
    match value {
        None | Some(Value::Null) => Ok(LlmCredentials::new("", "", "", "desktop")),
        Some(obj @ Value::Object(_)) => {
            LlmCredentials::from_config(obj, "desktop").map_err(|err| err.message)
        }
        Some(_) => Err("llm_config must be a JSON object".to_string()),
    }
}

fn parse_llm_config(value: Option<&Value>) -> Result<LlmConfig, String> {
    let creds = parse_llm_credentials(value)?;
    Ok(LlmConfig {
        api_key: creds.api_key,
        base_url: creds.base_url,
        model: creds.model,
    })
}

fn param_string(params: &Map<String, Value>, key: &str) -> Option<String> {
    match params.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

fn param_bool(params: &Map<String, Value>, key: &str) -> Option<bool> {
    params.get(key).and_then(Value::as_bool)
}

fn param_i64(params: &Map<String, Value>, key: &str) -> Option<i64> {
    match params.get(key)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn param_usize(params: &Map<String, Value>, key: &str) -> Option<usize> {
    let val = param_i64(params, key)?;
    usize::try_from(val).ok()
}

fn param_string_list(params: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    let arr = params.get(key)?.as_array()?;
    let items: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    Some(items)
}

fn param_custom_modules(
    params: &Map<String, Value>,
    key: &str,
) -> Option<Vec<CustomAnalysisModule>> {
    let arr = params.get(key)?.as_array()?;
    let mut modules = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_object() {
            if let Ok(parsed) = serde_json::from_value::<CustomAnalysisModule>(item.clone()) {
                modules.push(parsed);
            }
        }
    }
    Some(modules)
}

struct PreparedChartAsset {
    key: String,
    title: String,
    filename: String,
    payload: ChartAssetPayload,
}

enum ChartAssetPayload {
    Svg(String),
    Bytes(Vec<u8>),
}

fn sanitize_asset_filename(filename: &str) -> String {
    let mut safe = RE_UNSAFE_FILENAME_CHAR
        .replace_all(filename, "-")
        .into_owned();
    while safe.contains("..") {
        safe = safe.replace("..", "-");
    }
    safe.trim_start_matches('.').to_string()
}

fn parse_chart_assets(value: Option<&Value>) -> Vec<PreparedChartAsset> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut assets = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let filename = obj
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if filename.is_empty() {
            continue;
        }
        let key = obj
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let svg = obj.get("svg").and_then(Value::as_str).unwrap_or_default();
        let data_url = obj
            .get("data_url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let file_path = obj
            .get("file_path")
            .and_then(Value::as_str)
            .unwrap_or_default();

        let lower_name = filename.to_ascii_lowercase();
        let payload = if lower_name.ends_with(".svg") {
            if svg.trim_start().starts_with("<svg") {
                Some(ChartAssetPayload::Svg(svg.to_string()))
            } else if let Some(b64) = data_url.strip_prefix("data:image/svg+xml;base64,") {
                base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .filter(|text| text.trim_start().starts_with("<svg"))
                    .map(ChartAssetPayload::Svg)
            } else if !file_path.is_empty() && Path::new(file_path).is_file() {
                fs::read_to_string(file_path)
                    .ok()
                    .filter(|text| text.trim_start().starts_with("<svg"))
                    .map(ChartAssetPayload::Svg)
            } else {
                None
            }
        } else if lower_name.ends_with(".png") {
            if let Some(b64) = data_url.strip_prefix("data:image/png;base64,") {
                base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .ok()
                    .map(ChartAssetPayload::Bytes)
            } else if !file_path.is_empty() && Path::new(file_path).is_file() {
                fs::read(file_path).ok().map(ChartAssetPayload::Bytes)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(payload) = payload {
            let safe_filename = sanitize_asset_filename(filename);
            if !safe_filename.is_empty() {
                assets.push(PreparedChartAsset {
                    key,
                    title,
                    filename: safe_filename,
                    payload,
                });
            }
        }
    }

    assets
}
