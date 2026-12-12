//! End-to-end desktop RPC verification for Douyin analysis/export and Tauri security boundaries.

use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bilibili_crawler_core::comment_crawler::CancelToken as CrawlCancelToken;
use bilibili_crawler_core::douyin::{
    parse_douyin_comments_json, parse_douyin_replies_json, parse_douyin_video_detail_json,
    CommentPageRequest, DouyinFuture, DouyinPage, DouyinTransport, DouyinVideo, ReplyPageRequest,
};
use bilibili_crawler_core::platform::CrawlTarget;
use bilibili_crawler_core::RunStore;
use bilibili_crawler_service::DouyinCommentCrawlerBackend;
use bilibilicrawler_desktop::backend::{DesktopBackend, EventSink};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

const ID_A: &str = "7401234567890123456";
const ID_B: &str = "7401234567890123457";
const VIDEO_ID: &str = "7409876543210987654";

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

    async fn wait_for<F>(&self, after: usize, label: &str, pred: F) -> Value
    where
        F: Fn(&Value) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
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
                panic!("timed out waiting for {label}");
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
}

impl EventSink for RecordingSink {
    fn emit(&self, payload: Value) {
        self.frames.lock().unwrap().push(payload);
        self.notify.notify_waiters();
    }
}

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
struct RawDouyinDesktopTransport;

impl DouyinTransport for RawDouyinDesktopTransport {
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
                        "desc": "桌面端端到端抖音分析视频",
                        "create_time": 1735660800,
                        "author": {{ "nickname": "桌面抖音作者" }}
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
                    "comments": [
                        {{
                            "cid": {ID_A},
                            "aweme_id": {aweme_id},
                            "reply_id": 0,
                            "text": "桌面端抖音主评论",
                            "digg_count": 30,
                            "reply_comment_total": 1,
                            "create_time": 1735660800,
                            "ip_label": "上海",
                            "user": {{ "uid": "201", "nickname": "桌面用户甲" }}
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
                            "text": "桌面端抖音子评论",
                            "digg_count": 12,
                            "reply_comment_total": 0,
                            "create_time": 1735660860,
                            "ip_label": "北京",
                            "user": {{ "uid": "202", "nickname": "桌面用户乙" }}
                        }}
                    ]
                }}"#
            );
            parse_douyin_replies_json(&raw, &aweme_id, &root_cid)
        })
    }
}

#[tokio::test]
async fn desktop_rpc_douyin_analysis_latest_meta_platform_and_markdown_export() {
    let dir = TempDir::new().unwrap();
    let store = RunStore::new(Some(dir.path().join("runs"))).unwrap();
    let sink = RecordingSink::new();

    let llm_handler: RouteHandler = Arc::new(|method, target, _body| {
        let is_chat = method == "POST" && target.ends_with("/chat/completions");
        Box::pin(async move {
            if is_chat {
                let llm_json = json!({
                    "summary": "桌面端抖音分析测试总结。",
                    "sentiment_counts": [
                        {"name": "正向", "value": 2},
                        {"name": "中性", "value": 0},
                        {"name": "负向", "value": 0}
                    ],
                    "topic_counts": [{"name": "内容", "value": 2}],
                    "word_counts": [{"name": "桌面", "value": 3}],
                    "insights": ["评论区正向反馈集中"],
                    "risk_points": [],
                    "notable_quotes": ["桌面端抖音主评论"],
                    "deep_analysis": {
                        "sociology": "互动良性。",
                        "psychology": "认同感明显。",
                        "philosophy": "简洁即传播。"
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

    let douyin_backend = Arc::new(
        DouyinCommentCrawlerBackend::new(RawDouyinDesktopTransport).with_page_delay(Duration::ZERO),
    );
    let backend = DesktopBackend::builder(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        tokio::runtime::Handle::current(),
    )
    .store(store)
    .douyin_backend(douyin_backend)
    .emit_ready_on_first_request(false)
    .build()
    .unwrap();

    // 1. Crawl Douyin comments via DesktopBackend using `platform: "auto"` + `av123` trap param.
    let after_crawl = sink.len();
    backend
        .dispatch(json!({
            "id": "dy-crawl",
            "method": "comments.start",
            "params": {
                "input": format!("https://www.douyin.com/video/{VIDEO_ID}?tag=av123"),
                "platform": "auto",
                "max_pages": 3,
                "include_replies": true,
                "sort_mode": 0
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("dy-crawl").await["ok"], true);
    sink.wait_idle(after_crawl, "comments").await;

    let fin_crawl = sink.frames()[after_crawl..]
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "comments")
        .unwrap()
        .clone();
    assert_eq!(fin_crawl["platform"], "douyin");
    assert_eq!(fin_crawl["count"], 2);

    // 2. Analyze via real DefaultAnalysisBackend requesting only `level_distribution`.
    let after_an = sink.len();
    backend
        .dispatch(json!({
            "id": "dy-an",
            "method": "analysis.start",
            "params": {
                "source": "comments",
                "strategy": "full",
                "chart_keys": ["level_distribution"],
                "llm_config": {
                    "api_key": "sk-desktop-douyin-test",
                    "model": "mock-gpt",
                    "base_url": format!("{}/v1", llm_server.addr)
                }
            }
        }))
        .unwrap();
    assert_eq!(sink.wait_response("dy-an").await["ok"], true);
    sink.wait_idle(after_an, "analysis").await;

    let fin_an = sink.frames()[after_an..]
        .iter()
        .find(|f| f["event"] == "finished" && f["mode"] == "analysis")
        .unwrap()
        .clone();
    assert_eq!(fin_an["result"]["meta"]["platform"], "douyin");
    let fin_keys = fin_an["result"]["meta"]["chart_keys"].as_array().unwrap();
    assert!(!fin_keys.contains(&json!("level_distribution")));
    assert_eq!(fin_an["result"]["user_level_counts"], json!([]));

    // 3. `analysis.latest` matches `meta.platform == "douyin"` and stripped `level_distribution`.
    backend
        .dispatch(json!({"id": "dy-latest", "method": "analysis.latest", "params": {}}))
        .unwrap();
    let latest_resp = sink.wait_response("dy-latest").await;
    assert_eq!(latest_resp["ok"], true);
    assert_eq!(latest_resp["result"]["meta"]["platform"], "douyin");
    assert!(!latest_resp["result"]["meta"]["chart_keys"]
        .as_array()
        .unwrap()
        .contains(&json!("level_distribution")));

    // 4. `analysis.export` Markdown emits Douyin-neutral headings & zero Bilibili wording.
    let report_path = dir.path().join("douyin_analysis_report.md");
    backend
        .dispatch(json!({
            "id": "dy-exp-md",
            "method": "analysis.export",
            "params": {
                "format": "markdown",
                "path": report_path.to_string_lossy()
            }
        }))
        .unwrap();
    let exp_resp = sink.wait_response("dy-exp-md").await;
    assert_eq!(exp_resp["ok"], true);

    let report_md = fs::read_to_string(&report_path).unwrap();
    assert!(report_md.contains("桌面端端到端抖音分析视频"));
    assert!(report_md.contains("- 作者：桌面抖音作者"));
    assert!(!report_md.contains("## 等级分布"));
    for forbidden in ["B 站", "B站", "Bilibili", "UP 主", "UP主", "BILIBILI_COOKIE"] {
        assert!(
            !report_md.contains(forbidden),
            "exported Douyin report must not contain {forbidden:?}:\n{report_md}"
        );
    }
}

#[test]
fn tauri_security_boundaries_and_webview2_bridge_contracts() {
    // 1. tauri.conf.json: withGlobalTauri == false, main window labeled "main".
    let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    assert_eq!(conf["app"]["withGlobalTauri"], json!(false));
    let windows = conf["app"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["label"], json!("main"));

    // 2. capabilities/default.json: scoped strictly to ["main"].
    let cap: Value = serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    assert_eq!(cap["windows"], json!(["main"]));

    // 3. src/main.rs: all 9 #[tauri::command] handlers check ensure_main_window,
    //    TauriEventSink emits only to "main", and on_window_event separates "main" vs "douyin-session".
    let main_rs = include_str!("../src/main.rs");
    let command_count = main_rs.matches("#[tauri::command]").count();
    assert_eq!(command_count, 9, "expected exact 9 Tauri commands");

    // Every #[tauri::command] block before the next fn/mod must check ensure_main_window(&window)?
    for (idx, chunk) in main_rs.split("#[tauri::command]").skip(1).enumerate() {
        let body_head: String = chunk.lines().take(12).collect::<Vec<_>>().join("\n");
        assert!(
            body_head.contains("ensure_main_window(&window)?;"),
            "command #{idx} missing ensure_main_window(&window)? check:\n{body_head}"
        );
    }
    assert!(main_rs.contains(r#"self.app.emit_to("main", "sidecar-event", payload)"#));
    assert!(main_rs.contains(r#""main" =>"#));
    assert!(main_rs.contains(r#""douyin-session" =>"#));
    assert!(main_rs.contains(r#"if window.label() == "douyin-session""#));

    // 4. src/douyin/window.rs: exact navigation lock, Deny new window, false on_download.
    let window_rs = include_str!("../src/douyin/window.rs");
    assert!(window_rs.contains(".on_navigation(is_allowed_douyin_nav_url)"));
    assert!(window_rs.contains("NewWindowResponse::Deny"));
    assert!(window_rs.contains(".on_download(|_webview, _event| false)"));

    // 5. src/douyin/bridge.rs: raw resp.text(), eval + eval_with_callback, no JSON.parse/postMessage/loopback HTTP.
    let bridge_rs = include_str!("../src/douyin/bridge.rs");
    let bridge_prod = bridge_rs.split("#[cfg(test)]").next().unwrap();
    assert!(bridge_prod.contains("win.eval("));
    assert!(bridge_prod.contains("win.eval_with_callback("));
    assert!(!bridge_prod.contains("TcpListener"));
    assert!(!bridge_prod.contains("127.0.0.1"));

    let start_js = bilibilicrawler_desktop::douyin::bridge::build_fetch_start_script(
        "sec-req-1",
        "/aweme/v1/web/comment/list/?aweme_id=7401234567890123456",
    )
    .unwrap();
    let poll_js =
        bilibilicrawler_desktop::douyin::bridge::build_fetch_poll_script("sec-req-1").unwrap();
    let cleanup_js =
        bilibilicrawler_desktop::douyin::bridge::build_fetch_cleanup_script("sec-req-1").unwrap();
    let probe_js = bilibilicrawler_desktop::douyin::bridge::build_status_probe_script();

    assert!(start_js.contains("await resp.text()"));
    for js in [&start_js, &poll_js, &cleanup_js, &probe_js.to_string()] {
        assert!(!js.contains("JSON.parse"), "generated JS must never call JSON.parse: {js}");
        assert!(
            !js.contains("postMessage"),
            "generated JS must never call postMessage: {js}"
        );
        assert!(
            !js.contains("127.0.0.1"),
            "generated JS must never use loopback HTTP: {js}"
        );
    }
}
