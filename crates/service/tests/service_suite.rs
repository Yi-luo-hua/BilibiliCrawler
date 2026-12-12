use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use bilibili_crawler_analysis::aggregation::{DOUYIN_NO_LOCATION_WARNING, NO_LOCATION_WARNING};
use bilibili_crawler_analysis::types::{
    AnalysisMeta, AnalysisParams, AnalysisPlatform, AnalysisResult,
    CancelToken as AnalysisCancelToken, ChartDatum, CommentInput, CustomAnalysisModule,
    DynamicInput, OverviewStats, AGENT_CHART_KEYS, ALL_CHART_KEYS,
};
use bilibili_crawler_analysis::AnalysisError;
use bilibili_crawler_core::api::BilibiliApi;
use bilibili_crawler_core::comment_crawler::{
    CancelToken as CrawlCancelToken, ProgressCallback as CrawlProgressCallback,
};
use bilibili_crawler_core::config::{ApiEndpoints, ClientConfig};
use bilibili_crawler_core::douyin::{
    CommentPageRequest, DouyinComment, DouyinFuture, DouyinPage, DouyinTransport, DouyinVideo,
    ReplyPageRequest,
};
use bilibili_crawler_core::models::{
    CallerPolicy, Comment, Dynamic, ErrorCode, EventKind, RunStatus, TargetInfo, TaskEvent,
    MAX_PAGES_UNLIMITED,
};
use bilibili_crawler_core::platform::{CrawlTarget, Platform};
use bilibili_crawler_core::run_store::RunStore;
use bilibili_crawler_core::LlmCredentials;
use bilibili_crawler_service::{
    comments_to_inputs, comments_to_inputs_for, dynamics_to_inputs, AgentService, AnalysisBackend,
    AnalyzeRequest, CommentCrawlerBackend, CrawlAndAnalyzeRequest, CrawlBackendOutput,
    CrawlRequest, DefaultAnalysisBackend, DouyinCommentCrawlerBackend,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

const TEST_SECRET_KEY: &str = "sk-SVC-TEST-DO-NOT-LEAK-9876543210";

// Valid 1x1 transparent PNG.
const TINY_PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn tiny_svg_data_url() -> String {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><text x="10" y="50">测试词云</text></svg>"##;
    format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
    )
}

fn fake_credentials() -> Result<LlmCredentials, bilibili_crawler_core::ServiceError> {
    Ok(LlmCredentials::new(
        TEST_SECRET_KEY,
        "https://example.invalid/v1",
        "test-model",
        "test",
    ))
}

fn sample_comments(with_location: bool) -> Vec<Comment> {
    vec![
        Comment {
            comment_id: 1,
            root_id: 0,
            parent_id: Some(0),
            is_reply: false,
            video_oid: 12345,
            user_id: Some("101".to_string()),
            username: "用户A".to_string(),
            user_level: 5,
            content: "第一条评论非常精彩".to_string(),
            like_count: 12,
            reply_count: 1,
            ctime: 1_735_660_800,
            ctime_text: "2025-01-01 00:00:00".to_string(),
            ip_location: if with_location {
                "广东".to_string()
            } else {
                String::new()
            },
        },
        Comment {
            comment_id: 2,
            root_id: 1,
            parent_id: Some(1),
            is_reply: true,
            video_oid: 12345,
            user_id: Some("102".to_string()),
            username: "用户B".to_string(),
            user_level: 3,
            content: "第二条回复很有共鸣".to_string(),
            like_count: 4,
            reply_count: 0,
            ctime: 1_735_660_900,
            ctime_text: "2025-01-01 00:01:40".to_string(),
            ip_location: if with_location {
                "北京".to_string()
            } else {
                String::new()
            },
        },
    ]
}

fn default_target_info() -> TargetInfo {
    TargetInfo {
        bvid: "BV1xx411c7mD".to_string(),
        aid: 12345,
        title: "测试视频标题".to_string(),
        owner: "测试UP主".to_string(),
        pubdate: Some(1_735_660_800),
        ..Default::default()
    }
}

// =========================================================================
//  Reusable Mock Backends
// =========================================================================

#[derive(Debug, Clone)]
struct RecordedCrawlCall {
    url: String,
    include_replies: bool,
    max_pages: i64,
    sort_mode: i64,
}

struct MockCrawlerBackend {
    comments: Mutex<Vec<Comment>>,
    target_info: Mutex<Option<TargetInfo>>,
    reply_warnings: Mutex<Vec<String>>,
    error: Mutex<Option<String>>,
    gate_started: Arc<Notify>,
    gate_release: Option<Arc<Notify>>,
    calls: Mutex<Vec<RecordedCrawlCall>>,
}

impl MockCrawlerBackend {
    fn new(comments: Vec<Comment>) -> Arc<Self> {
        Arc::new(Self {
            comments: Mutex::new(comments),
            target_info: Mutex::new(Some(default_target_info())),
            reply_warnings: Mutex::new(Vec::new()),
            error: Mutex::new(None),
            gate_started: Arc::new(Notify::new()),
            gate_release: None,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn with_gate(comments: Vec<Comment>, release: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            comments: Mutex::new(comments),
            target_info: Mutex::new(Some(default_target_info())),
            reply_warnings: Mutex::new(Vec::new()),
            error: Mutex::new(None),
            gate_started: Arc::new(Notify::new()),
            gate_release: Some(release),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<RecordedCrawlCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl CommentCrawlerBackend for MockCrawlerBackend {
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
            progress("正在爬取第 1 页评论...");
            self.gate_started.notify_waiters();
            if let Some(ref release) = self.gate_release {
                tokio::select! {
                    _ = release.notified() => {}
                    _ = cancel.cancelled() => {}
                }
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

struct MockAnalysisBackend {
    summary: String,
    word_cloud_image: Option<String>,
    warnings: Vec<String>,
    fail: Option<AnalysisError>,
    gate_started: Arc<Notify>,
    gate_release: Option<Arc<Notify>>,
    cancel_on_return: bool,
    render_with_context: bool,
    recorded_params: Mutex<Vec<AnalysisParams>>,
}

impl MockAnalysisBackend {
    fn ok(summary: &str) -> Arc<Self> {
        Arc::new(Self {
            summary: summary.to_string(),
            word_cloud_image: None,
            warnings: Vec::new(),
            fail: None,
            gate_started: Arc::new(Notify::new()),
            gate_release: None,
            cancel_on_return: false,
            render_with_context: true,
            recorded_params: Mutex::new(Vec::new()),
        })
    }

    fn params(&self) -> Vec<AnalysisParams> {
        self.recorded_params.lock().unwrap().clone()
    }
}

impl AnalysisBackend for MockAnalysisBackend {
    fn analyze<'a>(
        &'a self,
        comments: &'a [CommentInput],
        _dynamics: &'a [DynamicInput],
        params: &'a AnalysisParams,
        progress: Option<bilibili_crawler_analysis::ProgressCallback>,
        cancel: AnalysisCancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<AnalysisResult, AnalysisError>> + Send + 'a>> {
        Box::pin(async move {
            self.recorded_params.lock().unwrap().push(params.clone());
            if let Some(ref cb) = progress {
                cb("正在调用 LLM 分析第 1/1 批", 50);
            }
            self.gate_started.notify_waiters();
            if let Some(ref release) = self.gate_release {
                tokio::select! {
                    _ = release.notified() => {}
                    _ = cancel.cancelled() => {
                        return Err(AnalysisError::cancelled("分析已被取消"));
                    }
                }
            }
            if let Some(ref err) = self.fail {
                return Err(err.clone());
            }
            let chart_keys = params
                .chart_keys
                .clone()
                .unwrap_or_else(|| ALL_CHART_KEYS.iter().map(|s| (*s).to_string()).collect());
            let mut result = AnalysisResult {
                summary: self.summary.clone(),
                summary_points: vec!["观点一".to_string(), "观点二".to_string()],
                overview: OverviewStats {
                    total_records: comments.len(),
                    analyzed_records: comments.len(),
                    comments: comments.len(),
                    ..OverviewStats::default()
                },
                sentiment_counts: vec![
                    ChartDatum::value_item("正向", 2),
                    ChartDatum::value_item("中性", 0),
                    ChartDatum::value_item("负向", 0),
                ],
                word_cloud_image: self.word_cloud_image.clone(),
                notable_quotes: vec!["第一条评论非常精彩".to_string()],
                warnings: self.warnings.clone(),
                report_markdown: format!("# 原始报告\n\n{}", self.summary),
                meta: AnalysisMeta {
                    schema_version: 1,
                    source: "comments".to_string(),
                    strategy: params
                        .strategy
                        .clone()
                        .unwrap_or_else(|| "sample".to_string()),
                    model: params.llm_config.model.clone(),
                    total_records: comments.len(),
                    analyzed_records: comments.len(),
                    batch_count: 1,
                    generated_at: "2025-01-01 12:00:00".to_string(),
                    elapsed_seconds: 0.2,
                    chart_keys,
                    custom_modules: params.custom_modules.clone().unwrap_or_default(),
                    ..AnalysisMeta::default()
                },
                ..AnalysisResult::default()
            };
            if self.cancel_on_return {
                cancel.cancel();
                result.report_markdown = format!("# 付费完成报告\n\n{}", self.summary);
            }
            Ok(result)
        })
    }

    fn render_report(
        &self,
        result: &AnalysisResult,
        context: &bilibili_crawler_analysis::ReportContext,
    ) -> Option<String> {
        if self.render_with_context {
            Some(bilibili_crawler_analysis::build_markdown_report(
                result,
                Some(context),
            ))
        } else {
            None
        }
    }
}

// =========================================================================
//  Local Mock HTTP Server (for full end-to-end integration tests)
// =========================================================================

struct MockHttpServer {
    addr: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

type RouteHandler =
    Arc<dyn Fn(&str, &str, &str) -> Pin<Box<dyn Future<Output = (u16, String)> + Send>> + Send + Sync>;

async fn spawn_mock_http_server(handler: RouteHandler) -> MockHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(4096);
                let mut temp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;

                while let Ok(n) = stream.read(&mut temp).await {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&temp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let header_str = String::from_utf8_lossy(&buf[..pos]);
                            for line in header_str.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }

                let header_end = header_end.unwrap_or(buf.len());
                let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = header_str.lines();
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let target = parts.next().unwrap_or("/").to_string();
                let body = String::from_utf8_lossy(&buf[header_end..]).to_string();

                let (status, resp_body) = handler(&method, &target, &body).await;
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    MockHttpServer { addr, handle }
}

fn mock_bilibili_api(base: &str) -> BilibiliApi {
    let cfg = ClientConfig {
        endpoints: ApiEndpoints::with_base_url(base),
        delay_min: Duration::ZERO,
        delay_default: Duration::ZERO,
        delay_max: Duration::ZERO,
        max_retries: 0,
        ..ClientConfig::default()
    };
    BilibiliApi::with_config(cfg, None).unwrap()
}

fn check_no_secret_in_dir(dir: &Path, secret: &str) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(curr) = stack.pop() {
        for entry in std::fs::read_dir(&curr).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                let text = String::from_utf8_lossy(&bytes);
                assert!(
                    !text.contains(secret),
                    "secret leaked into {}",
                    path.display()
                );
            }
        }
    }
}

// =========================================================================
//  1. End-to-End Real Crawler + Real LLM Processor via Local Mock Servers
// =========================================================================

#[tokio::test]
async fn e2e_mock_server_crawl_and_analyze_happy_path_with_svg_wordcloud_and_provenance() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    // Mock Bilibili + OpenAI server on one local listener.
    let handler: RouteHandler = Arc::new(|_method, target, _body| {
        let target = target.to_string();
        Box::pin(async move {
            if target.starts_with("/x/web-interface/nav") {
                return (
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "wbi_img": {
                                "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                                "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                            }
                        }
                    })
                    .to_string(),
                );
            }
            if target.starts_with("/x/web-interface/view") {
                return (
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "aid": 54321,
                            "bvid": "BV1xx411c7mD",
                            "title": "端到端真实集成测试视频",
                            "owner": { "name": "集成测试UP主" },
                            "pubdate": 1_735_660_800
                        }
                    })
                    .to_string(),
                );
            }
            if target.starts_with("/x/v2/reply/") {
                return (
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "cursor": { "is_end": true, "next": 0 },
                            "replies": [
                                {
                                    "rpid": 1001,
                                    "member": { "uname": "观众甲", "mid": 11, "level_info": { "current_level": 5 } },
                                    "content": { "message": "=HYPERLINK(\"http://evil\") 这个视频质量太高了！" },
                                    "like": 42,
                                    "rcount": 0,
                                    "ctime": 1_735_660_800,
                                    "reply_control": { "location": "IP属地：上海" }
                                },
                                {
                                    "rpid": 1002,
                                    "member": { "uname": "观众乙", "mid": 12, "level_info": { "current_level": 4 } },
                                    "content": { "message": "讲解非常清晰，支持UP主！" },
                                    "like": 15,
                                    "rcount": 0,
                                    "ctime": 1_735_660_900,
                                    "reply_control": { "location": "IP属地：浙江" }
                                }
                            ]
                        }
                    })
                    .to_string(),
                );
            }
            if target.ends_with("/chat/completions") {
                let llm_json = json!({
                    "summary": "观众对视频质量与讲解清晰度高度认可。",
                    "sentiment_counts": [
                        {"name": "正向", "value": 2},
                        {"name": "中性", "value": 0},
                        {"name": "负向", "value": 0}
                    ],
                    "topic_counts": [{"name": "视频质量", "value": 2}],
                    "word_counts": [
                        {"name": "视频", "value": 10},
                        {"name": "清晰", "value": 8},
                        {"name": "质量", "value": 6}
                    ],
                    "insights": ["高赞评论集中夸赞讲解清晰"],
                    "risk_points": [],
                    "notable_quotes": ["讲解非常清晰，支持UP主！"],
                    "deep_analysis": {
                        "sociology": "知识分享社区正向反馈明显。",
                        "psychology": "清晰表达降低了学习焦虑。",
                        "philosophy": "理性交流构成了健康讨论基础。"
                    }
                });
                return (
                    200,
                    json!({
                        "choices": [{
                            "message": { "content": llm_json.to_string() }
                        }]
                    })
                    .to_string(),
                );
            }
            (404, json!({"error": "not found"}).to_string())
        })
    });
    let server = spawn_mock_http_server(handler).await;
    let base_url = server.addr.clone();

    let events_log: Arc<Mutex<Vec<TaskEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events_log);

    let service = AgentService::builder()
        .store(store.clone())
        .own_api(mock_bilibili_api(&base_url))
        .policy(CallerPolicy::desktop())
        .retain_outcome(true)
        .events(move |ev| {
            events_sink.lock().unwrap().push(ev);
        })
        .credentials_resolver({
            let llm_url = format!("{base_url}/v1");
            move || {
                Ok(LlmCredentials::new(
                    TEST_SECRET_KEY,
                    &llm_url,
                    "mock-gpt",
                    "test",
                ))
            }
        })
        .build()
        .unwrap();

    let started = service
        .start_crawl_and_analyze(
            CrawlAndAnalyzeRequest::new("BV1xx411c7mD")
                .with_max_pages(3)
                .with_strategy("full"),
        )
        .unwrap();

    // take_outcome must refuse while running (or succeed only after done).
    let finished = service.wait(&started.task_id, Duration::from_secs(15)).await.unwrap();
    assert_eq!(finished.status, RunStatus::Completed, "{:?}", finished.error);
    assert!(finished.done());
    assert_eq!(finished.counts.get("comments"), Some(&2));
    assert_eq!(finished.counts.get("analyzed"), Some(&2));
    assert_eq!(service.active_run_id(), "");

    // Verify outcome handoff (zero-deepcopy Arc, once-only).
    let outcome = service.take_outcome(&started.task_id).expect("outcome available");
    assert_eq!(outcome.comments.len(), 2);
    assert_eq!(outcome.stats.total, 2);
    assert_eq!(outcome.stats.ip_locations, 2);
    let analysis = outcome.analysis.as_ref().expect("analysis result present");
    assert_eq!(analysis.meta.strategy, "all", "strategy=full must normalize to all");
    #[cfg(windows)]
    let (expected_prefix, expected_wc_file) = ("data:image/png;base64,", "word_cloud.png");
    #[cfg(not(windows))]
    let (expected_prefix, expected_wc_file) = ("data:image/svg+xml;base64,", "word_cloud.svg");

    assert!(
        analysis
            .word_cloud_image
            .as_deref()
            .is_some_and(|u| u.starts_with(expected_prefix)),
        "desktop default chart_keys must generate word cloud ({expected_prefix})"
    );
    assert!(
        service.take_outcome(&started.task_id).is_none(),
        "second take_outcome must return None"
    );

    // Verify on-disk run directory layout (Schema v2 + word cloud + report provenance + CSV formula sanitization + zero secret leaks).
    let run_dir = store.run_dir(&finished.run_id, false).unwrap();
    assert!(run_dir.join("comments.json").is_file());
    assert!(run_dir.join("comments.csv").is_file());
    assert!(run_dir.join("analysis.json").is_file());
    assert!(run_dir.join("report.md").is_file());
    assert!(run_dir.join("assets").join(expected_wc_file).is_file());

    let csv_text = std::fs::read_to_string(run_dir.join("comments.csv")).unwrap();
    assert!(csv_text.starts_with('\u{FEFF}'), "CSV must include UTF-8 BOM");
    assert!(
        csv_text.contains("'=HYPERLINK"),
        "CSV must sanitize Excel formula prefix"
    );

    let report_md = std::fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(report_md.contains("# 舆论分析报告：端到端真实集成测试视频"));
    assert!(report_md.contains(&format!("- Run ID：{}", finished.run_id)));
    assert!(report_md.contains("- 数据来源：BV1xx411c7mD（端到端真实集成测试视频）"));
    assert!(report_md.contains("- UP 主：集成测试UP主"));
    assert!(report_md.contains(&format!("![词云图](assets/{expected_wc_file})")));
    assert!(report_md.contains("「讲解非常清晰，支持UP主！」—— 观众乙，点赞 15"));

    let manifest = store.read_manifest(&finished.run_id).unwrap();
    assert_eq!(manifest.get("schema_version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        manifest["target"]["title"].as_str(),
        Some("端到端真实集成测试视频")
    );
    assert_eq!(manifest["target"]["owner"].as_str(), Some("集成测试UP主"));
    assert_eq!(manifest["target"]["aid"].as_i64(), Some(54321));
    assert_eq!(manifest["artifacts"]["comments_json"].as_str(), Some("comments.json"));
    check_no_secret_in_dir(&run_dir, TEST_SECRET_KEY);

    // Verify events emitted both Log and unscaled AnalysisProgress (0..=100), and progress ends with 100.
    let progress_events = service.drain_progress(&started.task_id);
    assert_eq!(progress_events.last().map(|(p, _)| *p), Some(100));
    let recorded_events = events_log.lock().unwrap().clone();
    assert!(recorded_events.iter().any(|e| e.kind == EventKind::Log));
    assert!(recorded_events
        .iter()
        .any(|e| e.kind == EventKind::AnalysisProgress && e.percent == Some(8)));

    // Verify provenance survives even after a newer crawl runs later.
    let second = service.start_crawl("BV1xx411c7mD").unwrap();
    let second_done = service.wait(&second.task_id, Duration::from_secs(10)).await.unwrap();
    assert_eq!(second_done.status, RunStatus::Completed);
    let old_ctx = service.report_context(&finished.run_id, &outcome.comments);
    assert_eq!(old_ctx.run_id, finished.run_id);
    assert_eq!(old_ctx.source_title, "端到端真实集成测试视频");
    assert_eq!(old_ctx.source_owner, "集成测试UP主");
    assert_eq!(old_ctx.source_url, "BV1xx411c7mD");
    assert_eq!(old_ctx.records.len(), 2);
}

// =========================================================================
//  2. BUSY Guard & Slot Release After Persistence
// =========================================================================

#[tokio::test]
async fn busy_guard_rejects_second_task_without_orphan_dir_and_releases_slot_immediately() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let release = Arc::new(Notify::new());
    let crawler = MockCrawlerBackend::with_gate(sample_comments(true), Arc::clone(&release));

    let service = AgentService::builder()
        .store(store.clone())
        .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();

    let first = service.start_crawl("BV1xx411c7mD").unwrap();
    crawler.gate_started.notified().await;
    assert_eq!(service.active_run_id(), first.run_id);
    assert!(service.is_busy());
    let runs_before = store.list_runs(100);

    let err = service.start_crawl("BV2yy411c7mD").unwrap_err();
    assert_eq!(err.code, ErrorCode::Busy);
    assert_eq!(
        err.context.get("task_id").and_then(Value::as_str),
        Some(first.task_id.as_str())
    );
    assert_eq!(
        store.list_runs(100),
        runs_before,
        "BUSY rejection must not create an orphan run directory"
    );

    release.notify_waiters();
    assert!(service
        .wait_until_finished(&first.task_id, Duration::from_secs(5))
        .await
        .unwrap());
    assert_eq!(service.active_run_id(), "");

    // Immediate next start MUST succeed without BUSY!
    let second = service.start_crawl("BV2yy411c7mD").unwrap();
    crawler.gate_started.notified().await;
    release.notify_waiters();
    let second_done = service
        .wait(&second.task_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(second_done.status, RunStatus::Completed);
}

// =========================================================================
//  3. Pre-Cancel (0 HTTP Requests) & Mid-Crawl Cancel (Partial Retained)
// =========================================================================

#[tokio::test]
async fn mid_crawl_cancel_preserves_partial_comments_and_skips_analysis() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let page2_entered = Arc::new(Notify::new());
    let page2_release = Arc::new(Notify::new());
    let comment_calls = Arc::new(AtomicUsize::new(0));

    let handler: RouteHandler = {
        let page2_entered = Arc::clone(&page2_entered);
        let page2_release = Arc::clone(&page2_release);
        let comment_calls = Arc::clone(&comment_calls);
        Arc::new(move |_method, target, _body| {
            let target = target.to_string();
            let page2_entered = Arc::clone(&page2_entered);
            let page2_release = Arc::clone(&page2_release);
            let comment_calls = Arc::clone(&comment_calls);
            Box::pin(async move {
                if target.starts_with("/x/web-interface/nav") {
                    return (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "wbi_img": {
                                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                                }
                            }
                        })
                        .to_string(),
                    );
                }
                if target.starts_with("/x/web-interface/view") {
                    return (
                        200,
                        json!({"code": 0, "data": {"aid": 777, "bvid": "BV1xx411c7mD", "title": "双页测试"}})
                            .to_string(),
                    );
                }
                if target.starts_with("/x/v2/reply/") {
                    let call_num = comment_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if call_num >= 2 {
                        page2_entered.notify_waiters();
                        let _ = tokio::time::timeout(
                            Duration::from_secs(5),
                            page2_release.notified(),
                        )
                        .await;
                    }
                    let base_id = (call_num * 10) as i64;
                    return (
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "cursor": { "is_end": false, "next": call_num + 1 },
                                "replies": [
                                    {
                                        "rpid": base_id + 1,
                                        "member": { "uname": "u1", "mid": 1, "level_info": { "current_level": 3 } },
                                        "content": { "message": format!("page {call_num} c1") },
                                        "like": 1, "rcount": 0, "ctime": 1_735_660_800,
                                        "reply_control": { "location": "IP属地：广东" }
                                    },
                                    {
                                        "rpid": base_id + 2,
                                        "member": { "uname": "u2", "mid": 2, "level_info": { "current_level": 4 } },
                                        "content": { "message": format!("page {call_num} c2") },
                                        "like": 2, "rcount": 0, "ctime": 1_735_660_801,
                                        "reply_control": { "location": "IP属地：北京" }
                                    }
                                ]
                            }
                        })
                        .to_string(),
                    );
                }
                (404, "{}".to_string())
            })
        })
    };
    let server = spawn_mock_http_server(handler).await;
    let analysis_mock = MockAnalysisBackend::ok("不应触发分析");

    let service = AgentService::builder()
        .store(store.clone())
        .own_api(mock_bilibili_api(&server.addr))
        .analysis_backend(Arc::clone(&analysis_mock) as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();

    let started = service
        .start_crawl_and_analyze(CrawlAndAnalyzeRequest::new("BV1xx411c7mD").with_max_pages(5))
        .unwrap();

    page2_entered.notified().await;
    let stopping = service.stop(&started.task_id).unwrap();
    assert!(matches!(
        stopping.status,
        RunStatus::Cancelling | RunStatus::Cancelled
    ));
    page2_release.notify_waiters();

    let final_snap = service
        .wait(&started.task_id, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(final_snap.status, RunStatus::Cancelled);
    assert_eq!(final_snap.error_code, Some(ErrorCode::Cancelled));
    assert_eq!(final_snap.counts.get("comments"), Some(&2));
    assert!(final_snap.artifacts.contains_key("comments_json"));
    assert!(
        analysis_mock.params().is_empty(),
        "cancelled crawl must NEVER trigger LLM analysis"
    );
}

#[tokio::test]
async fn pre_cancelled_desktop_crawl_issues_zero_http_requests_and_yields_empty_outcome() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let total_http_calls = Arc::new(AtomicUsize::new(0));
    let total_http_clone = Arc::clone(&total_http_calls);

    let server = spawn_mock_http_server(Arc::new(move |_m, _t, _b| {
        total_http_clone.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { (200, "{}".to_string()) })
    }))
    .await;

    let service = AgentService::builder()
        .store(store.clone())
        .api(mock_bilibili_api(&server.addr))
        .policy(CallerPolicy::desktop())
        .retain_outcome(true)
        .build()
        .unwrap();

    // Spawn on current task and stop immediately before worker gets polled.
    let started = service.start_crawl("BV1xx411c7mD").unwrap();
    service.stop(&started.task_id).unwrap();
    let final_snap = service
        .wait(&started.task_id, Duration::from_secs(5))
        .await
        .unwrap();

    assert_eq!(final_snap.status, RunStatus::Cancelled);
    assert_eq!(total_http_calls.load(Ordering::SeqCst), 0);
    assert_eq!(final_snap.counts.get("comments"), Some(&0));
    assert!(final_snap.warnings.is_empty());
    let outcome = service
        .take_outcome(&started.task_id)
        .expect("desktop pre-cancel must record empty outcome");
    assert!(outcome.comments.is_empty());
}

// =========================================================================
//  4. Schema v2 Re-Analysis Attempt Isolation (Failed / Cancelled / Replaced)
// =========================================================================

#[tokio::test]
async fn failed_and_cancelled_reanalysis_preserve_prior_committed_report_and_aliases() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let crawler = MockCrawlerBackend::new(sample_comments(true));

    // Step 1: Crawl + first successful analysis WITH SVG word cloud.
    let first_analysis = Arc::new(MockAnalysisBackend {
        summary: "第一版有效报告摘要".to_string(),
        word_cloud_image: Some(tiny_svg_data_url()),
        warnings: Vec::new(),
        fail: None,
        gate_started: Arc::new(Notify::new()),
        gate_release: None,
        cancel_on_return: false,
        render_with_context: true,
        recorded_params: Mutex::new(Vec::new()),
    });
    let svc1 = AgentService::builder()
        .store(store.clone())
        .crawler_backend(Arc::clone(&crawler) as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(Arc::clone(&first_analysis) as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .policy(CallerPolicy::desktop())
        .build()
        .unwrap();

    let crawled = svc1
        .wait(&svc1.start_crawl("BV1xx411c7mD").unwrap().task_id, Duration::from_secs(5))
        .await
        .unwrap();
    let run_id = crawled.run_id.clone();

    let first_done = svc1
        .wait(
            &svc1.start_analyze(AnalyzeRequest::new(&run_id)).unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(first_done.status, RunStatus::Completed);
    assert!(first_done.artifacts.contains_key("word_cloud_image"));
    let run_dir = store.run_dir(&run_id, false).unwrap();
    let first_report = std::fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(first_report.contains("第一版有效报告摘要"));
    assert!(first_report.contains("![词云图](assets/word_cloud.svg)"));

    // Step 2: Failed re-analysis (401 echoing secret key) -> must NOT degrade run_id report!
    let failing_analysis = Arc::new(MockAnalysisBackend {
        summary: String::new(),
        word_cloud_image: None,
        warnings: Vec::new(),
        fail: Some(AnalysisError::new(
            "LLM_AUTH",
            format!("上游 401，key={TEST_SECRET_KEY}"),
        )),
        gate_started: Arc::new(Notify::new()),
        gate_release: None,
        cancel_on_return: false,
        render_with_context: true,
        recorded_params: Mutex::new(Vec::new()),
    });
    let svc2 = AgentService::builder()
        .store(store.clone())
        .analysis_backend(failing_analysis as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();

    let failed_start = svc2.start_analyze(AnalyzeRequest::new(&run_id)).unwrap();
    let failed_done = svc2
        .wait(&failed_start.task_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(failed_done.status, RunStatus::Failed);
    assert_eq!(failed_done.error_code, Some(ErrorCode::LlmAuth));
    assert!(!failed_done.error.as_deref().unwrap_or("").contains(TEST_SECRET_KEY));
    assert!(failed_done.error.as_deref().unwrap_or("").contains("***"));

    // Querying by run_id returns prior committed report + warning!
    let run_status = svc2.get_status(None, Some(&run_id)).unwrap();
    assert_eq!(run_status.status, RunStatus::Completed);
    assert_eq!(run_status.summary, "第一版有效报告摘要");
    assert!(run_status
        .warnings
        .iter()
        .any(|w| w.contains("最近一次分析尝试未完成")));
    assert_eq!(
        std::fs::read_to_string(run_dir.join("report.md")).unwrap(),
        first_report
    );
    check_no_secret_in_dir(&run_dir, TEST_SECRET_KEY);

    // Step 3: Mid-analysis cancel -> still preserves first committed report!
    let release_cancel = Arc::new(Notify::new());
    let gated_analysis = Arc::new(MockAnalysisBackend {
        summary: "会被取消".to_string(),
        word_cloud_image: None,
        warnings: Vec::new(),
        fail: None,
        gate_started: Arc::new(Notify::new()),
        gate_release: Some(Arc::clone(&release_cancel)),
        cancel_on_return: false,
        render_with_context: true,
        recorded_params: Mutex::new(Vec::new()),
    });
    let svc3 = AgentService::builder()
        .store(store.clone())
        .analysis_backend(Arc::clone(&gated_analysis) as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();

    let cancel_start = svc3.start_analyze(AnalyzeRequest::new(&run_id)).unwrap();
    gated_analysis.gate_started.notified().await;
    svc3.stop(&cancel_start.task_id).unwrap();
    let cancelled_done = svc3
        .wait(&cancel_start.task_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(cancelled_done.status, RunStatus::Cancelled);

    let after_cancel_run = svc3.get_status(None, Some(&run_id)).unwrap();
    assert_eq!(after_cancel_run.status, RunStatus::Completed);
    assert_eq!(after_cancel_run.summary, "第一版有效报告摘要");
    assert!(after_cancel_run
        .warnings
        .iter()
        .any(|w| w.contains("最近一次分析尝试未完成")));

    // Step 4: Successful re-analysis WITHOUT word cloud -> replaces report & drops stale word_cloud!
    let fresh_analysis = MockAnalysisBackend::ok("新版无词云报告");
    let svc4 = AgentService::builder()
        .store(store.clone())
        .analysis_backend(Arc::clone(&fresh_analysis) as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();
    let fresh_done = svc4
        .wait(
            &svc4.start_analyze(AnalyzeRequest::new(&run_id)).unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(fresh_done.status, RunStatus::Completed);
    assert!(!fresh_done.artifacts.contains_key("word_cloud_image"));
    assert!(fresh_done.artifacts.contains_key("analysis_json"));
    assert!(!run_dir.join("assets").join("word_cloud.svg").exists());
    assert!(run_dir.join("archive").is_dir());
    let new_report = std::fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(new_report.contains("新版无词云报告"));
}

#[tokio::test]
async fn cancel_on_return_preserves_paid_analysis_and_settles_cancelled() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let crawler = MockCrawlerBackend::new(sample_comments(true));
    let cancel_proc = Arc::new(MockAnalysisBackend {
        summary: "已付费的分析摘要".to_string(),
        word_cloud_image: Some(TINY_PNG_DATA_URL.to_string()),
        warnings: Vec::new(),
        fail: None,
        gate_started: Arc::new(Notify::new()),
        gate_release: None,
        cancel_on_return: true,
        render_with_context: true,
        recorded_params: Mutex::new(Vec::new()),
    });

    let service = AgentService::builder()
        .store(store.clone())
        .crawler_backend(crawler as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(cancel_proc as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .policy(CallerPolicy::desktop())
        .build()
        .unwrap();

    let crawled = service
        .wait(
            &service.start_crawl("BV1xx411c7mD").unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let run_id = crawled.run_id.clone();

    let done = service
        .wait(
            &service
                .start_analyze(AnalyzeRequest::new(&run_id))
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(done.status, RunStatus::Cancelled);
    let run_dir = store.run_dir(&run_id, false).unwrap();
    assert!(run_dir.join("analysis.json").is_file());
    assert!(run_dir.join("report.md").is_file());
    assert!(run_dir.join("assets").join("word_cloud.png").is_file());
    let report = std::fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(report.contains("![词云图](assets/word_cloud.png)"));
}

// =========================================================================
//  5. CallerPolicy::desktop vs CallerPolicy::agent + Strategy & Custom Modules
// =========================================================================

#[tokio::test]
async fn caller_policy_empty_crawl_chart_defaults_strategy_full_and_custom_modules() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    // Agent policy: empty crawl fails with actionable message naming video title.
    let empty_crawler = MockCrawlerBackend::new(Vec::new());
    let agent_svc = AgentService::builder()
        .store(store.clone())
        .crawler_backend(Arc::clone(&empty_crawler) as Arc<dyn CommentCrawlerBackend>)
        .policy(CallerPolicy::agent())
        .build()
        .unwrap();
    let agent_empty = agent_svc
        .wait(
            &agent_svc.start_crawl("BV1xx411c7mD").unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(agent_empty.status, RunStatus::Failed);
    assert_eq!(agent_empty.error_code, Some(ErrorCode::CrawlFailed));
    let err_text = agent_empty.error.as_deref().unwrap_or("");
    assert!(err_text.contains("目标可以访问"));
    assert!(err_text.contains("测试视频标题"));
    assert!(!err_text.contains("请检查链接"));

    // Desktop policy: empty crawl succeeds cleanly without CSV export warning.
    let desktop_svc = AgentService::builder()
        .store(store.clone())
        .crawler_backend(empty_crawler as Arc<dyn CommentCrawlerBackend>)
        .policy(CallerPolicy::desktop())
        .retain_outcome(true)
        .build()
        .unwrap();
    let desktop_empty = desktop_svc
        .wait(
            &desktop_svc.start_crawl("BV1xx411c7mD").unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(desktop_empty.status, RunStatus::Completed);
    assert_eq!(desktop_empty.counts.get("comments"), Some(&0));
    assert!(desktop_empty.artifacts.contains_key("comments_json"));
    assert!(!desktop_empty.artifacts.contains_key("comments_csv"));
    assert!(desktop_empty.warnings.is_empty());

    // Agent chart defaults exclude word_cloud, strategy="full" -> "all", id-less custom modules auto-enabled,
    // max_pages=0 -> MAX_PAGES_UNLIMITED, invalid sort_mode -> 3.
    let ok_crawler = MockCrawlerBackend::new(sample_comments(true));
    let analysis_mock = MockAnalysisBackend::ok("ok");
    let full_agent = AgentService::builder()
        .store(store.clone())
        .crawler_backend(Arc::clone(&ok_crawler) as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(Arc::clone(&analysis_mock) as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .policy(CallerPolicy::agent())
        .build()
        .unwrap();

    let req = CrawlAndAnalyzeRequest::new("BV1xx411c7mD")
        .with_max_pages(0)
        .with_sort_mode(999)
        .with_strategy("full")
        .with_sample_size(2500)
        .with_custom_modules(vec![CustomAnalysisModule {
            id: String::new(),
            title: "价格敏感度".to_string(),
            prompt: "分析用户对定价的反馈".to_string(),
        }]);
    let snap = full_agent
        .wait(
            &full_agent.start_crawl_and_analyze(req).unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(snap.status, RunStatus::Completed);
    // strategy=full ("all") must NOT emit sample_size warning!
    assert!(
        !snap.warnings.iter().any(|w| w.contains("sample_size=")),
        "full/all analysis must not warn about sample_size"
    );

    let crawl_calls = ok_crawler.calls();
    assert_eq!(crawl_calls[0].url, "BV1xx411c7mD");
    assert!(crawl_calls[0].include_replies);
    assert_eq!(crawl_calls[0].max_pages, MAX_PAGES_UNLIMITED);
    assert_eq!(crawl_calls[0].sort_mode, 3);

    let recorded = analysis_mock.params();
    assert_eq!(recorded[0].strategy.as_deref(), Some("all"));
    let chart_keys = recorded[0].chart_keys.as_ref().unwrap();
    for expected in AGENT_CHART_KEYS {
        assert!(chart_keys.iter().any(|k| k == expected));
    }
    assert!(!chart_keys.iter().any(|k| k == "word_cloud"));
    let generated_id = recorded[0]
        .custom_modules
        .as_ref()
        .unwrap()
        .first()
        .unwrap()
        .id
        .clone();
    assert!(generated_id.starts_with("custom_"));
    assert!(
        chart_keys.contains(&generated_id),
        "id-less custom module must be auto-enabled in chart_keys"
    );

    // sample strategy with sample_size > 2000 MUST warn!
    let sample_warn_done = full_agent
        .wait(
            &full_agent
                .start_analyze(
                    AnalyzeRequest::new(&snap.run_id)
                        .with_strategy("sample")
                        .with_sample_size(2500),
                )
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(sample_warn_done
        .warnings
        .iter()
        .any(|w| w.contains("sample_size=2500")));
}

// =========================================================================
//  6. Zero Duplicate Location Warnings (Anonymous vs Stale Cookie vs Desktop)
// =========================================================================

#[tokio::test]
async fn location_warnings_never_duplicate_and_respect_caller_identity() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let unlocated_crawler = MockCrawlerBackend::new(sample_comments(false));

    let make_no_loc_processor = || {
        Arc::new(MockAnalysisBackend {
            summary: "总结".to_string(),
            word_cloud_image: None,
            warnings: vec![NO_LOCATION_WARNING.to_string()],
            fail: None,
            gate_started: Arc::new(Notify::new()),
            gate_release: None,
            cancel_on_return: false,
            render_with_context: true,
            recorded_params: Mutex::new(Vec::new()),
        }) as Arc<dyn AnalysisBackend>
    };

    // Case A: Anonymous CLI/MCP (own_api, no cookie) crawl+analyze -> exactly 1 warning ("匿名爬取" + "BILIBILI_COOKIE").
    let anon_svc = AgentService::builder()
        .store(store.clone())
        .own_api(BilibiliApi::default())
        .cookie("")
        .crawler_backend(Arc::clone(&unlocated_crawler) as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(make_no_loc_processor())
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();
    // Ensure env BILIBILI_COOKIE doesn't affect test by explicitly clearing cookie via set_cookie.
    anon_svc.set_cookie("");
    let anon_done = anon_svc
        .wait(
            &anon_svc
                .start_crawl_and_analyze("BV1xx411c7mD")
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let anon_loc_warnings: Vec<&String> = anon_done
        .warnings
        .iter()
        .filter(|w| w.contains("属地"))
        .collect();
    assert_eq!(anon_loc_warnings.len(), 1, "{:?}", anon_loc_warnings);
    assert!(anon_loc_warnings[0].contains("匿名爬取"));
    assert!(anon_loc_warnings[0].contains("BILIBILI_COOKIE"));

    // Case B: Configured cookie (stale SESSDATA) crawl+analyze -> exactly 1 warning ("会话已失效", NOT "匿名爬取").
    let stale_svc = AgentService::builder()
        .store(store.clone())
        .own_api(BilibiliApi::default())
        .cookie("SESSDATA=expired-session-0123456789")
        .crawler_backend(Arc::clone(&unlocated_crawler) as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(make_no_loc_processor())
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();
    let stale_done = stale_svc
        .wait(
            &stale_svc
                .start_crawl_and_analyze("BV1xx411c7mD")
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let stale_loc_warnings: Vec<&String> = stale_done
        .warnings
        .iter()
        .filter(|w| w.contains("属地"))
        .collect();
    assert_eq!(stale_loc_warnings.len(), 1, "{:?}", stale_loc_warnings);
    assert!(stale_loc_warnings[0].contains("会话已失效"));
    assert!(!stale_loc_warnings[0].contains("匿名"));

    // Case C: Standalone analyze on unlocated run (own_api) -> 1 warning mentioning BILIBILI_COOKIE.
    let standalone_done = anon_svc
        .wait(
            &anon_svc
                .start_analyze(AnalyzeRequest::new(&anon_done.run_id))
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let standalone_loc: Vec<&String> = standalone_done
        .warnings
        .iter()
        .filter(|w| w.contains("属地"))
        .collect();
    assert_eq!(standalone_loc.len(), 1, "{:?}", standalone_loc);
    assert!(standalone_loc[0].contains("BILIBILI_COOKIE"));

    // Case D: Desktop foreign API -> 1 neutral location warning NEVER mentioning BILIBILI_COOKIE.
    let desktop_svc = AgentService::builder()
        .store(store.clone())
        .api(BilibiliApi::default())
        .policy(CallerPolicy::desktop())
        .crawler_backend(unlocated_crawler as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(make_no_loc_processor())
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();
    let desktop_done = desktop_svc
        .wait(
            &desktop_svc
                .start_crawl_and_analyze("BV1xx411c7mD")
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let desktop_loc: Vec<&String> = desktop_done
        .warnings
        .iter()
        .filter(|w| w.contains("属地"))
        .collect();
    assert_eq!(desktop_loc.len(), 1, "{:?}", desktop_loc);
    assert!(!desktop_loc[0].contains("BILIBILI_COOKIE"));
    let desktop_report =
        std::fs::read_to_string(store.run_dir(&desktop_done.run_id, false).unwrap().join("report.md"))
            .unwrap();
    assert!(!desktop_report.contains("BILIBILI_COOKIE"));
}

// =========================================================================
//  7. Restart Recovery, Reply Failures, Input Validation, Secret Scrubbing & Conversions
// =========================================================================

#[tokio::test]
async fn restart_recovery_reply_warnings_validation_and_conversions() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    // Input validation rejects bad/space URLs without creating run directories.
    let service = AgentService::builder()
        .store(store.clone())
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();
    for bad in ["   ", "not a url", "https://space.bilibili.com/946974", "946974"] {
        let err = service.start_crawl(bad).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput, "input={bad}");
    }
    assert!(store.list_runs(100).is_empty());

    // Partial reply failures still complete with reply_failures count & 1 aggregated warning.
    let reply_warn_crawler = MockCrawlerBackend::new(sample_comments(true));
    *reply_warn_crawler.reply_warnings.lock().unwrap() = vec![
        format!("评论 1 的第 1 页回复获取失败 key={TEST_SECRET_KEY}"),
        "评论 2 的第 1 页回复获取失败".to_string(),
    ];
    let svc = AgentService::builder()
        .store(store.clone())
        .crawler_backend(reply_warn_crawler as Arc<dyn CommentCrawlerBackend>)
        .credentials_resolver(fake_credentials)
        .build()
        .unwrap();
    let crawled = svc
        .wait(
            &svc.start_crawl("BV1xx411c7mD").unwrap().task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(crawled.status, RunStatus::Completed);
    assert_eq!(crawled.counts.get("reply_failures"), Some(&2));
    assert!(crawled
        .warnings
        .iter()
        .any(|w| w.contains("2 条评论的回复未能获取") && !w.contains(TEST_SECRET_KEY)));

    // Simulate dead process leaving non-terminal status on disk -> restart recovery marks FAILED.
    let mut non_term = serde_json::Map::new();
    non_term.insert("status".to_string(), Value::String("crawling".to_string()));
    non_term.insert("stage".to_string(), Value::String("正在爬取评论".to_string()));
    store.update_manifest(&crawled.run_id, non_term).unwrap();

    let restarted = AgentService::builder()
        .store(store.clone())
        .analysis_backend(Arc::new(DefaultAnalysisBackend::default()))
        .build()
        .unwrap();
    let recovered = restarted.get_status(None, Some(&crawled.run_id)).unwrap();
    assert_eq!(recovered.status, RunStatus::Failed);
    assert!(recovered.done());
    assert!(recovered.stage.contains("中断"));
    assert!(recovered.artifacts.contains_key("comments_json"));

    // Verify core <-> analysis conversions preserve fields accurately.
    let c_inputs = comments_to_inputs(&sample_comments(true));
    assert_eq!(c_inputs.len(), 2);
    assert_eq!(c_inputs[0].comment_id, Value::from(1));
    assert_eq!(c_inputs[0].ip_location, Value::String("广东".to_string()));
    assert!(c_inputs[1].is_reply);

    let dyn_inputs = dynamics_to_inputs(&[Dynamic {
        dynamic_id: "998877".to_string(),
        dynamic_type: "DYNAMIC_TYPE_WORD".to_string(),
        content: "一条测试动态".to_string(),
        username: "动态作者".to_string(),
        timestamp: 1_735_660_800,
        publish_time: "2025-01-01 00:00:00".to_string(),
        like_count: 50,
        comment_count: 10,
        forward_count: 3,
    }]);
    assert_eq!(dyn_inputs.len(), 1);
    assert_eq!(dyn_inputs[0].dynamic_id, Value::String("998877".to_string()));
    assert_eq!(dyn_inputs[0].forward_count, Value::from(3));

    // Confirm synchronous blocking wait helper works cleanly too.
    let sync_ok = MockCrawlerBackend::new(sample_comments(true));
    let sync_svc = AgentService::builder()
        .store(store)
        .crawler_backend(sync_ok as Arc<dyn CommentCrawlerBackend>)
        .build()
        .unwrap();
    let started = sync_svc.start_crawl("BV1xx411c7mD").unwrap();
    let done = tokio::task::spawn_blocking(move || {
        sync_svc
            .wait_blocking(&started.task_id, Duration::from_secs(5))
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(done.status, RunStatus::Completed);
}

#[tokio::test]
async fn corrupt_word_cloud_warns_and_strips_dead_markdown_link() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let crawler = MockCrawlerBackend::new(sample_comments(true));
    let bad_wc = Arc::new(MockAnalysisBackend {
        summary: "词云损坏测试".to_string(),
        word_cloud_image: Some("data:image/png;base64,iVBORw0KGgo=".to_string()),
        warnings: Vec::new(),
        fail: None,
        gate_started: Arc::new(Notify::new()),
        gate_release: None,
        cancel_on_return: false,
        render_with_context: true,
        recorded_params: Mutex::new(Vec::new()),
    });

    let service = AgentService::builder()
        .store(store.clone())
        .crawler_backend(crawler as Arc<dyn CommentCrawlerBackend>)
        .analysis_backend(bad_wc as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .policy(CallerPolicy::desktop())
        .build()
        .unwrap();

    let done = service
        .wait(
            &service
                .start_crawl_and_analyze("BV1xx411c7mD")
                .unwrap()
                .task_id,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(done.status, RunStatus::Completed);
    assert!(!done.artifacts.contains_key("word_cloud_image"));
    assert!(done.warnings.iter().any(|w| w.contains("词云")));
    let run_dir = store.run_dir(&done.run_id, false).unwrap();
    assert!(!run_dir.join("assets").join("word_cloud.png").exists());
    let report = std::fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(!report.contains("assets/word_cloud.png"));
}

#[derive(Clone)]
struct FakeDouyinTransport {
    aweme_id: String,
    comments: Vec<DouyinComment>,
    replies: Vec<DouyinComment>,
}

impl DouyinTransport for FakeDouyinTransport {
    fn resolve_video<'a>(
        &'a self,
        target: &'a CrawlTarget,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinVideo> {
        let aweme_id = match target {
            CrawlTarget::DouyinVideo { aweme_id, .. } => aweme_id.clone(),
            _ => self.aweme_id.clone(),
        };
        Box::pin(async move {
            Ok(DouyinVideo {
                aweme_id: aweme_id.clone(),
                canonical_url: format!("https://www.douyin.com/video/{aweme_id}"),
                title: "抖音测试视频标题".to_string(),
                owner: "抖音作者A".to_string(),
                create_time: Some(1_735_660_800),
            })
        })
    }

    fn fetch_comments<'a>(
        &'a self,
        _req: &'a CommentPageRequest,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let page = DouyinPage {
            comments: self.comments.clone(),
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        };
        Box::pin(async move { Ok(page) })
    }

    fn fetch_replies<'a>(
        &'a self,
        _req: &'a ReplyPageRequest,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let page = DouyinPage {
            comments: self.replies.clone(),
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        };
        Box::pin(async move { Ok(page) })
    }
}

#[tokio::test]
async fn douyin_preflight_missing_backend_leaves_no_orphan_and_supports_full_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    // 1. Service without douyin_backend rejects Douyin live crawl before touching disk.
    let cli_like = AgentService::builder()
        .store(store.clone())
        .crawler_backend(MockCrawlerBackend::new(sample_comments(true)))
        .credentials_resolver(fake_credentials)
        .policy(CallerPolicy::agent())
        .build()
        .unwrap();

    let err_crawl = cli_like
        .start_crawl("https://www.douyin.com/video/7401234567890123456")
        .unwrap_err();
    assert_eq!(err_crawl.code, ErrorCode::InvalidInput);
    assert!(err_crawl.message.contains("不支持抖音交互式爬取"));
    assert!(
        store.list_runs(20).is_empty(),
        "preflight Douyin rejection must not create orphan run directories"
    );

    let err_ca = cli_like
        .start_crawl_and_analyze("https://v.douyin.com/mockShortLink/")
        .unwrap_err();
    assert_eq!(err_ca.code, ErrorCode::InvalidInput);
    assert!(store.list_runs(20).is_empty());

    // 2. Service WITH DouyinCommentCrawlerBackend + real DefaultAnalysisBackend against mock LLM server.
    let llm_handler: RouteHandler = Arc::new(|method, target, _body| {
        let is_chat = method == "POST" && target.ends_with("/chat/completions");
        Box::pin(async move {
            if is_chat {
                let llm_json = json!({
                    "summary": "抖音观众讨论热烈，整体反馈正向。",
                    "sentiment_counts": [
                        {"name": "正向", "value": 2},
                        {"name": "中性", "value": 0},
                        {"name": "负向", "value": 0}
                    ],
                    "topic_counts": [{"name": "内容体验", "value": 2}],
                    "word_counts": [
                        {"name": "视频", "value": 8},
                        {"name": "清晰", "value": 6}
                    ],
                    "insights": ["主评论和回复都给出了正向反馈"],
                    "risk_points": [],
                    "notable_quotes": ["抖音主评论非常真实"],
                    "deep_analysis": {
                        "sociology": "短视频评论区互动直接。",
                        "psychology": "共鸣驱动留言意愿。",
                        "philosophy": "简洁信息传播迅速。"
                    }
                });
                return (
                    200,
                    json!({
                        "choices": [{
                            "message": { "content": llm_json.to_string() }
                        }]
                    })
                    .to_string(),
                );
            }
            (404, json!({"error": "not found"}).to_string())
        })
    });
    let llm_server = spawn_mock_http_server(llm_handler).await;

    let transport = FakeDouyinTransport {
        aweme_id: "7401234567890123456".to_string(),
        comments: vec![DouyinComment {
            cid: "7401234567890123456".to_string(),
            aweme_id: "7401234567890123456".to_string(),
            root_cid: "7401234567890123456".to_string(),
            parent_cid: None,
            user_id: None,
            nickname: "抖音用户甲".to_string(),
            text: "抖音主评论非常真实".to_string(),
            like_count: 18,
            reply_count: 1,
            create_time: 1_735_660_800,
            ip_location: None,
            has_non_text_attachment: false,
            inline_replies: Vec::new(),
        }],
        replies: vec![DouyinComment {
            cid: "7409876543210987654".to_string(),
            aweme_id: "7401234567890123456".to_string(),
            root_cid: "7401234567890123456".to_string(),
            parent_cid: Some("7401234567890123456".to_string()),
            user_id: None,
            nickname: "抖音用户乙".to_string(),
            text: "确实如此，赞同！".to_string(),
            like_count: 5,
            reply_count: 0,
            create_time: 1_735_660_900,
            ip_location: None,
            has_non_text_attachment: false,
            inline_replies: Vec::new(),
        }],
    };
    let douyin_backend = Arc::new(
        DouyinCommentCrawlerBackend::new(transport).with_page_delay(Duration::ZERO),
    );
    let llm_base = format!("{}/v1", llm_server.addr);
    let service = AgentService::builder()
        .store(store.clone())
        .crawler_backend(MockCrawlerBackend::new(Vec::new()))
        .douyin_backend(douyin_backend)
        .policy(CallerPolicy::desktop())
        .retain_outcome(true)
        .credentials_resolver(move || {
            Ok(LlmCredentials::new(
                TEST_SECRET_KEY,
                &llm_base,
                "mock-gpt",
                "test",
            ))
        })
        .build()
        .unwrap();

    // 2a. Crawl Douyin comments via raw 19-digit ID + explicit Platform::Douyin hint.
    let crawled_snap = service
        .start_crawl(
            CrawlRequest::new("7401234567890123456")
                .with_platform(Platform::Douyin)
                .with_sort_mode(2)
                .with_max_pages(2),
        )
        .unwrap();
    let crawled = service
        .wait(&crawled_snap.task_id, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(crawled.status, RunStatus::Completed, "{:?}", crawled.error);
    assert_eq!(crawled.counts.get("comments"), Some(&2));
    assert!(
        crawled
            .warnings
            .iter()
            .any(|w| w == DOUYIN_NO_LOCATION_WARNING),
        "Douyin empty IP warning expected, got {:?}",
        crawled.warnings
    );
    for w in &crawled.warnings {
        assert!(!w.contains("BILIBILI_COOKIE") && !w.contains("SESSDATA") && !w.contains("--cookie"));
    }

    let manifest_after_crawl = store.read_manifest(&crawled.run_id).unwrap();
    assert_eq!(manifest_after_crawl["platform"], json!("douyin"));
    assert_eq!(manifest_after_crawl["comment_encoding"], json!("douyin_v1"));
    assert_eq!(
        manifest_after_crawl["params"]["effective_sort"],
        json!("platform_default")
    );
    assert_eq!(
        manifest_after_crawl["target"]["external_id"],
        json!("7401234567890123456")
    );

    let run_dir = store.run_dir(&crawled.run_id, false).unwrap();
    let comments_json = std::fs::read_to_string(run_dir.join("comments.json")).unwrap();
    assert!(comments_json.contains("\"7401234567890123456\""));
    assert!(comments_json.contains("\"7409876543210987654\""));
    assert!(comments_json.contains("\"user_level\": null"));
    let comments_csv = std::fs::read_to_string(run_dir.join("comments.csv")).unwrap();
    assert!(comments_csv.contains("7401234567890123456"));
    assert!(comments_csv.contains("7409876543210987654"));
    assert!(comments_csv.contains("视频ID,是否回复"));
    assert!(!comments_csv.contains("用户等级"));

    let outcome = service.take_outcome(&crawled.task_id).unwrap();
    let douyin_inputs = comments_to_inputs_for(Platform::Douyin, &outcome.comments);
    assert_eq!(
        douyin_inputs[0].comment_id,
        Value::String("7401234567890123456".to_string())
    );
    assert_eq!(douyin_inputs[0].user_level, Value::Null);

    // 2b. Re-analyze persisted Douyin run (verifies load_platform_comments, AnalysisPlatform::Douyin,
    //     omitted level_distribution, schema_version == 2, and preserved TargetInfo).
    let re_snap = service
        .start_analyze(AnalyzeRequest::new(&crawled.run_id).with_strategy("full"))
        .unwrap();
    let reanalyzed = service
        .wait(&re_snap.task_id, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        reanalyzed.status,
        RunStatus::Completed,
        "{:?}",
        reanalyzed.error
    );
    for w in &reanalyzed.warnings {
        assert!(!w.contains("BILIBILI_COOKIE") && !w.contains("SESSDATA") && !w.contains("--cookie"));
    }

    let re_outcome = service.take_outcome(&re_snap.task_id).unwrap();
    let re_analysis = re_outcome.analysis.as_ref().unwrap();
    assert_eq!(re_analysis.meta.platform, AnalysisPlatform::Douyin);
    let display = re_analysis.to_display_json();
    assert!(
        display.get("level_distribution").is_none(),
        "Douyin analysis must omit level_distribution chart"
    );

    let manifest_after_analyze = store.read_manifest(&crawled.run_id).unwrap();
    assert_eq!(
        manifest_after_analyze.get("schema_version").and_then(Value::as_i64),
        Some(2)
    );
    assert_eq!(manifest_after_analyze["platform"], json!("douyin"));
    assert_eq!(manifest_after_analyze["comment_encoding"], json!("douyin_v1"));
    let report_md = std::fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(!report_md.contains("UP 主"));
    assert_eq!(
        service
            .report_context(&crawled.run_id, &outcome.comments)
            .platform,
        AnalysisPlatform::Douyin
    );

    // 2c. Also verify MockAnalysisBackend receives AnalysisPlatform::Douyin on analyze-run.
    let mock_analysis = MockAnalysisBackend::ok("douyin mock check");
    let inspector = AgentService::builder()
        .store(store.clone())
        .analysis_backend(mock_analysis.clone() as Arc<dyn AnalysisBackend>)
        .credentials_resolver(fake_credentials)
        .policy(CallerPolicy::agent())
        .build()
        .unwrap();
    let inspect_snap = inspector
        .start_analyze(AnalyzeRequest::new(&crawled.run_id))
        .unwrap();
    let inspect_done = inspector
        .wait(&inspect_snap.task_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(inspect_done.status, RunStatus::Completed);
    let recorded = mock_analysis.params();
    assert_eq!(recorded[0].platform, AnalysisPlatform::Douyin);
    let manifest_after_inspect = store.read_manifest(&crawled.run_id).unwrap();
    assert_eq!(
        manifest_after_inspect["target"]["external_id"],
        json!("7401234567890123456")
    );
}
