//! Cross-layer integration tests for 19-digit Douyin ID precision,
//! `level_distribution` fallback filtering, and legacy v4 Bilibili run parity.

use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bilibili_crawler_analysis::types::{AnalysisPlatform, DOUYIN_UNSUPPORTED_CHART_KEYS};
use bilibili_crawler_core::comment_crawler::CancelToken as CrawlCancelToken;
use bilibili_crawler_core::douyin::{
    parse_douyin_comments_json, parse_douyin_replies_json, parse_douyin_video_detail_json,
    CommentPageRequest, DouyinFuture, DouyinPage, DouyinTransport, DouyinVideo, ReplyPageRequest,
};
use bilibili_crawler_core::models::{CallerPolicy, Comment, RunStatus, TaskKind};
use bilibili_crawler_core::platform::{CrawlTarget, Platform};
use bilibili_crawler_core::run_store::RunStore;
use bilibili_crawler_core::LlmCredentials;
use bilibili_crawler_service::{
    comments_to_inputs_for, AgentService, AnalyzeRequest, CrawlRequest, DouyinCommentCrawlerBackend,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ID_A: &str = "7401234567890123456";
const ID_B: &str = "7401234567890123457";
const VIDEO_ID: &str = "7409876543210987654";
const TEST_KEY: &str = "sk-INTEGRATION-TEST-KEY-123456";

struct MockServer {
    addr: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

type RouteHandler =
    Arc<dyn Fn(&str, &str, &str) -> Pin<Box<dyn Future<Output = (u16, String)> + Send>> + Send + Sync>;

async fn spawn_mock_http_server(handler: RouteHandler) -> MockServer {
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
                let req_line = header_str.lines().next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let target = parts.next().unwrap_or("/").to_string();
                let body = String::from_utf8_lossy(&buf[header_end..]).to_string();

                let (status, resp_body) = handler(&method, &target, &body).await;
                let reason = if status == 200 { "OK" } else { "Error" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    MockServer { addr, handle }
}

#[derive(Clone)]
struct RawJsonDouyinTransport;

impl DouyinTransport for RawJsonDouyinTransport {
    fn resolve_video<'a>(
        &'a self,
        _target: &'a CrawlTarget,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinVideo> {
        Box::pin(async move {
            let raw = format!(
                r#"{{
                    "status_code": 0,
                    "aweme_detail": {{
                        "aweme_id": {VIDEO_ID},
                        "desc": "相邻19位ID精度验证视频",
                        "create_time": 1735660800,
                        "author": {{ "nickname": "抖音作者精确测试" }}
                    }}
                }}"#
            );
            parse_douyin_video_detail_json(&raw)
        })
    }

    fn fetch_comments<'a>(
        &'a self,
        req: &'a CommentPageRequest,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let aweme_id = req.aweme_id.clone();
        Box::pin(async move {
            let raw = format!(
                r#"{{
                    "status_code": 0,
                    "has_more": 0,
                    "cursor": 1,
                    "comments": [
                        {{
                            "cid": {ID_A},
                            "aweme_id": {aweme_id},
                            "reply_id": 0,
                            "reply_to_reply_id": 0,
                            "text": "第一条相邻ID主评论",
                            "digg_count": 21,
                            "reply_comment_total": 1,
                            "create_time": 1735660800,
                            "ip_label": "IP属地：广东",
                            "user": {{ "uid": "1001", "nickname": "抖音甲" }}
                        }}
                    ]
                }}"#
            );
            parse_douyin_comments_json(&raw, &aweme_id)
        })
    }

    fn fetch_replies<'a>(
        &'a self,
        req: &'a ReplyPageRequest,
        _cancel: &'a CrawlCancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let aweme_id = req.aweme_id.clone();
        let root_cid = req.comment_id.clone();
        Box::pin(async move {
            let raw = format!(
                r#"{{
                    "status_code": 0,
                    "has_more": 0,
                    "comments": [
                        {{
                            "cid": {ID_B},
                            "aweme_id": {aweme_id},
                            "reply_id": {root_cid},
                            "reply_to_reply_id": {root_cid},
                            "text": "第二条相邻ID子回复",
                            "digg_count": 8,
                            "reply_comment_total": 0,
                            "create_time": 1735660860,
                            "ip_label": "浙江",
                            "user": {{ "uid": "1002", "nickname": "抖音乙" }}
                        }}
                    ]
                }}"#
            );
            parse_douyin_replies_json(&raw, &aweme_id, &root_cid)
        })
    }
}

#[tokio::test]
async fn douyin_adjacent_19_digit_ids_stay_distinct_and_filter_level_distribution() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let recorded_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let bodies_ref = Arc::clone(&recorded_bodies);

    let llm_handler: RouteHandler = Arc::new(move |method, target, body| {
        let bodies_ref = Arc::clone(&bodies_ref);
        let body = body.to_string();
        let is_chat = method == "POST" && target.ends_with("/chat/completions");
        Box::pin(async move {
            if is_chat {
                bodies_ref.lock().unwrap().push(body);
                let llm_json = json!({
                    "summary": "两条相邻 19 位 ID 评论均已精确解析并分析。",
                    "sentiment_counts": [
                        {"name": "正向", "value": 2},
                        {"name": "中性", "value": 0},
                        {"name": "负向", "value": 0}
                    ],
                    "topic_counts": [{"name": "ID精度", "value": 2}],
                    "word_counts": [{"name": "相邻", "value": 4}],
                    "insights": ["相邻雪花 ID 未发生精度截断"],
                    "risk_points": [],
                    "notable_quotes": ["第一条相邻ID主评论"],
                    "deep_analysis": {
                        "sociology": "讨论聚焦内容本身。",
                        "psychology": "反馈直观。",
                        "philosophy": "精确标识保障统计一致。"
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
    let llm_base = format!("{}/v1", llm_server.addr);

    let douyin_backend = Arc::new(
        DouyinCommentCrawlerBackend::new(RawJsonDouyinTransport).with_page_delay(Duration::ZERO),
    );
    let service = AgentService::builder()
        .store(store.clone())
        .douyin_backend(douyin_backend)
        .policy(CallerPolicy::desktop())
        .retain_outcome(true)
        .credentials_resolver(move || {
            Ok(LlmCredentials::new(TEST_KEY, &llm_base, "mock-gpt", "test"))
        })
        .build()
        .unwrap();

    // URL includes `av123` trap in query param to verify Douyin host takes priority over Bilibili patterns.
    let crawl_snap = service
        .start_crawl(CrawlRequest::new(format!(
            "https://www.douyin.com/video/{VIDEO_ID}?from=av123"
        )))
        .unwrap();
    let crawl_done = service
        .wait(&crawl_snap.task_id, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(crawl_done.status, RunStatus::Completed, "{:?}", crawl_done.error);
    assert_eq!(crawl_done.counts.get("comments"), Some(&2));

    let reloaded = store.load_platform_comments(&crawl_done.run_id).unwrap();
    assert_eq!(reloaded.len(), 2);
    assert_eq!(reloaded[0].comment_id, 7_401_234_567_890_123_456);
    assert_eq!(reloaded[1].comment_id, 7_401_234_567_890_123_457);
    assert_ne!(reloaded[0].comment_id, reloaded[1].comment_id);

    let run_dir = store.run_dir(&crawl_done.run_id, false).unwrap();
    let json_text = fs::read_to_string(run_dir.join("comments.json")).unwrap();
    assert!(json_text.contains(&format!("\"{ID_A}\"")));
    assert!(json_text.contains(&format!("\"{ID_B}\"")));
    let csv_text = fs::read_to_string(run_dir.join("comments.csv")).unwrap();
    assert!(csv_text.contains(ID_A));
    assert!(csv_text.contains(ID_B));
    assert!(!csv_text.contains("用户等级"));

    let inputs = comments_to_inputs_for(Platform::Douyin, &reloaded);
    assert_eq!(inputs[0].comment_id, json!(ID_A));
    assert_eq!(inputs[1].comment_id, json!(ID_B));
    assert_eq!(inputs[0].user_level, Value::Null);
    assert_eq!(inputs[1].user_level, Value::Null);

    // Deliberately request ONLY `level_distribution` to verify Douyin strips it BEFORE empty fallback.
    let analyze_snap = service
        .start_analyze(
            AnalyzeRequest::new(&crawl_done.run_id)
                .with_strategy("full")
                .with_chart_keys(vec!["level_distribution".to_string()]),
        )
        .unwrap();
    let analyze_done = service
        .wait(&analyze_snap.task_id, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        analyze_done.status,
        RunStatus::Completed,
        "{:?}",
        analyze_done.error
    );

    let outcome = service.take_outcome(&analyze_snap.task_id).unwrap();
    let analysis = outcome.analysis.as_ref().unwrap();
    assert_eq!(analysis.meta.platform, AnalysisPlatform::Douyin);
    assert!(
        !analysis
            .meta
            .chart_keys
            .iter()
            .any(|k| DOUYIN_UNSUPPORTED_CHART_KEYS.contains(&k.as_str())),
        "level_distribution must be excluded before fallback: {:?}",
        analysis.meta.chart_keys
    );
    assert_eq!(analysis.meta.chart_keys.len(), 6);
    assert!(analysis.user_level_counts.is_empty());

    let recorded = recorded_bodies.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].contains(ID_A));
    assert!(recorded[0].contains(ID_B));
    assert!(recorded[0].contains("不得根据昵称、措辞或其他信息推断用户等级"));
    for forbidden in ["B 站", "B站", "Bilibili", "UP 主", "UP主", "BILIBILI_COOKIE"] {
        assert!(
            !recorded[0].contains(forbidden),
            "LLM prompt must not contain {forbidden:?}"
        );
    }

    let manifest = store.read_manifest(&crawl_done.run_id).unwrap();
    assert_eq!(manifest["schema_version"], json!(2));
    assert_eq!(manifest["platform"], json!("douyin"));
    assert_eq!(manifest["comment_encoding"], json!("douyin_v1"));

    let report_md = fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(report_md.contains("- 作者：抖音作者精确测试"));
    assert!(!report_md.contains("## 等级分布"));
    for forbidden in ["B 站", "B站", "Bilibili", "UP 主", "UP主", "BILIBILI_COOKIE"] {
        assert!(
            !report_md.contains(forbidden),
            "Douyin report must not contain {forbidden:?}:\n{report_md}"
        );
    }
}

#[tokio::test]
async fn legacy_v4_bilibili_run_loads_and_reanalyzes_identically() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    let llm_handler: RouteHandler = Arc::new(|method, target, _body| {
        let is_chat = method == "POST" && target.ends_with("/chat/completions");
        Box::pin(async move {
            if is_chat {
                let llm_json = json!({
                    "summary": "旧版 B 站运行兼容复分析成功。",
                    "sentiment_counts": [{"name": "正向", "value": 1}],
                    "topic_counts": [{"name": "怀旧", "value": 1}],
                    "word_counts": [{"name": "经典", "value": 2}],
                    "insights": ["旧版目录结构可无缝升级并重分析"],
                    "risk_points": [],
                    "notable_quotes": ["旧版 B 站评论内容"],
                    "deep_analysis": {
                        "sociology": "社区互动稳定。",
                        "psychology": "老观众粘性强。",
                        "philosophy": "长期记忆沉淀。"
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
    let llm_base = format!("{}/v1", llm_server.addr);

    // Seed a legacy pre-Douyin v4 Bilibili run on disk (no `schema_version`, `platform`, or `comment_encoding`).
    let run_id = "20250101-120000-01020304";
    let run_dir = store.run_dir(run_id, true).unwrap();
    let legacy_comments = vec![Comment {
        comment_id: 999001,
        root_id: 999001,
        parent_id: Some(0),
        is_reply: false,
        video_oid: 888001,
        user_id: Some("42".to_string()),
        username: "B站老用户".to_string(),
        user_level: 5,
        content: "旧版 B 站评论内容".to_string(),
        like_count: 16,
        reply_count: 0,
        ctime: 1_735_660_800,
        ctime_text: "2025-01-01 00:00:00".to_string(),
        ip_location: "上海".to_string(),
    }];
    let arts = store.save_comments(run_id, &legacy_comments).unwrap();
    let legacy_manifest = json!({
        "run_id": run_id,
        "kind": TaskKind::Crawl.as_str(),
        "status": RunStatus::COMPLETED,
        "stage": "评论爬取完成",
        "created_at": "2025-01-01 12:00:00.000000",
        "params": { "url": "https://www.bilibili.com/video/BV1xx411c7mD" },
        "target": {
            "bvid": "BV1xx411c7mD",
            "aid": 888001,
            "title": "旧版 B 站视频",
            "owner": "旧版UP主",
            "pubdate": 1_735_660_800
        },
        "counts": { "comments": 1, "main_comments": 1, "replies": 0 },
        "artifacts": {
            "comments_json": "comments.json",
            "comments_csv": "comments.csv"
        },
        "warnings": [],
        "error": Value::Null,
        "error_code": Value::Null
    });
    fs::write(
        run_dir.join("manifest.json"),
        serde_json::to_string_pretty(&legacy_manifest).unwrap(),
    )
    .unwrap();

    // Verify legacy `load_comments` and platform-aware `load_platform_comments` match identically.
    assert_eq!(store.load_comments(run_id).unwrap(), legacy_comments);
    assert_eq!(store.load_platform_comments(run_id).unwrap(), legacy_comments);
    let legacy_csv = fs::read_to_string(&arts["comments_csv"]).unwrap();
    assert!(legacy_csv.contains("用户等级"));

    let service = AgentService::builder()
        .store(store.clone())
        .policy(CallerPolicy::desktop())
        .retain_outcome(true)
        .credentials_resolver(move || {
            Ok(LlmCredentials::new(TEST_KEY, &llm_base, "mock-gpt", "test"))
        })
        .build()
        .unwrap();

    let snap = service
        .start_analyze(AnalyzeRequest::new(run_id).with_strategy("full"))
        .unwrap();
    let done = service
        .wait(&snap.task_id, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(done.status, RunStatus::Completed, "{:?}", done.error);

    let outcome = service.take_outcome(&snap.task_id).unwrap();
    let analysis = outcome.analysis.as_ref().unwrap();
    assert_eq!(analysis.meta.platform, AnalysisPlatform::Bilibili);
    assert!(analysis
        .meta
        .chart_keys
        .contains(&"level_distribution".to_string()));
    assert!(analysis
        .user_level_counts
        .iter()
        .any(|d| d.name == "Lv5" && d.value == Some(1)));

    let report_md = fs::read_to_string(run_dir.join("report.md")).unwrap();
    assert!(report_md.contains("- UP 主：旧版UP主"));
    assert!(report_md.contains("## 等级分布"));

    let manifest_after = store.read_manifest(run_id).unwrap();
    assert_eq!(manifest_after["schema_version"], json!(2));
}
