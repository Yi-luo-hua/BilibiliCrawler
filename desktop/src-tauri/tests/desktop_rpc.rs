//! Comprehensive automated tests for the native in-process Rust desktop RPC backend.
//!
//! Exercises all 10 RPC methods, event ordering, cancellation races, SVG QR login,
//! UTF-8 BOM CSV export with formula sanitization, Markdown + SVG/PNG chart asset export,
//! provenance preservation across subsequent crawls, v3.2.0 legacy migration, and a full
//! end-to-end mock-HTTP test over real `BilibiliApi`, `CommentCrawler`, `DynamicCrawler`,
//! `AgentService`, and `LlmAnalysisProcessor`.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use bilibili_crawler_analysis::{
    AnalysisError, AnalysisMeta, AnalysisParams, AnalysisPlatform, AnalysisResult,
    CancelToken as AnalysisCancelToken, ChartDatum, CommentInput, DeepAnalysis, DynamicInput,
    OverviewStats, ProgressCallback,
};
use bilibili_crawler_core::comment_crawler::{
    CancelToken as CrawlCancelToken, ProgressCallback as CrawlProgressCallback,
};
use bilibili_crawler_core::douyin::{
    CommentPageRequest, DouyinComment, DouyinFetchError, DouyinFuture, DouyinPage,
    DouyinTransport, DouyinVideo, ReplyPageRequest,
};
use bilibili_crawler_core::platform::{CrawlTarget, Platform};
use bilibili_crawler_core::{
    ApiEndpoints, BilibiliApi, ClientConfig, Comment, CrawlError, Dynamic, RunStore, TargetInfo,
};
use bilibili_crawler_service::{
    AnalysisBackend, CommentCrawlerBackend, CrawlBackendOutput, DouyinCommentCrawlerBackend,
};
use bilibilicrawler_desktop::backend::{
    migrate_legacy_install_outputs_into, BoxFuture, DesktopBackend, DouyinSessionController,
    DynamicCrawlResult, DynamicCrawlerBackend, EventSink, QrLoginBackend, QrPollResult,
};
use bilibilicrawler_desktop::douyin::{DouyinSessionSnapshot, DouyinSessionStatus};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

// ============================================================================
//  Test Harness & Recording Sink
// ============================================================================

struct RecordingSink {
    frames: Mutex<Vec<Value>>,
    notify: Notify,
}

impl RecordingSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            frames: Mutex::new(Vec::new()),
            notify: Notify::new(),
        })
    }

    fn frames(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }

    fn len(&self) -> usize {
        self.frames.lock().unwrap().len()
    }

    fn clear(&self) {
        self.frames.lock().unwrap().clear();
    }

    async fn wait_for<F>(&self, after: usize, label: &str, pred: F) -> Value
    where
        F: Fn(&Value) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let guard = self.frames.lock().unwrap();
                if let Some(found) = guard.get(after..).and_then(|s| s.iter().find(|v| pred(v))) {
                    return found.clone();
                }
            }
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {label}; frames={:#?}",
                    self.frames.lock().unwrap()
                );
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), notified).await;
        }
    }

    async fn wait_response(&self, id: &str) -> Value {
        self.wait_for(0, &format!("response {id}"), |v| {
            v.get("kind").and_then(Value::as_str) == Some("response")
                && v.get("id").and_then(Value::as_str) == Some(id)
        })
        .await
    }

    async fn wait_idle(&self, after: usize, mode: &str) -> Value {
        self.wait_for(after, &format!("progress idle/{mode}"), |v| {
            v.get("kind").and_then(Value::as_str) == Some("event")
                && v.get("event").and_then(Value::as_str) == Some("progress")
                && v.get("status").and_then(Value::as_str) == Some("idle")
                && v.get("mode").and_then(Value::as_str) == Some(mode)
        })
        .await
    }

    async fn wait_event(&self, after: usize, event: &str) -> Value {
        self.wait_for(after, &format!("event {event}"), |v| {
            v.get("kind").and_then(Value::as_str) == Some("event")
                && v.get("event").and_then(Value::as_str) == Some(event)
        })
        .await
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, payload: Value) {
        self.frames.lock().unwrap().push(payload);
        self.notify.notify_waiters();
    }
}

fn sample_comment(id: i64, is_reply: bool, content: &str, likes: i64, ip: &str) -> Comment {
    Comment {
        comment_id: id,
        root_id: if is_reply { 1 } else { 0 },
        parent_id: Some(if is_reply { 1 } else { 0 }),
        is_reply,
        video_oid: 10001,
        user_id: Some(format!("{}", 100 + id)),
        username: format!("用户{id}"),
        user_level: 5,
        content: content.to_string(),
        like_count: likes,
        reply_count: if is_reply { 0 } else { 1 },
        ctime: 1_735_660_800 + id * 60,
        ctime_text: "2025-01-01 00:00:00".to_string(),
        ip_location: ip.to_string(),
    }
}

fn sample_dynamic(id: &str, content: &str) -> Dynamic {
    Dynamic {
        dynamic_id: id.to_string(),
        dynamic_type: "DYNAMIC_TYPE_WORD".to_string(),
        content: content.to_string(),
        username: "动态作者".to_string(),
        timestamp: 1_735_660_800,
        publish_time: "2025-01-01 00:00:00".to_string(),
        like_count: 12,
        comment_count: 3,
        forward_count: 1,
    }
}

fn sample_analysis_result() -> AnalysisResult {
    AnalysisResult {
        summary: "整体舆论偏正向，内容质量获得认可".to_string(),
        summary_points: vec!["节奏紧凑".to_string(), "干货充足".to_string()],
        overview: OverviewStats {
            total_records: 9,
            analyzed_records: 7,
            comments: 9,
            dynamics: 0,
            risk_count: 1,
            ip_locations: 5,
            missing_ip_locations: 4,
            ip_location_coverage: 0.5556,
        },
        sentiment_counts: vec![
            ChartDatum::value_item("正向", 5),
            ChartDatum::value_item("负向", 2),
        ],
        topic_counts: vec![ChartDatum::value_item("内容质量", 6)],
        word_counts: vec![
            ChartDatum::value_item("干货", 8),
            ChartDatum::value_item("精彩", 5),
        ],
        word_cloud_image: None,
        word_cloud_image_path: None,
        risk_points: vec!["标题略有争议".to_string()],
        insights: vec!["观众关注后续更新".to_string()],
        notable_quotes: vec!["第一条精彩评论".to_string()],
        time_series: vec![ChartDatum::time_bucket("2025-01-01", 9, 30)],
        region_counts: vec![ChartDatum::value_item("广东", 5)],
        overseas_region_counts: vec![],
        user_level_counts: vec![ChartDatum::value_item("LV5", 7)],
        content_type_counts: vec![ChartDatum::value_item("主评论", 5)],
        engagement_items: vec![ChartDatum::engagement("用户1", 3, 1, "主评论")],
        deep_analysis: DeepAnalysis {
            sociology: "群体讨论积极".to_string(),
            psychology: "期待心理强烈".to_string(),
            philosophy: "信息透明建立信任".to_string(),
        },
        custom_results: BTreeMap::new(),
        warnings: vec!["内部警告不应进入显示投影".to_string()],
        report_markdown: "# 原始报告".to_string(),
        meta: AnalysisMeta {
            schema_version: 1,
            source: "comments".to_string(),
            strategy: "all".to_string(),
            model: "test-model".to_string(),
            total_records: 9,
            analyzed_records: 7,
            batch_count: 1,
            generated_at: "2026-12-08 12:00:00".to_string(),
            elapsed_seconds: 1.5,
            chart_keys: vec![
                "sentiment_distribution".to_string(),
                "topic_ranking".to_string(),
                "word_cloud".to_string(),
            ],
            custom_modules: vec![],
            ip_locations: 5,
            missing_ip_locations: 4,
            ip_location_coverage: 0.5556,
            ..AnalysisMeta::default()
        },
    }
}

// ============================================================================
//  Stub Backends
// ============================================================================

#[derive(Debug, Clone)]
struct RecordedCrawlCall {
    url: String,
    include_replies: bool,
    max_pages: i64,
    sort_mode: i64,
}

struct StubCommentCrawler {
    comments: Mutex<Vec<Comment>>,
    target_info: Mutex<Option<TargetInfo>>,
    reply_warnings: Mutex<Vec<String>>,
    error: Mutex<Option<String>>,
    logs: Mutex<Vec<String>>,
    calls: Mutex<Vec<RecordedCrawlCall>>,
    entered: Arc<Notify>,
    block_until_cancel: AtomicBool,
    partial_on_cancel: Mutex<Vec<Comment>>,
}

impl StubCommentCrawler {
    fn new(comments: Vec<Comment>) -> Arc<Self> {
        Arc::new(Self {
            comments: Mutex::new(comments),
            target_info: Mutex::new(None),
            reply_warnings: Mutex::new(Vec::new()),
            error: Mutex::new(None),
            logs: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            entered: Arc::new(Notify::new()),
            block_until_cancel: AtomicBool::new(false),
            partial_on_cancel: Mutex::new(Vec::new()),
        })
    }

    fn set_target(&self, info: TargetInfo) {
        *self.target_info.lock().unwrap() = Some(info);
    }

    fn set_comments(&self, comments: Vec<Comment>) {
        *self.comments.lock().unwrap() = comments;
    }

    fn set_reply_warnings(&self, warnings: Vec<String>) {
        *self.reply_warnings.lock().unwrap() = warnings;
    }

    fn set_error(&self, err: Option<String>) {
        *self.error.lock().unwrap() = err;
    }

    fn set_logs(&self, logs: Vec<String>) {
        *self.logs.lock().unwrap() = logs;
    }

    fn enable_block_until_cancel(&self, partial: Vec<Comment>) {
        *self.partial_on_cancel.lock().unwrap() = partial;
        self.block_until_cancel.store(true, Ordering::SeqCst);
    }
}

impl CommentCrawlerBackend for StubCommentCrawler {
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
            self.calls.lock().unwrap().push(RecordedCrawlCall {
                url: url.to_string(),
                include_replies,
                max_pages,
                sort_mode,
            });
            for line in self.logs.lock().unwrap().clone() {
                progress(&line);
            }
            self.entered.notify_waiters();
            if self.block_until_cancel.load(Ordering::SeqCst) {
                cancel.cancelled().await;
                return CrawlBackendOutput {
                    comments: self.partial_on_cancel.lock().unwrap().clone(),
                    target_info: self.target_info.lock().unwrap().clone(),
                    reply_warnings: Vec::new(),
                    error: None,
                };
            }
            CrawlBackendOutput {
                comments: self.comments.lock().unwrap().clone(),
                target_info: self.target_info.lock().unwrap().clone(),
                reply_warnings: self.reply_warnings.lock().unwrap().clone(),
                error: self.error.lock().unwrap().clone(),
            }
        })
    }
}

struct StubDynamicCrawler {
    user_result: Mutex<Result<Vec<Dynamic>, CrawlError<Dynamic>>>,
    following_result: Mutex<Result<Vec<Dynamic>, CrawlError<Dynamic>>>,
    entered: Arc<Notify>,
    block_until_cancel: AtomicBool,
}

impl StubDynamicCrawler {
    fn new(dynamics: Vec<Dynamic>) -> Arc<Self> {
        Arc::new(Self {
            user_result: Mutex::new(Ok(dynamics.clone())),
            following_result: Mutex::new(Ok(dynamics)),
            entered: Arc::new(Notify::new()),
            block_until_cancel: AtomicBool::new(false),
        })
    }
}

impl DynamicCrawlerBackend for StubDynamicCrawler {
    fn crawl_user<'a>(
        &'a self,
        _uid: i64,
        _keyword: &'a str,
        _max_pages: usize,
        _start_ts: i64,
        _end_ts: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> BoxFuture<'a, DynamicCrawlResult> {
        Box::pin(async move {
            progress("正在爬取第 1 页动态...");
            self.entered.notify_waiters();
            if self.block_until_cancel.load(Ordering::SeqCst) {
                cancel.cancelled().await;
            }
            self.user_result.lock().unwrap().clone()
        })
    }

    fn crawl_following<'a>(
        &'a self,
        _keyword: &'a str,
        _max_pages: usize,
        _start_ts: i64,
        _end_ts: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> BoxFuture<'a, DynamicCrawlResult> {
        Box::pin(async move {
            progress("正在爬取第 1 页动态...");
            self.entered.notify_waiters();
            if self.block_until_cancel.load(Ordering::SeqCst) {
                cancel.cancelled().await;
            }
            self.following_result.lock().unwrap().clone()
        })
    }
}

#[derive(Debug, Clone)]
struct RecordedAnalysisCall {
    comment_count: usize,
    dynamic_count: usize,
    params: AnalysisParams,
    comment_ids: Vec<Value>,
    user_levels: Vec<Value>,
}

struct StubAnalysisBackend {
    result: Mutex<Result<AnalysisResult, AnalysisError>>,
    calls: Mutex<Vec<RecordedAnalysisCall>>,
    entered: Arc<Notify>,
    block_until_cancel: AtomicBool,
    cancel_on_return: AtomicBool,
}

impl StubAnalysisBackend {
    fn new(result: AnalysisResult) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(Ok(result)),
            calls: Mutex::new(Vec::new()),
            entered: Arc::new(Notify::new()),
            block_until_cancel: AtomicBool::new(false),
            cancel_on_return: AtomicBool::new(false),
        })
    }
}

impl AnalysisBackend for StubAnalysisBackend {
    fn analyze<'a>(
        &'a self,
        comments: &'a [CommentInput],
        dynamics: &'a [DynamicInput],
        params: &'a AnalysisParams,
        progress: Option<ProgressCallback>,
        cancel: AnalysisCancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<AnalysisResult, AnalysisError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(RecordedAnalysisCall {
                comment_count: comments.len(),
                dynamic_count: dynamics.len(),
                params: params.clone(),
                comment_ids: comments.iter().map(|c| c.comment_id.clone()).collect(),
                user_levels: comments.iter().map(|c| c.user_level.clone()).collect(),
            });
            if let Some(cb) = progress {
                cb("正在调用 LLM 分析第 1/1 批", 50);
            }
            self.entered.notify_waiters();
            if self.block_until_cancel.load(Ordering::SeqCst) {
                cancel.cancelled().await;
                return Err(AnalysisError::cancelled("分析已被取消"));
            }
            if self.cancel_on_return.load(Ordering::SeqCst) {
                cancel.cancel();
            }
            self.result.lock().unwrap().clone()
        })
    }
}

struct StubQrBackend {
    generated: Mutex<Option<(String, String)>>,
    polls: Mutex<VecDeque<QrPollResult>>,
    poll_count: AtomicUsize,
}

impl StubQrBackend {
    fn new(generated: Option<(String, String)>, polls: Vec<QrPollResult>) -> Arc<Self> {
        Arc::new(Self {
            generated: Mutex::new(generated),
            polls: Mutex::new(polls.into()),
            poll_count: AtomicUsize::new(0),
        })
    }
}

impl QrLoginBackend for StubQrBackend {
    fn generate_qrcode(&self) -> BoxFuture<'_, Option<(String, String)>> {
        Box::pin(async move { self.generated.lock().unwrap().clone() })
    }

    fn poll_qrcode<'a>(&'a self, _qrcode_key: &'a str) -> BoxFuture<'a, QrPollResult> {
        Box::pin(async move {
            self.poll_count.fetch_add(1, Ordering::SeqCst);
            self.polls
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((86101, None))
        })
    }
}

// ============================================================================
//  Tests
// ============================================================================

#[tokio::test]
async fn startup_ready_emitted_once_and_session_status_and_unknown_method() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .build()
    .unwrap();

    backend
        .dispatch(json!({"id": "s1", "method": "session.status", "params": {}}))
        .unwrap();
    let resp1 = sink.wait_response("s1").await;
    assert_eq!(resp1["ok"], true);
    assert_eq!(resp1["logged_in"], false);
    assert_eq!(resp1["task_running"], false);

    let frames = sink.frames();
    assert_eq!(frames[0]["kind"], "event");
    assert_eq!(frames[0]["event"], "ready");
    assert_eq!(frames[1]["kind"], "event");
    assert_eq!(frames[1]["event"], "log");
    assert_eq!(frames[1]["message"], "原生 Rust 后端引擎已就绪");
    assert_eq!(frames[2]["kind"], "response");
    assert_eq!(frames[2]["id"], "s1");

    // Second request must NOT emit `ready` again.
    backend
        .dispatch(json!({"id": "s2", "method": "session.status", "params": {}}))
        .unwrap();
    let _ = sink.wait_response("s2").await;
    let ready_count = sink
        .frames()
        .iter()
        .filter(|f| f.get("event").and_then(Value::as_str) == Some("ready"))
        .count();
    assert_eq!(ready_count, 1);

    // Unknown method -> error response + error event.
    let before = sink.len();
    backend
        .dispatch(json!({"id": "u1", "method": "does.not.exist", "params": {}}))
        .unwrap();
    let bad = sink.wait_response("u1").await;
    assert_eq!(bad["ok"], false);
    assert!(bad["error"].as_str().unwrap().contains("未知请求方法"));
    let err_evt = sink.wait_event(before, "error").await;
    assert!(err_evt["message"].as_str().unwrap().contains("未知请求方法"));
}

#[tokio::test]
async fn comments_start_event_ordering_all_9_stats_and_no_page_ceiling() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![
        sample_comment(1, false, "第一条精彩评论", 3, "广东"),
        sample_comment(2, true, "第二条回复", 0, ""),
    ]);
    crawler.set_logs(vec!["正在爬取第 40 页评论".to_string()]);
    crawler.set_reply_warnings(vec!["子回复超时".to_string()]);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend
        .dispatch(json!({
            "id": "c1",
            "method": "comments.start",
            "params": {
                "input": "BV1xx411c7mD",
                "max_pages": 80,
                "include_replies": false,
                "sort_mode": 2
            }
        }))
        .unwrap();

    let resp = sink.wait_response("c1").await;
    assert_eq!(resp["ok"], true);
    let _ = sink.wait_idle(0, "comments").await;

    // Verify params forwarded verbatim with no 50-page ceiling.
    let calls = crawler.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "BV1xx411c7mD");
    assert!(!calls[0].include_replies);
    assert_eq!(calls[0].max_pages, 80);
    assert_eq!(calls[0].sort_mode, 2);

    // Verify exact ordering: response -> progress(running, 0) -> log(started) -> log(page 40) -> progress(running, 50) -> log(warning) -> stats -> finished -> progress(idle, 100)
    let frames = sink.frames();
    assert_eq!(frames[0], json!({"kind": "response", "id": "c1", "ok": true}));
    assert_eq!(
        frames[1],
        json!({"kind": "event", "event": "progress", "status": "running", "mode": "comments", "percent": 0})
    );
    assert_eq!(
        frames[2],
        json!({"kind": "event", "event": "log", "message": "评论任务已启动"})
    );

    let event_names: Vec<&str> = frames
        .iter()
        .filter(|f| f["kind"] == "event")
        .filter_map(|f| f["event"].as_str())
        .collect();
    assert_eq!(
        event_names,
        vec![
            "progress", // running 0
            "log",      // 评论任务已启动
            "log",      // 正在爬取第 40 页评论
            "progress", // running 50
            "log",      // reply warning
            "stats",
            "finished",
            "progress", // idle 100
        ]
    );

    // Verify page progress computed as 40/80 = 50%
    assert_eq!(frames[4]["percent"], 50);

    // Verify all 9 CommentStats fields
    let stats_evt = frames.iter().find(|f| f["event"] == "stats").unwrap();
    let stats = &stats_evt["stats"];
    assert_eq!(stats["total"], 2);
    assert_eq!(stats["main_comments"], 1);
    assert_eq!(stats["replies"], 1);
    assert_eq!(stats["total_likes"], 3);
    assert_eq!(stats["avg_likes"], 1.5);
    assert_eq!(stats["total_replies"], 1);
    assert_eq!(stats["ip_locations"], 1);
    assert_eq!(stats["missing_ip_locations"], 1);
    assert_eq!(stats["ip_location_coverage"], 0.5);

    let finished = frames.iter().find(|f| f["event"] == "finished").unwrap();
    assert_eq!(finished["count"], 2);
    assert_eq!(finished["stats"], *stats);

    // Immediately after idle, AgentService and DesktopBackend must BOTH be ready for the next task.
    assert!(!backend.is_task_running());
    assert!(!backend.agent_service().is_busy());
    assert!(!backend.last_comment_run_id().is_empty());
}

#[tokio::test]
async fn comments_empty_crawl_is_success_and_partial_failure_remains_exportable() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![]);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // 1. Empty crawl is success (count=0, EMPTY_STATS, no error).
    backend
        .dispatch(json!({"id": "empty-1", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    let _ = sink.wait_idle(0, "comments").await;
    assert!(!sink.frames().iter().any(|f| f["event"] == "error"));
    let fin = sink.frames().into_iter().find(|f| f["event"] == "finished").unwrap();
    assert_eq!(fin["count"], 0);
    assert_eq!(fin["stats"]["total"], 0);

    // 2. Partial failure emits partial -> error -> idle (no finished) and keeps comments exportable.
    sink.clear();
    crawler.set_comments(vec![sample_comment(10, false, "=SUM(A1:A2)", 5, "上海")]);
    crawler.set_error(Some("第 2 页接口返回 412".to_string()));
    backend
        .dispatch(json!({"id": "partial-1", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    let _ = sink.wait_idle(0, "comments").await;

    let partial_frames = sink.frames();
    let events: Vec<&str> = partial_frames
        .iter()
        .filter(|f| f["kind"] == "event")
        .filter_map(|f| f["event"].as_str())
        .collect();
    assert!(events.contains(&"partial"));
    assert!(events.contains(&"error"));
    assert!(!events.contains(&"finished"));

    // Export partial comments to CSV -> UTF-8 BOM + Excel formula sanitization.
    let csv_path = dir.path().join("partial_comments.csv");
    backend
        .dispatch(json!({
            "id": "csv-1",
            "method": "export.csv",
            "params": {"kind": "comments", "path": csv_path.to_string_lossy()}
        }))
        .unwrap();
    let csv_resp = sink.wait_response("csv-1").await;
    assert_eq!(csv_resp["ok"], true);
    let raw_bytes = fs::read(&csv_path).unwrap();
    assert!(raw_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let text = String::from_utf8(raw_bytes[3..].to_vec()).unwrap();
    assert!(text.contains("'=SUM(A1:A2)"), "formula should be prefixed: {text}");
}

#[tokio::test]
async fn stopping_comment_crawl_finishes_partial_and_never_arms_analysis_cancel() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![
        sample_comment(1, false, "首条评论", 3, "北京"),
        sample_comment(2, false, "第二条评论", 1, "北京"),
    ]);
    crawler.enable_block_until_cancel(vec![sample_comment(1, false, "首条评论", 3, "北京")]);
    let analysis_backend = StubAnalysisBackend::new(sample_analysis_result());

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .analysis_backend(Arc::clone(&analysis_backend) as Arc<dyn AnalysisBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    let entered = crawler.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();

    backend
        .dispatch(json!({"id": "c1", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    let _ = sink.wait_response("c1").await;
    entered.await;

    // Concurrent start while busy must reject.
    backend
        .dispatch(json!({"id": "busy", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    let busy_resp = sink.wait_response("busy").await;
    assert_eq!(busy_resp["ok"], false);
    assert!(busy_resp["error"].as_str().unwrap().contains("已有任务正在运行"));

    // Stop the running comment crawl.
    backend
        .dispatch(json!({"id": "stop-1", "method": "task.stop", "params": {}}))
        .unwrap();
    let stop_resp = sink.wait_response("stop-1").await;
    assert_eq!(stop_resp["ok"], true);
    let _ = sink.wait_idle(0, "comments").await;

    let frames = sink.frames();
    assert!(frames
        .iter()
        .any(|f| f["event"] == "log" && f["message"] == "正在停止爬取任务..."));
    assert!(!frames
        .iter()
        .any(|f| f["event"] == "log" && f["message"] == "正在停止分析任务..."));
    let finished = frames
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "comments")
        .expect("stopped comment crawl must still settle as finished(partial)");
    assert_eq!(finished["count"], 1);

    // Follow-up analysis must succeed (stopping crawl must NOT arm analysis cancel!).
    let after = sink.len();
    backend
        .dispatch(json!({
            "id": "a1",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "llm_config": {"api_key": "sk-test-12345678", "model": "test-model"}
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after, "analysis").await;
    let analysis_frames = &sink.frames()[after..];
    assert!(analysis_frames
        .iter()
        .any(|f| f["event"] == "finished" && f["mode"] == "analysis"));
    assert!(!analysis_frames.iter().any(|f| f["event"] == "cancelled"));
}

#[tokio::test]
async fn dynamics_start_auth_gate_user_crawl_partial_error_and_csv_export() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let dyn_backend = StubDynamicCrawler::new(vec![sample_dynamic("dyn-1", "+MALICIOUS()")]);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .dynamic_backend(Arc::clone(&dyn_backend) as Arc<dyn DynamicCrawlerBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // 1. Following feed without login must be rejected.
    backend
        .dispatch(json!({"id": "d-unauth", "method": "dynamics.start", "params": {"uid": null}}))
        .unwrap();
    let unauth = sink.wait_response("d-unauth").await;
    assert_eq!(unauth["ok"], false);
    assert_eq!(unauth["error"], "爬取关注页动态流需要先扫码登录");

    // 2. User space dynamics succeeds even when logged out.
    let after = sink.len();
    backend
        .dispatch(json!({"id": "d-user", "method": "dynamics.start", "params": {"uid": 12345, "max_pages": 10}}))
        .unwrap();
    let _ = sink.wait_idle(after, "dynamics").await;
    let user_frames = &sink.frames()[after..];
    let fin = user_frames
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "dynamics")
        .unwrap();
    assert_eq!(fin["count"], 1);
    assert_eq!(fin["stats"]["total"], 1);

    // 3. Export dynamics CSV with UTF-8 BOM + formula sanitization.
    let csv_path = dir.path().join("dynamics.csv");
    backend
        .dispatch(json!({
            "id": "d-csv",
            "method": "export.csv",
            "params": {"kind": "dynamics", "path": csv_path.to_string_lossy()}
        }))
        .unwrap();
    let csv_resp = sink.wait_response("d-csv").await;
    assert_eq!(csv_resp["ok"], true);
    let raw = fs::read(&csv_path).unwrap();
    assert!(raw.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert!(String::from_utf8(raw[3..].to_vec())
        .unwrap()
        .contains("'+MALICIOUS()"));

    // 4. Partial CrawlError emits partial -> error -> idle.
    *dyn_backend.user_result.lock().unwrap() = Err(CrawlError::new(
        "动态接口风控",
        vec![sample_dynamic("dyn-partial", "部分动态")],
    ));
    let after_err = sink.len();
    backend
        .dispatch(json!({"id": "d-err", "method": "dynamics.start", "params": {"uid": 12345}}))
        .unwrap();
    let _ = sink.wait_idle(after_err, "dynamics").await;
    let err_frames = &sink.frames()[after_err..];
    let partial = err_frames
        .iter()
        .find(|f| f["event"] == "partial" && f["mode"] == "dynamics")
        .unwrap();
    assert_eq!(partial["count"], 1);
    assert!(err_frames
        .iter()
        .any(|f| f["event"] == "error" && f["mode"] == "dynamics"));
    assert!(!err_frames
        .iter()
        .any(|f| f["event"] == "finished" && f["mode"] == "dynamics"));

    // 5. Following feed succeeds once logged in.
    backend.set_logged_in(true);
    let after_follow = sink.len();
    backend
        .dispatch(json!({"id": "d-follow", "method": "dynamics.start", "params": {"uid": null}}))
        .unwrap();
    let _ = sink.wait_idle(after_follow, "dynamics").await;
    assert!(sink.frames()[after_follow..]
        .iter()
        .any(|f| f["event"] == "finished" && f["mode"] == "dynamics"));
}

#[tokio::test]
async fn qr_login_svg_generation_poll_states_cookie_propagation_and_cancel() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let mut cookies = BTreeMap::new();
    cookies.insert("SESSDATA".to_string(), "sess_secret_token_999".to_string());
    cookies.insert("bili_jct".to_string(), "jct_token_888".to_string());

    let qr_backend = StubQrBackend::new(
        Some((
            "https://passport.bilibili.com/h5-app/passport/login/scan?navhide=1&qrcode_key=k1".to_string(),
            "k1".to_string(),
        )),
        vec![
            (86101, None),
            (86090, None),
            (0, Some(cookies.clone())),
        ],
    );

    let unlocated_crawler = StubCommentCrawler::new(vec![
        sample_comment(1, false, "无属地历史评论", 1, ""),
    ]);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&unlocated_crawler) as Arc<dyn CommentCrawlerBackend>)
    .qr_backend(Arc::clone(&qr_backend) as Arc<dyn QrLoginBackend>)
    .qr_poll_interval(Duration::from_millis(15))
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend
        .dispatch(json!({"id": "qr-1", "method": "qr.login.start", "params": {}}))
        .unwrap();
    let resp = sink.wait_response("qr-1").await;
    assert_eq!(resp["ok"], true);

    let qr_evt = sink.wait_event(0, "qr").await;
    let image = qr_evt["image"].as_str().unwrap();
    assert!(image.starts_with("data:image/svg+xml;base64,"));
    let svg_bytes = base64::engine::general_purpose::STANDARD
        .decode(image.strip_prefix("data:image/svg+xml;base64,").unwrap())
        .unwrap();
    let svg_str = String::from_utf8(svg_bytes).unwrap();
    assert!(svg_str.contains("<svg"), "expected valid SVG QR: {svg_str}");
    assert_eq!(qr_evt["key"], "k1");
    assert!(qr_evt["url"].as_str().unwrap().contains("qrcode_key=k1"));

    let login_evt = sink.wait_event(0, "login.success").await;
    assert_eq!(login_evt["cookies"]["SESSDATA"], "sess_secret_token_999");
    assert!(backend.is_logged_in());

    // Cookie propagates via shared BilibiliApi (`Arc`), while AgentService's own CLI cookie
    // remains empty so desktop never emits CLI-only `BILIBILI_COOKIE` warnings.
    assert!(backend
        .api()
        .get_cookie()
        .unwrap_or_default()
        .contains("SESSDATA=sess_secret_token_999"));
    assert!(backend
        .agent_service()
        .api()
        .get_cookie()
        .unwrap_or_default()
        .contains("SESSDATA=sess_secret_token_999"));
    assert!(backend.agent_service().cookie().is_empty());

    assert!(sink
        .frames()
        .iter()
        .any(|f| f["event"] == "log" && f["message"] == "已扫码，请在手机上确认登录"));

    // Post-QR crawl of comments without IP locations must NOT emit any BILIBILI_COOKIE warning.
    let after_qr = sink.len();
    backend
        .dispatch(json!({"id": "post-qr-crawl", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    let _ = sink.wait_idle(after_qr, "comments").await;
    let post_qr_frames = &sink.frames()[after_qr..];
    assert!(
        !post_qr_frames.iter().any(|f| {
            f.get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.contains("BILIBILI_COOKIE"))
        }),
        "desktop post-QR crawl must not emit BILIBILI_COOKIE warning: {post_qr_frames:#?}"
    );
    let run_id = backend.last_comment_run_id();
    let manifest = backend.agent_service().store().read_manifest(&run_id).unwrap();
    let manifest_warnings = manifest["warnings"].as_array().unwrap();
    assert!(
        !manifest_warnings.iter().any(|w| {
            w.as_str()
                .is_some_and(|m| m.contains("BILIBILI_COOKIE"))
        }),
        "manifest must not record CLI-only BILIBILI_COOKIE warning: {manifest_warnings:#?}"
    );

    // Verify duplicate rejection + qr.login.cancel + expired (86038).
    let qr_cancel_backend = StubQrBackend::new(
        Some(("https://passport.bilibili.com/scan?key=k2".to_string(), "k2".to_string())),
        vec![(86101, None), (86101, None), (86101, None)],
    );
    let sink2 = RecordingSink::new();
    let backend2 = DesktopBackend::builder(
        Arc::clone(&sink2) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .qr_backend(Arc::clone(&qr_cancel_backend) as Arc<dyn QrLoginBackend>)
    .qr_poll_interval(Duration::from_millis(200))
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend2
        .dispatch(json!({"id": "q1", "method": "qr.login.start", "params": {}}))
        .unwrap();
    let _ = sink2.wait_event(0, "qr").await;

    // Duplicate start while polling must reject.
    backend2
        .dispatch(json!({"id": "q-dup", "method": "qr.login.start", "params": {}}))
        .unwrap();
    let dup_resp = sink2.wait_response("q-dup").await;
    assert_eq!(dup_resp["ok"], false);
    assert_eq!(dup_resp["error"], "扫码登录正在进行中");

    // Cancel clears polling cleanly.
    backend2
        .dispatch(json!({"id": "q-cancel", "method": "qr.login.cancel", "params": {}}))
        .unwrap();
    assert_eq!(sink2.wait_response("q-cancel").await["ok"], true);

    // Expired poll (86038) emits error("二维码已过期").
    qr_cancel_backend.polls.lock().unwrap().clear();
    qr_cancel_backend.polls.lock().unwrap().push_back((86038, None));
    let after = sink2.len();
    backend2
        .dispatch(json!({"id": "q-exp", "method": "qr.login.start", "params": {}}))
        .unwrap();
    let exp_err = sink2.wait_event(after, "error").await;
    assert_eq!(exp_err["message"], "二维码已过期");
}

#[tokio::test]
async fn analysis_agent_delegation_display_projection_provenance_and_svg_png_export() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![
        sample_comment(1, false, "第一条精彩评论", 42, "广东"),
    ]);
    crawler.set_target(TargetInfo {
        bvid: "BV1videoA1234".to_string(),
        aid: 1111,
        title: "视频A标题".to_string(),
        owner: "作者A".to_string(),
        pubdate: Some(1_735_660_800),
        ..Default::default()
    });

    let canary = "sk-desktop-secret-canary-999999";
    let mut analysis_res = sample_analysis_result();
    analysis_res.summary = format!("分析结论（含秘密 {canary} 应被脱敏）");
    analysis_res
        .custom_results
        .insert("custom_abcdef".to_string(), "有效自定义结论".to_string());
    analysis_res
        .custom_results
        .insert("invalid_key".to_string(), "应被过滤".to_string());
    let analysis_backend = StubAnalysisBackend::new(analysis_res);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .analysis_backend(Arc::clone(&analysis_backend) as Arc<dyn AnalysisBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // analysis.latest before any analysis -> error "暂无分析结果"
    backend
        .dispatch(json!({"id": "latest-empty", "method": "analysis.latest", "params": {}}))
        .unwrap();
    let latest_empty = sink.wait_response("latest-empty").await;
    assert_eq!(latest_empty["ok"], false);
    assert_eq!(latest_empty["error"], "暂无分析结果");

    // 1. Crawl Video A
    let after_c1 = sink.len();
    backend
        .dispatch(json!({
            "id": "crawl-a",
            "method": "comments.start",
            "params": {"input": "https://www.bilibili.com/video/BV1videoA1234", "max_pages": 1}
        }))
        .unwrap();
    let _ = sink.wait_idle(after_c1, "comments").await;
    let run_id_a = backend.last_comment_run_id();
    assert!(!run_id_a.is_empty());

    // 2. Analyze Video A with strategy="full" -> AgentService normalizes to "all"
    let after_a1 = sink.len();
    backend
        .dispatch(json!({
            "id": "analyze-a",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "strategy": "full",
                "sample_size": 123,
                "batch_size": 45,
                "chart_keys": ["sentiment_distribution", "word_cloud", "custom_abcdef"],
                "custom_modules": [{"id": "custom_abcdef", "title": "价格视角", "prompt": "分析价格"}],
                "llm_config": {
                    "api_key": canary,
                    "base_url": "https://desktop.example/v1",
                    "model": "desktop-model"
                }
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after_a1, "analysis").await;

    let calls = analysis_backend.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params.strategy.as_deref(), Some("all"));
    assert_eq!(calls[0].params.generate_word_cloud_image, Some(true));
    assert_eq!(calls[0].params.word_cloud_theme.as_deref(), Some("light"));
    assert_eq!(calls[0].params.sample_size, Some(123));
    assert_eq!(calls[0].params.batch_size, Some(45));

    // Verify unscaled analysis.progress (50, not 82)
    let a_frames = &sink.frames()[after_a1..];
    let prog = a_frames
        .iter()
        .find(|f| f["event"] == "analysis.progress")
        .unwrap();
    assert_eq!(prog["percent"], 50);

    // Verify finished + analysis.latest display projection
    let finished = a_frames
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "analysis")
        .unwrap();
    assert_eq!(finished["count"], 7);
    assert_eq!(finished["stats"]["analyzed_records"], 7);
    let display = &finished["result"];
    assert_eq!(display["report_markdown"], "");
    assert!(display.get("warnings").is_none());
    assert!(display["meta"].get("schema_version").is_none());
    assert!(display["meta"].get("elapsed_seconds").is_none());
    assert_eq!(display["custom_results"]["custom_abcdef"], "有效自定义结论");
    assert!(display["custom_results"].get("invalid_key").is_none());

    backend
        .dispatch(json!({"id": "latest-1", "method": "analysis.latest", "params": {}}))
        .unwrap();
    let latest_resp = sink.wait_response("latest-1").await;
    assert_eq!(latest_resp["ok"], true);
    assert_eq!(latest_resp["result"], *display);

    // 3. Crawl Video B AFTER Analysis A -> must NOT overwrite Analysis A's provenance!
    crawler.set_target(TargetInfo {
        bvid: "BV1videoB5678".to_string(),
        aid: 2222,
        title: "视频B标题".to_string(),
        owner: "作者B".to_string(),
        pubdate: Some(1_735_747_200),
        ..Default::default()
    });
    crawler.set_comments(vec![sample_comment(99, false, "视频B评论", 1, "北京")]);
    let after_c2 = sink.len();
    backend
        .dispatch(json!({
            "id": "crawl-b",
            "method": "comments.start",
            "params": {"input": "https://www.bilibili.com/video/BV1videoB5678", "max_pages": 1}
        }))
        .unwrap();
    let _ = sink.wait_idle(after_c2, "comments").await;
    assert_ne!(backend.last_comment_run_id(), run_id_a);

    // 4. Export Analysis A to Markdown with SVG inline, SVG data_url, SVG file_path, PNG data_url, and PNG file_path.
    let src_png_path = dir.path().join("src-wc.png");
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-content";
    fs::write(&src_png_path, png_bytes).unwrap();
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    let svg_inline = "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let svg_b64 = base64::engine::general_purpose::STANDARD.encode(svg_inline.as_bytes());
    let src_svg_path = dir.path().join("src-region.svg");
    fs::write(&src_svg_path, svg_inline).unwrap();
    let md_path = dir.path().join("report_a.md");

    backend
        .dispatch(json!({
            "id": "exp-md",
            "method": "analysis.export",
            "params": {
                "format": "markdown",
                "path": md_path.to_string_lossy(),
                "chart_assets": [
                    {"key": "sentiment_distribution", "title": "情绪分布", "filename": "sentiment-distribution.svg", "svg": svg_inline},
                    {"key": "topic_ranking", "title": "主题排行", "filename": "topic-ranking.svg", "data_url": format!("data:image/svg+xml;base64,{svg_b64}")},
                    {"key": "region_map", "title": "地域分布", "filename": "region-map.svg", "file_path": src_svg_path.to_string_lossy()},
                    {"key": "level_distribution", "title": "等级分布", "filename": "level-dist.png", "data_url": format!("data:image/png;base64,{png_b64}")},
                    {"key": "word_cloud", "title": "词云图", "filename": "word-cloud.png", "file_path": src_png_path.to_string_lossy()},
                    {"key": "evil", "title": "path traversal", "filename": "../escape.svg", "svg": svg_inline}
                ]
            }
        }))
        .unwrap();
    let exp_md_resp = sink.wait_response("exp-md").await;
    assert_eq!(exp_md_resp["ok"], true);

    let assets_dir = dir.path().join("report_a_assets");
    assert!(assets_dir.join("sentiment-distribution.svg").is_file());
    assert!(assets_dir.join("topic-ranking.svg").is_file());
    assert!(assets_dir.join("region-map.svg").is_file());
    assert_eq!(fs::read(assets_dir.join("level-dist.png")).unwrap(), png_bytes);
    assert_eq!(fs::read(assets_dir.join("word-cloud.png")).unwrap(), png_bytes);
    // Traversal file must NOT escape into parent dir.
    assert!(!dir.path().join("escape.svg").exists());

    let md_text = fs::read_to_string(&md_path).unwrap();
    assert!(!md_text.contains(canary), "secret leaked into markdown");
    assert!(md_text.contains(&run_id_a), "must preserve Video A run_id");
    assert!(md_text.contains("视频A标题"), "must preserve Video A title");
    assert!(md_text.contains("作者A"), "must preserve Video A owner");
    assert!(md_text.contains("点赞 42"), "must preserve Video A quote attribution");
    assert!(!md_text.contains("视频B标题"), "must not leak Video B provenance");
    assert!(md_text.contains("report_a_assets/sentiment-distribution.svg"));
    assert!(md_text.contains("report_a_assets/word-cloud.png"));

    // 5. Export JSON scrubs secret.
    let json_path = dir.path().join("report_a.json");
    backend
        .dispatch(json!({
            "id": "exp-json",
            "method": "analysis.export",
            "params": {"format": "json", "path": json_path.to_string_lossy()}
        }))
        .unwrap();
    assert_eq!(sink.wait_response("exp-json").await["ok"], true);
    let json_text = fs::read_to_string(&json_path).unwrap();
    assert!(!json_text.contains(canary), "secret leaked into JSON export");
    assert!(json_text.contains("***"));
}

#[tokio::test]
async fn analysis_direct_path_routing_and_cancellation_races() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![sample_comment(1, false, "评论一", 2, "北京")]);
    let analysis_backend = StubAnalysisBackend::new(sample_analysis_result());

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .analysis_backend(Arc::clone(&analysis_backend) as Arc<dyn AnalysisBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // Create a persisted comment run + seed dynamics.
    backend
        .dispatch(json!({"id": "c1", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    let _ = sink.wait_idle(0, "comments").await;
    backend.seed_in_memory_dynamics(vec![sample_dynamic("d1", "动态内容")]);

    // 1. Direct path for `dynamics` and `all` receives both datasets.
    for source in ["dynamics", "all"] {
        let after = sink.len();
        backend
            .dispatch(json!({
                "id": format!("direct-{source}"),
                "method": "analysis.start",
                "params": {"source": source, "llm_config": {"api_key": "sk-direct-123456"}}
            }))
            .unwrap();
        let _ = sink.wait_idle(after, "analysis").await;
        let last_call = analysis_backend.calls.lock().unwrap().last().unwrap().clone();
        assert_eq!(last_call.comment_count, 1);
        assert_eq!(last_call.dynamic_count, 1);
        assert_eq!(last_call.params.source.as_deref(), Some(source));
    }

    // 2. Mid-analysis cancellation on AgentService path -> cancelled + log + idle, NO finished/error, clean retry!
    analysis_backend.block_until_cancel.store(true, Ordering::SeqCst);
    let entered = analysis_backend.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();

    let after_cancel_start = sink.len();
    backend
        .dispatch(json!({
            "id": "cancel-a",
            "method": "analysis.start",
            "params": {"source": "comments", "llm_config": {"api_key": "sk-cancel-123456"}}
        }))
        .unwrap();
    entered.await;

    backend
        .dispatch(json!({"id": "stop-a", "method": "task.stop", "params": {}}))
        .unwrap();
    let _ = sink.wait_idle(after_cancel_start, "analysis").await;

    let cancel_frames = &sink.frames()[after_cancel_start..];
    assert!(cancel_frames
        .iter()
        .any(|f| f["event"] == "cancelled" && f["mode"] == "analysis" && f["message"] == "分析已被取消"));
    assert!(cancel_frames
        .iter()
        .any(|f| f["event"] == "log" && f["message"] == "分析任务已取消"));
    assert!(!cancel_frames
        .iter()
        .any(|f| f["event"] == "finished" || f["event"] == "error"));

    // Immediate retry must NOT hit BUSY!
    analysis_backend.block_until_cancel.store(false, Ordering::SeqCst);
    let after_retry = sink.len();
    backend
        .dispatch(json!({
            "id": "retry-a",
            "method": "analysis.start",
            "params": {"source": "comments", "llm_config": {"api_key": "sk-retry-123456"}}
        }))
        .unwrap();
    let _ = sink.wait_idle(after_retry, "analysis").await;
    assert!(sink.frames()[after_retry..]
        .iter()
        .any(|f| f["event"] == "finished" && f["mode"] == "analysis"));
    assert!(!sink.frames()[after_retry..]
        .iter()
        .any(|f| f["event"] == "error"));

    // 3. Cancel-after-return race on direct path must NOT emit finished.
    analysis_backend.cancel_on_return.store(true, Ordering::SeqCst);
    let after_race = sink.len();
    backend
        .dispatch(json!({
            "id": "race-a",
            "method": "analysis.start",
            "params": {"source": "dynamics", "llm_config": {"api_key": "sk-race-123456"}}
        }))
        .unwrap();
    let _ = sink.wait_idle(after_race, "analysis").await;
    let race_frames = &sink.frames()[after_race..];
    assert!(race_frames
        .iter()
        .any(|f| f["event"] == "cancelled" && f["mode"] == "analysis"));
    assert!(!race_frames.iter().any(|f| f["event"] == "finished"));
}

#[tokio::test]
async fn shutdown_cancels_active_task_and_qr_poll_cleanly() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let dyn_backend = StubDynamicCrawler::new(vec![]);
    dyn_backend.block_until_cancel.store(true, Ordering::SeqCst);
    let qr_backend = StubQrBackend::new(
        Some(("https://passport.bilibili.com/scan?key=k-shutdown".to_string(), "k-shutdown".to_string())),
        vec![(86101, None)],
    );

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .dynamic_backend(Arc::clone(&dyn_backend) as Arc<dyn DynamicCrawlerBackend>)
    .qr_backend(Arc::clone(&qr_backend) as Arc<dyn QrLoginBackend>)
    .qr_poll_interval(Duration::from_secs(30))
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    let entered = dyn_backend.entered.notified();
    tokio::pin!(entered);
    entered.as_mut().enable();

    backend
        .dispatch(json!({"id": "d1", "method": "dynamics.start", "params": {"uid": 42}}))
        .unwrap();
    backend
        .dispatch(json!({"id": "q1", "method": "qr.login.start", "params": {}}))
        .unwrap();
    entered.await;
    let _ = sink.wait_event(0, "qr").await;

    backend.shutdown();
    let _ = sink.wait_idle(0, "dynamics").await;
    assert!(!backend.is_task_running());
}

#[test]
fn legacy_v320_migration_copies_runs_and_assets_without_overwriting() {
    let dir = TempDir::new().unwrap();
    let install_dir = dir.path().join("install");
    let legacy_internal = install_dir
        .join("resources")
        .join("backend")
        .join("sidecar")
        .join("_internal");

    let legacy_run_only = legacy_internal.join("analysis-runs").join("20260101-010101-deadbeef");
    let legacy_run_conflict = legacy_internal.join("analysis-runs").join("20260102-020202-cafebabe");
    let legacy_asset = legacy_internal.join("analysis-assets").join("20260101-video");
    fs::create_dir_all(&legacy_run_only).unwrap();
    fs::create_dir_all(&legacy_run_conflict).unwrap();
    fs::create_dir_all(&legacy_asset).unwrap();
    fs::write(legacy_run_only.join("manifest.json"), "legacy-only").unwrap();
    fs::write(legacy_run_conflict.join("manifest.json"), "legacy-old").unwrap();
    fs::write(legacy_asset.join("wc.png"), b"png").unwrap();

    let runs_target = dir.path().join("stable").join("analysis-runs");
    let assets_target = dir.path().join("stable").join("analysis-assets");
    let existing_conflict = runs_target.join("20260102-020202-cafebabe");
    fs::create_dir_all(&existing_conflict).unwrap();
    fs::write(existing_conflict.join("manifest.json"), "stable-keep").unwrap();

    migrate_legacy_install_outputs_into(
        Some(&install_dir),
        None,
        &runs_target,
        &assets_target,
    );

    assert_eq!(
        fs::read_to_string(runs_target.join("20260101-010101-deadbeef").join("manifest.json"))
            .unwrap(),
        "legacy-only"
    );
    assert_eq!(
        fs::read_to_string(existing_conflict.join("manifest.json")).unwrap(),
        "stable-keep"
    );
    assert_eq!(
        fs::read(assets_target.join("20260101-video").join("wc.png")).unwrap(),
        b"png"
    );
    // Original legacy data stays untouched.
    assert!(legacy_run_only.join("manifest.json").is_file());
}

#[tokio::test]
async fn end_to_end_real_mock_http_bilibili_and_openai_provider() {
    // Real local TCP server serving Bilibili API + OpenAI compatible API (with 503 retry -> 200).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let llm_attempts = Arc::new(AtomicUsize::new(0));
    let llm_attempts_srv = Arc::clone(&llm_attempts);

    let server_handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let llm_attempts = Arc::clone(&llm_attempts_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (status, extra_headers, body) = if path.starts_with("/nav") {
                    let img = format!("https://i0.hdslb.com/bfs/wbi/{}.png", "a".repeat(32));
                    let sub = format!("https://i0.hdslb.com/bfs/wbi/{}.png", "b".repeat(32));
                    (
                        "200 OK",
                        "",
                        json!({"code": 0, "data": {"wbi_img": {"img_url": img, "sub_url": sub}}})
                            .to_string(),
                    )
                } else if path.starts_with("/view") {
                    (
                        "200 OK",
                        "",
                        json!({
                            "code": 0,
                            "data": {
                                "aid": 80433022,
                                "bvid": "BV1xx411c7mD",
                                "title": "端到端真实HTTP视频",
                                "owner": {"name": "测试UP主"},
                                "pubdate": 1735660800
                            }
                        })
                        .to_string(),
                    )
                } else if path.starts_with("/comments") {
                    (
                        "200 OK",
                        "",
                        json!({
                            "code": 0,
                            "data": {
                                "cursor": {"is_end": true, "next": 0},
                                "replies": [
                                    {
                                        "rpid": 1001,
                                        "root": 0,
                                        "parent": 0,
                                        "rcount": 0,
                                        "like": 15,
                                        "ctime": 1735660800,
                                        "member": {"mid": "9001", "uname": "端到端用户", "level_info": {"current_level": 6}},
                                        "content": {"message": "这个纯Rust引擎真的快"},
                                        "reply_control": {"location": "IP属地：浙江"}
                                    }
                                ]
                            }
                        })
                        .to_string(),
                    )
                } else if path.starts_with("/v1/chat/completions") {
                    let attempt = llm_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    if attempt == 1 {
                        (
                            "503 Service Unavailable",
                            "Retry-After: 1\r\n",
                            json!({"error": {"message": "temporary overload"}}).to_string(),
                        )
                    } else {
                        let content = json!({
                            "summary": "纯 Rust 端到端分析完成",
                            "summary_points": ["性能提升明显"],
                            "sentiment_counts": [{"name": "正向", "value": 1}],
                            "topic_counts": [{"name": "引擎性能", "value": 1}],
                            "word_counts": [{"name": "引擎", "value": 3}],
                            "risk_points": [],
                            "insights": ["本地推理响应迅速"],
                            "notable_quotes": ["这个纯Rust引擎真的快"],
                            "deep_analysis": {"sociology": "s", "psychology": "p", "philosophy": "ph"}
                        })
                        .to_string();
                        (
                            "200 OK",
                            "",
                            json!({"choices": [{"message": {"content": content}}]}).to_string(),
                        )
                    }
                } else {
                    ("404 Not Found", "", json!({"code": -404}).to_string())
                };

                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });

    let cfg = ClientConfig {
        delay_min: Duration::ZERO,
        delay_default: Duration::ZERO,
        delay_max: Duration::ZERO,
        endpoints: ApiEndpoints {
            nav_api_url: format!("{base}/nav"),
            video_info_api_url: format!("{base}/view"),
            comment_wbi_api_url: format!("{base}/comments"),
            comment_api_url: format!("{base}/comments"),
            ..ApiEndpoints::default()
        },
        ..ClientConfig::default()
    };
    let api = BilibiliApi::with_config(cfg, None).unwrap();

    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .api(api)
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .build()
    .unwrap();

    // 1. Real comment crawl over mock HTTP
    backend
        .dispatch(json!({
            "id": "e2e-crawl",
            "method": "comments.start",
            "params": {"input": "BV1xx411c7mD", "max_pages": 1, "include_replies": false}
        }))
        .unwrap();
    let _ = sink.wait_idle(0, "comments").await;
    let fin_crawl = sink
        .frames()
        .into_iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "comments")
        .unwrap();
    assert_eq!(fin_crawl["count"], 1);
    assert_eq!(fin_crawl["stats"]["ip_locations"], 1);

    // 2. Real LLM analysis over mock HTTP (including 503 retry -> 200 progress check!)
    let canary = "sk-e2e-real-http-canary-12345";
    let after = sink.len();
    backend
        .dispatch(json!({
            "id": "e2e-analyze",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "chart_keys": ["topic_ranking", "word_cloud"],
                "llm_config": {
                    "api_key": canary,
                    "model": "test-model",
                    "base_url": format!("{base}/v1")
                }
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after, "analysis").await;

    let a_frames = &sink.frames()[after..];
    let fin_analysis = a_frames
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "analysis")
        .expect("E2E analysis should finish cleanly");
    assert_eq!(fin_analysis["result"]["summary"], "纯 Rust 端到端分析完成");
    assert_eq!(fin_analysis["result"]["report_markdown"], "");
    assert!(fin_analysis["result"].get("custom_results").is_none());
    assert!(fin_analysis["result"].get("warnings").is_none());
    assert!(fin_analysis["result"]["meta"].get("schema_version").is_none());
    assert!(fin_analysis["result"]["meta"].get("elapsed_seconds").is_none());
    assert_eq!(llm_attempts.load(Ordering::SeqCst), 2);

    // Check provider waiting/retry progress stayed at 80% for batch 1/1 and never leaked API key.
    let batch_progress: Vec<&Value> = a_frames
        .iter()
        .filter(|f| {
            f["event"] == "analysis.progress"
                && f["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("第 1/1 批 ·"))
        })
        .collect();
    assert!(!batch_progress.is_empty());
    assert!(batch_progress.iter().all(|f| f["percent"] == 80));
    assert!(batch_progress
        .iter()
        .any(|f| f["message"].as_str().unwrap().contains("退避中")));
    assert!(batch_progress
        .iter()
        .any(|f| f["message"].as_str().unwrap().contains("请求 2/3（重试 1）")));
    assert!(!serde_json::to_string(&batch_progress)
        .unwrap()
        .contains(canary));

    server_handle.abort();
}

#[tokio::test]
async fn fast_failure_and_immediate_stop_preserve_event_order_and_release_slot() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![sample_comment(1, false, "测试", 1, "广东")]);
    crawler.enable_block_until_cancel(vec![]);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // 1. Analysis fast-failure (no data) must emit running -> error -> idle in strict order.
    backend
        .dispatch(json!({
            "id": "fast-fail",
            "method": "analysis.start",
            "params": {"llm_config": {"api_key": "sk-test-fast-fail", "model": "m"}}
        }))
        .unwrap();
    let _ = sink.wait_idle(0, "analysis").await;
    let frames = sink.frames();
    let running_pos = frames
        .iter()
        .position(|f| f["event"] == "progress" && f["status"] == "running" && f["mode"] == "analysis")
        .unwrap();
    let error_pos = frames
        .iter()
        .position(|f| f["event"] == "error" && f["mode"] == "analysis")
        .unwrap();
    let idle_pos = frames
        .iter()
        .position(|f| f["event"] == "progress" && f["status"] == "idle" && f["mode"] == "analysis")
        .unwrap();
    assert!(running_pos < error_pos && error_pos < idle_pos);
    assert!(!backend.is_task_running());

    // 2. Back-to-back comments.start + immediate task.stop settles cleanly with zero errors.
    let after = sink.len();
    backend
        .dispatch(json!({"id": "c-fast", "method": "comments.start", "params": {"input": "BV1xx411c7mD"}}))
        .unwrap();
    backend
        .dispatch(json!({"id": "s-fast", "method": "task.stop", "params": {}}))
        .unwrap();
    let _ = sink.wait_idle(after, "comments").await;
    let stop_frames = &sink.frames()[after..];
    assert!(!stop_frames.iter().any(|f| f["event"] == "error"));
    assert!(stop_frames
        .iter()
        .any(|f| f["event"] == "finished" && f["mode"] == "comments" && f["count"] == 0));
    assert!(!backend.is_task_running());

    // 3. Invalid comments.start input emits running -> error -> idle.
    let after_bad = sink.len();
    backend
        .dispatch(json!({"id": "c-bad", "method": "comments.start", "params": {"input": ""}}))
        .unwrap();
    let _ = sink.wait_idle(after_bad, "comments").await;
    let bad_frames = &sink.frames()[after_bad..];
    assert!(bad_frames
        .iter()
        .any(|f| f["event"] == "error" && f["mode"] == "comments"));
    assert!(!backend.is_task_running());

    // 4. export.csv & analysis.export error paths.
    backend
        .dispatch(json!({"id": "bad-csv", "method": "export.csv", "params": {"kind": "comments", "path": ""}}))
        .unwrap();
    assert_eq!(sink.wait_response("bad-csv").await["ok"], false);

    backend
        .dispatch(json!({"id": "bad-exp", "method": "analysis.export", "params": {"format": "markdown", "path": "out.md"}}))
        .unwrap();
    assert_eq!(sink.wait_response("bad-exp").await["error"], "没有可导出的分析结果");
}

#[tokio::test]
async fn rerender_word_cloud_errors_when_missing_and_noops_when_disabled_or_empty() {
    let dir = TempDir::new().unwrap();
    let sink = RecordingSink::new();
    let mut disabled_res = sample_analysis_result();
    disabled_res.meta.chart_keys = vec!["sentiment_distribution".to_string()];
    let analysis_backend = StubAnalysisBackend::new(disabled_res);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().to_path_buf())).unwrap())
    .analysis_backend(Arc::clone(&analysis_backend) as Arc<dyn AnalysisBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // 1. No analysis yet -> exact Chinese error message.
    let err = backend
        .rerender_word_cloud(Some("dark".to_string()), None)
        .await
        .expect_err("must fail before any analysis");
    assert_eq!(err, "暂无分析结果");

    // 2. Analysis without `word_cloud` in chart_keys -> returns unchanged display JSON.
    backend.seed_in_memory_dynamics(vec![sample_dynamic("d-1", "测试动态")]);
    let after = sink.len();
    backend
        .dispatch(json!({
            "id": "a-disabled",
            "method": "analysis.start",
            "params": {
                "source": "dynamics",
                "chart_keys": ["sentiment_distribution"],
                "llm_config": {"api_key": "sk-test-12345", "model": "test-model"}
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after, "analysis").await;

    let before_calls = analysis_backend.calls.lock().unwrap().len();
    let unchanged = backend
        .rerender_word_cloud(Some("dark".to_string()), Some("dark".to_string()))
        .await
        .expect("rerender should succeed as no-op");
    assert_eq!(analysis_backend.calls.lock().unwrap().len(), before_calls);
    assert!(unchanged.get("word_cloud_image").is_none());

    // 3. Analysis with empty `word_counts` -> returns unchanged display JSON cleanly.
    let mut empty_words = sample_analysis_result();
    empty_words.word_counts.clear();
    *analysis_backend.result.lock().unwrap() = Ok(empty_words);
    let after2 = sink.len();
    backend
        .dispatch(json!({
            "id": "a-empty-words",
            "method": "analysis.start",
            "params": {
                "source": "dynamics",
                "chart_keys": ["word_cloud"],
                "llm_config": {"api_key": "sk-test-12345", "model": "test-model"}
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after2, "analysis").await;
    let unchanged_empty = backend
        .rerender_word_cloud(Some("dark".to_string()), None)
        .await
        .expect("rerender with empty word_counts must no-op cleanly");
    assert!(unchanged_empty.get("word_cloud_image").is_none());
}

#[cfg(windows)]
#[tokio::test]
async fn gdi_wordcloud_start_and_inplace_rerender_switches_themes_without_llm_and_updates_disk_and_export() {
    fn decode_png_top_left_and_dims(raw: &[u8]) -> (u32, u32, [u8; 3]) {
        assert!(raw.starts_with(b"\x89PNG\r\n\x1a\n"), "invalid PNG signature");
        let decoder = png::Decoder::new(std::io::Cursor::new(raw));
        let mut reader = decoder.read_info().expect("valid PNG header");
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("valid PNG frame");
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        (info.width, info.height, [buf[0], buf[1], buf[2]])
    }

    fn decode_data_url_png(data_url: &str) -> Vec<u8> {
        let b64 = data_url
            .strip_prefix("data:image/png;base64,")
            .expect("expected data:image/png;base64, prefix");
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("valid base64 PNG")
    }

    // Real local mock OpenAI server counting every LLM request.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls_srv = Arc::clone(&llm_calls);

    let server_handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let counter = Arc::clone(&llm_calls_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let content = json!({
                    "summary": "词云主题切换端到端测试",
                    "summary_points": ["原生 GDI 词云正常生成"],
                    "sentiment_counts": [{"name": "正向", "value": 4}],
                    "topic_counts": [{"name": "性能体验", "value": 4}],
                    "word_counts": [
                        {"name": "内容质量", "value": 48},
                        {"name": "原生引擎", "value": 36},
                        {"name": "响应速度", "value": 28},
                        {"name": "交互体验", "value": 22},
                        {"name": "词云效果", "value": 18},
                        {"name": "清晰度", "value": 15}
                    ],
                    "risk_points": [],
                    "insights": ["渲染极快"],
                    "notable_quotes": ["第一条精彩评论"]
                })
                .to_string();
                let body = json!({"choices": [{"message": {"content": content}}]}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });

    let dir = TempDir::new().unwrap();
    let ui_cfg_path = dir.path().join("ui.json");
    fs::write(&ui_cfg_path, r#"{"theme":"dark","word_cloud_theme":"auto"}"#).unwrap();

    let sink = RecordingSink::new();
    let crawler = StubCommentCrawler::new(vec![
        sample_comment(1, false, "第一条精彩评论，原生引擎响应速度极快", 20, "上海"),
    ]);

    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(RunStore::new(Some(dir.path().join("runs"))).unwrap())
    .assets_root(dir.path().join("assets"))
    .ui_config_path(ui_cfg_path.clone())
    .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // 1. Persisted comment crawl + analysis with explicit `light` style.
    backend
        .dispatch(json!({
            "id": "crawl-wc",
            "method": "comments.start",
            "params": {"input": "BV1xx411c7mD", "max_pages": 1}
        }))
        .unwrap();
    let _ = sink.wait_idle(0, "comments").await;
    let run_id = backend.last_comment_run_id();
    assert!(!run_id.is_empty());

    let after_a1 = sink.len();
    backend
        .dispatch(json!({
            "id": "analyze-light",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "chart_keys": ["sentiment_distribution", "word_cloud"],
                "word_cloud_theme": "light",
                "ui_theme": "dark",
                "llm_config": {
                    "api_key": "sk-gdi-test-12345",
                    "model": "test-model",
                    "base_url": format!("http://{addr}/v1")
                }
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after_a1, "analysis").await;
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);

    let finished_light = sink.frames()[after_a1..]
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "analysis")
        .expect("light analysis must finish")
        .clone();
    let light_res = &finished_light["result"];
    let original_generated_at = light_res["meta"]["generated_at"]
        .as_str()
        .unwrap()
        .to_string();
    let light_url = light_res["word_cloud_image"].as_str().unwrap();
    let light_path = light_res["word_cloud_image_path"].as_str().unwrap();
    assert!(light_path.ends_with("word_cloud.png"));

    let light_bytes = decode_data_url_png(light_url);
    let (lw, lh, lbg) = decode_png_top_left_and_dims(&light_bytes);
    assert_eq!((lw, lh), (1600, 880));
    assert_eq!(lbg, [0xFF, 0xFF, 0xFF], "Light preset must have #FFFFFF background");
    assert_eq!(fs::read(light_path).unwrap(), light_bytes);

    // 2. In-place rerender -> `dark` with ZERO extra LLM calls!
    let dark_display = backend
        .rerender_word_cloud(Some("dark".to_string()), Some("light".to_string()))
        .await
        .expect("rerender dark must succeed");
    assert_eq!(
        llm_calls.load(Ordering::SeqCst),
        1,
        "rerender_word_cloud must NEVER invoke LLM"
    );
    assert_eq!(
        dark_display["meta"]["generated_at"].as_str(),
        Some(original_generated_at.as_str()),
        "meta.generated_at must remain intact"
    );
    let dark_url = dark_display["word_cloud_image"].as_str().unwrap();
    let dark_path = dark_display["word_cloud_image_path"].as_str().unwrap();
    let dark_bytes = decode_data_url_png(dark_url);
    let (dw, dh, dbg) = decode_png_top_left_and_dims(&dark_bytes);
    assert_eq!((dw, dh), (1600, 880));
    assert_eq!(dbg, [0x11, 0x18, 0x27], "Dark preset must have #111827 background");
    assert_ne!(light_bytes, dark_bytes);
    // On-disk asset overwritten atomically with new dark PNG!
    assert_eq!(fs::read(dark_path).unwrap(), dark_bytes);
    let run_root_png = backend
        .agent_service()
        .store()
        .run_dir(&run_id, false)
        .unwrap()
        .join("assets")
        .join("word_cloud.png");
    assert_eq!(fs::read(&run_root_png).unwrap(), dark_bytes);

    // `analysis.latest` returns the refreshed dark PNG immediately.
    backend
        .dispatch(json!({"id": "latest-dark", "method": "analysis.latest", "params": {}}))
        .unwrap();
    let latest_dark = sink.wait_response("latest-dark").await;
    assert_eq!(latest_dark["ok"], true);
    assert_eq!(latest_dark["result"], dark_display);

    // 3. In-place rerender -> `auto` + `ui_theme = light` switches back to `#FFFFFF` without LLM.
    let auto_light = backend
        .rerender_word_cloud(Some("auto".to_string()), Some("light".to_string()))
        .await
        .expect("rerender auto/light must succeed");
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
    let auto_light_bytes = decode_data_url_png(auto_light["word_cloud_image"].as_str().unwrap());
    assert_eq!(decode_png_top_left_and_dims(&auto_light_bytes).2, [0xFF, 0xFF, 0xFF]);

    // 4. In-place rerender -> `None, None` falls back to disk `ui.json` (`auto` + `dark` -> `#111827`).
    let disk_dark = backend
        .rerender_word_cloud(None, None)
        .await
        .expect("rerender using ui.json fallback must succeed");
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
    let disk_dark_bytes = decode_data_url_png(disk_dark["word_cloud_image"].as_str().unwrap());
    assert_eq!(decode_png_top_left_and_dims(&disk_dark_bytes).2, [0x11, 0x18, 0x27]);
    assert_eq!(fs::read(&run_root_png).unwrap(), disk_dark_bytes);

    // 5. Markdown export (both with explicit file_path asset and auto-resolved) exports the newly rerendered dark PNG!
    let md_path = dir.path().join("rerendered_report.md");
    backend
        .dispatch(json!({
            "id": "exp-rerendered-md",
            "method": "analysis.export",
            "params": {
                "format": "markdown",
                "path": md_path.to_string_lossy(),
                "chart_assets": [
                    {
                        "key": "word_cloud",
                        "title": "词云图",
                        "filename": "word-cloud.png",
                        "file_path": disk_dark["word_cloud_image_path"]
                    }
                ]
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("exp-rerendered-md").await["ok"], true);
    let exported_png = dir
        .path()
        .join("rerendered_report_assets")
        .join("word-cloud.png");
    assert_eq!(fs::read(&exported_png).unwrap(), disk_dark_bytes);
    let md_content = fs::read_to_string(&md_path).unwrap();
    assert!(md_content.contains("rerendered_report_assets/word-cloud.png"));

    // Auto-export fallback without explicit `chart_assets` also writes the rerendered dark PNG!
    let md_auto_path = dir.path().join("rerendered_auto.md");
    backend
        .dispatch(json!({
            "id": "exp-rerendered-auto-md",
            "method": "analysis.export",
            "params": {
                "format": "markdown",
                "path": md_auto_path.to_string_lossy()
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("exp-rerendered-auto-md").await["ok"], true);
    let exported_auto_png = dir
        .path()
        .join("rerendered_auto_assets")
        .join("word-cloud.png");
    assert_eq!(fs::read(&exported_auto_png).unwrap(), disk_dark_bytes);

    // 6. Direct in-memory dynamics analysis path persists to `analysis-assets/<dir>/word_cloud.png` and supports rerender!
    backend.seed_in_memory_dynamics(vec![sample_dynamic("dyn-wc", "原生词云动态测试")]);
    let after_dyn = sink.len();
    backend
        .dispatch(json!({
            "id": "analyze-dyn-dark",
            "method": "analysis.start",
            "params": {
                "source": "dynamics",
                "chart_keys": ["word_cloud"],
                "word_cloud_theme": "dark",
                "ui_theme": "light",
                "llm_config": {
                    "api_key": "sk-gdi-test-12345",
                    "model": "test-model",
                    "base_url": format!("http://{addr}/v1")
                }
            }
        }))
        .unwrap();
    let _ = sink.wait_idle(after_dyn, "analysis").await;
    assert_eq!(llm_calls.load(Ordering::SeqCst), 2);

    let dyn_fin = sink.frames()[after_dyn..]
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "analysis")
        .expect("dynamics analysis must finish")
        .clone();
    let dyn_path = dyn_fin["result"]["word_cloud_image_path"].as_str().unwrap();
    assert!(dyn_path.ends_with("word_cloud.png"));
    let dyn_dark_bytes = decode_data_url_png(dyn_fin["result"]["word_cloud_image"].as_str().unwrap());
    assert_eq!(decode_png_top_left_and_dims(&dyn_dark_bytes).2, [0x11, 0x18, 0x27]);
    assert_eq!(fs::read(dyn_path).unwrap(), dyn_dark_bytes);

    let dyn_light = backend
        .rerender_word_cloud(Some("light".to_string()), None)
        .await
        .expect("dynamics rerender light must succeed");
    assert_eq!(llm_calls.load(Ordering::SeqCst), 2, "no extra LLM call on dynamics rerender");
    let dyn_light_bytes = decode_data_url_png(dyn_light["word_cloud_image"].as_str().unwrap());
    assert_eq!(decode_png_top_left_and_dims(&dyn_light_bytes).2, [0xFF, 0xFF, 0xFF]);
    assert_eq!(fs::read(dyn_path).unwrap(), dyn_light_bytes);

    server_handle.abort();
}

struct StubDouyinSession {
    snapshot: Mutex<DouyinSessionSnapshot>,
    open_calls: AtomicUsize,
    check_calls: AtomicUsize,
    close_calls: AtomicUsize,
}

impl StubDouyinSession {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            snapshot: Mutex::new(DouyinSessionSnapshot {
                status: DouyinSessionStatus::Closed,
                logged_in: false,
                window_open: false,
                message: "未登录抖音".to_string(),
            }),
            open_calls: AtomicUsize::new(0),
            check_calls: AtomicUsize::new(0),
            close_calls: AtomicUsize::new(0),
        })
    }
}

impl DouyinSessionController for StubDouyinSession {
    fn open_session<'a>(&'a self) -> BoxFuture<'a, Result<DouyinSessionSnapshot, String>> {
        Box::pin(async move {
            self.open_calls.fetch_add(1, Ordering::SeqCst);
            let mut st = self.snapshot.lock().unwrap();
            *st = DouyinSessionSnapshot {
                status: DouyinSessionStatus::Ready,
                logged_in: true,
                window_open: true,
                message: "抖音会话已就绪".to_string(),
            };
            Ok(st.clone())
        })
    }

    fn check_status<'a>(&'a self) -> BoxFuture<'a, DouyinSessionSnapshot> {
        Box::pin(async move {
            self.check_calls.fetch_add(1, Ordering::SeqCst);
            self.snapshot.lock().unwrap().clone()
        })
    }

    fn close_session<'a>(&'a self) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            let mut st = self.snapshot.lock().unwrap();
            *st = DouyinSessionSnapshot {
                status: DouyinSessionStatus::Closed,
                logged_in: false,
                window_open: false,
                message: "已关闭抖音会话".to_string(),
            };
            Ok(())
        })
    }
}

#[derive(Clone)]
struct FakeDesktopDouyinTransport {
    fail_second_page: Arc<AtomicBool>,
}

impl FakeDesktopDouyinTransport {
    fn new(fail_second_page: bool) -> Self {
        Self {
            fail_second_page: Arc::new(AtomicBool::new(fail_second_page)),
        }
    }

    fn set_fail_second_page(&self, fail: bool) {
        self.fail_second_page.store(fail, Ordering::SeqCst);
    }
}

impl DouyinTransport for FakeDesktopDouyinTransport {
    fn resolve_video<'a>(
        &'a self,
        target: &'a CrawlTarget,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinVideo> {
        let aweme_id = match target {
            CrawlTarget::DouyinVideo { aweme_id, .. } => aweme_id.clone(),
            _ => "7401234567890123456".to_string(),
        };
        Box::pin(async move {
            Ok(DouyinVideo {
                aweme_id: aweme_id.clone(),
                canonical_url: format!("https://www.douyin.com/video/{aweme_id}"),
                title: "桌面抖音测试视频".to_string(),
                owner: "抖音作者桌面".to_string(),
                create_time: Some(1_735_660_800),
            })
        })
    }

    fn fetch_comments<'a>(
        &'a self,
        req: &'a CommentPageRequest,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let cursor = req.cursor.clone();
        let aweme_id = req.aweme_id.clone();
        let fail_second = self.fail_second_page.load(Ordering::SeqCst);
        Box::pin(async move {
            if cursor == "20" && fail_second {
                return Err(DouyinFetchError::RateLimited(Some(5)));
            }
            if cursor == "0" {
                Ok(DouyinPage {
                    comments: vec![DouyinComment {
                        cid: "7401234567890123456".to_string(),
                        aweme_id,
                        root_cid: "7401234567890123456".to_string(),
                        parent_cid: None,
                        user_id: None,
                        nickname: "抖音桌面上甲".to_string(),
                        text: "第一条桌面抖音评论".to_string(),
                        like_count: 33,
                        reply_count: 1,
                        create_time: 1_735_660_800,
                        ip_location: None,
                        has_non_text_attachment: false,
                        inline_replies: Vec::new(),
                    }],
                    next_cursor: Some("20".to_string()),
                    has_more: true,
                    skipped_non_text: 0,
                })
            } else {
                Ok(DouyinPage {
                    comments: vec![],
                    next_cursor: None,
                    has_more: false,
                    skipped_non_text: 0,
                })
            }
        })
    }

    fn fetch_replies<'a>(
        &'a self,
        req: &'a ReplyPageRequest,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let aweme_id = req.aweme_id.clone();
        let parent_cid = req.comment_id.clone();
        Box::pin(async move {
            Ok(DouyinPage {
                comments: vec![DouyinComment {
                    cid: "7409876543210987654".to_string(),
                    aweme_id,
                    root_cid: parent_cid.clone(),
                    parent_cid: Some(parent_cid),
                    user_id: None,
                    nickname: "抖音桌面乙".to_string(),
                    text: "桌面子回复评论".to_string(),
                    like_count: 9,
                    reply_count: 0,
                    create_time: 1_735_660_900,
                    ip_location: None,
                    has_non_text_attachment: false,
                    inline_replies: Vec::new(),
                }],
                next_cursor: None,
                has_more: false,
                skipped_non_text: 0,
            })
        })
    }
}

#[tokio::test]
async fn douyin_headless_rpc_session_crawl_partial_csv_analysis_and_mixed_guard() {
    let dir = TempDir::new().unwrap();
    let store = RunStore::new(Some(dir.path().join("runs"))).unwrap();
    let sink = RecordingSink::new();
    let transport = FakeDesktopDouyinTransport::new(true);
    let douyin_backend = Arc::new(
        DouyinCommentCrawlerBackend::new(transport.clone()).with_page_delay(Duration::ZERO),
    );
    let douyin_session = StubDouyinSession::new();
    let analysis_stub = StubAnalysisBackend::new(sample_analysis_result());
    let dynamic_stub = StubDynamicCrawler::new(vec![Dynamic {
        dynamic_id: "dyn-bili-1".to_string(),
        dynamic_type: "DYNAMIC_TYPE_WORD".to_string(),
        content: "一条 B 站动态".to_string(),
        username: "B站作者".to_string(),
        timestamp: 1_735_660_800,
        publish_time: "2025-01-01 00:00:00".to_string(),
        like_count: 10,
        comment_count: 2,
        forward_count: 1,
    }]);

    let rt = tokio::runtime::Handle::current();
    let backend = DesktopBackend::builder(Arc::clone(&sink) as Arc<dyn EventSink>, rt)
        .store(store.clone())
        .crawler_backend(StubCommentCrawler::new(vec![]))
        .douyin_backend(douyin_backend)
        .douyin_session(Arc::clone(&douyin_session) as Arc<dyn DouyinSessionController>)
        .dynamic_backend(dynamic_stub)
        .analysis_backend(Arc::clone(&analysis_stub) as Arc<dyn AnalysisBackend>)
        .build()
        .unwrap();

    // 1. session.status + douyin.session.{open,status,close}
    backend
        .dispatch(json!({ "id": "sess-0", "method": "session.status", "params": {} }))
        .unwrap();
    let s0 = sink.wait_response("sess-0").await;
    assert_eq!(s0["ok"], true);
    assert_eq!(s0["douyin_logged_in"], false);
    assert_eq!(s0["douyin_session_status"], "closed");

    backend
        .dispatch(json!({ "id": "dy-open", "method": "douyin.session.open", "params": {} }))
        .unwrap();
    let opened = sink.wait_response("dy-open").await;
    assert_eq!(opened["ok"], true);
    assert_eq!(opened["status"], "ready");
    assert_eq!(opened["logged_in"], true);
    assert_eq!(opened["douyin_logged_in"], true);
    assert_eq!(opened["douyin_session_status"], "ready");

    backend
        .dispatch(json!({ "id": "dy-stat", "method": "douyin.session.status", "params": {} }))
        .unwrap();
    let dstat = sink.wait_response("dy-stat").await;
    assert_eq!(dstat["logged_in"], true);
    assert_eq!(dstat["status"], "ready");

    backend
        .dispatch(json!({ "id": "sess-1", "method": "session.status", "params": {} }))
        .unwrap();
    let s1 = sink.wait_response("sess-1").await;
    assert_eq!(s1["douyin_logged_in"], true);
    assert_eq!(s1["douyin_session_status"], "ready");

    backend
        .dispatch(json!({ "id": "dy-close", "method": "douyin.session.close", "params": {} }))
        .unwrap();
    let closed = sink.wait_response("dy-close").await;
    assert_eq!(closed["ok"], true);
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["logged_in"], false);

    // 2. Partial Douyin crawl -> emits partial(platform="douyin"), exports Douyin CSV cleanly.
    let after_p = sink.len();
    backend
        .dispatch(json!({
            "id": "dy-partial",
            "method": "comments.start",
            "params": {
                "input": "7401234567890123456",
                "platform": "douyin",
                "max_pages": 5,
                "include_replies": true,
                "sort_mode": 0
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("dy-partial").await["ok"], true);
    sink.wait_idle(after_p, "comments").await;

    let partial_ev = sink.frames()[after_p..]
        .iter()
        .find(|f| f["event"] == "partial" && f["mode"] == "comments")
        .expect("partial event expected")
        .clone();
    assert_eq!(partial_ev["platform"], "douyin");
    assert_eq!(partial_ev["count"], 2);
    assert_eq!(backend.last_comment_platform(), Platform::Douyin);

    let partial_csv = dir.path().join("douyin_partial.csv");
    backend
        .dispatch(json!({
            "id": "exp-partial",
            "method": "export.csv",
            "params": { "kind": "comments", "path": partial_csv.to_string_lossy() }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("exp-partial").await["ok"], true);
    let partial_csv_text = fs::read_to_string(&partial_csv).unwrap();
    assert!(partial_csv_text.starts_with('\u{FEFF}'));
    assert!(partial_csv_text.contains("7401234567890123456"));
    assert!(partial_csv_text.contains("7409876543210987654"));
    assert!(partial_csv_text.contains("视频ID,是否回复"));
    assert!(!partial_csv_text.contains("用户等级"));

    // 3. Mixed-platform "all" rejection (explicit "all" and "auto") when Bilibili dynamics also exist.
    let after_dyn = sink.len();
    backend
        .dispatch(json!({
            "id": "dyn-1",
            "method": "dynamics.start",
            "params": { "mode": "user", "uid": 1001, "max_pages": 1 }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("dyn-1").await["ok"], true);
    sink.wait_idle(after_dyn, "dynamics").await;

    for (req_id, src) in [("mix-all", json!("all")), ("mix-auto", json!(null))] {
        let mut analysis_params = json!({
            "llm_config": {
                "api_key": "sk-test-douyin-rpc",
                "model": "mock",
                "base_url": "https://example.invalid/v1"
            }
        });
        if !src.is_null() {
            analysis_params["source"] = src;
        }
        backend
            .dispatch(json!({
                "id": req_id,
                "method": "analysis.start",
                "params": analysis_params
            }))
            .unwrap();
        let rej = sink.wait_response(req_id).await;
        assert_eq!(rej["ok"], false, "mixed {req_id} must reject cleanly");
        assert!(rej["error"]
            .as_str()
            .unwrap()
            .contains("不能将抖音评论与 B 站动态混合分析"));
    }
    assert!(analysis_stub.calls.lock().unwrap().is_empty());

    // Dynamics-only analysis IS allowed alongside Douyin comments and targets Bilibili!
    let after_dyn_an = sink.len();
    backend
        .dispatch(json!({
            "id": "an-dyn-only",
            "method": "analysis.start",
            "params": {
                "source": "dynamics",
                "llm_config": {
                    "api_key": "sk-test-douyin-rpc",
                    "model": "mock",
                    "base_url": "https://example.invalid/v1"
                }
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("an-dyn-only").await["ok"], true);
    sink.wait_idle(after_dyn_an, "analysis").await;
    {
        let calls = analysis_stub.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].params.platform, AnalysisPlatform::Bilibili);
    }

    // 4. Full Douyin crawl with platform="auto" -> finished(platform="douyin"), final export.csv,
    //    and persisted-run analysis.start (source="comments").
    transport.set_fail_second_page(false);
    let after_full = sink.len();
    backend
        .dispatch(json!({
            "id": "dy-auto",
            "method": "comments.start",
            "params": {
                "input": "https://www.douyin.com/video/7401234567890123456",
                "platform": "auto",
                "max_pages": 5,
                "include_replies": true,
                "sort_mode": 0
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("dy-auto").await["ok"], true);
    sink.wait_idle(after_full, "comments").await;

    let fin_ev = sink.frames()[after_full..]
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "comments")
        .expect("finished comments event expected")
        .clone();
    assert_eq!(fin_ev["platform"], "douyin");
    assert_eq!(fin_ev["count"], 2);
    assert!(!backend.last_comment_run_id().is_empty());

    let final_csv = dir.path().join("douyin_final.csv");
    backend
        .dispatch(json!({
            "id": "exp-final",
            "method": "export.csv",
            "params": { "kind": "comments", "path": final_csv.to_string_lossy() }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("exp-final").await["ok"], true);
    let final_csv_text = fs::read_to_string(&final_csv).unwrap();
    assert!(final_csv_text.contains("7401234567890123456"));
    assert!(final_csv_text.contains("7409876543210987654"));
    assert!(final_csv_text.contains("视频ID,是否回复"));
    assert!(!final_csv_text.contains("用户等级"));

    let after_run_an = sink.len();
    backend
        .dispatch(json!({
            "id": "an-run-dy",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "llm_config": {
                    "api_key": "sk-test-douyin-rpc",
                    "model": "mock",
                    "base_url": "https://example.invalid/v1"
                }
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("an-run-dy").await["ok"], true);
    sink.wait_idle(after_run_an, "analysis").await;
    {
        let calls = analysis_stub.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].params.platform, AnalysisPlatform::Douyin);
        assert_eq!(calls[1].comment_ids[0], json!("7401234567890123456"));
        assert_eq!(calls[1].user_levels[0], Value::Null);
    }

    // 5. Direct in-memory Douyin analysis path (seed_in_memory_platform_comments).
    backend.seed_in_memory_platform_comments(
        Platform::Douyin,
        vec![Comment {
            comment_id: 7_405_555_555_555_555_555,
            root_id: 7_405_555_555_555_555_555,
            parent_id: Some(0),
            is_reply: false,
            video_oid: 7_401_234_567_890_123_456,
            user_id: None,
            username: "直接分析用户".to_string(),
            user_level: 0,
            content: "直接抖音分析文本".to_string(),
            like_count: 11,
            reply_count: 0,
            ctime: 1_735_660_800,
            ctime_text: "2025-01-01 00:00:00".to_string(),
            ip_location: String::new(),
        }],
    );
    let after_direct_an = sink.len();
    backend
        .dispatch(json!({
            "id": "an-direct-dy",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "llm_config": {
                    "api_key": "sk-test-douyin-rpc",
                    "model": "mock",
                    "base_url": "https://example.invalid/v1"
                }
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("an-direct-dy").await["ok"], true);
    sink.wait_idle(after_direct_an, "analysis").await;
    {
        let calls = analysis_stub.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].params.platform, AnalysisPlatform::Douyin);
        assert_eq!(calls[2].comment_ids[0], json!("7405555555555555555"));
        assert_eq!(calls[2].user_levels[0], Value::Null);
    }
}

#[tokio::test]
async fn bilibili_session_persists_restores_expires_preserves_on_error_and_logs_out() {
    #[derive(Clone, Copy)]
    enum NavMode {
        Valid,
        Expired,
        ServerError,
    }

    let mode = Arc::new(Mutex::new(NavMode::Valid));
    let mode_srv = Arc::clone(&mode);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let _server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mode_req = *mode_srv.lock().unwrap();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let (status, body) = match mode_req {
                    NavMode::Valid => (
                        "200 OK",
                        json!({"code": 0, "data": {"isLogin": true}}).to_string(),
                    ),
                    NavMode::Expired => (
                        "200 OK",
                        json!({"code": -101, "data": {"isLogin": false}}).to_string(),
                    ),
                    NavMode::ServerError => (
                        "500 Internal Server Error",
                        json!({"code": -500}).to_string(),
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let dir = TempDir::new().unwrap();
    let session_path = dir.path().join("session").join("bilibili.bin");
    let make_api = || {
        let cfg = ClientConfig {
            delay_min: Duration::ZERO,
            delay_default: Duration::ZERO,
            delay_max: Duration::ZERO,
            endpoints: ApiEndpoints {
                nav_api_url: format!("{base}/nav"),
                ..ApiEndpoints::default()
            },
            ..ClientConfig::default()
        };
        BilibiliApi::with_config(cfg, None).unwrap()
    };

    // 1. QR login persists encrypted cookie on disk without storing raw token plaintext.
    let sink1 = RecordingSink::new();
    let mut cookies = BTreeMap::new();
    cookies.insert("SESSDATA".to_string(), "persist_secret_sess_777".to_string());
    cookies.insert("bili_jct".to_string(), "persist_jct_888".to_string());
    let qr_backend = StubQrBackend::new(
        Some((
            "https://passport.bilibili.com/h5-app/passport/login/scan?qrcode_key=p1".to_string(),
            "p1".to_string(),
        )),
        vec![(0, Some(cookies))],
    );

    let backend1 = DesktopBackend::builder(
        Arc::clone(&sink1) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .api(make_api())
    .store(RunStore::new(Some(dir.path().join("r1"))).unwrap())
    .qr_backend(qr_backend)
    .qr_poll_interval(Duration::from_millis(10))
    .bilibili_session_path(session_path.clone())
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend1
        .dispatch(json!({"id": "qr", "method": "qr.login.start", "params": {}}))
        .unwrap();
    assert_eq!(sink1.wait_response("qr").await["ok"], true);
    let _ = sink1.wait_event(0, "login.success").await;
    assert!(session_path.is_file());

    #[cfg(windows)]
    {
        let raw_file = fs::read_to_string(&session_path).unwrap();
        assert!(!raw_file.contains("persist_secret_sess_777"));
    }

    // 2. Restarted backend verifies valid persisted cookie and restores logged_in state quietly,
    //    plus verifies `session.logout` and `douyin.session.logout` clear sessions cleanly.
    let sink2 = RecordingSink::new();
    let douyin_stub = StubDouyinSession::new();
    let backend2 = DesktopBackend::builder(
        Arc::clone(&sink2) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .api(make_api())
    .store(RunStore::new(Some(dir.path().join("r2"))).unwrap())
    .douyin_session(Arc::clone(&douyin_stub) as Arc<dyn DouyinSessionController>)
    .bilibili_session_path(session_path.clone())
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend2
        .dispatch(json!({"id": "st2", "method": "session.status", "params": {}}))
        .unwrap();
    assert_eq!(sink2.wait_response("st2").await["ok"], true);
    let restored_evt = sink2.wait_event(0, "login.success").await;
    assert_eq!(restored_evt["restored"], json!(true));
    assert!(backend2.is_logged_in());
    assert!(backend2
        .api()
        .get_cookie()
        .unwrap_or_default()
        .contains("SESSDATA=persist_secret_sess_777"));

    backend2
        .dispatch(json!({"id": "dy-open", "method": "douyin.session.open", "params": {}}))
        .unwrap();
    assert_eq!(sink2.wait_response("dy-open").await["logged_in"], true);

    backend2
        .dispatch(json!({"id": "dy-out", "method": "douyin.session.logout", "params": {}}))
        .unwrap();
    let dy_out = sink2.wait_response("dy-out").await;
    assert_eq!(dy_out["ok"], true);
    assert_eq!(dy_out["logged_in"], false);
    assert_eq!(dy_out["status"], "closed");
    assert_eq!(douyin_stub.close_calls.load(Ordering::SeqCst), 1);

    backend2
        .dispatch(json!({"id": "bili-out", "method": "session.logout", "params": {}}))
        .unwrap();
    let bili_out = sink2.wait_response("bili-out").await;
    assert_eq!(bili_out["ok"], true);
    assert_eq!(bili_out["logged_in"], false);
    assert!(!backend2.is_logged_in());
    assert!(backend2.api().get_cookie().is_none());
    assert!(!session_path.exists());

    // 3. Re-seed cookie, simulate Expired (-101) -> stays logged out and deletes file.
    bilibilicrawler_desktop::session_store::save_bilibili_cookie(
        &session_path,
        "SESSDATA=expired_token_000",
    )
    .unwrap();
    *mode.lock().unwrap() = NavMode::Expired;
    let sink3 = RecordingSink::new();
    let backend3 = DesktopBackend::builder(
        Arc::clone(&sink3) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .api(make_api())
    .store(RunStore::new(Some(dir.path().join("r3"))).unwrap())
    .bilibili_session_path(session_path.clone())
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend3
        .dispatch(json!({"id": "st3", "method": "session.status", "params": {}}))
        .unwrap();
    assert_eq!(sink3.wait_response("st3").await["ok"], true);
    let exp_log = sink3
        .wait_for(0, "expired session log", |v| {
            v.get("event").and_then(Value::as_str) == Some("log")
                && v.get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.contains("已过期"))
        })
        .await;
    assert!(!exp_log["message"]
        .as_str()
        .unwrap()
        .contains("expired_token_000"));
    assert!(!backend3.is_logged_in());
    assert!(!session_path.exists());

    // 4. Re-seed cookie, simulate Indeterminate (HTTP 500) -> stays logged out and preserves file.
    bilibilicrawler_desktop::session_store::save_bilibili_cookie(
        &session_path,
        "SESSDATA=network_kept_token_111",
    )
    .unwrap();
    *mode.lock().unwrap() = NavMode::ServerError;
    let sink4 = RecordingSink::new();
    let backend4 = DesktopBackend::builder(
        Arc::clone(&sink4) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .api(make_api())
    .store(RunStore::new(Some(dir.path().join("r4"))).unwrap())
    .bilibili_session_path(session_path.clone())
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    backend4
        .dispatch(json!({"id": "st4", "method": "session.status", "params": {}}))
        .unwrap();
    assert_eq!(sink4.wait_response("st4").await["ok"], true);
    let net_log = sink4
        .wait_for(0, "indeterminate log", |v| {
            v.get("event").and_then(Value::as_str) == Some("log")
                && v.get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.contains("已保留本地会话"))
        })
        .await;
    assert!(!net_log["message"]
        .as_str()
        .unwrap()
        .contains("network_kept_token_111"));
    assert!(!backend4.is_logged_in());
    assert!(session_path.is_file());
}
