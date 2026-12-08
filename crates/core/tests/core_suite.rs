//! Comprehensive unit and local mock HTTP tests for `bilibili_crawler_core`.

use base64::Engine;
use bilibili_crawler_core::api::{
    derive_wbi_mixin_key, extract_login_cookies, render_qrcode_data_url, render_qrcode_svg,
    sign_wbi_params_with_ts, AdaptiveRateLimiter, BilibiliApi,
};
use bilibili_crawler_core::comment_crawler::{
    extract_complete_inline_replies, extract_ip_location, reply_thread_finished, CancelToken,
    CommentCrawler,
};
use bilibili_crawler_core::config::{ApiEndpoints, ClientConfig};
use bilibili_crawler_core::credentials::{
    cookie_status, parse_cookie_header, register_cookie_secrets, register_secret,
    resolve_llm_profile_with, scrub, validate_base_url, LlmCredentials, ENV_API_KEY, ENV_BASE_URL,
    ENV_CREDENTIALS_FILE, ENV_MODEL, REDACTED,
};
use bilibili_crawler_core::data_processor::{CommentFilter, DataProcessor};
use bilibili_crawler_core::dynamic_crawler::{
    extract_initial_state, extract_opus_text_from_html, process_dynamic, DynamicCrawler,
};
use bilibili_crawler_core::exporter::{
    sanitize_cell, CsvExporter, DEFAULT_COMMENT_COLUMNS, DEFAULT_DYNAMIC_COLUMNS, UTF8_BOM,
};
use bilibili_crawler_core::helpers::{
    extract_avid, extract_bvid, extract_cvid, extract_dynamic_id, extract_uid, parse_input,
    parse_video_id, validate_bvid, ContentType,
};
use bilibili_crawler_core::models::{
    mark_untrusted, CallerPolicy, Comment, Dynamic, ErrorCode, RunStatus, TaskKind, TaskSnapshot,
    AGENT_CHART_KEYS, MAX_PAGES_UNLIMITED, UNTRUSTED_CLOSE, UNTRUSTED_OPEN,
};
use bilibili_crawler_core::run_store::{
    new_run_id, sanitize_params, validate_png_bytes, RunStore,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

// ============================================================
//  Lightweight Local Mock HTTP Server (pure Tokio, zero extra deps)
// ============================================================

#[derive(Debug, Clone)]
struct MockRequest {
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct MockResponse {
    status: u16,
    content_type: String,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn json(value: Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json; charset=utf-8".to_string(),
            extra_headers: Vec::new(),
            body: serde_json::to_vec(&value).unwrap(),
        }
    }

    fn html(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "text/html; charset=utf-8".to_string(),
            extra_headers: Vec::new(),
            body: body.into().into_bytes(),
        }
    }

    fn status(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain".to_string(),
            extra_headers: Vec::new(),
            body: body.into().into_bytes(),
        }
    }

    fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }
}

struct MockServer {
    base_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_mock_server<F, Fut>(handler: F) -> MockServer
where
    F: Fn(MockRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = MockResponse> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(4096);
                let mut tmp = [0u8; 2048];
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf);
                let mut lines = text.split("\r\n");
                let request_line = lines.next().unwrap_or_default();
                let target = request_line.split_whitespace().nth(1).unwrap_or("/");
                let (path, raw_query) = match target.split_once('?') {
                    Some((p, q)) => (p.to_string(), q),
                    None => (target.to_string(), ""),
                };
                let mut query = HashMap::new();
                for (k, v) in url::form_urlencoded::parse(raw_query.as_bytes()) {
                    query.insert(k.into_owned(), v.into_owned());
                }
                let mut headers = HashMap::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }

                let resp = handler(MockRequest {
                    path,
                    query,
                    headers,
                })
                .await;

                let reason = match resp.status {
                    200 => "OK",
                    404 => "Not Found",
                    412 => "Precondition Failed",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let mut raw_resp = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status,
                    reason,
                    resp.content_type,
                    resp.body.len()
                );
                for (k, v) in &resp.extra_headers {
                    raw_resp.push_str(&format!("{k}: {v}\r\n"));
                }
                raw_resp.push_str("\r\n");
                let _ = stream.write_all(raw_resp.as_bytes()).await;
                let _ = stream.write_all(&resp.body).await;
                let _ = stream.flush().await;
            });
        }
    });

    MockServer {
        base_url: format!("http://{addr}"),
        handle,
    }
}

fn fast_api(base_url: &str) -> BilibiliApi {
    let cfg = ClientConfig {
        timeout: Duration::from_secs(5),
        delay_min: Duration::ZERO,
        delay_default: Duration::ZERO,
        delay_max: Duration::ZERO,
        max_retries: 3,
        retry_base_backoff: Duration::from_millis(5),
        page_size: 30,
        endpoints: ApiEndpoints::with_base_url(base_url),
    };
    BilibiliApi::with_config(cfg, None).unwrap()
}

fn sample_nav_json() -> Value {
    json!({
        "code": 0,
        "data": {
            "wbi_img": {
                "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
            }
        }
    })
}

fn make_reply_json(rpid: i64, rcount: i64) -> Value {
    json!({
        "rpid": rpid,
        "parent": 0,
        "rcount": rcount,
        "like": rpid,
        "ctime": 1717200000,
        "content": { "message": format!("comment {rpid}") },
        "member": {
            "mid": format!("{}", 1000 + rpid),
            "uname": format!("author {rpid}"),
            "level_info": { "current_level": 5 }
        }
    })
}

/// Minimal valid 1x1 RGB PNG (67 bytes, valid signature, IHDR, IDAT, IEND, CRCs).
fn minimal_valid_png_bytes() -> Vec<u8> {
    // Known valid 1x1 transparent PNG
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGBgAAAABQABpfZFQAAAAABJRU5ErkJggg==")
        .unwrap()
}

// ============================================================
//  1. WBI Signing Tests
// ============================================================

#[test]
fn test_wbi_mixin_key_and_signing_exact_parity() {
    let img = "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png";
    let sub = "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png";
    let mixin = derive_wbi_mixin_key(img, sub).expect("should derive 32-char mixin key");
    // Exact Bilibili documented reference test vector:
    assert_eq!(mixin, "ea1db124af3c7062474693fa704f4ff8");

    // Too short raw key must fail closed
    assert!(derive_wbi_mixin_key("https://example/short.png", "https://example/sub.png").is_none());

    // Verify deterministic MD5 signing matches Python urllib.parse.urlencode + hashlib.md5
    let params = vec![
        ("oid".to_string(), "12345".to_string()),
        ("type".to_string(), "1".to_string()),
        ("mode".to_string(), "3".to_string()),
    ];
    let signed = sign_wbi_params_with_ts(&params, &mixin, 1700000000);
    let map: HashMap<String, String> = signed.into_iter().collect();
    assert_eq!(map.get("wts").map(String::as_str), Some("1700000000"));
    // Expected: md5("mode=3&oid=12345&type=1&wts=1700000000ea1db124af3c7062474693fa704f4ff8")
    use md5::{Digest, Md5};
    let expected_raw = format!("mode=3&oid=12345&type=1&wts=1700000000{mixin}");
    let digest = Md5::digest(expected_raw.as_bytes());
    let expected_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(map.get("w_rid").map(String::as_str), Some(expected_hex.as_str()));
}

#[tokio::test]
async fn test_wbi_key_is_cached_across_requests() {
    let nav_hits = Arc::new(AtomicUsize::new(0));
    let wbi_hits = Arc::new(AtomicUsize::new(0));
    let nav_hits_c = nav_hits.clone();
    let wbi_hits_c = wbi_hits.clone();

    let server = start_mock_server(move |req| {
        let nav_hits = nav_hits_c.clone();
        let wbi_hits = wbi_hits_c.clone();
        async move {
            match req.path.as_str() {
                "/x/web-interface/nav" => {
                    nav_hits.fetch_add(1, Ordering::SeqCst);
                    MockResponse::json(sample_nav_json())
                }
                "/x/v2/reply/wbi/main" => {
                    wbi_hits.fetch_add(1, Ordering::SeqCst);
                    assert!(req.query.contains_key("w_rid"));
                    assert!(req.query.contains_key("wts"));
                    MockResponse::json(json!({"code": 0, "data": {"replies": [], "cursor": {"is_end": true}}}))
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let api = fast_api(&server.base_url);
    assert!(api.get_comments(100, 1, 3, 1, 0).await.is_some());
    assert!(api.get_comments(100, 2, 3, 1, 1).await.is_some());
    assert_eq!(nav_hits.load(Ordering::SeqCst), 1, "nav key must be cached");
    assert_eq!(wbi_hits.load(Ordering::SeqCst), 2);
}

// ============================================================
//  2. URL / ID Parsing Tests
// ============================================================

#[test]
fn test_url_and_id_parsing_all_formats_and_priority() {
    assert_eq!(
        extract_bvid("https://www.bilibili.com/video/bv1xx411c7mD?p=1"),
        Some("BV1xx411c7mD".to_string())
    );
    assert_eq!(extract_avid("https://www.bilibili.com/video/AV170001"), Some(170001));
    assert_eq!(
        parse_video_id("BV1xx411c7mD"),
        (Some("BV1xx411c7mD".to_string()), None)
    );
    assert!(validate_bvid("BV1xx411c7mD"));
    assert!(validate_bvid("bv1xx411c7mD"));
    assert!(!validate_bvid("BV123"));
    assert!(!validate_bvid(""));

    assert_eq!(
        extract_dynamic_id("https://t.bilibili.com/987654321012345678"),
        Some(987654321012345678)
    );
    assert_eq!(
        extract_dynamic_id("https://www.bilibili.com/opus/987654321012345679"),
        Some(987654321012345679)
    );

    assert_eq!(
        extract_cvid("https://www.bilibili.com/read/cv123456"),
        Some(123456)
    );
    assert_eq!(extract_cvid("CV9988"), Some(9988));

    assert_eq!(
        extract_uid("https://space.bilibili.com/672328094/video"),
        Some(672328094)
    );
    assert_eq!(extract_uid("123456"), Some(123456));
    assert_eq!(extract_uid("1000000000000"), None);

    // Unified parse_input priority
    let art = parse_input("https://www.bilibili.com/read/cv777").unwrap();
    assert_eq!(art.content_type, Some(ContentType::ARTICLE));
    assert_eq!(art.oid, Some(777));

    let dyn_in = parse_input("https://www.bilibili.com/opus/999888777666555").unwrap();
    assert_eq!(dyn_in.content_type, Some(ContentType::TEXT_DYNAMIC));
    assert_eq!(dyn_in.oid, Some(999888777666555));

    let user_in = parse_input("https://space.bilibili.com/42").unwrap();
    assert_eq!(user_in.uid, Some(42));
    assert_eq!(user_in.content_type, None);

    let vid_in = parse_input("BV1xx411c7mD").unwrap();
    assert_eq!(vid_in.content_type, Some(ContentType::VIDEO));
    assert_eq!(vid_in.bvid.as_deref(), Some("BV1xx411c7mD"));

    assert!(parse_input("").is_none());
    assert!(parse_input("0").is_none());
    assert!(parse_input("not a bilibili link").is_none());

    assert_eq!(ContentType::label(1), "视频");
    assert_eq!(ContentType::label(11), "图文动态");
    assert_eq!(ContentType::label(12), "专栏文章");
    assert_eq!(ContentType::label(17), "动态");
    assert_eq!(ContentType::label(99), "未知类型(99)");
}

// ============================================================
//  3. Adaptive Rate Limiting, 412 Retry & Cookie Wiring Tests
// ============================================================

#[tokio::test]
async fn test_adaptive_rate_limiter_backoff_and_recovery() {
    let limiter = AdaptiveRateLimiter::new(
        Duration::from_millis(5),
        Duration::from_millis(10),
        Duration::from_millis(40),
    );
    limiter.wait_turn(false).await;
    assert_eq!(limiter.current_delay().await, Duration::from_millis(8));
    limiter.wait_turn(true).await;
    assert_eq!(limiter.current_delay().await, Duration::from_millis(16));
    limiter.wait_turn(true).await;
    assert_eq!(limiter.current_delay().await, Duration::from_millis(32));
    limiter.wait_turn(true).await;
    assert_eq!(limiter.current_delay().await, Duration::from_millis(40));
    limiter.wait_turn(false).await;
    assert_eq!(limiter.current_delay().await, Duration::from_millis(32));
}

#[tokio::test]
async fn test_http_412_and_code_minus_412_retry_then_succeed() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = attempts.clone();

    let server = start_mock_server(move |_req| {
        let attempts = attempts_c.clone();
        async move {
            let n = attempts.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => MockResponse::status(412, "rate limited"),
                1 => MockResponse::json(json!({"code": -412, "message": "风控拦截"})),
                _ => MockResponse::json(json!({"code": 0, "data": {"aid": 42, "title": "ok"}})),
            }
        }
    })
    .await;

    let cfg = ClientConfig {
        timeout: Duration::from_secs(5),
        delay_min: Duration::from_millis(2),
        delay_default: Duration::from_millis(4),
        delay_max: Duration::from_millis(20),
        max_retries: 3,
        retry_base_backoff: Duration::from_millis(2),
        page_size: 30,
        endpoints: ApiEndpoints::with_base_url(&server.base_url),
    };
    let api = BilibiliApi::with_config(cfg, None).unwrap();
    let res = api.get_video_info(Some("BV1xx411c7mD"), None).await;
    assert!(res.is_some());
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn test_cookie_header_reaches_server_and_yields_ip_location() {
    let seen_cookies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = seen_cookies.clone();

    let server = start_mock_server(move |req| {
        let seen = seen_c.clone();
        async move {
            if req.path == "/x/web-interface/nav" {
                return MockResponse::json(sample_nav_json());
            }
            if req.path == "/x/web-interface/view" {
                return MockResponse::json(json!({"code": 0, "data": {"aid": 123, "bvid": "BV1xx411c7mD", "title": "T", "owner": {"name": "O"}, "pubdate": 100}}));
            }
            let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
            seen.lock().unwrap().push(cookie.clone());
            let authed = cookie.contains("SESSDATA=");
            let location = if authed { "IP属地：上海" } else { "" };
            MockResponse::json(json!({
                "code": 0,
                "data": {
                    "replies": [{
                        "rpid": 1,
                        "rcount": 0,
                        "content": {"message": "一条评论"},
                        "member": {"uname": "某人"},
                        "reply_control": {"location": location}
                    }],
                    "cursor": {"is_end": true, "next": 0}
                }
            }))
        }
    })
    .await;

    // Anonymous crawl -> empty IP location
    let anon_api = fast_api(&server.base_url);
    let anon_crawler = CommentCrawler::new(anon_api);
    let anon_comments = anon_crawler
        .crawl_comments("BV1xx411c7mD", false, 1, 3)
        .await
        .unwrap();
    assert_eq!(anon_comments.len(), 1);
    assert_eq!(anon_comments[0].ip_location, "");

    // Authenticated crawl -> stripped IP location
    let auth_api = fast_api(&server.base_url);
    auth_api.set_cookie("SESSDATA=canary-sessdata-1234567890; bili_jct=canary-jct-1234567890");
    let auth_crawler = CommentCrawler::new(auth_api);
    let auth_comments = auth_crawler
        .crawl_comments("BV1xx411c7mD", false, 1, 3)
        .await
        .unwrap();
    assert_eq!(auth_comments.len(), 1);
    assert_eq!(auth_comments[0].ip_location, "上海");
    assert!(seen_cookies
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.contains("SESSDATA=canary-sessdata-1234567890")));
}

// ============================================================
//  4. CommentCrawler: Multi-page Replies, Inline Reuse, Dedupe,
//     Pipelines, Failure & Cancellation
// ============================================================

#[test]
fn test_reply_thread_finished_and_ip_extraction() {
    assert!(!reply_thread_finished(&json!({"page": {"num": 1, "size": 20, "count": 25}}), 1));
    assert!(reply_thread_finished(&json!({"page": {"num": 2, "size": 20, "count": 25}}), 2));
    assert!(reply_thread_finished(&json!({"page": {"num": 1, "size": 20, "count": 0}}), 1));
    assert!(!reply_thread_finished(&json!({"cursor": {"is_end": false}}), 1));
    assert!(reply_thread_finished(&json!({"cursor": {"is_end": true}}), 1));
    assert!(!reply_thread_finished(&json!({}), 1));

    assert_eq!(
        extract_ip_location(&json!({"reply_control": {"location": "IP属地：广东"}})),
        "广东"
    );
    assert_eq!(
        extract_ip_location(&json!({"reply_control": {"location": "来自: 北京"}})),
        "北京"
    );
    assert_eq!(extract_ip_location(&json!({})), "");
}

#[test]
fn test_inline_reply_reuse_validation() {
    // Complete inline replies matching rcount -> reuse
    let root_complete = json!({
        "rpid": 10,
        "rcount": 2,
        "replies": [make_reply_json(101, 0), make_reply_json(102, 0)]
    });
    let reused = extract_complete_inline_replies(&root_complete, 999, 10, 2).unwrap();
    assert_eq!(reused.len(), 2);
    assert!(reused.iter().all(|c| c.is_reply && c.root_id == 10));

    // Partial inline preview (rcount=3, inline has 2) -> do NOT reuse
    let root_partial = json!({
        "rpid": 10,
        "rcount": 3,
        "replies": [make_reply_json(101, 0), make_reply_json(102, 0)]
    });
    assert!(extract_complete_inline_replies(&root_partial, 999, 10, 3).is_none());

    // Malformed stub missing member.uname -> do NOT reuse
    let root_stub = json!({
        "rpid": 10,
        "rcount": 1,
        "replies": [{"rpid": 101, "content": {"message": "hi"}, "member": {}}]
    });
    assert!(extract_complete_inline_replies(&root_stub, 999, 10, 1).is_none());
}

#[tokio::test]
async fn test_comment_crawler_inline_reuse_multipage_replies_dedupe_and_target_info() {
    let reply_calls: Arc<Mutex<Vec<(i64, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let reply_calls_c = reply_calls.clone();

    let server = start_mock_server(move |req| {
        let reply_calls = reply_calls_c.clone();
        async move {
            match req.path.as_str() {
                "/x/web-interface/nav" => MockResponse::json(sample_nav_json()),
                "/x/web-interface/view" => MockResponse::json(json!({
                    "code": 0,
                    "data": {
                        "aid": 555,
                        "bvid": "BV1xx411c7mD",
                        "title": "Test Video Title",
                        "owner": {"name": "Up主"},
                        "pubdate": 1700000000
                    }
                })),
                "/x/v2/reply/wbi/main" => {
                    let pn: usize = req.query.get("pn").and_then(|s| s.parse().ok()).unwrap_or(1);
                    if pn == 1 {
                        // Root 1: rcount=2 with COMPLETE inline replies -> MUST skip get_replies!
                        let mut r1 = make_reply_json(1, 2);
                        r1["replies"] = json!([make_reply_json(1001, 0), make_reply_json(1002, 0)]);
                        // Root 2: rcount=25 with NO inline replies -> MUST paginate 2 pages via page.{size,count}!
                        let r2 = make_reply_json(2, 25);
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": [r1, r1.clone(), r2],
                                "cursor": {"is_end": false, "next": 2}
                            }
                        }))
                    } else {
                        // Page 2 overlaps root 2 and adds root 3 (rcount=1, no inline -> fetch via cursor)
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": [make_reply_json(2, 25), make_reply_json(3, 1)],
                                "cursor": {"is_end": true, "next": 0}
                            }
                        }))
                    }
                }
                "/x/v2/reply/reply" => {
                    let root: i64 = req.query.get("root").and_then(|s| s.parse().ok()).unwrap_or(0);
                    let pn: usize = req.query.get("pn").and_then(|s| s.parse().ok()).unwrap_or(1);
                    reply_calls.lock().unwrap().push((root, pn));
                    if root == 2 {
                        let items: Vec<Value> = if pn == 1 {
                            (2001..=2020).map(|id| make_reply_json(id, 0)).collect()
                        } else {
                            (2021..=2025).map(|id| make_reply_json(id, 0)).collect()
                        };
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": items,
                                "page": {"num": pn, "size": 20, "count": 25}
                            }
                        }))
                    } else if root == 3 {
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": [make_reply_json(3001, 0)],
                                "cursor": {"is_end": true}
                            }
                        }))
                    } else {
                        MockResponse::status(500, "unexpected root")
                    }
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let api = fast_api(&server.base_url);
    let crawler = CommentCrawler::new(api);
    let comments = crawler
        .crawl_comments("BV1xx411c7mD", true, 10, 3)
        .await
        .unwrap();

    // Target metadata captured
    let info = crawler.target_info().expect("target_info should be set");
    assert_eq!(info.aid, 555);
    assert_eq!(info.bvid, "BV1xx411c7mD");
    assert_eq!(info.title, "Test Video Title");
    assert_eq!(info.owner, "Up主");

    // 3 unique roots + 2 inline replies (root 1) + 25 paged replies (root 2) + 1 reply (root 3) = 31
    assert_eq!(comments.len(), 31);
    assert!(crawler.reply_warnings().is_empty());

    let calls = reply_calls.lock().unwrap();
    // Root 1 MUST NOT have been requested over HTTP (inline reuse!)
    assert!(!calls.iter().any(|(root, _)| *root == 1));
    // Root 2 fetched page 1 & page 2 (deduped across overlapping main pages -> not fetched twice!)
    assert_eq!(calls.iter().filter(|(root, _)| *root == 2).count(), 2);
    // Root 3 fetched page 1
    assert_eq!(calls.iter().filter(|(root, _)| *root == 3).count(), 1);
}

#[tokio::test]
async fn test_comment_crawler_pipelined_bounded_concurrency_and_reply_warning() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let in_flight_c = in_flight.clone();
    let max_seen_c = max_seen.clone();

    let server = start_mock_server(move |req| {
        let in_flight = in_flight_c.clone();
        let max_seen = max_seen_c.clone();
        async move {
            match req.path.as_str() {
                "/x/web-interface/nav" => MockResponse::json(sample_nav_json()),
                "/x/web-interface/view" => {
                    MockResponse::json(json!({"code": 0, "data": {"aid": 77, "title": "V", "owner": {"name": "U"}}}))
                }
                "/x/v2/reply/wbi/main" => {
                    let roots: Vec<Value> = (1..=8).map(|i| make_reply_json(i, 1)).collect();
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {"replies": roots, "cursor": {"is_end": true, "next": 0}}
                    }))
                }
                "/x/v2/reply/reply" => {
                    let root: i64 = req.query.get("root").and_then(|s| s.parse().ok()).unwrap_or(0);
                    let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    if root == 4 {
                        // Simulate one deleted/locked thread failing both WBI and fallback
                        MockResponse::json(json!({"code": 12022, "message": "deleted"}))
                    } else {
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {"replies": [make_reply_json(root * 100, 0)], "cursor": {"is_end": true}}
                        }))
                    }
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let api = fast_api(&server.base_url);
    let crawler = CommentCrawler::new(api).with_max_reply_workers(4);
    let comments = crawler.crawl_comments("av77", true, 5, 3).await.unwrap();

    // 8 roots + 7 successful replies = 15; root 4 recorded as warning
    assert_eq!(comments.len(), 15);
    assert_eq!(crawler.reply_warnings().len(), 1);
    assert!(crawler.reply_warnings()[0].contains("评论 4"));
    let peak = max_seen.load(Ordering::SeqCst);
    assert!(peak >= 2, "expected concurrent reply fetching, peak was {peak}");
    assert!(peak <= 4, "concurrency must stay bounded by semaphore=4, peak was {peak}");
}

#[tokio::test]
async fn test_comment_crawler_second_page_failure_and_cancellation_partial_results() {
    let gate = Arc::new(Notify::new());
    let started_page2 = Arc::new(Notify::new());
    let gate_c = gate.clone();
    let started_c = started_page2.clone();

    // 1) Main page 2 failure preserves page 1 partial results in CrawlError
    let fail_server = start_mock_server(move |req| async move {
        match req.path.as_str() {
            "/x/web-interface/nav" => MockResponse::json(sample_nav_json()),
            "/x/web-interface/view" => {
                MockResponse::json(json!({"code": 0, "data": {"aid": 1, "title": "T", "owner": {"name": "O"}}}))
            }
            "/x/v2/reply/wbi/main" | "/x/v2/reply/main" => {
                let pn: usize = req.query.get("pn").and_then(|s| s.parse().ok()).unwrap_or(1);
                if pn == 1 {
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {
                            "replies": [make_reply_json(1, 0), make_reply_json(2, 0)],
                            "cursor": {"is_end": false, "next": 2}
                        }
                    }))
                } else {
                    MockResponse::json(json!({"code": -400, "message": "page 2 failed"}))
                }
            }
            _ => MockResponse::status(404, "not found"),
        }
    })
    .await;

    let crawler = CommentCrawler::new(fast_api(&fail_server.base_url));
    let err = crawler.crawl_comments("av1", false, 5, 3).await.unwrap_err();
    assert!(err.message.contains("第 2 页评论获取失败"));
    assert_eq!(err.records.len(), 2);

    // 2) Cancellation while page 2 is blocked returns promptly with page 1 partial results
    let cancel_server = start_mock_server(move |req| {
        let gate = gate_c.clone();
        let started = started_c.clone();
        async move {
            match req.path.as_str() {
                "/x/web-interface/nav" => MockResponse::json(sample_nav_json()),
                "/x/web-interface/view" => {
                    MockResponse::json(json!({"code": 0, "data": {"aid": 2, "title": "T", "owner": {"name": "O"}}}))
                }
                "/x/v2/reply/wbi/main" => {
                    let pn: usize = req.query.get("pn").and_then(|s| s.parse().ok()).unwrap_or(1);
                    if pn == 1 {
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": [make_reply_json(11, 0)],
                                "cursor": {"is_end": false, "next": 2}
                            }
                        }))
                    } else {
                        started.notify_one();
                        gate.notified().await;
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {"replies": [make_reply_json(22, 0)], "cursor": {"is_end": true}}
                        }))
                    }
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let token = CancelToken::new();
    let crawler = CommentCrawler::new(fast_api(&cancel_server.base_url))
        .with_cancel_token(token.clone());
    let start = Instant::now();
    let crawl_task = tokio::spawn(async move { crawler.crawl_comments("av2", false, 5, 3).await });
    started_page2.notified().await;
    token.cancel();
    let partial = crawl_task.await.unwrap().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "cancellation must return promptly"
    );
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].comment_id, 11);
    gate.notify_waiters();
}

// ============================================================
//  5. DynamicCrawler & OPUS HTML Parsing Tests
// ============================================================

#[test]
fn test_dynamic_opus_html_initial_state_and_item_processing() {
    let html = r##"
    <html><head><script>
      window.__INITIAL_STATE__ = {"detail":{"modules":[{"module_content":{"paragraphs":[
        {"text":{"nodes":[
          {"type":"TEXT_NODE_TYPE_WORD","word":{"words":"第一段"}},
          {"type":"TEXT_NODE_TYPE_RICH","rich":{"text":"#标签#"}}
        ]}},
        {"text":"{\"nodes\":[{\"type\":\"TEXT_NODE_TYPE_WORD\",\"word\":{\"words\":\"第二段\"}}]}"}
      ]}}]}};(function(){var s;(s=document.currentScript||document.scripts[0]).parentNode.removeChild(s);}());
    </script></head></html>
    "##;

    let state = extract_initial_state(html).expect("should extract JSON before trailing JS");
    assert!(state.get("detail").is_some());
    assert_eq!(
        extract_opus_text_from_html(html).as_deref(),
        Some("第一段#标签#第二段")
    );

    // Live recommendation dynamic item
    let live_item = json!({
        "id_str": "dyn_live_1",
        "type": "DYNAMIC_TYPE_LIVE_RCMD",
        "modules": {
            "module_author": {"pub_ts": 1700000000, "name": "主播"},
            "module_dynamic": {
                "major": {
                    "live_rcmd": {
                        "content": "{\"live_play_info\":{\"title\":\"正在直播\"}}"
                    }
                }
            },
            "module_stat": {"like": {"count": 10}, "comment": 2, "forward": {"count": 3}}
        }
    });
    let processed = process_dynamic(&live_item).unwrap();
    assert_eq!(processed.content, "正在直播");
    assert_eq!(processed.like_count, 10);
    assert_eq!(processed.comment_count, 2);
    assert_eq!(processed.forward_count, 3);
}

#[tokio::test]
async fn test_dynamic_crawler_space_following_opus_enrich_and_partial_error() {
    let server = start_mock_server(move |req| async move {
        match req.path.as_str() {
            "/x/polymer/web-dynamic/v1/feed/space" => {
                let offset = req.query.get("offset").cloned().unwrap_or_default();
                if offset.is_empty() {
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {
                                    "id_str": "img-1",
                                    "type": "DYNAMIC_TYPE_DRAW",
                                    "modules": {
                                        "module_author": {"pub_ts": 200, "name": "UP"},
                                        "module_dynamic": {
                                            "major": {
                                                "draw": {
                                                    "items": [{"src": "https://i0.hdslb.com/a.jpg"}]
                                                }
                                            }
                                        },
                                        "module_stat": {}
                                    }
                                },
                                {
                                    "id_str": "old-1",
                                    "type": "DYNAMIC_TYPE_WORD",
                                    "modules": {
                                        "module_author": {"pub_ts": 50, "name": "UP"},
                                        "module_dynamic": {"desc": {"text": "old keyword"}},
                                        "module_stat": {}
                                    }
                                }
                            ],
                            "has_more": true,
                            "offset": "p2"
                        }
                    }))
                } else {
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {
                            "items": [{
                                "id_str": "p2-ok",
                                "type": "DYNAMIC_TYPE_WORD",
                                "modules": {
                                    "module_author": {"pub_ts": 150, "name": "UP"},
                                    "module_dynamic": {"desc": {"text": "Rust keyword post"}},
                                    "module_stat": {}
                                }
                            }],
                            "has_more": false,
                            "offset": ""
                        }
                    }))
                }
            }
            "/opus/img-1" => MockResponse::html(
                r#"<script>window.__INITIAL_STATE__ = {"detail":{"modules":[{"module_content":{"paragraphs":[{"text":{"nodes":[{"type":"TEXT_NODE_TYPE_WORD","word":{"words":"Enriched Rust text"}}]}}]}}]}};</script>"#,
            ),
            "/x/polymer/web-dynamic/v1/feed/all" => {
                let offset = req.query.get("offset").cloned().unwrap_or_default();
                if offset.is_empty() {
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {
                                    "id_str": "f1",
                                    "type": "DYNAMIC_TYPE_WORD",
                                    "modules": {
                                        "module_author": {"pub_ts": 200, "name": "A"},
                                        "module_dynamic": {"desc": {"text": "keep me"}}
                                    }
                                },
                                {
                                    "id_str": "f2",
                                    "type": "DYNAMIC_TYPE_WORD",
                                    "modules": {
                                        "module_author": {"pub_ts": 10, "name": "A"},
                                        "module_dynamic": {"desc": {"text": "keep old"}}
                                    }
                                }
                            ],
                            "has_more": true,
                            "offset": "fail_page"
                        }
                    }))
                } else {
                    MockResponse::json(json!({"code": -101, "message": "not logged in"}))
                }
            }
            _ => MockResponse::status(404, "not found"),
        }
    })
    .await;

    let crawler = DynamicCrawler::new(fast_api(&server.base_url));
    let items = crawler
        .crawl_dynamics(123, "rust", 5, 100, 0)
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].dynamic_id, "img-1");
    assert_eq!(
        items[0].content,
        "Enriched Rust text\nhttps://i0.hdslb.com/a.jpg"
    );
    assert_eq!(items[1].dynamic_id, "p2-ok");

    // Following feed partial failure applies time + keyword filters to partial records
    let err = crawler
        .crawl_following_feed("keep", 5, 100, 0)
        .await
        .unwrap_err();
    assert!(err.message.contains("获取关注动态失败"));
    assert_eq!(err.records.len(), 1);
    assert_eq!(err.records[0].dynamic_id, "f1");
}

// ============================================================
//  6. QR Login & Pure-Rust SVG QR Generation Tests
// ============================================================

#[tokio::test]
async fn test_qr_login_flow_cookie_extraction_and_svg_rendering() {
    let poll_step = Arc::new(AtomicUsize::new(0));
    let poll_step_c = poll_step.clone();

    let server = start_mock_server(move |req| {
        let poll_step = poll_step_c.clone();
        async move {
            match req.path.as_str() {
                "/x/passport-login/web/qrcode/generate" => MockResponse::json(json!({
                    "code": 0,
                    "data": {
                        "url": "https://passport.bilibili.com/h5-app/passport/login/scan?navhide=1&qrcode_key=testkey123",
                        "qrcode_key": "testkey123"
                    }
                })),
                "/x/passport-login/web/qrcode/poll" => {
                    let step = poll_step.fetch_add(1, Ordering::SeqCst);
                    match step {
                        0 => MockResponse::json(json!({"code": 0, "data": {"code": 86101}})),
                        1 => MockResponse::json(json!({"code": 0, "data": {"code": 86090}})),
                        _ => MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "code": 0,
                                "cookie_info": {
                                    "cookies": [{"name": "bili_jct", "value": "jct-from-body-9999"}]
                                },
                                "token_info": {
                                    "dedeuserid": "424242"
                                }
                            }
                        }))
                        .with_header(
                            "Set-Cookie",
                            "SESSDATA=sess-from-header-9999; Path=/; HttpOnly",
                        ),
                    }
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let api = fast_api(&server.base_url);
    let (qr_url, key) = api.generate_qrcode().await.expect("should generate QR");
    assert_eq!(key, "testkey123");

    // Pure-Rust SVG QR rendering
    let svg = render_qrcode_svg(&qr_url).unwrap();
    assert!(svg.contains("<svg"));
    assert!(svg.contains("</svg>"));
    let data_url = render_qrcode_data_url(&qr_url).unwrap();
    assert!(data_url.starts_with("data:image/svg+xml;base64,"));
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(data_url.strip_prefix("data:image/svg+xml;base64,").unwrap())
        .unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), svg);

    // Poll states
    assert_eq!(api.poll_qrcode(&key).await, (86101, None));
    assert_eq!(api.poll_qrcode(&key).await, (86090, None));
    let (code, cookies) = api.poll_qrcode(&key).await;
    assert_eq!(code, 0);
    let cookies = cookies.unwrap();
    assert_eq!(cookies.get("SESSDATA").map(String::as_str), Some("sess-from-header-9999"));
    assert_eq!(cookies.get("bili_jct").map(String::as_str), Some("jct-from-body-9999"));
    assert_eq!(cookies.get("DedeUserID").map(String::as_str), Some("424242"));
    let installed = api.get_cookie().unwrap();
    assert!(installed.contains("SESSDATA=sess-from-header-9999"));
    assert!(installed.contains("bili_jct=jct-from-body-9999"));

    // Direct helper test
    let direct = extract_login_cookies(
        &["sid=sid-val-12345; Path=/".to_string()],
        &json!({"token_info": {"SESSDATA": "tok-sess-12345"}}),
    );
    assert_eq!(direct.get("sid").map(String::as_str), Some("sid-val-12345"));
    assert_eq!(direct.get("SESSDATA").map(String::as_str), Some("tok-sess-12345"));
}

// ============================================================
//  7. UTF-8 BOM CSV Exporter & Sanitization Tests
// ============================================================

#[test]
fn test_csv_exporter_bom_columns_and_formula_sanitization() {
    assert_eq!(
        &DEFAULT_COMMENT_COLUMNS[DEFAULT_COMMENT_COLUMNS.len() - 2..],
        &["parent_id", "user_id"]
    );
    assert_eq!(DEFAULT_DYNAMIC_COLUMNS.len(), 8);

    for prefix in ["=", "+", "-", "@", "\t", "\r"] {
        let input = format!("{prefix}payload");
        assert_eq!(sanitize_cell(&input), format!("'{input}"));
    }
    assert_eq!(sanitize_cell("正常评论"), "正常评论");
    assert_eq!(sanitize_cell("——前排"), "——前排");
    assert_eq!(sanitize_cell(""), "");

    let tmp = TempDir::new().unwrap();
    let comments_csv = tmp.path().join("comments.csv");
    assert!(!CsvExporter::export_comments(&[], &comments_csv, None, false).unwrap());

    let comments = vec![Comment {
        comment_id: 1,
        root_id: 1,
        parent_id: Some(0),
        is_reply: false,
        video_oid: 99,
        user_id: Some("10001".to_string()),
        username: "@attacker".to_string(),
        user_level: 5,
        content: "=1+1".to_string(),
        like_count: 12,
        reply_count: 3,
        ctime: 1717200000,
        ctime_text: "2024-06-01 08:00:00".to_string(),
        ip_location: "上海".to_string(),
    }];
    assert!(CsvExporter::export_comments(&comments, &comments_csv, None, false).unwrap());
    let raw = fs::read(&comments_csv).unwrap();
    assert!(raw.starts_with(UTF8_BOM), "CSV must start with UTF-8 BOM");
    let text = std::str::from_utf8(&raw[UTF8_BOM.len()..]).unwrap();
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(text.as_bytes());
    let rows: Vec<Vec<String>> = rdr
        .records()
        .map(|r| r.unwrap().iter().map(String::from).collect())
        .collect();
    assert_eq!(
        rows[0],
        vec![
            "评论ID",
            "根评论ID",
            "是否为回复",
            "用户名",
            "用户等级",
            "评论内容",
            "点赞数",
            "回复数",
            "时间",
            "IP归属地",
            "父评论ID",
            "用户ID"
        ]
    );
    assert_eq!(rows[1][2], "False");
    assert_eq!(rows[1][3], "'@attacker");
    assert_eq!(rows[1][5], "'=1+1");
    assert_eq!(rows[1][10], "0");
    assert_eq!(rows[1][11], "10001");

    // Dynamics CSV export
    let dyn_csv = tmp.path().join("dynamics.csv");
    let dynamics = vec![Dynamic {
        dynamic_id: "d1".to_string(),
        dynamic_type: "DYNAMIC_TYPE_WORD".to_string(),
        content: "+SUM(A1)".to_string(),
        username: "作者".to_string(),
        timestamp: 1717200000,
        publish_time: "2024-06-01 08:00:00".to_string(),
        like_count: 8,
        comment_count: 2,
        forward_count: 1,
    }];
    assert!(CsvExporter::export_dynamics(&dynamics, &dyn_csv, None, false).unwrap());
    let dyn_raw = fs::read(&dyn_csv).unwrap();
    assert!(dyn_raw.starts_with(UTF8_BOM));
    let dyn_text = std::str::from_utf8(&dyn_raw[UTF8_BOM.len()..]).unwrap();
    assert!(dyn_text.contains("'+SUM(A1)"));
}

// ============================================================
//  8. DataProcessor & Models / CallerPolicy Tests
// ============================================================

#[test]
fn test_data_processor_and_caller_policy() {
    let raw = vec![
        Comment {
            comment_id: 1,
            is_reply: false,
            content: "  你好\n  世界  ".to_string(),
            like_count: 10,
            user_level: 5,
            reply_count: 2,
            ip_location: "上海".to_string(),
            ..Default::default()
        },
        Comment {
            comment_id: 2,
            is_reply: true,
            content: "   ".to_string(),
            ..Default::default()
        },
        Comment {
            comment_id: 3,
            is_reply: true,
            content: "Reply Rust".to_string(),
            like_count: 5,
            user_level: 2,
            reply_count: 99,
            ip_location: "".to_string(),
            ..Default::default()
        },
    ];
    let cleaned = DataProcessor::clean_comments(raw);
    assert_eq!(cleaned.len(), 2);
    assert_eq!(cleaned[0].content, "你好 世界");

    let filtered = DataProcessor::filter_comments(
        &cleaned,
        &CommentFilter {
            min_likes: Some(6),
            min_level: Some(4),
            keyword: Some("世界".to_string()),
        },
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].comment_id, 1);

    let stats = DataProcessor::get_statistics(&cleaned);
    assert_eq!(stats.total, 2);
    assert_eq!(stats.main_comments, 1);
    assert_eq!(stats.replies, 1);
    assert_eq!(stats.total_likes, 15);
    assert_eq!(stats.avg_likes, 7.5);
    assert_eq!(stats.total_replies, 2); // Only main comments counted
    assert_eq!(stats.ip_locations, 1);
    assert_eq!(stats.missing_ip_locations, 1);
    assert_eq!(stats.ip_location_coverage, 0.5);

    // CallerPolicy parity
    let agent = CallerPolicy::agent();
    let desktop = CallerPolicy::desktop();
    assert_eq!(agent.resolve_max_pages_value(&json!(null)), 5);
    assert_eq!(agent.resolve_max_pages_value(&json!(true)), 5);
    assert_eq!(agent.resolve_max_pages_value(&json!(0)), MAX_PAGES_UNLIMITED);
    assert_eq!(agent.resolve_max_pages_value(&json!("-3")), MAX_PAGES_UNLIMITED);
    assert_eq!(desktop.resolve_max_pages_value(&json!(null)), 100);
    assert_eq!(
        agent.resolve_chart_keys(Some(&[])).unwrap(),
        AGENT_CHART_KEYS.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    );
    assert!(desktop.resolve_chart_keys(Some(&[])).is_none());

    let capped = CallerPolicy::new(5, Some(7), None, false).unwrap();
    assert_eq!(capped.resolve_max_pages(Some(0)), 7);
    assert_eq!(capped.resolve_max_pages(Some(99)), 7);
    assert!(CallerPolicy::new(0, None, None, false).is_err());
    assert!(CallerPolicy::new(10, Some(5), None, false).is_err());
    assert!(CallerPolicy::new(5, None, Some(vec![]), false).is_err());

    // Untrusted data framing
    let wrapped = mark_untrusted("abcdef", Some(3));
    assert!(wrapped.starts_with(UNTRUSTED_OPEN));
    assert!(wrapped.ends_with(UNTRUSTED_CLOSE));
    assert!(wrapped.contains("abc…（已截断）"));

    // TaskSnapshot includes `done`
    let snap = TaskSnapshot {
        task_id: "t1".to_string(),
        run_id: "r1".to_string(),
        kind: TaskKind::Crawl,
        status: RunStatus::Completed,
        stage: "done".to_string(),
        percent: 100,
        counts: BTreeMap::new(),
        summary: String::new(),
        artifacts: BTreeMap::new(),
        warnings: Vec::new(),
        error: None,
        error_code: None,
    };
    assert_eq!(snap.to_value()["done"], json!(true));
}

// ============================================================
//  9. Credentials & Secret Scrubbing Tests
// ============================================================

#[test]
fn test_credentials_resolution_validation_and_secret_scrubbing() {
    let tmp = TempDir::new().unwrap();
    let creds_path = tmp.path().join("credentials.json");
    let ui_path = tmp.path().join("ui.json");
    let key = "sk-rust-profile-canary-987654";

    // Write UTF-8 with BOM to verify BOM stripping
    let mut bom_bytes = UTF8_BOM.to_vec();
    bom_bytes.extend_from_slice(
        serde_json::to_string(&json!({"api_key": key}))
            .unwrap()
            .as_bytes(),
    );
    fs::write(&creds_path, bom_bytes).unwrap();
    fs::write(
        &ui_path,
        serde_json::to_string(&json!({
            "llm_base_url": "https://provider.example/v1/",
            "llm_model": "desktop-model"
        }))
        .unwrap(),
    )
    .unwrap();

    let candidates = vec![creds_path.clone()];
    let profile = resolve_llm_profile_with(|_| None, Some(&candidates)).unwrap();
    assert_eq!(profile.credentials.api_key, key);
    assert_eq!(profile.credentials.base_url, "https://provider.example/v1");
    assert_eq!(profile.credentials.model, "desktop-model");
    assert_eq!(profile.field_sources["api_key"], "discovered_file");
    assert_eq!(profile.field_sources["model"], "ui_file");

    // Env whitespace-only falls back; control char rejected
    let profile_ws = resolve_llm_profile_with(
        |name| match name {
            ENV_MODEL => Some(" \u{3000} ".to_string()),
            _ => None,
        },
        Some(&candidates),
    )
    .unwrap();
    assert_eq!(profile_ws.credentials.model, "desktop-model");

    let ctrl_err = resolve_llm_profile_with(
        |name| match name {
            ENV_MODEL => Some("model\nwrong".to_string()),
            _ => None,
        },
        Some(&candidates),
    )
    .unwrap_err();
    assert_eq!(ctrl_err.code, ErrorCode::ConfigInvalid);

    // Duplicate JSON keys fail closed
    fs::write(&ui_path, r#"{"llm_model": "a", "llm_model": "b"}"#).unwrap();
    let dup_err = resolve_llm_profile_with(|_| None, Some(&candidates)).unwrap_err();
    assert_eq!(dup_err.code, ErrorCode::ConfigInvalid);

    // Unsafe base_url forms rejected
    for bad_url in [
        "file:///tmp/endpoint",
        "https://user:pass@example.com/v1",
        "https://@example.com/v1",
        "https://example.com/v1?api_key=hidden",
        "https://example.com/v1#frag",
        "https://example.com:bad/v1",
        "https://example.com/v1 space",
    ] {
        assert_eq!(
            validate_base_url(bad_url).unwrap_err().code,
            ErrorCode::ConfigInvalid,
            "should reject {bad_url}"
        );
    }

    // Conflicting credentials.json vs ui.json rejected unless overridden by env
    fs::write(
        &creds_path,
        serde_json::to_string(&json!({"api_key": key, "base_url": "https://old.example/v1"}))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        &ui_path,
        serde_json::to_string(&json!({"llm_base_url": "https://new.example/v1"})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        resolve_llm_profile_with(|_| None, Some(&candidates))
            .unwrap_err()
            .code,
        ErrorCode::ConfigInvalid
    );
    let overridden = resolve_llm_profile_with(
        |name| match name {
            ENV_BASE_URL => Some("https://override.example/v1".to_string()),
            _ => None,
        },
        Some(&candidates),
    )
    .unwrap();
    assert_eq!(overridden.credentials.base_url, "https://override.example/v1");

    // Explicit missing profile fails closed with CONFIG_INVALID
    let missing = tmp.path().join("missing.json");
    let explicit_err = resolve_llm_profile_with(
        |name| match name {
            ENV_CREDENTIALS_FILE => Some(missing.to_string_lossy().to_string()),
            _ => None,
        },
        None,
    )
    .unwrap_err();
    assert_eq!(explicit_err.code, ErrorCode::ConfigInvalid);

    // Non-latin-1 API key rejected
    let non_latin = resolve_llm_profile_with(
        |name| match name {
            ENV_API_KEY => Some("中文密钥不能进请求头".to_string()),
            ENV_BASE_URL => Some("https://api.example/v1".to_string()),
            ENV_MODEL => Some("m".to_string()),
            _ => None,
        },
        Some(&[]),
    )
    .unwrap_err();
    assert_eq!(non_latin.code, ErrorCode::ConfigInvalid);

    // Secret scrubbing & Debug/Display redaction with quotes/backslashes
    let tricky_key = r#"sk-quote-'and-backslash-\-canary-xyz"#;
    let creds = LlmCredentials::new(tricky_key, "https://api.example/v1", tricky_key, "test");
    let debug_str = format!("{creds:?}");
    assert!(!debug_str.contains("canary-xyz"));
    assert!(debug_str.contains(REDACTED));

    register_secret("sk-custom-secret-canary-9999");
    assert_eq!(
        scrub("echoed sk-custom-secret-canary-9999 here"),
        "echoed *** here"
    );

    // Cookie secrets scrubbed, device ids untouched
    let sess = "sessdata-cookie-canary-55667788";
    let cookie = format!("SESSDATA={sess}; bili_jct=jct-canary-55667788; buvid3=device-id-not-secret");
    register_cookie_secrets(&cookie);
    assert!(!scrub(&format!("err {sess}")).contains(sess));
    assert!(scrub("buvid3=device-id-not-secret").contains("device-id-not-secret"));

    let status = cookie_status(&cookie);
    assert!(status.configured);
    assert!(status.has_sessdata);
    assert_eq!(status.names, vec!["SESSDATA", "bili_jct", "buvid3"]);
    assert_eq!(parse_cookie_header("a=1=2; b=3")["a"], "1=2");
}

// ============================================================
//  10. Atomic RunStore, Pure-Rust PNG Check & v2 Attempts Tests
// ============================================================

#[test]
fn test_run_store_atomic_roundtrip_png_check_scrubbing_and_v2_attempts() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    // Path traversal / invalid run_id rejected
    assert_eq!(
        store.run_dir("../escape", false).unwrap_err().code,
        ErrorCode::InvalidInput
    );
    assert_eq!(
        store.run_dir("invalid-run-id", false).unwrap_err().code,
        ErrorCode::InvalidInput
    );

    // Pure-Rust PNG validator checks
    let valid_png = minimal_valid_png_bytes();
    assert!(validate_png_bytes(&valid_png));
    assert!(!validate_png_bytes(b"not a png at all"));
    // Corrupt one byte inside IHDR -> CRC mismatch must fail!
    let mut bad_crc = valid_png.clone();
    bad_crc[20] ^= 0xFF;
    assert!(!validate_png_bytes(&bad_crc));

    // Create run with secret params -> sanitized before hitting manifest.json
    let secret = "sk-runstore-secret-canary-112233";
    register_secret(secret);
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            TaskKind::CrawlAndAnalyze,
            &json!({
                "input": "BV1xx411c7mD",
                "api_key": secret,
                "llm_config": {"api_key": secret},
                "nested": {"token": secret, "keep": "ok"}
            }),
        )
        .unwrap();
    let manifest = store.read_manifest(&run_id).unwrap();
    assert!(manifest["params"].get("api_key").is_none());
    assert!(manifest["params"].get("llm_config").is_none());
    assert!(manifest["params"]["nested"].get("token").is_none());
    assert_eq!(manifest["params"]["nested"]["keep"], json!("ok"));

    // Save & reload comments (JSON + UTF-8 BOM CSV)
    let comments = vec![Comment {
        comment_id: 101,
        root_id: 101,
        parent_id: Some(0),
        is_reply: false,
        video_oid: 555,
        user_id: Some("42".to_string()),
        username: "alice".to_string(),
        user_level: 5,
        content: "好视频".to_string(),
        like_count: 10,
        reply_count: 0,
        ctime: 1717200000,
        ctime_text: "2024-06-01 08:00:00".to_string(),
        ip_location: "上海".to_string(),
    }];
    let comment_arts = store.save_comments(&run_id, &comments).unwrap();
    assert!(PathBuf::from(&comment_arts["comments_json"]).is_file());
    assert!(PathBuf::from(&comment_arts["comments_csv"]).is_file());
    let loaded = store.load_comments(&run_id).unwrap();
    assert_eq!(loaded, comments);

    // Save legacy analysis with valid PNG word cloud & secret in report/summary -> scrubbed!
    let valid_data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&valid_png)
    );
    let mut warnings = Vec::new();
    let legacy_arts = store
        .save_analysis(
            &run_id,
            &json!({
                "summary": format!("legacy summary leaked {secret}"),
                "report_markdown": format!("# Report\n![词云](assets/word_cloud.png)\n{secret}"),
                "word_cloud_image": valid_data_url
            }),
            Some(&mut warnings),
            None,
        )
        .unwrap();
    assert!(warnings.is_empty());
    assert!(PathBuf::from(&legacy_arts["word_cloud_image"]).is_file());
    let report_disk = fs::read_to_string(&legacy_arts["report_markdown"]).unwrap();
    assert!(!report_disk.contains(secret));
    assert!(report_disk.contains(REDACTED));
    let loaded_analysis = store.load_analysis(&run_id).unwrap();
    assert!(!loaded_analysis["summary"].as_str().unwrap().contains(secret));

    // Mark run completed so v2 retry imports legacy analysis lazily
    let mut complete_changes = Map::new();
    complete_changes.insert("status".to_string(), json!(RunStatus::COMPLETED));
    store.update_manifest(&run_id, complete_changes).unwrap();

    // Failed retry on v2 must preserve legacy report as current_analysis!
    let fail_attempt = json!({
        "attempt_id": format!("task-{}", new_run_id()),
        "started_at": "2026-01-01T00:00:00",
        "finished_at": "2026-01-01T00:00:01",
        "status": RunStatus::FAILED,
        "stage": "失败",
        "artifacts": {},
        "counts": {},
        "summary": "",
        "warnings": [],
        "error": "wrong model",
        "error_code": "LLM_MODEL"
    });
    let effective = store
        .update_analysis_attempt(&run_id, &fail_attempt, None)
        .unwrap();
    assert!(!effective);
    let m2 = store.read_manifest(&run_id).unwrap();
    assert_eq!(m2["schema_version"], json!(2));
    assert_eq!(m2["status"], json!(RunStatus::COMPLETED));
    assert!(m2["current_analysis"]["attempt_id"]
        .as_str()
        .unwrap()
        .starts_with("legacy-"));

    // Invalid PNG data URL in a new attempt -> warning + dead markdown link stripped!
    let mut bad_wc_warnings = Vec::new();
    let bad_attempt_id = format!("task-{}", new_run_id());
    let bad_arts = store
        .save_analysis(
            &run_id,
            &json!({
                "summary": "second version",
                "report_markdown": "# Title\n![词云](assets/word_cloud.png)\nBody",
                "word_cloud_image": "data:image/png;base64,bm90LWEtcG5n"
            }),
            Some(&mut bad_wc_warnings),
            Some(&bad_attempt_id),
        )
        .unwrap();
    assert_eq!(bad_wc_warnings.len(), 1);
    assert!(!bad_arts.contains_key("word_cloud_image"));
    let report2 = fs::read_to_string(&bad_arts["report_markdown"]).unwrap();
    assert!(!report2.contains("assets/word_cloud.png"));
    assert!(report2.contains("Body"));

    // List, prune, delete runs
    let run2 = new_run_id();
    let run3 = new_run_id();
    store.create_run(&run2, TaskKind::Crawl, &json!({})).unwrap();
    store.create_run(&run3, TaskKind::Crawl, &json!({})).unwrap();
    let all = store.list_runs(10);
    assert_eq!(all.len(), 3);

    let mut skip = HashSet::new();
    skip.insert(run_id.clone());
    let removed = store.prune_runs(1, &skip);
    assert!(store.run_dir(&run_id, false).is_ok(), "skipped run must survive");
    assert!(!removed.contains(&run_id));
    assert_eq!(sanitize_params(&json!({"secret": "x", "ok": 1})), json!({"ok": 1}));

    // Headless SVG word cloud persistence roundtrip
    let svg_run = new_run_id();
    store.create_run(&svg_run, TaskKind::Analyze, &json!({})).unwrap();
    let svg_data_url = format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD
            .encode(b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\"></svg>")
    );
    let mut svg_warnings = Vec::new();
    let svg_arts = store
        .save_analysis(
            &svg_run,
            &json!({
                "summary": "svg wordcloud run",
                "report_markdown": "# SVG\n![词云](assets/word_cloud.svg)",
                "word_cloud_image": svg_data_url
            }),
            Some(&mut svg_warnings),
            None,
        )
        .unwrap();
    assert!(svg_warnings.is_empty());
    assert!(svg_arts["word_cloud_image"].ends_with("word_cloud.svg"));
    assert!(PathBuf::from(&svg_arts["word_cloud_image"]).is_file());
    assert_eq!(
        store.load_analysis(&svg_run).unwrap()["word_cloud_image"].as_str(),
        Some(svg_arts["word_cloud_image"].as_str())
    );
}

#[tokio::test]
async fn test_dynamic_crawler_prompt_cancellation_during_blocked_opus_request() {
    let opus_started = Arc::new(Notify::new());
    let opus_gate = Arc::new(Notify::new());
    let started_c = opus_started.clone();
    let gate_c = opus_gate.clone();

    let server = start_mock_server(move |req| {
        let started = started_c.clone();
        let gate = gate_c.clone();
        async move {
            match req.path.as_str() {
                "/x/polymer/web-dynamic/v1/feed/space" => MockResponse::json(json!({
                    "code": 0,
                    "data": {
                        "items": [{
                            "id_str": "slow-img",
                            "type": "DYNAMIC_TYPE_DRAW",
                            "modules": {
                                "module_author": {"pub_ts": 200, "name": "UP"},
                                "module_dynamic": {
                                    "major": {
                                        "draw": {"items": [{"src": "https://example.test/img.jpg"}]}
                                    }
                                }
                            }
                        }],
                        "has_more": false,
                        "offset": ""
                    }
                })),
                "/opus/slow-img" => {
                    started.notify_one();
                    gate.notified().await;
                    MockResponse::html("<html></html>")
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let token = CancelToken::new();
    let crawler = DynamicCrawler::new(fast_api(&server.base_url))
        .with_cancel_token(token.clone());
    let t0 = Instant::now();
    let task = tokio::spawn(async move { crawler.crawl_dynamics(123, "", 1, 0, 0).await });
    opus_started.notified().await;
    token.cancel();
    let res = task.await.unwrap().unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "dynamic crawl must return promptly when cancelled during OPUS fetch"
    );
    assert_eq!(res.len(), 1);
    opus_gate.notify_waiters();
}

#[tokio::test]
async fn test_comment_crawler_resolves_dynamic_and_article_targets() {
    let server = start_mock_server(move |req| async move {
        match req.path.as_str() {
            "/x/polymer/web-dynamic/v1/detail" => MockResponse::json(json!({
                "code": 0,
                "data": {
                    "item": {
                        "basic": {
                            "comment_id_str": "88888",
                            "comment_type": 11
                        }
                    }
                }
            })),
            _ => MockResponse::status(404, "not found"),
        }
    })
    .await;

    let crawler = CommentCrawler::new(fast_api(&server.base_url));
    let resolved_dyn = crawler
        .resolve_target("https://t.bilibili.com/987654321012345678")
        .await
        .unwrap();
    assert_eq!(resolved_dyn.content_type, Some(ContentType::PHOTO_DYNAMIC));
    assert_eq!(resolved_dyn.oid, Some(88888));

    let resolved_art = crawler
        .resolve_target("https://www.bilibili.com/read/cv4567")
        .await
        .unwrap();
    assert_eq!(resolved_art.content_type, Some(ContentType::ARTICLE));
    assert_eq!(resolved_art.oid, Some(4567));
}

#[tokio::test]
async fn test_comment_crawler_pipelines_page_two_before_page_one_replies_finish() {
    let page2_reached = Arc::new(AtomicUsize::new(0));
    let page2_notify = Arc::new(Notify::new());
    let page2_reached_c = page2_reached.clone();
    let page2_notify_c = page2_notify.clone();

    // Sub-reply for Page 1's root 1 waits until Page 2 has ALREADY arrived!
    // If the crawler waited for Page 1 replies before fetching Page 2, this would deadlock/timeout.
    let server = start_mock_server(move |req| {
        let page2_reached = page2_reached_c.clone();
        let page2_notify = page2_notify_c.clone();
        async move {
            match req.path.as_str() {
                "/x/web-interface/nav" => MockResponse::json(sample_nav_json()),
                "/x/web-interface/view" => {
                    MockResponse::json(json!({"code": 0, "data": {"aid": 321, "title": "P", "owner": {"name": "U"}}}))
                }
                "/x/v2/reply/wbi/main" => {
                    let pn: usize = req.query.get("pn").and_then(|s| s.parse().ok()).unwrap_or(1);
                    if pn == 1 {
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": [make_reply_json(1, 1)],
                                "cursor": {"is_end": false, "next": 2}
                            }
                        }))
                    } else {
                        page2_reached.store(1, Ordering::SeqCst);
                        page2_notify.notify_waiters();
                        MockResponse::json(json!({
                            "code": 0,
                            "data": {
                                "replies": [make_reply_json(2, 0)],
                                "cursor": {"is_end": true, "next": 0}
                            }
                        }))
                    }
                }
                "/x/v2/reply/reply" => {
                    if page2_reached.load(Ordering::SeqCst) == 0 {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            page2_notify.notified(),
                        )
                        .await;
                    }
                    assert_eq!(
                        page2_reached.load(Ordering::SeqCst),
                        1,
                        "Page 2 must be fetched while Page 1 sub-reply is still in flight"
                    );
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {"replies": [make_reply_json(100, 0)], "cursor": {"is_end": true}}
                    }))
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let crawler = CommentCrawler::new(fast_api(&server.base_url));
    let comments = tokio::time::timeout(
        Duration::from_secs(3),
        crawler.crawl_comments("av321", true, 5, 3),
    )
    .await
    .expect("pipelined crawl must not deadlock")
    .unwrap();
    assert_eq!(comments.len(), 3);
    assert_eq!(comments[0].comment_id, 1);
    assert_eq!(comments[1].comment_id, 2);
    assert_eq!(comments[2].comment_id, 100);
}

#[tokio::test]
async fn test_wbi_failure_falls_back_to_legacy_comment_endpoint() {
    let legacy_hits = Arc::new(AtomicUsize::new(0));
    let legacy_c = legacy_hits.clone();

    let server = start_mock_server(move |req| {
        let legacy = legacy_c.clone();
        async move {
            match req.path.as_str() {
                "/x/web-interface/nav" => MockResponse::json(json!({"code": -101, "message": "nav failed"})),
                "/x/v2/reply/main" => {
                    legacy.fetch_add(1, Ordering::SeqCst);
                    MockResponse::json(json!({
                        "code": 0,
                        "data": {"replies": [make_reply_json(9, 0)], "cursor": {"is_end": true}}
                    }))
                }
                _ => MockResponse::status(404, "not found"),
            }
        }
    })
    .await;

    let api = fast_api(&server.base_url);
    let data = api.get_comments(123, 1, 3, 1, 0).await.unwrap();
    assert_eq!(data["data"]["replies"][0]["rpid"], json!(9));
    assert_eq!(legacy_hits.load(Ordering::SeqCst), 1);
}

#[test]
fn test_run_store_v2_direct_save_analysis_and_alias_refresh() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let run_id = new_run_id();
    store.create_run(&run_id, TaskKind::Analyze, &json!({})).unwrap();

    // Seed v2 run via first completed attempt
    let attempt1 = format!("task-{}", new_run_id());
    let arts1 = store
        .save_analysis(
            &run_id,
            &json!({"summary": "v1 summary", "report_markdown": "# v1"}),
            None,
            Some(&attempt1),
        )
        .unwrap();
    store
        .update_analysis_attempt(
            &run_id,
            &json!({
                "attempt_id": attempt1,
                "started_at": "2026-01-01T00:00:00",
                "finished_at": "2026-01-01T00:00:01",
                "status": RunStatus::COMPLETED,
                "stage": "分析完成",
                "artifacts": arts1,
                "counts": {},
                "summary": "v1 summary",
                "warnings": [],
                "error": Value::Null,
                "error_code": Value::Null
            }),
            None,
        )
        .unwrap();

    // Direct save_analysis (attempt_id=None) on a v2 run must create a new version & refresh aliases
    let arts2 = store
        .save_analysis(
            &run_id,
            &json!({"summary": "v2 direct summary", "report_markdown": "# v2"}),
            None,
            None,
        )
        .unwrap();
    assert_ne!(arts2["analysis_json"], arts1["analysis_json"]);
    assert_eq!(
        store.load_analysis(&run_id).unwrap()["summary"],
        json!("v2 direct summary")
    );
    let root_alias_report = fs::read_to_string(store.run_dir(&run_id, false).unwrap().join("report.md")).unwrap();
    assert_eq!(root_alias_report, "# v2");
}

#[test]
fn test_paths_writability_legacy_migration_and_dynamic_filter() {
    use bilibili_crawler_core::paths::{is_writable, migrate_legacy_output};

    let tmp = TempDir::new().unwrap();
    let legacy = tmp.path().join("legacy");
    let target = tmp.path().join("target");
    assert!(is_writable(&target));

    fs::create_dir_all(legacy.join("20260101-000000-deadbeef")).unwrap();
    fs::write(legacy.join("20260101-000000-deadbeef/manifest.json"), "{}").unwrap();
    fs::create_dir_all(target.join("20260101-000000-existing")).unwrap();
    fs::write(
        target.join("20260101-000000-existing/manifest.json"),
        "{\"keep\":true}",
    )
    .unwrap();
    fs::create_dir_all(legacy.join("20260101-000000-existing")).unwrap();
    fs::write(
        legacy.join("20260101-000000-existing/manifest.json"),
        "{\"keep\":false}",
    )
    .unwrap();

    migrate_legacy_output(&legacy, &target);
    assert!(target.join("20260101-000000-deadbeef/manifest.json").is_file());
    assert_eq!(
        fs::read_to_string(target.join("20260101-000000-existing/manifest.json")).unwrap(),
        "{\"keep\":true}"
    );

    let filtered = DataProcessor::filter_dynamics(
        &[
            Dynamic {
                dynamic_id: "1".to_string(),
                content: "Hello Rust".to_string(),
                ..Default::default()
            },
            Dynamic {
                dynamic_id: "2".to_string(),
                content: "Python".to_string(),
                ..Default::default()
            },
        ],
        "rust",
    );
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].dynamic_id, "1");
}

#[test]
fn test_source_checkout_accepts_rust_workspace_and_legacy_python() {
    use bilibili_crawler_core::paths::is_source_checkout;

    let tmp = TempDir::new().unwrap();

    // Pure Rust workspace checkout (zero Python files)
    let rust_repo = tmp.path().join("rust-repo");
    fs::create_dir_all(rust_repo.join("crates/core")).unwrap();
    fs::create_dir_all(rust_repo.join("desktop/src-tauri")).unwrap();
    fs::write(rust_repo.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(rust_repo.join("crates/core/Cargo.toml"), "[package]\n").unwrap();
    fs::write(rust_repo.join("desktop/src-tauri/Cargo.toml"), "[package]\n").unwrap();
    assert!(is_source_checkout(&rust_repo));

    // Legacy Python checkout
    let py_repo = tmp.path().join("py-repo");
    fs::create_dir_all(py_repo.join("desktop/src-tauri")).unwrap();
    fs::create_dir_all(py_repo.join("backend")).unwrap();
    fs::write(py_repo.join("pyproject.toml"), "").unwrap();
    fs::write(py_repo.join("desktop/src-tauri/Cargo.toml"), "").unwrap();
    fs::write(py_repo.join("backend/agent.py"), "").unwrap();
    assert!(is_source_checkout(&py_repo));

    // Installed directory without checkout markers
    let installed = tmp.path().join("installed");
    fs::create_dir_all(&installed).unwrap();
    assert!(!is_source_checkout(&installed));
}

#[test]
fn test_run_store_rejects_nonexistent_artifact_traversal_and_sorts_runs_deterministically() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let run_id = new_run_id();
    store.create_run(&run_id, TaskKind::Analyze, &json!({})).unwrap();

    // Relative traversal pointing to a non-existent outside file must fail with INVALID_INPUT (not NOT_FOUND)
    let bad_rel_manifest = json!({
        "schema_version": 2,
        "current_analysis": {
            "artifacts": {
                "analysis_json": "../../outside-nonexistent.json"
            }
        }
    });
    assert_eq!(
        store
            .artifacts(&run_id, Some(&bad_rel_manifest))
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );

    // Absolute path outside run_dir pointing to a non-existent file must also fail with INVALID_INPUT
    let outside_abs = tmp
        .path()
        .join("outside-does-not-exist.json")
        .to_string_lossy()
        .to_string();
    let bad_abs_manifest = json!({
        "schema_version": 2,
        "current_analysis": {
            "artifacts": {
                "analysis_json": outside_abs
            }
        }
    });
    assert_eq!(
        store
            .artifacts(&run_id, Some(&bad_abs_manifest))
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );

    // Valid in-bounds relative path that is missing must still fail with NOT_FOUND
    let missing_in_bounds = json!({
        "schema_version": 2,
        "current_analysis": {
            "artifacts": {
                "analysis_json": "analysis-attempts/task-20260101-000000-deadbeef/analysis.json"
            }
        }
    });
    assert_eq!(
        store
            .artifacts(&run_id, Some(&missing_in_bounds))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    // Deterministic newest-first ordering by precomputed (created_at, run_id)
    let r_old = "20250101-000000-00000001";
    let r_mid = "20260101-000000-00000002";
    let r_new = "20260601-000000-00000003";
    for (rid, ts) in [
        (r_old, "2025-01-01 00:00:00.000000"),
        (r_mid, "2026-01-01 00:00:00.000000"),
        (r_new, "2026-06-01 00:00:00.000000"),
    ] {
        store.create_run(rid, TaskKind::Crawl, &json!({})).unwrap();
        let mut ch = Map::new();
        ch.insert("created_at".to_string(), json!(ts));
        store.update_manifest(rid, ch).unwrap();
    }
    let ordered = store.list_runs(10);
    let idx_new = ordered.iter().position(|r| r == r_new).unwrap();
    let idx_mid = ordered.iter().position(|r| r == r_mid).unwrap();
    let idx_old = ordered.iter().position(|r| r == r_old).unwrap();
    assert!(idx_new < idx_mid && idx_mid < idx_old);
}
