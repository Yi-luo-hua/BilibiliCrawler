//! `AgentService`: stateful single-slot orchestration for Bilibili comment crawling and LLM analysis.
//!
//! Full parity with `bilibili_crawler/service/agent_service.py`:
//! - Single active task slot (`ErrorCode::Busy` if already running); slot released strictly
//!   AFTER persistence finishes and BEFORE completion waiters wake.
//! - Cooperative cancellation across pre-crawl, mid-crawl (preserving partial comments),
//!   mid-analysis, export-phase race (preventing `EXPORTING` from rolling back `CANCELLING`),
//!   and cancel-on-return (persisting paid-for analysis before settling `CANCELLED`).
//! - Schema v2 `analysis-attempts/<task_id>/` isolation so failed or cancelled re-analyses
//!   never degrade the prior committed report or root compatibility aliases.
//! - Zero full-list `deepcopy`: comments travel in `Arc<Vec<Comment>>` and results in
//!   `Arc<AnalysisResult>`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use bilibili_crawler_analysis::aggregation::{no_location_warning_for, NO_LOCATION_WARNING};
use bilibili_crawler_analysis::processor::LlmAnalysisProcessor;
use bilibili_crawler_analysis::prompt::normalize_custom_modules;
use bilibili_crawler_analysis::provider_errors::AnalysisError;
use bilibili_crawler_analysis::report::build_markdown_report;
use bilibili_crawler_analysis::types::{
    AnalysisParams, AnalysisPlatform, AnalysisResult, CancelToken as AnalysisCancelToken,
    CommentInput, CustomAnalysisModule, DynamicInput, ReportContext,
};
use bilibili_crawler_core::api::BilibiliApi;
use bilibili_crawler_core::comment_crawler::{
    CancelToken as CrawlCancelToken, CommentCrawler, ProgressCallback as CrawlProgressCallback,
};
use bilibili_crawler_core::credentials::{
    register_secret, resolve_bilibili_cookie, resolve_llm_credentials, scrub, LlmCredentials,
};
use bilibili_crawler_core::data_processor::DataProcessor;
use bilibili_crawler_core::models::{
    CallerPolicy, Comment, CommentStats, ErrorCode, EventKind, RunStatus, ServiceError, TargetInfo,
    TaskEvent, TaskKind, TaskOutcome, TaskSnapshot, SAMPLE_SIZE_DEFAULT,
    SAMPLE_SIZE_WARN_THRESHOLD,
};
use bilibili_crawler_core::platform::{
    parse_crawl_target, CommentEncoding, CommentSort, CrawlTarget, Platform,
};
use bilibili_crawler_core::run_store::{new_run_id, RunStore, ANALYSIS_JSON, ANALYSIS_KEYS};
use chrono::Local;
use serde_json::{json, Map, Value};
use tokio::sync::Notify;

use crate::convert::{
    comments_to_inputs_for, comments_to_quote_sources, credentials_to_llm_config,
    error_code_from_str, format_pubdate, platform_to_analysis, with_generated_module_ids,
    word_cloud_chart_assets,
};

/// One progress queue item `(percent 0..=100, stage_message)`.
pub type ProgressEvent = (u8, String);

/// Adapter listener callback receiving typed [`TaskEvent`] updates.
pub type EventListener = Arc<dyn Fn(TaskEvent) + Send + Sync>;

/// Credentials resolver invoked per analysis call when explicit credentials are not provided.
pub type CredentialsResolver = Arc<dyn Fn() -> Result<LlmCredentials, ServiceError> + Send + Sync>;

/// Output returned by a [`CommentCrawlerBackend`] execution.
#[derive(Debug, Clone, Default)]
pub struct CrawlBackendOutput {
    pub comments: Vec<Comment>,
    pub target_info: Option<TargetInfo>,
    pub reply_warnings: Vec<String>,
    pub error: Option<String>,
}

/// Pluggable async comment crawler backend (defaults to [`CommentCrawler`]).
pub trait CommentCrawlerBackend: Send + Sync {
    fn crawl<'a>(
        &'a self,
        url: &'a str,
        include_replies: bool,
        max_pages: i64,
        sort_mode: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> Pin<Box<dyn Future<Output = CrawlBackendOutput> + Send + 'a>>;
}

/// Pluggable async analysis backend (defaults to [`LlmAnalysisProcessor`]).
pub trait AnalysisBackend: Send + Sync {
    fn analyze<'a>(
        &'a self,
        comments: &'a [CommentInput],
        dynamics: &'a [DynamicInput],
        params: &'a AnalysisParams,
        progress: Option<bilibili_crawler_analysis::ProgressCallback>,
        cancel: AnalysisCancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<AnalysisResult, AnalysisError>> + Send + 'a>>;

    /// Re-render `report_markdown` with run provenance and chart asset links.
    ///
    /// Return `None` to keep the processor's own `result.report_markdown` verbatim.
    fn render_report(&self, result: &AnalysisResult, context: &ReportContext) -> Option<String> {
        Some(build_markdown_report(result, Some(context)))
    }
}

/// Default crawler backend backed by a shared [`BilibiliApi`].
pub struct DefaultCommentCrawlerBackend {
    api: BilibiliApi,
}

impl DefaultCommentCrawlerBackend {
    pub fn new(api: BilibiliApi) -> Self {
        Self { api }
    }
}

impl CommentCrawlerBackend for DefaultCommentCrawlerBackend {
    fn crawl<'a>(
        &'a self,
        url: &'a str,
        include_replies: bool,
        max_pages: i64,
        sort_mode: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> Pin<Box<dyn Future<Output = CrawlBackendOutput> + Send + 'a>> {
        Box::pin(async move {
            let crawler = CommentCrawler::new(self.api.clone())
                .with_progress_callback(move |msg| progress(msg))
                .with_cancel_token(cancel);
            let res = crawler
                .crawl_comments(url, include_replies, max_pages, sort_mode)
                .await;
            let target_info = crawler.target_info();
            let reply_warnings = crawler.reply_warnings();
            match res {
                Ok(comments) => CrawlBackendOutput {
                    comments,
                    target_info,
                    reply_warnings,
                    error: None,
                },
                Err(err) => CrawlBackendOutput {
                    comments: err.records,
                    target_info,
                    reply_warnings,
                    error: Some(err.message),
                },
            }
        })
    }
}

/// Default analysis backend backed by a shared [`LlmAnalysisProcessor`].
pub struct DefaultAnalysisBackend {
    processor: LlmAnalysisProcessor,
}

impl DefaultAnalysisBackend {
    pub fn new(processor: LlmAnalysisProcessor) -> Self {
        Self { processor }
    }
}

impl Default for DefaultAnalysisBackend {
    fn default() -> Self {
        Self::new(LlmAnalysisProcessor::new())
    }
}

impl AnalysisBackend for DefaultAnalysisBackend {
    fn analyze<'a>(
        &'a self,
        comments: &'a [CommentInput],
        dynamics: &'a [DynamicInput],
        params: &'a AnalysisParams,
        progress: Option<bilibili_crawler_analysis::ProgressCallback>,
        cancel: AnalysisCancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<AnalysisResult, AnalysisError>> + Send + 'a>> {
        Box::pin(async move {
            self.processor
                .analyze(comments, dynamics, params, progress, Some(cancel))
                .await
        })
    }
}

/// Request parameters for [`AgentService::start_crawl`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrawlRequest {
    pub url: String,
    pub max_pages: Option<i64>,
    pub include_replies: bool,
    pub sort_mode: i64,
    pub platform: Option<Platform>,
}

impl CrawlRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            max_pages: None,
            include_replies: true,
            sort_mode: 3,
            platform: None,
        }
    }

    pub fn with_max_pages(mut self, max_pages: i64) -> Self {
        self.max_pages = Some(max_pages);
        self
    }

    pub fn with_max_pages_opt(mut self, max_pages: Option<i64>) -> Self {
        self.max_pages = max_pages;
        self
    }

    pub fn with_include_replies(mut self, include_replies: bool) -> Self {
        self.include_replies = include_replies;
        self
    }

    pub fn with_sort_mode(mut self, sort_mode: i64) -> Self {
        self.sort_mode = sort_mode;
        self
    }

    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = Some(platform);
        self
    }

    pub fn with_platform_opt(mut self, platform: Option<Platform>) -> Self {
        self.platform = platform;
        self
    }
}

impl From<&str> for CrawlRequest {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for CrawlRequest {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

/// Request parameters for [`AgentService::start_analyze`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzeRequest {
    pub run_id: String,
    pub sample_size: Option<usize>,
    pub strategy: Option<String>,
    pub chart_keys: Option<Vec<String>>,
    pub batch_size: Option<usize>,
    pub credentials: Option<LlmCredentials>,
    pub custom_modules: Option<Vec<CustomAnalysisModule>>,
    pub generate_word_cloud_image: Option<bool>,
    pub word_cloud_theme: Option<String>,
    pub enforce_custom_module_limits: bool,
}

impl AnalyzeRequest {
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            sample_size: None,
            strategy: None,
            chart_keys: None,
            batch_size: None,
            credentials: None,
            custom_modules: None,
            generate_word_cloud_image: None,
            word_cloud_theme: None,
            enforce_custom_module_limits: false,
        }
    }

    pub fn with_sample_size(mut self, sample_size: usize) -> Self {
        self.sample_size = Some(sample_size);
        self
    }

    pub fn with_strategy(mut self, strategy: impl Into<String>) -> Self {
        self.strategy = Some(strategy.into());
        self
    }

    pub fn with_chart_keys(mut self, chart_keys: Vec<String>) -> Self {
        self.chart_keys = Some(chart_keys);
        self
    }

    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = Some(batch_size);
        self
    }

    pub fn with_credentials(mut self, credentials: LlmCredentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    pub fn with_custom_modules(mut self, custom_modules: Vec<CustomAnalysisModule>) -> Self {
        self.custom_modules = Some(custom_modules);
        self
    }

    pub fn with_generate_word_cloud_image(mut self, generate: bool) -> Self {
        self.generate_word_cloud_image = Some(generate);
        self
    }

    pub fn with_word_cloud_theme(mut self, theme: impl Into<String>) -> Self {
        self.word_cloud_theme = Some(theme.into());
        self
    }

    pub fn with_enforce_custom_module_limits(mut self, enforce: bool) -> Self {
        self.enforce_custom_module_limits = enforce;
        self
    }
}

impl From<&str> for AnalyzeRequest {
    fn from(run_id: &str) -> Self {
        Self::new(run_id)
    }
}

impl From<String> for AnalyzeRequest {
    fn from(run_id: String) -> Self {
        Self::new(run_id)
    }
}

/// Request parameters for [`AgentService::start_crawl_and_analyze`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrawlAndAnalyzeRequest {
    pub crawl: CrawlRequest,
    pub sample_size: Option<usize>,
    pub strategy: Option<String>,
    pub chart_keys: Option<Vec<String>>,
    pub batch_size: Option<usize>,
    pub credentials: Option<LlmCredentials>,
    pub custom_modules: Option<Vec<CustomAnalysisModule>>,
    pub generate_word_cloud_image: Option<bool>,
    pub word_cloud_theme: Option<String>,
    pub enforce_custom_module_limits: bool,
}

impl CrawlAndAnalyzeRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            crawl: CrawlRequest::new(url),
            sample_size: None,
            strategy: None,
            chart_keys: None,
            batch_size: None,
            credentials: None,
            custom_modules: None,
            generate_word_cloud_image: None,
            word_cloud_theme: None,
            enforce_custom_module_limits: false,
        }
    }

    pub fn with_max_pages(mut self, max_pages: i64) -> Self {
        self.crawl.max_pages = Some(max_pages);
        self
    }

    pub fn with_include_replies(mut self, include_replies: bool) -> Self {
        self.crawl.include_replies = include_replies;
        self
    }

    pub fn with_sort_mode(mut self, sort_mode: i64) -> Self {
        self.crawl.sort_mode = sort_mode;
        self
    }

    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.crawl.platform = Some(platform);
        self
    }

    pub fn with_platform_opt(mut self, platform: Option<Platform>) -> Self {
        self.crawl.platform = platform;
        self
    }

    pub fn with_sample_size(mut self, sample_size: usize) -> Self {
        self.sample_size = Some(sample_size);
        self
    }

    pub fn with_strategy(mut self, strategy: impl Into<String>) -> Self {
        self.strategy = Some(strategy.into());
        self
    }

    pub fn with_chart_keys(mut self, chart_keys: Vec<String>) -> Self {
        self.chart_keys = Some(chart_keys);
        self
    }

    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = Some(batch_size);
        self
    }

    pub fn with_credentials(mut self, credentials: LlmCredentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    pub fn with_custom_modules(mut self, custom_modules: Vec<CustomAnalysisModule>) -> Self {
        self.custom_modules = Some(custom_modules);
        self
    }

    pub fn with_generate_word_cloud_image(mut self, generate: bool) -> Self {
        self.generate_word_cloud_image = Some(generate);
        self
    }

    pub fn with_word_cloud_theme(mut self, theme: impl Into<String>) -> Self {
        self.word_cloud_theme = Some(theme.into());
        self
    }

    pub fn with_enforce_custom_module_limits(mut self, enforce: bool) -> Self {
        self.enforce_custom_module_limits = enforce;
        self
    }
}

impl From<&str> for CrawlAndAnalyzeRequest {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for CrawlAndAnalyzeRequest {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

/// Heavy results retained for adapters (`retain_outcome = true`) without full-list deepcopy.
///
/// Comments are stored in `Arc<Vec<Comment>>` and the untouched analysis output in
/// `Option<Arc<AnalysisResult>>`, so both desktop display projection (`to_display_json`)
/// and Markdown export (`build_markdown_report`) operate without extra clones or JSON round-trips.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceOutcome {
    pub task_id: String,
    pub run_id: String,
    pub comments: Arc<Vec<Comment>>,
    pub stats: CommentStats,
    pub analysis: Option<Arc<AnalysisResult>>,
}

impl ServiceOutcome {
    /// Serialize the untouched analysis result to JSON `Value`, if analysis ran.
    pub fn analysis_value(&self) -> Option<Value> {
        self.analysis
            .as_ref()
            .and_then(|res| serde_json::to_value(res.as_ref()).ok())
    }

    /// Convert into [`bilibili_crawler_core::TaskOutcome`], unwrapping `Arc` without copying when unique.
    pub fn into_task_outcome(self) -> TaskOutcome {
        let analysis = self.analysis_value();
        let comments = Arc::try_unwrap(self.comments).unwrap_or_else(|arc| (*arc).clone());
        TaskOutcome {
            task_id: self.task_id,
            run_id: self.run_id,
            comments,
            stats: self.stats,
            analysis,
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedCrawlParams {
    url: String,
    platform: Platform,
    max_pages: i64,
    include_replies: bool,
    sort_mode: i64,
    effective_sort: CommentSort,
    crawler_sort_mode: i64,
}

impl ResolvedCrawlParams {
    fn to_public_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("url".to_string(), Value::String(self.url.clone()));
        map.insert(
            "platform".to_string(),
            Value::String(self.platform.as_str().to_string()),
        );
        map.insert(
            "comment_encoding".to_string(),
            Value::String(self.platform.default_comment_encoding().as_str().to_string()),
        );
        map.insert("max_pages".to_string(), Value::from(self.max_pages));
        map.insert(
            "include_replies".to_string(),
            Value::Bool(self.include_replies),
        );
        map.insert("sort_mode".to_string(), Value::from(self.sort_mode));
        if self.platform == Platform::Douyin {
            if let Ok(val) = serde_json::to_value(self.effective_sort) {
                map.insert("effective_sort".to_string(), val);
            }
        }
        map
    }
}

#[derive(Debug, Clone)]
struct ResolvedAnalysisParams {
    params: AnalysisParams,
}

impl ResolvedAnalysisParams {
    fn to_public_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "source".to_string(),
            Value::String(
                self.params
                    .source
                    .clone()
                    .unwrap_or_else(|| "comments".to_string()),
            ),
        );
        map.insert(
            "strategy".to_string(),
            Value::String(
                self.params
                    .strategy
                    .clone()
                    .unwrap_or_else(|| "sample".to_string()),
            ),
        );
        map.insert(
            "sample_size".to_string(),
            Value::from(self.params.sample_size.unwrap_or(SAMPLE_SIZE_DEFAULT)),
        );
        if let Some(ref keys) = self.params.chart_keys {
            map.insert("chart_keys".to_string(), json!(keys));
        }
        if let Some(batch_size) = self.params.batch_size {
            map.insert("batch_size".to_string(), Value::from(batch_size));
        }
        if let Some(ref modules) = self.params.custom_modules {
            if !modules.is_empty() {
                map.insert("custom_modules".to_string(), json!(modules));
            }
        }
        if let Some(ref wc_theme) = self.params.word_cloud_theme {
            if !wc_theme.trim().is_empty() {
                map.insert(
                    "word_cloud_theme".to_string(),
                    Value::String(wc_theme.clone()),
                );
            }
        }
        map
    }
}

/// Dual async/blocking one-shot completion signal without lost-wakeup races.
struct DoneSignal {
    done: AtomicBool,
    cond_lock: Mutex<bool>,
    condvar: Condvar,
    notify: Notify,
}

impl DoneSignal {
    fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            cond_lock: Mutex::new(false),
            condvar: Condvar::new(),
            notify: Notify::new(),
        }
    }

    fn set(&self) {
        self.done.store(true, Ordering::SeqCst);
        {
            let mut guard = self.cond_lock.lock().unwrap_or_else(|e| e.into_inner());
            *guard = true;
            self.condvar.notify_all();
        }
        self.notify.notify_waiters();
    }

    fn is_set(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    async fn wait_async(&self, timeout: Duration) -> bool {
        if self.is_set() {
            return true;
        }
        if timeout.is_zero() {
            return false;
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_set() {
            return true;
        }
        let _ = tokio::time::timeout(timeout, notified).await;
        self.is_set()
    }

    fn wait_blocking(&self, timeout: Duration) -> bool {
        if self.is_set() {
            return true;
        }
        if timeout.is_zero() {
            return false;
        }
        let deadline = Instant::now() + timeout;
        let mut guard = self.cond_lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*guard {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline - now;
            let (next_guard, wait_res) = self
                .condvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() && !*guard {
                return false;
            }
        }
        true
    }
}

#[derive(Default)]
struct StateChanges {
    counts: Option<BTreeMap<String, i64>>,
    artifacts: Option<BTreeMap<String, String>>,
    target: Option<TargetInfo>,
    summary: Option<String>,
    percent: Option<u8>,
}

struct TaskState {
    status: RunStatus,
    stage: String,
    percent: u8,
    counts: BTreeMap<String, i64>,
    summary: String,
    artifacts: BTreeMap<String, String>,
    platform: Platform,
    target: Option<TargetInfo>,
    warnings: Vec<String>,
    location_warned: bool,
    error: Option<String>,
    error_code: Option<ErrorCode>,
    phase: TaskKind,
    attempt_started_at: String,
    attempt_finished_at: String,
    attempt_artifacts: BTreeMap<String, String>,
    terminal: bool,
    progress: VecDeque<ProgressEvent>,
}

struct PersistSnapshot {
    status: RunStatus,
    stage: String,
    counts: BTreeMap<String, i64>,
    summary: String,
    artifacts: BTreeMap<String, String>,
    target: Option<TargetInfo>,
    warnings: Vec<String>,
    error: Option<String>,
    error_code: Option<ErrorCode>,
    phase: TaskKind,
    attempt_started_at: String,
    attempt_finished_at: String,
    attempt_artifacts: BTreeMap<String, String>,
    terminal: bool,
}

struct TaskEntry {
    task_id: String,
    run_id: String,
    kind: TaskKind,
    events: Option<EventListener>,
    cancel_flag: Arc<AtomicBool>,
    crawl_cancel: CrawlCancelToken,
    analysis_cancel: AnalysisCancelToken,
    done: DoneSignal,
    state: Mutex<TaskState>,
}

impl TaskEntry {
    fn new(task_id: String, run_id: String, kind: TaskKind, events: Option<EventListener>) -> Self {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let analysis_cancel = AnalysisCancelToken::from_atomic(Arc::clone(&cancel_flag));
        Self {
            task_id,
            run_id,
            kind,
            events,
            cancel_flag,
            crawl_cancel: CrawlCancelToken::new(),
            analysis_cancel,
            done: DoneSignal::new(),
            state: Mutex::new(TaskState {
                status: RunStatus::Queued,
                stage: String::new(),
                percent: 0,
                counts: BTreeMap::new(),
                summary: String::new(),
                artifacts: BTreeMap::new(),
                platform: Platform::Bilibili,
                target: None,
                warnings: Vec::new(),
                location_warned: false,
                error: None,
                error_code: None,
                phase: TaskKind::Crawl,
                attempt_started_at: String::new(),
                attempt_finished_at: String::new(),
                attempt_artifacts: BTreeMap::new(),
                terminal: false,
                progress: VecDeque::new(),
            }),
        }
    }

    fn alive(&self) -> bool {
        !self.done.is_set()
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
            || self.crawl_cancel.is_cancelled()
            || self.analysis_cancel.is_cancelled()
    }

    /// Ask the task to stop. Returns `false` if it already reached a terminal state.
    ///
    /// Raises the cancel flag and cancels crawler/analysis tokens BEFORE taking the
    /// state lock so a concurrent `settle()` either sees the cancel flag (and commits
    /// `CANCELLED`) or has already committed `terminal = true` (and we leave it untouched).
    fn request_cancel(&self) -> bool {
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.crawl_cancel.cancel();
        self.analysis_cancel.cancel();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.terminal {
            return false;
        }
        st.status = RunStatus::Cancelling;
        st.stage = "正在停止任务".to_string();
        true
    }

    fn update_status_phase(
        &self,
        phase: Option<TaskKind>,
        status: Option<RunStatus>,
        stage: Option<String>,
        percent: Option<u8>,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = phase {
            st.phase = p;
        }
        let preserve_cancelling = st.status == RunStatus::Cancelling && !st.terminal;
        if !preserve_cancelling {
            if let Some(s) = status {
                st.status = s;
            }
            if let Some(stg) = stage {
                st.stage = stg;
            }
            if let Some(pct) = percent {
                st.percent = pct;
            }
        }
    }

    fn apply_non_terminal_changes(
        &self,
        status: RunStatus,
        stage: &str,
        changes: StateChanges,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let preserve_cancelling = st.status == RunStatus::Cancelling && !st.terminal;
        if !preserve_cancelling {
            st.status = status;
            st.stage = stage.to_string();
            if let Some(pct) = changes.percent {
                st.percent = pct;
            }
        }
        if let Some(counts) = changes.counts {
            st.counts = counts;
        }
        if let Some(artifacts) = changes.artifacts {
            st.artifacts = artifacts;
        }
        if let Some(target) = changes.target {
            st.target = Some(target);
        }
        if let Some(summary) = changes.summary {
            st.summary = summary;
        }
    }

    /// Atomically commit terminal status, record results, and enqueue the final 100% progress event
    /// under the same lock so no poller can ever observe `done == true` without the final event.
    fn settle(
        &self,
        completed_stage: &str,
        cancelled_stage: &str,
        failure: Option<(ErrorCode, String)>,
        changes: StateChanges,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            st.status = RunStatus::Cancelled;
            st.stage = cancelled_stage.to_string();
            st.error_code = Some(ErrorCode::Cancelled);
        } else if let Some((code, msg)) = failure {
            st.status = RunStatus::Failed;
            st.stage = completed_stage.to_string();
            st.error_code = Some(code);
            st.error = Some(msg);
        } else {
            st.status = RunStatus::Completed;
            st.stage = completed_stage.to_string();
        }
        if let Some(counts) = changes.counts {
            st.counts = counts;
        }
        if let Some(artifacts) = changes.artifacts {
            st.artifacts = artifacts;
        }
        if let Some(target) = changes.target {
            st.target = Some(target);
        }
        if let Some(summary) = changes.summary {
            st.summary = summary;
        }
        st.percent = 100;
        st.terminal = true;
        let final_stage = st.stage.clone();
        st.progress.push_back((100, final_stage));
    }

    fn mark_failed(&self, code: ErrorCode, message: String) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = RunStatus::Failed;
        st.error = Some(message);
        st.error_code = Some(code);
        st.percent = 100;
        st.terminal = true;
        let stage = st.stage.clone();
        st.progress.push_back((100, stage));
    }

    fn add_warning(&self, message: impl Into<String>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.warnings.push(message.into());
    }

    fn emit(&self, percent: u8, message: String) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let preserve_cancelling = st.status == RunStatus::Cancelling && !st.terminal;
        if !preserve_cancelling {
            st.percent = percent;
            st.stage = message.clone();
        }
        st.progress.push_back((percent, message));
    }

    fn emit_crawl_step(&self, message: String) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let next_percent = st.percent.saturating_add(2).min(70);
        let preserve_cancelling = st.status == RunStatus::Cancelling && !st.terminal;
        if !preserve_cancelling {
            st.percent = next_percent;
            st.stage = message.clone();
        }
        st.progress.push_back((next_percent, message));
    }

    /// Push one typed event to the adapter listener outside the task state lock.
    fn notify(&self, kind: EventKind, message: String, percent: Option<u8>) {
        let Some(ref listener) = self.events else {
            return;
        };
        let event = TaskEvent {
            kind,
            task_id: self.task_id.clone(),
            run_id: self.run_id.clone(),
            message,
            percent,
        };
        if let Err(panic_payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(event)))
        {
            let detail = panic_payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            log::error!(
                "listener panicked for task {}: {}",
                self.task_id,
                scrub(detail)
            );
        }
    }

    fn drain_progress(&self) -> Vec<ProgressEvent> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.progress.drain(..).collect()
    }

    fn snapshot(&self) -> TaskSnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        TaskSnapshot {
            task_id: self.task_id.clone(),
            run_id: self.run_id.clone(),
            kind: self.kind,
            status: st.status,
            stage: st.stage.clone(),
            percent: st.percent,
            counts: st.counts.clone(),
            summary: st.summary.clone(),
            artifacts: st.artifacts.clone(),
            warnings: st.warnings.clone(),
            error: st.error.clone(),
            error_code: st.error_code,
        }
    }

    fn persist_snapshot(&self) -> PersistSnapshot {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.attempt_started_at.is_empty() && st.terminal && st.attempt_finished_at.is_empty() {
            st.attempt_finished_at = Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string();
        }
        PersistSnapshot {
            status: st.status,
            stage: st.stage.clone(),
            counts: st.counts.clone(),
            summary: st.summary.clone(),
            artifacts: st.artifacts.clone(),
            target: st.target.clone(),
            warnings: st.warnings.clone(),
            error: st.error.clone(),
            error_code: st.error_code,
            phase: st.phase,
            attempt_started_at: st.attempt_started_at.clone(),
            attempt_finished_at: st.attempt_finished_at.clone(),
            attempt_artifacts: st.attempt_artifacts.clone(),
            terminal: st.terminal,
        }
    }

    fn current_phase(&self) -> TaskKind {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).phase
    }

    fn current_target(&self) -> Option<TargetInfo> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .target
            .clone()
    }

    fn set_target(&self, target: TargetInfo) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).target = Some(target);
    }

    fn set_location_warned(&self, warned: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .location_warned = warned;
    }

    fn location_warned(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .location_warned
    }

    fn set_attempt_started_at(&self, stamp: String) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attempt_started_at = stamp;
    }

    fn set_attempt_artifacts(&self, artifacts: BTreeMap<String, String>) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attempt_artifacts = artifacts;
    }

    fn insert_count(&self, key: impl Into<String>, value: i64) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .counts
            .insert(key.into(), value);
    }

    fn clone_counts(&self) -> BTreeMap<String, i64> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .counts
            .clone()
    }

    fn clone_artifacts(&self) -> BTreeMap<String, String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .artifacts
            .clone()
    }

    fn set_platform(&self, platform: Platform) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.platform = platform;
    }

    fn platform(&self) -> Platform {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.platform
    }

    fn seed_from_manifest(
        &self,
        counts: BTreeMap<String, i64>,
        artifacts: BTreeMap<String, String>,
        platform: Platform,
        target: Option<TargetInfo>,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.counts = counts;
        st.artifacts = artifacts;
        st.platform = platform;
        if target.is_some() {
            st.target = target;
        }
    }
}

struct ServiceRuntimeState {
    active: Option<Arc<TaskEntry>>,
    tasks: HashMap<String, Arc<TaskEntry>>,
    task_order: Vec<String>,
    outcome: Option<ServiceOutcome>,
}

struct AgentServiceInner {
    store: RunStore,
    api: BilibiliApi,
    api_is_foreign: bool,
    cookie: RwLock<String>,
    crawler_backend: Arc<dyn CommentCrawlerBackend>,
    douyin_backend: Option<Arc<dyn CommentCrawlerBackend>>,
    analysis_backend: Arc<dyn AnalysisBackend>,
    credentials_resolver: CredentialsResolver,
    policy: CallerPolicy,
    events: Option<EventListener>,
    retain_outcome: bool,
    runtime_handle: Option<tokio::runtime::Handle>,
    fallback_runtime: OnceLock<tokio::runtime::Runtime>,
    state: Mutex<ServiceRuntimeState>,
}

/// RAII guard ensuring the active task slot is released strictly AFTER worker persistence
/// and strictly BEFORE completion waiters are woken.
struct ActiveSlotGuard {
    inner: Arc<AgentServiceInner>,
    task: Arc<TaskEntry>,
}

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard
                .active
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.task))
            {
                guard.active = None;
            }
        }
        // Signals both worker completion and readiness for the next task.
        self.task.done.set();
    }
}

/// Builder for configuring an [`AgentService`] instance.
pub struct AgentServiceBuilder {
    store: Option<RunStore>,
    api: Option<BilibiliApi>,
    api_is_foreign: bool,
    cookie: String,
    crawler_backend: Option<Arc<dyn CommentCrawlerBackend>>,
    douyin_backend: Option<Arc<dyn CommentCrawlerBackend>>,
    analysis_backend: Option<Arc<dyn AnalysisBackend>>,
    credentials_resolver: Option<CredentialsResolver>,
    policy: CallerPolicy,
    events: Option<EventListener>,
    retain_outcome: bool,
    runtime_handle: Option<tokio::runtime::Handle>,
}

impl Default for AgentServiceBuilder {
    fn default() -> Self {
        Self {
            store: None,
            api: None,
            api_is_foreign: false,
            cookie: String::new(),
            crawler_backend: None,
            douyin_backend: None,
            analysis_backend: None,
            credentials_resolver: None,
            policy: CallerPolicy::agent(),
            events: None,
            retain_outcome: false,
            runtime_handle: None,
        }
    }
}

impl AgentServiceBuilder {
    pub fn store(mut self, store: RunStore) -> Self {
        self.store = Some(store);
        self
    }

    /// Inject a foreign [`BilibiliApi`] owned by the caller (e.g. desktop QR login session).
    ///
    /// Matches Python `AgentService(api=...)`: the service does not overwrite its cookie
    /// header and never emits `BILIBILI_COOKIE` / anonymous-crawl CLI hints.
    pub fn api(mut self, api: BilibiliApi) -> Self {
        self.api = Some(api);
        self.api_is_foreign = true;
        self
    }

    /// Provide a pre-configured [`BilibiliApi`] owned by the service itself (CLI/MCP behavior,
    /// e.g. pointed at a local mock server during integration tests).
    pub fn own_api(mut self, api: BilibiliApi) -> Self {
        self.api = Some(api);
        self.api_is_foreign = false;
        self
    }

    /// Explicit Bilibili cookie header (used when the service owns its `BilibiliApi`).
    pub fn cookie(mut self, cookie: impl Into<String>) -> Self {
        self.cookie = cookie.into();
        self
    }

    pub fn crawler_backend(mut self, backend: Arc<dyn CommentCrawlerBackend>) -> Self {
        self.crawler_backend = Some(backend);
        self
    }

    pub fn douyin_backend(mut self, backend: Arc<dyn CommentCrawlerBackend>) -> Self {
        self.douyin_backend = Some(backend);
        self
    }

    pub fn analysis_backend(mut self, backend: Arc<dyn AnalysisBackend>) -> Self {
        self.analysis_backend = Some(backend);
        self
    }

    pub fn credentials_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn() -> Result<LlmCredentials, ServiceError> + Send + Sync + 'static,
    {
        self.credentials_resolver = Some(Arc::new(resolver));
        self
    }

    pub fn policy(mut self, policy: CallerPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn events<F>(mut self, listener: F) -> Self
    where
        F: Fn(TaskEvent) + Send + Sync + 'static,
    {
        self.events = Some(Arc::new(listener));
        self
    }

    pub fn retain_outcome(mut self, retain: bool) -> Self {
        self.retain_outcome = retain;
        self
    }

    pub fn runtime_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.runtime_handle = Some(handle);
        self
    }

    pub fn build(self) -> Result<AgentService, ServiceError> {
        let store = match self.store {
            Some(s) => s,
            None => RunStore::new(None)?,
        };

        let (api, resolved_cookie) = if self.api_is_foreign {
            let foreign_api = self.api.unwrap_or_default();
            (foreign_api, String::new())
        } else {
            let own_api = self.api.unwrap_or_default();
            let cookie = resolve_bilibili_cookie(&self.cookie);
            if !cookie.is_empty() {
                own_api.set_cookie(&cookie);
            }
            (own_api, cookie)
        };

        let crawler_backend = self
            .crawler_backend
            .unwrap_or_else(|| Arc::new(DefaultCommentCrawlerBackend::new(api.clone())));
        let analysis_backend = self
            .analysis_backend
            .unwrap_or_else(|| Arc::new(DefaultAnalysisBackend::default()));
        let credentials_resolver: CredentialsResolver = self
            .credentials_resolver
            .unwrap_or_else(|| Arc::new(resolve_llm_credentials));

        Ok(AgentService {
            inner: Arc::new(AgentServiceInner {
                store,
                api,
                api_is_foreign: self.api_is_foreign,
                cookie: RwLock::new(resolved_cookie),
                crawler_backend,
                douyin_backend: self.douyin_backend,
                analysis_backend,
                credentials_resolver,
                policy: self.policy,
                events: self.events,
                retain_outcome: self.retain_outcome,
                runtime_handle: self.runtime_handle,
                fallback_runtime: OnceLock::new(),
                state: Mutex::new(ServiceRuntimeState {
                    active: None,
                    tasks: HashMap::new(),
                    task_order: Vec::new(),
                    outcome: None,
                }),
            }),
        })
    }
}

/// Stateful single-task orchestration entry point shared by CLI, MCP, and Desktop adapters.
#[derive(Clone)]
pub struct AgentService {
    inner: Arc<AgentServiceInner>,
}

impl AgentService {
    /// Create a default headless agent service backed by `store`.
    pub fn new(store: RunStore) -> Self {
        Self::builder()
            .store(store)
            .build()
            .expect("AgentService with explicit RunStore must initialize")
    }

    /// Create a customizable [`AgentServiceBuilder`].
    pub fn builder() -> AgentServiceBuilder {
        AgentServiceBuilder::default()
    }

    /// Access the underlying [`RunStore`].
    pub fn store(&self) -> &RunStore {
        &self.inner.store
    }

    /// Access the static [`CallerPolicy`] configured for this service.
    pub fn policy(&self) -> &CallerPolicy {
        &self.inner.policy
    }

    /// Access the shared [`BilibiliApi`] client.
    pub fn api(&self) -> &BilibiliApi {
        &self.inner.api
    }

    /// Update the Bilibili Cookie header on the shared [`BilibiliApi`] and internal state.
    pub fn set_cookie(&self, cookie: impl Into<String>) {
        let raw = cookie.into();
        let trimmed = raw.trim().to_string();
        self.inner.api.set_cookie(&trimmed);
        if let Ok(mut guard) = self.inner.cookie.write() {
            *guard = trimmed;
        }
    }

    /// Read the currently tracked cookie string (empty for unconfigured or foreign desktop API).
    pub fn cookie(&self) -> String {
        self.inner
            .cookie
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// The `run_id` the currently executing task writes to, or `""` when idle.
    ///
    /// Callers pruning runs should pass this to `RunStore::prune_runs` so an active run
    /// directory is never deleted mid-execution.
    pub fn active_run_id(&self) -> String {
        let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .active
            .as_ref()
            .map(|task| task.run_id.clone())
            .unwrap_or_default()
    }

    /// Whether a task currently holds the single active task slot.
    pub fn is_busy(&self) -> bool {
        let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.active.as_ref().is_some_and(|t| t.alive())
    }

    // -- Public task entrypoints -------------------------------------------

    /// Validate input, allocate a run directory, and launch an async comment crawl task.
    pub fn start_crawl(&self, request: impl Into<CrawlRequest>) -> Result<TaskSnapshot, ServiceError> {
        let params = self.resolve_crawl_params(&request.into())?;
        // Claim the slot before touching disk so a BUSY rejection never leaves an orphan run dir.
        let task = self.begin(TaskKind::Crawl, new_run_id())?;
        task.set_platform(params.platform);
        let public_params = Value::Object(params.to_public_map());
        self.create_run_or_release(&task, TaskKind::Crawl, &public_params, Some(params.platform))?;

        let snapshot = task.snapshot();
        let inner = Arc::clone(&self.inner);
        let worker_task = Arc::clone(&task);
        self.spawn_task(async move {
            let _slot_guard = ActiveSlotGuard {
                inner: Arc::clone(&inner),
                task: Arc::clone(&worker_task),
            };
            if let Err(err) = inner.do_crawl(&worker_task, &params).await {
                inner.fail_task(&worker_task, err.code, err.message);
            }
        });
        Ok(snapshot)
    }

    /// Validate an existing run and its comments, resolve credentials, and launch an async analysis task.
    pub fn start_analyze(
        &self,
        request: impl Into<AnalyzeRequest>,
    ) -> Result<TaskSnapshot, ServiceError> {
        let req = request.into();
        // Validate run and comments BEFORE claiming the single-task slot.
        self.inner.store.run_dir(&req.run_id, false)?;
        let loaded_comments = Arc::new(self.inner.store.load_platform_comments(&req.run_id)?);
        let analysis_params = self.resolve_analysis_params(
            req.sample_size,
            req.strategy.as_deref(),
            req.chart_keys.as_deref(),
            req.batch_size,
            req.credentials,
            req.custom_modules.as_deref(),
            req.generate_word_cloud_image,
            req.word_cloud_theme.as_deref(),
            req.enforce_custom_module_limits,
        )?;

        let task = self.begin(TaskKind::Analyze, req.run_id.clone())?;
        self.seed_task_from_manifest(&task, &req.run_id);

        let snapshot = task.snapshot();
        let inner = Arc::clone(&self.inner);
        let worker_task = Arc::clone(&task);
        self.spawn_task(async move {
            let _slot_guard = ActiveSlotGuard {
                inner: Arc::clone(&inner),
                task: Arc::clone(&worker_task),
            };
            if let Err(err) = inner
                .do_analyze(&worker_task, &analysis_params, Some(loaded_comments))
                .await
            {
                inner.fail_task(&worker_task, err.code, err.message);
            }
        });
        Ok(snapshot)
    }

    /// Validate both crawl and analysis parameters, allocate a run, and run crawl followed by analysis.
    pub fn start_crawl_and_analyze(
        &self,
        request: impl Into<CrawlAndAnalyzeRequest>,
    ) -> Result<TaskSnapshot, ServiceError> {
        let req = request.into();
        let crawl_params = self.resolve_crawl_params(&req.crawl)?;
        let analysis_params = self.resolve_analysis_params(
            req.sample_size,
            req.strategy.as_deref(),
            req.chart_keys.as_deref(),
            req.batch_size,
            req.credentials,
            req.custom_modules.as_deref(),
            req.generate_word_cloud_image,
            req.word_cloud_theme.as_deref(),
            req.enforce_custom_module_limits,
        )?;

        let task = self.begin(TaskKind::CrawlAndAnalyze, new_run_id())?;
        task.set_platform(crawl_params.platform);
        let mut combined_params = crawl_params.to_public_map();
        combined_params.extend(analysis_params.to_public_map());
        self.create_run_or_release(
            &task,
            TaskKind::CrawlAndAnalyze,
            &Value::Object(combined_params),
            Some(crawl_params.platform),
        )?;

        let snapshot = task.snapshot();
        let inner = Arc::clone(&self.inner);
        let worker_task = Arc::clone(&task);
        self.spawn_task(async move {
            let _slot_guard = ActiveSlotGuard {
                inner: Arc::clone(&inner),
                task: Arc::clone(&worker_task),
            };
            match inner.do_crawl(&worker_task, &crawl_params).await {
                Ok(Some(cleaned)) => {
                    let snap = worker_task.snapshot();
                    if snap.status == RunStatus::Cancelled || snap.error.is_some() {
                        return;
                    }
                    if let Err(err) = inner
                        .do_analyze(&worker_task, &analysis_params, Some(cleaned))
                        .await
                    {
                        inner.fail_task(&worker_task, err.code, err.message);
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    inner.fail_task(&worker_task, err.code, err.message);
                }
            }
        });
        Ok(snapshot)
    }

    /// Query status by `task_id`, by `run_id` (falling back to manifest restart-recovery), or active task.
    pub fn get_status(
        &self,
        task_id: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<TaskSnapshot, ServiceError> {
        if let Some(tid) = task_id.filter(|s| !s.is_empty()) {
            let task = self.lookup_task(tid)?;
            return Ok(task.snapshot());
        }
        if let Some(rid) = run_id.filter(|s| !s.is_empty()) {
            let live_match = {
                let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .task_order
                    .iter()
                    .rev()
                    .filter_map(|id| guard.tasks.get(id))
                    .find(|t| t.run_id == rid && t.alive())
                    .cloned()
            };
            if let Some(task) = live_match {
                return Ok(task.snapshot());
            }
            return self.snapshot_from_manifest(rid);
        }
        let active = {
            let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active.clone()
        };
        if let Some(task) = active {
            return Ok(task.snapshot());
        }
        Err(ServiceError::new(
            ErrorCode::InvalidInput,
            "当前没有活动任务，请提供 task_id 或 run_id。",
        ))
    }

    /// Cooperatively cancel a running task. Returns its updated snapshot.
    pub fn stop(&self, task_id: &str) -> Result<TaskSnapshot, ServiceError> {
        let task = self.lookup_task(task_id)?;
        if !task.alive() {
            return Ok(task.snapshot());
        }
        task.request_cancel();
        Ok(task.snapshot())
    }

    /// Asynchronously wait up to `timeout` for `task_id` to finish and return its snapshot.
    pub async fn wait(
        &self,
        task_id: &str,
        timeout: Duration,
    ) -> Result<TaskSnapshot, ServiceError> {
        let task = self.lookup_task(task_id)?;
        task.done.wait_async(timeout).await;
        Ok(task.snapshot())
    }

    /// Asynchronously wait up to `timeout` until `task_id` has exited and released the active slot.
    pub async fn wait_until_finished(
        &self,
        task_id: &str,
        timeout: Duration,
    ) -> Result<bool, ServiceError> {
        let task = self.lookup_task(task_id)?;
        Ok(task.done.wait_async(timeout).await)
    }

    /// Synchronously block up to `timeout` for `task_id` to finish and return its snapshot.
    pub fn wait_blocking(
        &self,
        task_id: &str,
        timeout: Duration,
    ) -> Result<TaskSnapshot, ServiceError> {
        let task = self.lookup_task(task_id)?;
        task.done.wait_blocking(timeout);
        Ok(task.snapshot())
    }

    /// Synchronously block up to `timeout` until `task_id` has exited and released the active slot.
    pub fn wait_until_finished_blocking(
        &self,
        task_id: &str,
        timeout: Duration,
    ) -> Result<bool, ServiceError> {
        let task = self.lookup_task(task_id)?;
        Ok(task.done.wait_blocking(timeout))
    }

    /// Drain all queued `(percent, stage_message)` progress events for `task_id`.
    pub fn drain_progress(&self, task_id: &str) -> Vec<ProgressEvent> {
        let task = {
            let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.tasks.get(task_id).cloned()
        };
        match task {
            Some(t) => t.drain_progress(),
            None => Vec::new(),
        }
    }

    /// Transfer ownership of the heavy results of a finished task once (when `retain_outcome = true`).
    ///
    /// Returns `None` while the task is still running, when `task_id` is unknown or not the latest,
    /// when `retain_outcome` is disabled, or if already taken.
    pub fn take_outcome(&self, task_id: &str) -> Option<ServiceOutcome> {
        let task = {
            let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.tasks.get(task_id).cloned()
        }?;
        if !task.snapshot().done() {
            return None;
        }
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .outcome
            .as_ref()
            .is_some_and(|o| o.task_id == task_id)
        {
            guard.outcome.take()
        } else {
            None
        }
    }

    /// Snapshot provenance for persisted and desktop-exported Markdown reports.
    ///
    /// Reads `manifest.json` for `run_id` best-effort so `analysis.export` retains the
    /// analyzed run's `source_url`, `title`, `owner`, `pubdate`, and `records` even if a
    /// newer crawl ran afterwards.
    pub fn report_context(&self, run_id: &str, records: &[Comment]) -> ReportContext {
        self.inner.report_context(run_id, records)
    }

    // -- Internal helpers --------------------------------------------------

    fn lookup_task(&self, task_id: &str) -> Result<Arc<TaskEntry>, ServiceError> {
        let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.tasks.get(task_id).cloned().ok_or_else(|| {
            ServiceError::new(ErrorCode::NotFound, format!("找不到 task_id: {task_id}"))
        })
    }

    fn begin(&self, kind: TaskKind, run_id: String) -> Result<Arc<TaskEntry>, ServiceError> {
        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref active) = guard.active {
            if active.alive() {
                return Err(ServiceError::new(
                    ErrorCode::Busy,
                    format!(
                        "已有任务正在运行（task_id={}），本进程同时只允许一个任务。请等待其完成或先调用 stop_task。",
                        active.task_id
                    ),
                )
                .with_context("task_id", Value::String(active.task_id.clone()))
                .with_context("run_id", Value::String(active.run_id.clone())));
            }
        }
        let mut task_id = format!("task-{}", new_run_id());
        while guard.tasks.contains_key(&task_id) {
            task_id = format!("task-{}", new_run_id());
        }
        let task = Arc::new(TaskEntry::new(
            task_id.clone(),
            run_id,
            kind,
            self.inner.events.clone(),
        ));
        guard.active = Some(Arc::clone(&task));
        guard.tasks.insert(task_id.clone(), Arc::clone(&task));
        guard.task_order.push(task_id);
        // Only the newest task's outcome is retained.
        guard.outcome = None;
        Ok(task)
    }

    fn create_run_or_release(
        &self,
        task: &Arc<TaskEntry>,
        kind: TaskKind,
        params: &Value,
        platform: Option<Platform>,
    ) -> Result<(), ServiceError> {
        let created = self.inner.store.create_run(&task.run_id, kind, params);
        let persisted = created.and_then(|_| {
            if let Some(plat) = platform {
                let mut changes = Map::new();
                changes.insert(
                    "platform".to_string(),
                    Value::String(plat.as_str().to_string()),
                );
                changes.insert(
                    "comment_encoding".to_string(),
                    Value::String(plat.default_comment_encoding().as_str().to_string()),
                );
                self.inner.store.update_manifest(&task.run_id, changes)?;
            }
            Ok(())
        });
        match persisted {
            Ok(()) => Ok(()),
            Err(err) => {
                {
                    let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard
                        .active
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, task))
                    {
                        guard.active = None;
                    }
                    guard.tasks.remove(&task.task_id);
                    guard.task_order.retain(|id| id != &task.task_id);
                }
                task.done.set();
                Err(err)
            }
        }
    }

    fn seed_task_from_manifest(&self, task: &TaskEntry, run_id: &str) {
        let Ok(existing) = self.inner.store.read_manifest(run_id) else {
            log::warn!("could not seed task from manifest for run {run_id}");
            return;
        };
        let counts = extract_counts_map(existing.get("counts"));
        let artifacts = self
            .inner
            .store
            .artifacts(run_id, Some(&existing))
            .unwrap_or_default();
        let platform = detect_run_platform(&existing);
        let target = existing
            .get("target")
            .and_then(|v| serde_json::from_value::<TargetInfo>(v.clone()).ok())
            .filter(|t| {
                !t.bvid.is_empty()
                    || t.aid != 0
                    || !t.external_id.as_deref().unwrap_or("").is_empty()
                    || !t.title.is_empty()
                    || !t.owner.is_empty()
                    || t.pubdate.is_some()
            });
        task.seed_from_manifest(counts, artifacts, platform, target);
    }

    fn spawn_task<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if let Some(ref handle) = self.inner.runtime_handle {
            handle.spawn(fut);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(fut);
            return;
        }
        let rt = self.inner.fallback_runtime.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("bili-service-worker")
                .build()
                .expect("fallback tokio runtime must build")
        });
        rt.spawn(fut);
    }

    fn resolve_crawl_params(
        &self,
        request: &CrawlRequest,
    ) -> Result<ResolvedCrawlParams, ServiceError> {
        let target = request.url.trim();
        if target.is_empty() {
            return Err(ServiceError::new(ErrorCode::InvalidInput, "url 不能为空"));
        }
        let parsed_target = parse_crawl_target(target, request.platform)?;
        if let CrawlTarget::Bilibili(ref parsed) = parsed_target {
            if parsed.content_type.is_none() && parsed.uid.is_some() {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!(
                        "{target:?} 是用户空间/UID。本命令只爬取单个内容的评论区；按用户爬取动态目前只有桌面应用支持。"
                    ),
                ));
            }
        }
        let platform = parsed_target.platform();
        if platform == Platform::Douyin && self.inner.douyin_backend.is_none() {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                "当前运行环境不支持抖音交互式爬取（仅桌面端支持抖音登录采集；CLI/MCP 可对已保存的抖音 run 执行 analyze-run 重新分析）",
            ));
        }
        let (sort_mode, effective_sort, crawler_sort_mode) = match platform {
            Platform::Bilibili => {
                let s = if matches!(request.sort_mode, 2 | 3) {
                    request.sort_mode
                } else {
                    3
                };
                let eff = if s == 2 {
                    CommentSort::Time
                } else {
                    CommentSort::Hot
                };
                (s, eff, s)
            }
            Platform::Douyin => {
                let requested = if matches!(request.sort_mode, 0 | 2 | 3) {
                    request.sort_mode
                } else {
                    0
                };
                (requested, CommentSort::PlatformDefault, 0)
            }
        };
        Ok(ResolvedCrawlParams {
            url: target.to_string(),
            platform,
            max_pages: self.inner.policy.resolve_max_pages(request.max_pages),
            include_replies: request.include_replies,
            sort_mode,
            effective_sort,
            crawler_sort_mode,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_analysis_params(
        &self,
        sample_size: Option<usize>,
        strategy: Option<&str>,
        chart_keys: Option<&[String]>,
        batch_size: Option<usize>,
        credentials: Option<LlmCredentials>,
        custom_modules: Option<&[CustomAnalysisModule]>,
        generate_word_cloud_image: Option<bool>,
        word_cloud_theme: Option<&str>,
        enforce_custom_module_limits: bool,
    ) -> Result<ResolvedAnalysisParams, ServiceError> {
        let chosen = match strategy.unwrap_or("sample").trim() {
            // Desktop calls full analysis "full"; CLI and MCP call it "all".
            "full" | "all" => "all",
            _ => "sample",
        };
        let resolved_creds = match credentials {
            Some(creds) => {
                register_secret(&creds.api_key);
                creds
            }
            None => (self.inner.credentials_resolver)()?,
        };

        let sample_size_val = sample_size
            .filter(|&n| n > 0)
            .unwrap_or(SAMPLE_SIZE_DEFAULT);
        let batch_size_val = batch_size.map(|n| if n > 0 { n } else { 80 });

        let mut selected_charts = self.inner.policy.resolve_chart_keys(chart_keys);
        let (supplied_modules, generated_ids) = match custom_modules {
            Some(list) if !list.is_empty() => with_generated_module_ids(list),
            _ => (Vec::new(), std::collections::HashSet::new()),
        };
        let normalized_modules = normalize_custom_modules(&supplied_modules);

        // Auto-enable id-less agent custom modules when chart_keys is explicitly populated.
        let wanted: Vec<String> = normalized_modules
            .iter()
            .filter(|m| generated_ids.contains(&m.id))
            .map(|m| m.id.clone())
            .collect();
        if !wanted.is_empty() {
            if let Some(ref mut keys) = selected_charts {
                for key in wanted {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
        }

        let params = AnalysisParams {
            source: Some("comments".to_string()),
            strategy: Some(chosen.to_string()),
            sample_size: Some(sample_size_val),
            batch_size: batch_size_val,
            chart_keys: selected_charts,
            custom_modules: if normalized_modules.is_empty() {
                None
            } else {
                Some(normalized_modules)
            },
            llm_config: credentials_to_llm_config(&resolved_creds),
            generate_word_cloud_image,
            word_cloud_theme: word_cloud_theme
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            enforce_custom_module_limits,
            ..AnalysisParams::default()
        };

        Ok(ResolvedAnalysisParams { params })
    }

    fn snapshot_from_manifest(&self, run_id: &str) -> Result<TaskSnapshot, ServiceError> {
        let manifest = self.inner.store.read_manifest(run_id)?;
        let mut status = manifest
            .get("status")
            .and_then(Value::as_str)
            .and_then(|s| RunStatus::from_str(s).ok())
            .unwrap_or(RunStatus::Completed);
        let mut stage = manifest
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut error = manifest
            .get("error")
            .and_then(Value::as_str)
            .map(String::from);
        let mut error_code = manifest
            .get("error_code")
            .and_then(Value::as_str)
            .map(error_code_from_str);
        let mut warnings: Vec<String> = manifest
            .get("warnings")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        let has_current = manifest
            .get("current_analysis")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        if has_current {
            if let Some(latest) = manifest
                .get("analysis_attempts")
                .and_then(Value::as_array)
                .and_then(|arr| arr.last())
            {
                let latest_status = latest
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(|s| RunStatus::from_str(s).ok());
                match latest_status {
                    Some(RunStatus::Cancelled) | Some(RunStatus::Failed) => {
                        warnings.push(
                            "最近一次分析尝试未完成；当前返回上一次已提交的有效报告。".to_string(),
                        );
                    }
                    Some(other) if !other.is_terminal() => {
                        warnings.push(
                            "上一次分析尝试未正常结束；已提交的有效报告仍可用。".to_string(),
                        );
                    }
                    _ => {}
                }
            }
        }

        if !status.is_terminal() {
            status = RunStatus::Failed;
            stage = "任务在上一个进程中被中断".to_string();
            if error.is_none() {
                error = Some(format!(
                    "run {run_id} 的上一次执行未正常结束，已爬取的数据仍可用。"
                ));
            }
            if error_code.is_none() {
                error_code = Some(ErrorCode::CrawlFailed);
            }
        }

        let summary = manifest
            .get("current_analysis")
            .and_then(|c| c.get("summary"))
            .and_then(Value::as_str)
            .map(scrub)
            .unwrap_or_default();
        let kind = match manifest.get("kind").and_then(Value::as_str) {
            Some("analyze") => TaskKind::Analyze,
            Some("crawl_and_analyze") => TaskKind::CrawlAndAnalyze,
            _ => TaskKind::Crawl,
        };
        let artifacts = self.inner.store.artifacts(run_id, Some(&manifest))?;
        let counts = extract_counts_map(manifest.get("counts"));

        Ok(TaskSnapshot {
            task_id: String::new(),
            run_id: run_id.to_string(),
            kind,
            status,
            stage,
            percent: 100,
            counts,
            summary,
            artifacts,
            warnings,
            error,
            error_code,
        })
    }
}

impl AgentServiceInner {
    fn current_cookie(&self) -> String {
        self.cookie.read().map(|g| g.clone()).unwrap_or_default()
    }

    fn fail_task(&self, task: &TaskEntry, code: ErrorCode, message: String) {
        task.mark_failed(code, scrub(&message));
        self.persist(task);
    }

    fn settle_task(
        &self,
        task: &TaskEntry,
        completed_stage: &str,
        cancelled_stage: &str,
        failure: Option<(ErrorCode, String)>,
        changes: StateChanges,
    ) {
        task.settle(completed_stage, cancelled_stage, failure, changes);
        self.persist(task);
    }

    fn persist(&self, task: &TaskEntry) {
        let existing = match self.store.read_manifest(&task.run_id) {
            Ok(m) => m,
            Err(_) => {
                log::warn!("could not persist manifest for run {}", task.run_id);
                return;
            }
        };

        let snap = task.persist_snapshot();

        let mut merged_counts = extract_counts_map(existing.get("counts"));
        for (k, v) in &snap.counts {
            merged_counts.insert(k.clone(), *v);
        }

        let mut merged_artifacts = extract_string_map(existing.get("artifacts"));
        for (k, v) in &snap.artifacts {
            merged_artifacts.insert(k.clone(), v.clone());
        }
        if snap.phase == TaskKind::Analyze && snap.terminal {
            for &key in ANALYSIS_KEYS {
                if !snap.artifacts.contains_key(key) {
                    merged_artifacts.remove(key);
                }
            }
        }

        let mut merged_target = existing
            .get("target")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(ref target) = snap.target {
            if let Ok(Value::Object(obj)) = serde_json::to_value(target) {
                for (k, v) in obj {
                    merged_target.insert(k, v);
                }
            }
        }

        let mut changes = Map::new();
        changes.insert(
            "status".to_string(),
            Value::String(snap.status.as_str().to_string()),
        );
        changes.insert("stage".to_string(), Value::String(snap.stage.clone()));
        changes.insert("counts".to_string(), json!(merged_counts));
        changes.insert("artifacts".to_string(), json!(merged_artifacts));
        changes.insert("target".to_string(), Value::Object(merged_target));
        changes.insert("warnings".to_string(), json!(snap.warnings));
        changes.insert(
            "error".to_string(),
            snap.error.clone().map(Value::String).unwrap_or(Value::Null),
        );
        changes.insert(
            "error_code".to_string(),
            snap.error_code
                .map(|c| Value::String(c.as_str().to_string()))
                .unwrap_or(Value::Null),
        );

        if !snap.attempt_started_at.is_empty() {
            let attempt = json!({
                "attempt_id": task.task_id,
                "started_at": snap.attempt_started_at,
                "finished_at": snap.attempt_finished_at,
                "status": snap.status.as_str(),
                "stage": snap.stage,
                "counts": snap.counts,
                "summary": snap.summary,
                "artifacts": snap.attempt_artifacts,
                "warnings": snap.warnings,
                "error": snap.error,
                "error_code": snap.error_code.map(|c| c.as_str()),
            });
            match self
                .store
                .update_analysis_attempt(&task.run_id, &attempt, Some(changes))
            {
                Ok(publish_aliases) => {
                    if snap.terminal && !snap.attempt_artifacts.is_empty() && publish_aliases {
                        self.sync_analysis_aliases(task, &snap.attempt_artifacts);
                    }
                }
                Err(err) => {
                    log::warn!(
                        "could not persist manifest for run {}: {}",
                        task.run_id,
                        scrub(&err.message)
                    );
                    task.add_warning("运行记录更新失败；已保存结果仍在，原有效报告指针未改变。");
                    // Preserve first-analysis paid-result contract without overwriting an existing report.
                    if snap.terminal && !snap.attempt_artifacts.is_empty() {
                        if let Ok(run_dir) = self.store.run_dir(&task.run_id, false) {
                            if !run_dir.join(ANALYSIS_JSON).exists() {
                                self.sync_analysis_aliases(task, &snap.attempt_artifacts);
                            }
                        }
                    }
                }
            }
        } else if let Err(err) = self.store.update_manifest(&task.run_id, changes) {
            log::warn!(
                "could not persist manifest for run {}: {}",
                task.run_id,
                scrub(&err.message)
            );
            task.add_warning("运行记录更新失败；已保存结果仍在，原有效报告指针未改变。");
        }
    }

    fn sync_analysis_aliases(&self, task: &TaskEntry, artifacts: &BTreeMap<String, String>) {
        for warning in self
            .store
            .refresh_analysis_aliases(&task.run_id, &task.task_id, artifacts)
        {
            task.add_warning(warning);
        }
    }

    fn record_outcome_comments(&self, task: &TaskEntry, comments: Arc<Vec<Comment>>) {
        if !self.retain_outcome {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = guard.outcome.get_or_insert_with(|| ServiceOutcome {
            task_id: task.task_id.clone(),
            run_id: task.run_id.clone(),
            comments: Arc::new(Vec::new()),
            stats: CommentStats::default(),
            analysis: None,
        });
        outcome.comments = comments;
    }

    fn record_outcome_stats(&self, task: &TaskEntry, stats: CommentStats) {
        if !self.retain_outcome {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = guard.outcome.get_or_insert_with(|| ServiceOutcome {
            task_id: task.task_id.clone(),
            run_id: task.run_id.clone(),
            comments: Arc::new(Vec::new()),
            stats: CommentStats::default(),
            analysis: None,
        });
        outcome.stats = stats;
    }

    fn record_outcome_analysis(&self, task: &TaskEntry, analysis: Arc<AnalysisResult>) {
        if !self.retain_outcome {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = guard.outcome.get_or_insert_with(|| ServiceOutcome {
            task_id: task.task_id.clone(),
            run_id: task.run_id.clone(),
            comments: Arc::new(Vec::new()),
            stats: CommentStats::default(),
            analysis: None,
        });
        outcome.analysis = Some(analysis);
    }

    async fn do_crawl(
        &self,
        task: &Arc<TaskEntry>,
        params: &ResolvedCrawlParams,
    ) -> Result<Option<Arc<Vec<Comment>>>, ServiceError> {
        task.update_status_phase(
            Some(TaskKind::Crawl),
            Some(RunStatus::Crawling),
            Some("正在爬取评论".to_string()),
            None,
        );
        self.persist(task);

        // Pre-cancel guard: never hit the network if cancelled before crawling starts.
        if task.is_cancelled() {
            let changes = if self.policy.empty_crawl_is_success() {
                self.crawl_results(task, Arc::new(Vec::new()))?
            } else {
                StateChanges::default()
            };
            self.settle_task(task, "评论爬取完成", "任务已取消", None, changes);
            return Ok(None);
        }

        let task_for_cb = Arc::clone(task);
        let progress_cb: CrawlProgressCallback = Arc::new(move |message: &str| {
            let text = message.to_string();
            task_for_cb.emit_crawl_step(text.clone());
            task_for_cb.notify(EventKind::Log, text, None);
        });

        let backend = match params.platform {
            Platform::Bilibili => &self.crawler_backend,
            Platform::Douyin => self.douyin_backend.as_ref().ok_or_else(|| {
                ServiceError::new(
                    ErrorCode::InvalidInput,
                    "当前运行环境不支持抖音交互式爬取（仅桌面端支持抖音登录采集；CLI/MCP 可对已保存的抖音 run 执行 analyze-run 重新分析）",
                )
            })?,
        };
        let output = backend
            .crawl(
                &params.url,
                params.include_replies,
                params.max_pages,
                params.crawler_sort_mode,
                progress_cb,
                task.crawl_cancel.clone(),
            )
            .await;

        if let Some(target_info) = output.target_info {
            task.set_target(target_info);
        }

        if !output.reply_warnings.is_empty() {
            let count = output.reply_warnings.len();
            let first_reason = scrub(&output.reply_warnings[0]);
            task.add_warning(format!(
                "{count} 条评论的回复未能获取，主评论与其余回复完整；首个原因：{first_reason}"
            ));
            task.insert_count("reply_failures", count as i64);
        }

        let cleaned = Arc::new(DataProcessor::clean_comments(output.comments));

        if task.is_cancelled() {
            let changes = self.crawl_results(task, Arc::clone(&cleaned))?;
            self.settle_task(task, "评论爬取完成", "任务已取消", None, changes);
            return Ok(None);
        }

        if let Some(err_msg) = output.error {
            let changes = self.crawl_results(task, Arc::clone(&cleaned))?;
            self.settle_task(
                task,
                "评论爬取失败",
                "任务已取消",
                Some((ErrorCode::CrawlFailed, scrub(&err_msg))),
                changes,
            );
            return Ok(None);
        }

        if cleaned.is_empty() && !self.policy.empty_crawl_is_success() {
            return Err(ServiceError::new(
                ErrorCode::CrawlFailed,
                empty_crawl_message(task),
            ));
        }

        self.warn_if_locations_missing(task, params.platform, &cleaned);

        task.update_status_phase(
            None,
            Some(RunStatus::Exporting),
            Some("正在写入评论文件".to_string()),
            None,
        );
        let changes = self.crawl_results(task, Arc::clone(&cleaned))?;

        if task.kind == TaskKind::Crawl || task.is_cancelled() {
            self.settle_task(task, "评论爬取完成", "任务已取消", None, changes);
            Ok(None)
        } else {
            task.apply_non_terminal_changes(RunStatus::Analyzing, "评论爬取完成", changes);
            self.persist(task);
            Ok(Some(cleaned))
        }
    }

    fn crawl_results(
        &self,
        task: &TaskEntry,
        cleaned: Arc<Vec<Comment>>,
    ) -> Result<StateChanges, ServiceError> {
        if cleaned.is_empty() && !self.policy.empty_crawl_is_success() {
            return Ok(StateChanges {
                percent: Some(70),
                ..StateChanges::default()
            });
        }

        self.record_outcome_comments(task, Arc::clone(&cleaned));

        let encoding = CommentEncoding::for_platform(task.platform());
        let artifacts = self
            .store
            .save_platform_comments(&task.run_id, encoding, &cleaned)
            .map_err(|err| {
                let code = if task.current_phase() == TaskKind::Analyze {
                    ErrorCode::AnalysisFailed
                } else {
                    ErrorCode::CrawlFailed
                };
                ServiceError::new(code, err.message)
            })?;

        if !cleaned.is_empty() && !artifacts.contains_key("comments_csv") {
            task.add_warning("CSV 导出失败，评论数据仍完整保存在 comments.json 中。");
        }

        let stats = DataProcessor::get_statistics(&cleaned);
        self.record_outcome_stats(task, stats.clone());

        let mut counts = task.clone_counts();
        counts.insert("comments".to_string(), cleaned.len() as i64);
        counts.insert("main_comments".to_string(), stats.main_comments as i64);
        counts.insert("replies".to_string(), stats.replies as i64);

        let mut merged_artifacts = task.clone_artifacts();
        merged_artifacts.extend(artifacts);

        Ok(StateChanges {
            counts: Some(counts),
            artifacts: Some(merged_artifacts),
            target: task.current_target(),
            summary: None,
            percent: Some(70),
        })
    }

    fn warn_if_locations_missing(&self, task: &TaskEntry, platform: Platform, cleaned: &[Comment]) {
        if cleaned.is_empty() {
            return;
        }
        if cleaned.iter().any(|c| !c.ip_location.trim().is_empty()) {
            return;
        }
        if platform == Platform::Douyin {
            task.add_warning(no_location_warning_for(AnalysisPlatform::Douyin));
            task.set_location_warned(true);
            return;
        }
        let cookie = self.current_cookie();
        if self.api_is_foreign && cookie.is_empty() {
            return;
        }
        if !cookie.is_empty() {
            task.add_warning(
                "已配置 BILIBILI_COOKIE，但评论 IP 属地仍全部为空。通常是会话已失效或 Cookie 中缺少 SESSDATA，请重新复制登录后的 Cookie。",
            );
            task.set_location_warned(true);
            return;
        }
        task.add_warning(
            "本次为匿名爬取，评论 IP 属地全部为空（地域分布将没有数据）。如需属地，请设置环境变量 BILIBILI_COOKIE（CLI 也可用 --cookie）。",
        );
        task.set_location_warned(true);
    }

    fn analysis_location_warning(
        &self,
        task: &TaskEntry,
        platform: Platform,
        warning: &str,
    ) -> String {
        if task.location_warned() {
            return String::new();
        }
        if platform == Platform::Douyin {
            return no_location_warning_for(AnalysisPlatform::Douyin).to_string();
        }
        if self.api_is_foreign {
            return warning.to_string();
        }
        format!("{warning}如需属地，请设置环境变量 BILIBILI_COOKIE（CLI 也可用 --cookie）后重新爬取。")
    }

    async fn do_analyze(
        &self,
        task: &Arc<TaskEntry>,
        resolved: &ResolvedAnalysisParams,
        preloaded_comments: Option<Arc<Vec<Comment>>>,
    ) -> Result<(), ServiceError> {
        task.set_attempt_started_at(Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string());
        task.update_status_phase(
            Some(TaskKind::Analyze),
            Some(RunStatus::Analyzing),
            Some("正在分析评论".to_string()),
            None,
        );
        self.persist(task);

        if task.is_cancelled() {
            self.settle_task(
                task,
                "分析完成",
                "分析已取消",
                None,
                StateChanges::default(),
            );
            return Ok(());
        }

        let platform = self
            .store
            .read_manifest(&task.run_id)
            .map(|m| detect_run_platform(&m))
            .unwrap_or_else(|_| task.platform());
        let analysis_platform = platform_to_analysis(platform);

        let comments = match preloaded_comments {
            Some(c) => c,
            None => Arc::new(self.store.load_platform_comments(&task.run_id)?),
        };
        warn_if_sample_is_large(task, &resolved.params, comments.len());

        let comment_inputs = comments_to_inputs_for(platform, &comments);
        let mut params_for_analysis = resolved.params.clone();
        params_for_analysis.platform = analysis_platform;

        let task_for_cb = Arc::clone(task);
        let progress_cb: bilibili_crawler_analysis::ProgressCallback =
            Arc::new(move |message: &str, percent: u8| {
                let text = message.to_string();
                let mapped = 70u8.saturating_add(((percent as u16) * 25 / 100) as u8);
                task_for_cb.emit(mapped, text.clone());
                // Unscaled 0..=100 percentage for adapter (desktop analysis.progress contract).
                task_for_cb.notify(EventKind::AnalysisProgress, text, Some(percent));
            });

        let result = match self
            .analysis_backend
            .analyze(
                &comment_inputs,
                &[],
                &params_for_analysis,
                Some(progress_cb),
                task.analysis_cancel.clone(),
            )
            .await
        {
            Ok(res) => res,
            Err(err) if err.is_cancelled() => {
                self.settle_task(
                    task,
                    "分析完成",
                    "分析已取消",
                    None,
                    StateChanges::default(),
                );
                return Ok(());
            }
            Err(err) => {
                return Err(ServiceError::new(
                    error_code_from_str(err.code()),
                    err.message,
                ));
            }
        };

        // Keep untouched analysis result behind Arc for zero-deepcopy outcome handoff.
        let result_arc = Arc::new(result);
        self.record_outcome_analysis(task, Arc::clone(&result_arc));

        let expected_no_loc = no_location_warning_for(analysis_platform);
        for warning in &result_arc.warnings {
            if warning == NO_LOCATION_WARNING || warning == expected_no_loc {
                let adjusted = self.analysis_location_warning(task, platform, warning);
                if adjusted.is_empty() {
                    continue;
                }
                task.add_warning(scrub(&adjusted));
            } else {
                task.add_warning(scrub(warning));
            }
        }

        task.update_status_phase(
            None,
            Some(RunStatus::Exporting),
            Some("正在导出分析结果".to_string()),
            Some(95),
        );

        let mut payload_val = serde_json::to_value(result_arc.as_ref()).map_err(|err| {
            ServiceError::new(ErrorCode::AnalysisFailed, format!("序列化分析结果失败: {err}"))
        })?;

        let chart_assets = word_cloud_chart_assets(result_arc.word_cloud_image.as_deref());
        let mut ctx = self.report_context(&task.run_id, &comments);
        ctx.asset_dir_name = if chart_assets.is_empty() {
            String::new()
        } else {
            "assets".to_string()
        };
        ctx.chart_assets = chart_assets;

        if let Some(rendered_report) = self.analysis_backend.render_report(&result_arc, &ctx) {
            if let Some(obj) = payload_val.as_object_mut() {
                obj.insert(
                    "report_markdown".to_string(),
                    Value::String(rendered_report),
                );
            }
        }

        let mut store_warnings = Vec::new();
        let artifacts = self
            .store
            .save_analysis(
                &task.run_id,
                &payload_val,
                Some(&mut store_warnings),
                Some(&task.task_id),
            )
            .map_err(|err| ServiceError::new(ErrorCode::AnalysisFailed, err.message))?;

        task.set_attempt_artifacts(artifacts.clone());
        for message in store_warnings {
            task.add_warning(message);
        }

        // Replace analysis-owned artifact keys wholesale so a stale word cloud cannot survive.
        let mut final_artifacts: BTreeMap<String, String> = task
            .clone_artifacts()
            .into_iter()
            .filter(|(k, _)| !ANALYSIS_KEYS.contains(&k.as_str()))
            .collect();
        final_artifacts.extend(artifacts);

        let mut counts = task.clone_counts();
        counts.insert(
            "analyzed".to_string(),
            result_arc.meta.analyzed_records as i64,
        );
        counts.insert(
            "total_records".to_string(),
            result_arc.meta.total_records as i64,
        );

        self.settle_task(
            task,
            "分析完成",
            "分析已取消",
            None,
            StateChanges {
                counts: Some(counts),
                artifacts: Some(final_artifacts),
                target: None,
                summary: Some(scrub(&result_arc.summary)),
                percent: Some(100),
            },
        );
        Ok(())
    }

    fn report_context(&self, run_id: &str, records: &[Comment]) -> ReportContext {
        let (source_url, target, platform) = match self.store.read_manifest(run_id) {
            Ok(manifest) => {
                let url = manifest
                    .get("params")
                    .and_then(|p| p.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let target_map = manifest
                    .get("target")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let platform = detect_run_platform(&manifest);
                (url, target_map, platform)
            }
            Err(_) => (String::new(), Map::new(), Platform::Bilibili),
        };

        let source_title = target
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let source_owner = target
            .get("owner")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let pubdate_raw = target.get("pubdate").and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        });

        ReportContext {
            platform: platform_to_analysis(platform),
            chart_assets: Vec::new(),
            asset_dir_name: String::new(),
            source_url,
            source_title,
            source_owner,
            source_pubdate: format_pubdate(pubdate_raw),
            run_id: run_id.to_string(),
            records: comments_to_quote_sources(records),
        }
    }
}

fn detect_run_platform(manifest: &Value) -> Platform {
    if let Some(raw) = manifest.get("platform").and_then(Value::as_str) {
        if let Ok(platform) = raw.parse::<Platform>() {
            return platform;
        }
    }
    if let Some(raw) = manifest
        .get("target")
        .and_then(|t| t.get("platform"))
        .and_then(Value::as_str)
        .or_else(|| {
            manifest
                .get("params")
                .and_then(|p| p.get("platform"))
                .and_then(Value::as_str)
        })
    {
        if let Ok(platform) = raw.parse::<Platform>() {
            return platform;
        }
    }
    if let Some(raw) = manifest.get("comment_encoding").and_then(Value::as_str) {
        if let Ok(enc) = raw.parse::<CommentEncoding>() {
            return match enc {
                CommentEncoding::BilibiliV1 => Platform::Bilibili,
                CommentEncoding::DouyinV1 => Platform::Douyin,
            };
        }
    }
    Platform::Bilibili
}

fn empty_crawl_message(task: &TaskEntry) -> String {
    let title = task
        .current_target()
        .map(|t| t.title.trim().to_string())
        .unwrap_or_default();
    let named = if title.is_empty() {
        "该目标".to_string()
    } else {
        format!("《{title}》")
    };
    format!(
        "{named}的评论区没有内容：目标可以访问，但没有抓到任何评论（可能是评论数为 0、评论区已关闭，或筛选后没有剩余评论）。"
    )
}

fn warn_if_sample_is_large(task: &TaskEntry, params: &AnalysisParams, available: usize) {
    let requested = params.sample_size.unwrap_or(0);
    if params.strategy.as_deref() != Some("sample") || requested <= SAMPLE_SIZE_WARN_THRESHOLD {
        return;
    }
    let analysed = requested.min(available);
    let batch = params.batch_size.filter(|&b| b > 0).unwrap_or(80);
    let batches = if analysed > 0 {
        analysed.div_ceil(batch).max(1)
    } else {
        0
    };
    task.add_warning(format!(
        "sample_size={requested} 超过 {SAMPLE_SIZE_WARN_THRESHOLD}：送入 LLM 的评论越多，耗时和费用越高。本次共有 {available} 条数据，将分析 {analysed} 条，约 {batches} 批。"
    ));
}

fn extract_counts_map(value: Option<&Value>) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    let Some(map) = value.and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in map {
        if let Some(n) = v
            .as_i64()
            .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        {
            out.insert(k.clone(), n);
        }
    }
    out
}

fn extract_string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(map) = value.and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            out.insert(k.clone(), s.to_string());
        }
    }
    out
}
