//! Comprehensive unit + real subprocess E2E tests for `bilibili-crawler` CLI and stdio MCP server.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bilibili_crawler_cli::mcp::serve_stdio;
use bilibili_crawler_core::comment_crawler::{
    CancelToken as CrawlCancelToken, ProgressCallback as CrawlProgressCallback,
};
use bilibili_crawler_core::models::{
    Comment, RunStatus, TargetInfo, TaskKind, UNTRUSTED_CLOSE, UNTRUSTED_OPEN,
};
use bilibili_crawler_core::platform::{CommentEncoding, Platform};
use bilibili_crawler_core::run_store::RunStore;
use bilibili_crawler_core::LlmCredentials;
use bilibili_crawler_service::{
    AgentService, CommentCrawlerBackend, CrawlBackendOutput,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command as AsyncCommand;
use tokio::sync::Notify;

const DOCTOR_KEY: &str = "sk-doctor-canary-123456789";
const MCP_KEY: &str = "sk-mcp-stdio-canary-777888999";
const COOKIE_SESSDATA: &str = "cli-cookie-sessdata-canary-0123456789";
const COMMENT_CANARY: &str = "这条评论正文绝不能出现在MCP工具返回值里-canary-42";
const PRIVATE_ERROR_BODY: &str = "private-upstream-error-body-do-not-echo";

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_bilibili-crawler")
}

/// Build an isolated environment stripped of ambient `BILIBILI_*` variables.
fn clean_env() -> HashMap<String, String> {
    std::env::vars()
        .filter(|(k, _)| !k.starts_with("BILIBILI_"))
        .collect()
}

// =========================================================================
//  Minimal Local Mock HTTP Server (Bilibili API + OpenAI LLM API)
// =========================================================================

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

type RouteHandler = Arc<
    dyn Fn(RecordedHttpRequest) -> Pin<Box<dyn Future<Output = (u16, Vec<(String, String)>, String)> + Send>>
        + Send
        + Sync,
>;

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    _task: tokio::task::JoinHandle<()>,
}

async fn spawn_mock_server(handler: RouteHandler) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs_clone = Arc::clone(&requests);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            let reqs_clone = Arc::clone(&reqs_clone);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_length = 0usize;

                loop {
                    let Ok(n) = socket.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let header_text = String::from_utf8_lossy(&buf[..pos]);
                            for line in header_text.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_length {
                            break;
                        }
                    }
                }

                let Some(end) = header_end else {
                    return;
                };
                let header_text = String::from_utf8_lossy(&buf[..end - 4]);
                let mut lines = header_text.lines();
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let body = String::from_utf8_lossy(&buf[end..end + content_length]).to_string();
                let recorded = RecordedHttpRequest {
                    method,
                    path,
                    headers,
                    body,
                };
                reqs_clone.lock().unwrap().push(recorded.clone());

                let (status, extra_headers, resp_body) = handler(recorded).await;
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    _ => "Error",
                };
                let mut response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp_body.len()
                );
                for (k, v) in extra_headers {
                    response.push_str(&format!("{k}: {v}\r\n"));
                }
                response.push_str("\r\n");
                response.push_str(&resp_body);
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    MockServer {
        base_url,
        requests,
        _task: task,
    }
}

fn bilibili_and_llm_handler() -> RouteHandler {
    Arc::new(move |req: RecordedHttpRequest| {
        Box::pin(async move {
            let path = req.path.split('?').next().unwrap_or(&req.path);
            if path == "/x/web-interface/view" {
                return (
                    200,
                    vec![],
                    json!({
                        "code": 0,
                        "data": {
                            "bvid": "BV1xx411c7mD",
                            "aid": 54321,
                            "title": "CLI与MCP端到端测试视频",
                            "owner": { "name": "测试UP主" },
                            "pubdate": 1_735_660_800
                        }
                    })
                    .to_string(),
                );
            }
            if path == "/x/web-interface/nav" {
                return (
                    200,
                    vec![],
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
            if path == "/x/v2/reply/wbi/main" || path == "/x/v2/reply/main" {
                let cookie = req.headers.get("cookie").map(String::as_str).unwrap_or("");
                let authenticated = cookie.contains("SESSDATA=");
                let loc = if authenticated {
                    json!({ "location": "IP属地：上海" })
                } else {
                    json!({})
                };
                return (
                    200,
                    vec![],
                    json!({
                        "code": 0,
                        "data": {
                            "cursor": { "is_end": true, "next": 0 },
                            "replies": [
                                {
                                    "rpid": 1001,
                                    "member": { "uname": "观众甲", "mid": 11, "level_info": { "current_level": 5 } },
                                    "content": { "message": COMMENT_CANARY },
                                    "like": 42,
                                    "rcount": 0,
                                    "ctime": 1_735_660_800,
                                    "reply_control": loc
                                },
                                {
                                    "rpid": 1002,
                                    "member": { "uname": "观众乙", "mid": 12, "level_info": { "current_level": 4 } },
                                    "content": { "message": "讲解非常清晰，支持UP主！" },
                                    "like": 15,
                                    "rcount": 0,
                                    "ctime": 1_735_660_900,
                                    "reply_control": loc
                                }
                            ]
                        }
                    })
                    .to_string(),
                );
            }
            if path == "/v1/chat/completions" {
                let parsed: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
                let model = parsed
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("mock-model");
                if model == "bad-model" {
                    return (
                        401,
                        vec![],
                        json!({
                            "error": {
                                "message": format!("{MCP_KEY} {PRIVATE_ERROR_BODY}"),
                                "code": "invalid_api_key"
                            }
                        })
                        .to_string(),
                    );
                }
                let echo = req
                    .headers
                    .get("authorization")
                    .map(|s| s.trim_start_matches("Bearer ").to_string())
                    .unwrap_or_default();
                let mut custom_results = serde_json::Map::new();
                // Populate any custom_xxxxxx id mentioned in prompt.
                let prompt_str = req.body.as_str();
                if let Some(pos) = prompt_str.find("custom_") {
                    let candidate = &prompt_str[pos..];
                    if candidate.len() >= 13 {
                        let id = &candidate[..13];
                        if id.starts_with("custom_") {
                            custom_results.insert(
                                id.to_string(),
                                Value::String("自定义视角分析：讨论围绕清晰度正向扩散。".to_string()),
                            );
                        }
                    }
                }
                let mut llm_json = json!({
                    "summary": format!("中文舆情总结：观众高度认可视频讲解清晰度。 {echo}"),
                    "sentiment_counts": [
                        {"name": "正向", "value": 2},
                        {"name": "中性", "value": 0},
                        {"name": "负向", "value": 0}
                    ],
                    "topic_counts": [{"name": "视频质量", "value": 2}],
                    "word_counts": [
                        {"name": "清晰", "value": 10},
                        {"name": "支持", "value": 8},
                        {"name": "质量", "value": 6}
                    ],
                    "insights": ["评论整体偏正向"],
                    "risk_points": [],
                    "notable_quotes": [COMMENT_CANARY],
                    "deep_analysis": {
                        "sociology": "知识社区良性互动。",
                        "psychology": "清晰表达增强信任。",
                        "philosophy": "理性交流是核心。"
                    }
                });
                if !custom_results.is_empty() {
                    llm_json["custom_results"] = Value::Object(custom_results);
                }
                return (
                    200,
                    vec![],
                    json!({
                        "choices": [{
                            "message": { "content": llm_json.to_string() }
                        }]
                    })
                    .to_string(),
                );
            }
            (404, vec![], json!({"error": "not found"}).to_string())
        })
    })
}

fn assert_no_secret_in_dir(dir: &Path, secret: &str) {
    if !dir.exists() {
        return;
    }
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_no_secret_in_dir(&path, secret);
        } else if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains(secret),
                "secret leaked in file {}",
                path.display()
            );
        }
    }
}

async fn run_bin(args: &[&str], env: &HashMap<String, String>) -> std::process::Output {
    let mut cmd = AsyncCommand::new(bin_path());
    cmd.args(args)
        .env_clear()
        .envs(env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.output().await.expect("spawn bilibili-crawler binary")
}

// =========================================================================
//  1. CLI `--version`, `--help`, and Usage Errors
// =========================================================================

#[tokio::test]
async fn cli_version_help_and_usage_exit_codes() {
    let env = clean_env();

    let ver = run_bin(&["--version"], &env).await;
    assert_eq!(ver.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(ver.stdout).unwrap().trim(),
        "bilibili-crawler 4.1.0"
    );

    for help_args in [
        &["--help"][..],
        &["-h"][..],
        &["doctor", "--help"][..],
        &["crawl-and-analyze", "-h"][..],
        &["mcp", "--help"][..],
    ] {
        let out = run_bin(help_args, &env).await;
        assert_eq!(out.status.code(), Some(0), "args={help_args:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("bilibili-crawler"), "args={help_args:?}");
    }

    for bad_args in [
        &[][..],
        &["nonexistent-cmd"][..],
        &["crawl-comments"][..],
        &["analyze-run", "20260101-000000-abcdef01", "--strategy", "invalid"][..],
    ] {
        let out = run_bin(bad_args, &env).await;
        assert_eq!(out.status.code(), Some(2), "args={bad_args:?}");
        assert!(out.stdout.is_empty(), "usage error must keep stdout empty");
        assert!(!out.stderr.is_empty());
    }
}

// =========================================================================
//  2. CLI `doctor` (Read-Only, ASCII-Safe JSON, Short Keys, Invalid Timeouts, Mock /models)
// =========================================================================

#[tokio::test]
async fn cli_doctor_offline_read_only_and_mock_provider_checks() {
    let tmp = TempDir::new().unwrap();
    let profile = tmp.path().join("credentials.json");
    let ui = tmp.path().join("ui.json");
    let runs_dir = tmp.path().join("must-not-be-created-runs");

    std::fs::write(&profile, json!({"api_key": DOCTOR_KEY}).to_string()).unwrap();
    std::fs::write(
        &ui,
        json!({"llm_base_url": "https://provider.invalid/v1", "llm_model": "中文模型"}).to_string(),
    )
    .unwrap();

    let mut env = clean_env();
    env.insert(
        "BILIBILI_AGENT_CREDENTIALS".to_string(),
        profile.to_string_lossy().to_string(),
    );
    env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        runs_dir.to_string_lossy().to_string(),
    );

    // 2a. Default offline doctor: pure ASCII JSON, zero directory creation, zero secret leaks.
    let before_profile = std::fs::read(&profile).unwrap();
    let before_ui = std::fs::read(&ui).unwrap();

    let out = run_bin(&["doctor"], &env).await;
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout_raw = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        stdout_raw.is_ascii(),
        "doctor stdout must be ASCII-safe (\\uXXXX escaped): {stdout_raw}"
    );
    assert!(!stdout_raw.contains(DOCTOR_KEY));
    assert!(!String::from_utf8_lossy(&out.stderr).contains(DOCTOR_KEY));
    assert!(
        !runs_dir.exists(),
        "doctor must NEVER create runs directory!"
    );
    assert_eq!(std::fs::read(&profile).unwrap(), before_profile);
    assert_eq!(std::fs::read(&ui).unwrap(), before_ui);

    let payload: Value = serde_json::from_str(&stdout_raw).unwrap();
    assert_eq!(payload["ok"], json!(true));
    assert_eq!(payload["version"], json!("4.1.0"));
    assert_eq!(payload["profile"]["model"], json!("中文模型"));
    assert_eq!(payload["profile"]["base_url"], json!("https://provider.invalid/v1"));
    assert_eq!(payload["profile"]["credential_source"], json!("explicit_file"));
    assert_eq!(payload["profile"]["field_sources"]["model"], json!("ui_file"));
    assert_eq!(payload["provider"], json!({"checked": false}));
    assert_eq!(payload["runs"]["check"], json!("permissions_only"));
    assert_eq!(payload["mcp"]["installed"], json!(true));
    assert_eq!(payload["mcp"]["version"], json!("4.1.0"));
    assert_eq!(payload["bilibili_login"]["configured"], json!(false));

    // 2b. Invalid timeout values rejected without hitting network.
    for bad_timeout in ["0", "-1", "61", "nan", "inf"] {
        let out = run_bin(&["doctor", "--check-provider", "--timeout", bad_timeout], &env).await;
        assert_eq!(out.status.code(), Some(1), "timeout={bad_timeout}");
        let raw = String::from_utf8(out.stdout).unwrap();
        assert!(raw.is_ascii());
        let val: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(val["ok"], json!(false));
        assert_eq!(val["error_code"], json!("INVALID_INPUT"));
    }

    // 2c. Short API key ("ok") masked in string values without mutating `"ok": true` JSON key.
    std::fs::write(&profile, json!({"api_key": "ok"}).to_string()).unwrap();
    std::fs::write(&ui, json!({"llm_model": "model-ok"}).to_string()).unwrap();
    let short_out = run_bin(&["doctor"], &env).await;
    assert_eq!(short_out.status.code(), Some(0));
    let short_val: Value = serde_json::from_slice(&short_out.stdout).unwrap();
    assert_eq!(short_val["ok"], json!(true));
    assert_eq!(short_val["profile"]["model"], json!("model-***"));

    // 2d. Non-directory runs override -> writable_hint=false, exit 1, file untouched.
    let mut bad_runs_env = env.clone();
    bad_runs_env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        profile.to_string_lossy().to_string(),
    );
    let non_dir_out = run_bin(&["doctor"], &bad_runs_env).await;
    assert_eq!(non_dir_out.status.code(), Some(1));
    let non_dir_val: Value = serde_json::from_slice(&non_dir_out.stdout).unwrap();
    assert_eq!(non_dir_val["runs"]["writable_hint"], json!(false));

    // 2e. Corrupted ui.json echoing secret key -> CONFIG_INVALID, zero leak.
    std::fs::write(&profile, json!({"api_key": DOCTOR_KEY}).to_string()).unwrap();
    std::fs::write(&ui, format!("{{\"secret\":\"{DOCTOR_KEY}")).unwrap();
    let corrupt_out = run_bin(&["doctor"], &env).await;
    assert_eq!(corrupt_out.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&corrupt_out.stdout).contains(DOCTOR_KEY));
    assert!(!String::from_utf8_lossy(&corrupt_out.stderr).contains(DOCTOR_KEY));
    let corrupt_val: Value = serde_json::from_slice(&corrupt_out.stdout).unwrap();
    assert_eq!(corrupt_val["profile"]["error_code"], json!("CONFIG_INVALID"));

    // 2f. Unencodable Chinese API key rejected BEFORE provider request.
    let bad_key = "中文错误密钥测试";
    std::fs::write(&profile, json!({"api_key": bad_key}).to_string()).unwrap();
    std::fs::write(
        &ui,
        json!({"llm_base_url": "http://127.0.0.1:1/v1", "llm_model": "m"}).to_string(),
    )
    .unwrap();
    let unenc = run_bin(&["doctor", "--check-provider"], &env).await;
    assert_eq!(unenc.status.code(), Some(1));
    let unenc_val: Value = serde_json::from_slice(&unenc.stdout).unwrap();
    assert_eq!(unenc_val["profile"]["error_code"], json!("CONFIG_INVALID"));
    assert!(!serde_json::to_string(&unenc_val).unwrap().contains(bad_key));

    // 2g. Opt-in GET /models probe across 200, 401, 302 (no redirect!), 404; never echoes body/key.
    std::fs::write(&profile, json!({"api_key": DOCTOR_KEY}).to_string()).unwrap();
    let status_holder = Arc::new(Mutex::new(200u16));
    let status_for_srv = Arc::clone(&status_holder);
    let models_server = spawn_mock_server(Arc::new(move |_req| {
        let code = *status_for_srv.lock().unwrap();
        Box::pin(async move {
            (
                code,
                vec![(
                    "Location".to_string(),
                    "/redirect-should-never-be-followed".to_string(),
                )],
                DOCTOR_KEY.to_string(),
            )
        })
    }))
    .await;

    std::fs::write(
        &ui,
        json!({
            "llm_base_url": format!("{}/v1", models_server.base_url),
            "llm_model": "local-model"
        })
        .to_string(),
    )
    .unwrap();

    for (code, expected_err) in [
        (200u16, None),
        (401, Some("PROVIDER_AUTH")),
        (302, Some("PROVIDER_REDIRECT")),
        (404, Some("PROVIDER_HTTP")),
    ] {
        *status_holder.lock().unwrap() = code;
        let res = run_bin(&["doctor", "--check-provider", "--timeout", "2"], &env).await;
        assert_eq!(res.status.code(), Some(if code == 200 { 0 } else { 1 }));
        assert!(!String::from_utf8_lossy(&res.stdout).contains(DOCTOR_KEY));
        assert!(!String::from_utf8_lossy(&res.stderr).contains(DOCTOR_KEY));
        let val: Value = serde_json::from_slice(&res.stdout).unwrap();
        assert_eq!(val["provider"]["error_code"].as_str(), expected_err);
    }

    let seen = models_server.requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 4);
    for req in &seen {
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/v1/models");
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some(format!("Bearer {DOCTOR_KEY}").as_str())
        );
    }
}

// =========================================================================
//  3. Real Subprocess CLI: list-runs, crawl-comments, analyze-run, crawl-and-analyze, status
// =========================================================================

#[tokio::test]
async fn cli_subprocess_crawl_analyze_status_and_recovery_e2e() {
    let tmp = TempDir::new().unwrap();
    let runs_dir = tmp.path().join("cli-runs");
    let server = spawn_mock_server(bilibili_and_llm_handler()).await;

    let mut env = clean_env();
    env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        runs_dir.to_string_lossy().to_string(),
    );
    env.insert("BILIBILI_API_BASE_URL".to_string(), server.base_url.clone());
    env.insert("BILIBILI_LLM_API_KEY".to_string(), MCP_KEY.to_string());
    env.insert(
        "BILIBILI_LLM_BASE_URL".to_string(),
        format!("{}/v1", server.base_url),
    );
    env.insert("BILIBILI_LLM_MODEL".to_string(), "mock-model".to_string());

    // 3a. Empty list-runs.
    let empty_list = run_bin(&["list-runs"], &env).await;
    assert_eq!(empty_list.status.code(), Some(0));
    let list_val: Value = serde_json::from_slice(&empty_list.stdout).unwrap();
    assert_eq!(list_val["runs"], json!([]));
    assert!(list_val["root"].as_str().is_some_and(|s| !s.is_empty()));

    // 3b. crawl-comments with explicit --cookie (must scrub cookie from stdout/stderr).
    let cookie_arg = format!("SESSDATA={COOKIE_SESSDATA}; bili_jct=jct-canary-0123456789");
    let crawl = run_bin(
        &[
            "crawl-comments",
            "BV1xx411c7mD",
            "--max-pages",
            "1",
            "--no-replies",
            "--cookie",
            &cookie_arg,
        ],
        &env,
    )
    .await;
    assert_eq!(
        crawl.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&crawl.stderr)
    );
    let crawl_stdout = String::from_utf8(crawl.stdout).unwrap();
    let crawl_stderr = String::from_utf8(crawl.stderr).unwrap();
    assert!(!crawl_stdout.contains(COOKIE_SESSDATA));
    assert!(!crawl_stderr.contains(COOKIE_SESSDATA));
    assert!(
        crawl_stderr.contains('%'),
        "progress lines must be emitted to stderr: {crawl_stderr}"
    );
    let crawl_val: Value = serde_json::from_str(&crawl_stdout).unwrap();
    assert_eq!(crawl_val["status"], json!("completed"));
    assert_eq!(crawl_val["done"], json!(true));
    assert_eq!(crawl_val["counts"]["comments"], json!(2));
    let run_id = crawl_val["run_id"].as_str().unwrap().to_string();
    assert!(Path::new(crawl_val["artifacts"]["comments_json"].as_str().unwrap()).is_file());
    assert!(Path::new(crawl_val["artifacts"]["comments_csv"].as_str().unwrap()).is_file());

    // 3c. status --run-id returns persisted snapshot.
    let status = run_bin(&["status", "--run-id", &run_id], &env).await;
    assert_eq!(status.status.code(), Some(0));
    let status_val: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status_val["run_id"], json!(run_id));
    assert_eq!(status_val["status"], json!("completed"));

    // 3d. list-runs now lists run_id.
    let list_after = run_bin(&["list-runs"], &env).await;
    assert_eq!(list_after.status.code(), Some(0));
    let list_after_val: Value = serde_json::from_slice(&list_after.stdout).unwrap();
    assert_eq!(list_after_val["runs"], json!([run_id]));

    // 3e. Malformed --custom-module exits 1 with INVALID_INPUT JSON.
    let bad_mod = run_bin(
        &["analyze-run", &run_id, "--custom-module", "只有标题没有等号"],
        &env,
    )
    .await;
    assert_eq!(bad_mod.status.code(), Some(1));
    let bad_mod_val: Value = serde_json::from_slice(&bad_mod.stdout).unwrap();
    assert_eq!(bad_mod_val["ok"], json!(false));
    assert_eq!(bad_mod_val["error_code"], json!("INVALID_INPUT"));

    // 3f. analyze-run with --strategy full, --charts word_cloud,topic_ranking, and --custom-module.
    let analyzed = run_bin(
        &[
            "analyze-run",
            &run_id,
            "--strategy",
            "full",
            "--charts",
            "topic_ranking,word_cloud",
            "--custom-module",
            "传播路径=分析争议如何扩散",
        ],
        &env,
    )
    .await;
    assert_eq!(
        analyzed.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&analyzed.stderr)
    );
    let analyzed_stdout = String::from_utf8(analyzed.stdout).unwrap();
    assert!(!analyzed_stdout.contains(MCP_KEY));
    let analyzed_val: Value = serde_json::from_str(&analyzed_stdout).unwrap();
    assert_eq!(analyzed_val["status"], json!("completed"));
    let summary = analyzed_val["summary"].as_str().unwrap();
    assert!(summary.starts_with(UNTRUSTED_OPEN));
    assert!(summary.ends_with(UNTRUSTED_CLOSE));
    assert!(summary.contains("中文舆情总结"));
    assert!(!summary.contains(MCP_KEY));
    let report_path = analyzed_val["artifacts"]["report_markdown"].as_str().unwrap();
    let report_md = std::fs::read_to_string(report_path).unwrap();
    assert!(report_md.contains("传播路径"));
    assert!(analyzed_val["artifacts"].get("word_cloud_image").is_some());
    assert_no_secret_in_dir(&runs_dir, MCP_KEY);

    // 3g. crawl-and-analyze with bad-model (401) -> exit 1, LLM_AUTH, CLI next_step recovery hint, zero body/key leak.
    let mut bad_env = env.clone();
    bad_env.insert("BILIBILI_LLM_MODEL".to_string(), "bad-model".to_string());
    let failed = run_bin(&["crawl-and-analyze", "BV1xx411c7mD", "--max-pages", "1"], &bad_env).await;
    assert_eq!(failed.status.code(), Some(1));
    let failed_stdout = String::from_utf8(failed.stdout).unwrap();
    assert!(!failed_stdout.contains(MCP_KEY));
    assert!(!failed_stdout.contains(PRIVATE_ERROR_BODY));
    let failed_val: Value = serde_json::from_str(&failed_stdout).unwrap();
    assert_eq!(failed_val["status"], json!("failed"));
    assert_eq!(failed_val["error_code"], json!("LLM_AUTH"));
    let failed_run_id = failed_val["run_id"].as_str().unwrap();
    assert!(
        failed_val["next_step"]
            .as_str()
            .unwrap()
            .contains(&format!("bilibili-crawler analyze-run {failed_run_id}")),
        "expected CLI recovery hint, got: {:?}",
        failed_val["next_step"]
    );
}

// =========================================================================
//  4. Real Subprocess Stdio MCP JSON-RPC 2.0 E2E Session
// =========================================================================

async fn send_rpc(stdin: &mut tokio::process::ChildStdin, msg: &Value) {
    let mut line = serde_json::to_string(msg).unwrap();
    line.push('\n');
    stdin.write_all(line.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
}

async fn recv_rpc_until_id(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: &Value,
    notifications: &mut Vec<Value>,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let next = tokio::time::timeout_at(deadline, lines.next_line())
            .await
            .expect("MCP response timed out")
            .expect("read stdout line")
            .expect("unexpected EOF before response");
        let frame: Value = serde_json::from_str(&next)
            .unwrap_or_else(|e| panic!("non-JSON-RPC line on stdout: {next:?} ({e})"));
        assert_eq!(frame["jsonrpc"], json!("2.0"), "invalid frame: {frame}");
        if frame.get("id").is_none() {
            notifications.push(frame);
            continue;
        }
        if frame.get("id") == Some(expected_id) {
            return frame;
        }
        panic!("unexpected response id: expected {expected_id}, got {frame}");
    }
}

#[tokio::test]
async fn mcp_subprocess_handshake_and_tools_list_never_creates_runs_dir() {
    let tmp = TempDir::new().unwrap();
    let runs_dir = tmp.path().join("mcp-never-created");
    let mut env = clean_env();
    env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        runs_dir.to_string_lossy().to_string(),
    );

    let mut child = AsyncCommand::new(bin_path())
        .arg("mcp")
        .env_clear()
        .envs(&env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let mut notes = Vec::new();

    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "e2e-test", "version": "1.0"}
            }
        }),
    )
    .await;
    let init = recv_rpc_until_id(&mut lines, &json!(1), &mut notes).await;
    assert_eq!(init["result"]["protocolVersion"], json!("2025-06-18"));
    assert_eq!(init["result"]["serverInfo"]["name"], json!("bilibili-crawler"));
    assert_eq!(init["result"]["serverInfo"]["version"], json!("4.1.0"));
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("<untrusted-data>"));

    // Notification: no response.
    send_rpc(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;

    // Ping
    send_rpc(&mut stdin, &json!({"jsonrpc": "2.0", "id": 2, "method": "ping"})).await;
    let ping = recv_rpc_until_id(&mut lines, &json!(2), &mut notes).await;
    assert_eq!(ping["result"], json!({}));

    // tools/list
    send_rpc(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
    )
    .await;
    let list = recv_rpc_until_id(&mut lines, &json!(3), &mut notes).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "analyze_run",
            "crawl_and_analyze",
            "crawl_comments",
            "delete_run",
            "get_task_status",
            "list_runs",
            "stop_task",
        ]
    );
    // Verify annotations on key tools.
    let by_name: HashMap<&str, &Value> = tools
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t))
        .collect();
    assert_eq!(by_name["get_task_status"]["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(by_name["list_runs"]["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(by_name["stop_task"]["annotations"]["idempotentHint"], json!(true));
    assert_eq!(by_name["delete_run"]["annotations"]["destructiveHint"], json!(true));
    assert_eq!(by_name["crawl_and_analyze"]["annotations"]["openWorldHint"], json!(true));

    // Unknown method returns -32601.
    send_rpc(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 4, "method": "unknown/method"}),
    )
    .await;
    let unk = recv_rpc_until_id(&mut lines, &json!(4), &mut notes).await;
    assert_eq!(unk["error"]["code"], json!(-32601));

    drop(stdin);
    let status = child.wait().await.unwrap();
    assert_eq!(status.code(), Some(0));

    let mut stderr_text = String::new();
    stderr.read_to_string(&mut stderr_text).await.unwrap();
    assert!(stderr_text.contains("starting bilibili-crawler MCP server on stdio"));
    assert!(
        !runs_dir.exists(),
        "initialize + tools/list must NEVER create runs directory"
    );
}

#[tokio::test]
async fn mcp_subprocess_full_workflow_progress_envelopes_and_guardrails() {
    let tmp = TempDir::new().unwrap();
    let runs_dir = tmp.path().join("中文运行目录");
    let server = spawn_mock_server(bilibili_and_llm_handler()).await;

    let mut env = clean_env();
    env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        runs_dir.to_string_lossy().to_string(),
    );
    env.insert("BILIBILI_API_BASE_URL".to_string(), server.base_url.clone());
    env.insert("BILIBILI_LLM_API_KEY".to_string(), MCP_KEY.to_string());
    env.insert(
        "BILIBILI_LLM_BASE_URL".to_string(),
        format!("{}/v1", server.base_url),
    );
    env.insert("BILIBILI_LLM_MODEL".to_string(), "mock-model".to_string());

    let mut child = AsyncCommand::new(bin_path())
        .arg("mcp")
        .env_clear()
        .envs(&env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let mut notes = Vec::new();

    // Handshake
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" }
        }),
    )
    .await;
    let _ = recv_rpc_until_id(&mut lines, &json!(1), &mut notes).await;

    // 1. crawl_comments with progressToken -> emits notifications/progress + completed ToolResult.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "crawl_comments",
                "arguments": { "url": "BV1xx411c7mD", "max_pages": 1 },
                "_meta": { "progressToken": "tok-crawl-1" }
            }
        }),
    )
    .await;
    let crawled = recv_rpc_until_id(&mut lines, &json!(10), &mut notes).await;
    assert_eq!(crawled["result"]["isError"], json!(false));
    let crawled_sc = &crawled["result"]["structuredContent"];
    assert_eq!(crawled_sc["ok"], json!(true));
    assert_eq!(crawled_sc["done"], json!(true));
    assert_eq!(crawled_sc["status"], json!("completed"));
    assert_eq!(crawled_sc["counts"]["comments"], json!(2));
    let run_id_1 = crawled_sc["run_id"].as_str().unwrap().to_string();
    assert!(
        !serde_json::to_string(&crawled).unwrap().contains(COMMENT_CANARY),
        "raw comment body must never cross into MCP response"
    );
    assert!(
        notes.iter().any(|n| {
            n["method"] == "notifications/progress"
                && n["params"]["progressToken"] == "tok-crawl-1"
                && n["params"]["total"] == 100
        }),
        "expected notifications/progress for tok-crawl-1, got: {notes:?}"
    );

    // 2. analyze_run with integer progressToken + custom_modules.
    notes.clear();
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "analyze_run",
                "arguments": {
                    "run_id": run_id_1,
                    "custom_modules": [{"title": "传播路径", "prompt": "分析争议扩散"}]
                },
                "_meta": { "progressToken": 42 }
            }
        }),
    )
    .await;
    let analyzed = recv_rpc_until_id(&mut lines, &json!(11), &mut notes).await;
    assert_eq!(analyzed["result"]["isError"], json!(false));
    let analyzed_sc = &analyzed["result"]["structuredContent"];
    assert_eq!(analyzed_sc["status"], json!("completed"));
    assert_eq!(analyzed_sc["counts"]["analyzed"], json!(2));
    let summary = analyzed_sc["summary"].as_str().unwrap();
    assert!(summary.starts_with(UNTRUSTED_OPEN));
    assert!(summary.ends_with(UNTRUSTED_CLOSE));
    assert!(summary.contains("中文舆情总结"));
    assert!(!serde_json::to_string(&analyzed).unwrap().contains(MCP_KEY));
    assert!(!serde_json::to_string(&analyzed).unwrap().contains(COMMENT_CANARY));
    assert!(
        notes.iter().any(|n| {
            n["method"] == "notifications/progress" && n["params"]["progressToken"] == 42
        }),
        "expected progress notification for token 42"
    );

    // 3. list_runs -> FastMCP structuredContent: {"result": [...]} + JSON array text in content.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "list_runs", "arguments": {} }
        }),
    )
    .await;
    let listing = recv_rpc_until_id(&mut lines, &json!(12), &mut notes).await;
    assert_eq!(listing["result"]["isError"], json!(false));
    let list_items = listing["result"]["structuredContent"]["result"]
        .as_array()
        .expect("list_runs structuredContent must wrap array in result");
    assert_eq!(list_items[0]["run_id"], json!(run_id_1));
    assert_eq!(list_items[0]["status"], json!("completed"));
    let content_arr: Value =
        serde_json::from_str(listing["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(content_arr.is_array());

    // 4. get_task_status by run_id.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": { "name": "get_task_status", "arguments": { "run_id": run_id_1 } }
        }),
    )
    .await;
    let st = recv_rpc_until_id(&mut lines, &json!(13), &mut notes).await;
    assert_eq!(st["result"]["isError"], json!(false));
    assert_eq!(st["result"]["structuredContent"]["run_id"], json!(run_id_1));
    assert_eq!(st["result"]["structuredContent"]["status"], json!("completed"));

    // 5. Missing required argument -> isError: true.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": { "name": "crawl_comments", "arguments": {} }
        }),
    )
    .await;
    let missing = recv_rpc_until_id(&mut lines, &json!(14), &mut notes).await;
    assert_eq!(missing["result"]["isError"], json!(true));

    // 6. delete_run guardrails: empty run_id without prune_to, prune_to <= 0, traversal run_id.
    for (req_id, args, expected_substr) in [
        (15, json!({"run_id": ""}), "prune_to"),
        (16, json!({"run_id": "", "prune_to": 0}), ">= 1"),
        (17, json!({"prune_to": -1}), ">= 1"),
        (18, json!({"run_id": "../../etc"}), "INVALID_INPUT"),
    ] {
        send_rpc(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": { "name": "delete_run", "arguments": args }
            }),
        )
        .await;
        let resp = recv_rpc_until_id(&mut lines, &json!(req_id), &mut notes).await;
        assert_eq!(resp["result"]["isError"], json!(true), "id={req_id}");
        let err_text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            err_text.contains(expected_substr),
            "id={req_id}, text={err_text}"
        );
    }

    // 7. Create a second run, then test single delete_run & prune_to without run_id.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 19,
            "method": "tools/call",
            "params": { "name": "crawl_comments", "arguments": { "url": "BV1xx411c7mD", "max_pages": 1 } }
        }),
    )
    .await;
    let run_2 = recv_rpc_until_id(&mut lines, &json!(19), &mut notes).await;
    let run_id_2 = run_2["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": { "name": "crawl_comments", "arguments": { "url": "BV1xx411c7mD", "max_pages": 1 } }
        }),
    )
    .await;
    let _run_3 = recv_rpc_until_id(&mut lines, &json!(20), &mut notes).await;

    // Single delete_run returns unwrapped {ok: true, deleted: [run_id_1]}.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": { "name": "delete_run", "arguments": { "run_id": run_id_1 } }
        }),
    )
    .await;
    let del_single = recv_rpc_until_id(&mut lines, &json!(21), &mut notes).await;
    assert_eq!(del_single["result"]["isError"], json!(false));
    assert_eq!(
        del_single["result"]["structuredContent"],
        json!({ "ok": true, "deleted": [run_id_1] })
    );
    assert!(!runs_dir.join(&run_id_1).exists());

    // Prune keeping newest 1 without passing run_id.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": { "name": "delete_run", "arguments": { "prune_to": 1 } }
        }),
    )
    .await;
    let pruned = recv_rpc_until_id(&mut lines, &json!(22), &mut notes).await;
    assert_eq!(pruned["result"]["isError"], json!(false));
    assert_eq!(pruned["result"]["structuredContent"]["ok"], json!(true));
    assert_eq!(
        pruned["result"]["structuredContent"]["deleted"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let _ = run_id_2;

    drop(stdin);
    let status = child.wait().await.unwrap();
    assert_eq!(status.code(), Some(0));

    let mut stderr_text = String::new();
    stderr.read_to_string(&mut stderr_text).await.unwrap();
    assert!(!stderr_text.contains(MCP_KEY));
    assert_no_secret_in_dir(&runs_dir, MCP_KEY);
}

// =========================================================================
//  5. In-Process MCP Guardrails: wait_seconds=0, BUSY dedup, active delete_run refusal, stop_task
// =========================================================================

struct GatedCrawler {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl CommentCrawlerBackend for GatedCrawler {
    fn crawl<'a>(
        &'a self,
        _url: &'a str,
        _include_replies: bool,
        _max_pages: i64,
        _sort_mode: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> Pin<Box<dyn Future<Output = CrawlBackendOutput> + Send + 'a>> {
        Box::pin(async move {
            progress("正在爬取第 1 页");
            // Use notify_one() so the permit is stored even if the test awaits after entry.
            self.started.notify_one();
            tokio::select! {
                _ = self.release.notified() => {}
                _ = cancel.cancelled() => {}
            }
            let comments = if cancel.is_cancelled() {
                Vec::new()
            } else {
                vec![Comment {
                    comment_id: 1,
                    content: "测试评论".to_string(),
                    username: "用户A".to_string(),
                    user_level: 5,
                    ..Comment::default()
                }]
            };
            CrawlBackendOutput {
                comments,
                target_info: Some(TargetInfo {
                    bvid: "BV1xx411c7mD".to_string(),
                    aid: 1,
                    title: "门控视频".to_string(),
                    owner: "UP".to_string(),
                    pubdate: Some(1_735_660_800),
                    ..Default::default()
                }),
                reply_warnings: Vec::new(),
                error: None,
            }
        })
    }
}

#[tokio::test]
async fn mcp_inprocess_wait_zero_busy_dedup_active_delete_refusal_and_stop() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let crawler = Arc::new(GatedCrawler {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    });
    let service = AgentService::builder()
        .store(store.clone())
        .crawler_backend(crawler as Arc<dyn CommentCrawlerBackend>)
        .credentials_resolver(|| {
            Ok(LlmCredentials::new(
                MCP_KEY,
                "https://example.invalid/v1",
                "m",
                "test",
            ))
        })
        .build()
        .unwrap();

    let (client_write, server_read) = tokio::io::duplex(64 * 1024);
    let (server_write, client_read) = tokio::io::duplex(64 * 1024);

    let srv_svc = service.clone();
    let server_task = tokio::spawn(async move {
        serve_stdio(BufReader::new(server_read), server_write, Some(srv_svc))
            .await
            .unwrap();
    });

    let mut cw = client_write;
    let mut cr = BufReader::new(client_read).lines();

    async fn call_duplex(
        cw: &mut tokio::io::DuplexStream,
        cr: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        req: &Value,
    ) -> Value {
        let mut line = serde_json::to_string(req).unwrap();
        line.push('\n');
        cw.write_all(line.as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let target_id = req.get("id").cloned();
        loop {
            let raw = cr.next_line().await.unwrap().unwrap();
            let frame: Value = serde_json::from_str(&raw).unwrap();
            if frame.get("id") == target_id.as_ref() {
                return frame;
            }
        }
    }

    // Start crawl with wait_seconds=0 -> returns done: false + pollable task_id.
    let first = call_duplex(
        &mut cw,
        &mut cr,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "crawl_comments",
                "arguments": { "url": "BV1xx411c7mD", "wait_seconds": 0 }
            }
        }),
    )
    .await;
    assert_eq!(first["result"]["isError"], json!(false));
    let sc = &first["result"]["structuredContent"];
    assert_eq!(sc["done"], json!(false));
    let task_id = sc["task_id"].as_str().unwrap().to_string();
    let run_id = sc["run_id"].as_str().unwrap().to_string();
    assert!(sc["next_step"]
        .as_str()
        .unwrap()
        .contains(&format!("get_task_status(task_id=\"{task_id}\")")));

    // Wait until crawler actually entered.
    started.notified().await;

    // Concurrent crawl hits BUSY; task_id must appear EXACTLY ONCE in error text.
    let busy = call_duplex(
        &mut cw,
        &mut cr,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "crawl_comments",
                "arguments": { "url": "BV2yy411c7mD" }
            }
        }),
    )
    .await;
    assert_eq!(busy["result"]["isError"], json!(true));
    let busy_text = busy["result"]["content"][0]["text"].as_str().unwrap();
    assert!(busy_text.contains("[BUSY]"));
    assert_eq!(
        busy_text.matches(&task_id).count(),
        1,
        "BUSY error must not duplicate task_id: {busy_text}"
    );

    // Deleting active run must be refused with stop_task guidance, preserving run directory.
    let refused = call_duplex(
        &mut cw,
        &mut cr,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "delete_run",
                "arguments": { "run_id": run_id }
            }
        }),
    )
    .await;
    assert_eq!(refused["result"]["isError"], json!(true));
    assert!(refused["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("stop_task"));
    assert!(store.list_runs(20).contains(&run_id));

    // stop_task cancels the running crawl cleanly.
    let stopped = call_duplex(
        &mut cw,
        &mut cr,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "stop_task",
                "arguments": { "task_id": task_id }
            }
        }),
    )
    .await;
    assert_eq!(stopped["result"]["isError"], json!(false));

    let final_snap = service
        .wait(&task_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(final_snap.status, RunStatus::Cancelled);

    drop(cw);
    server_task.await.unwrap();
}

#[tokio::test]
async fn mcp_subprocess_provider_failure_recovery_and_protocol_errors() {
    let tmp = TempDir::new().unwrap();
    let runs_dir = tmp.path().join("mcp-recovery-runs");
    let server = spawn_mock_server(bilibili_and_llm_handler()).await;

    let mut env = clean_env();
    env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        runs_dir.to_string_lossy().to_string(),
    );
    env.insert("BILIBILI_API_BASE_URL".to_string(), server.base_url.clone());
    env.insert("BILIBILI_LLM_API_KEY".to_string(), MCP_KEY.to_string());
    env.insert(
        "BILIBILI_LLM_BASE_URL".to_string(),
        format!("{}/v1", server.base_url),
    );
    env.insert("BILIBILI_LLM_MODEL".to_string(), "bad-model".to_string());

    let mut child = AsyncCommand::new(bin_path())
        .arg("mcp")
        .env_clear()
        .envs(&env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let mut notes = Vec::new();

    // Parse error (-32700) on malformed JSON line.
    stdin.write_all(b"{not-valid-json\n").await.unwrap();
    stdin.flush().await.unwrap();
    let parse_err_line = lines.next_line().await.unwrap().unwrap();
    let parse_err: Value = serde_json::from_str(&parse_err_line).unwrap();
    assert_eq!(parse_err["error"]["code"], json!(-32700));

    // crawl_and_analyze with bad-model -> isError=false, ok=false, LLM_AUTH, MCP recovery hint.
    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "crawl_and_analyze",
                "arguments": { "url": "BV1xx411c7mD", "max_pages": 1 }
            }
        }),
    )
    .await;
    let failed = recv_rpc_until_id(&mut lines, &json!(99), &mut notes).await;
    assert_eq!(failed["result"]["isError"], json!(false));
    let sc = &failed["result"]["structuredContent"];
    assert_eq!(sc["ok"], json!(false));
    assert_eq!(sc["status"], json!("failed"));
    assert_eq!(sc["error_code"], json!("LLM_AUTH"));
    let run_id = sc["run_id"].as_str().unwrap().to_string();
    assert!(sc["next_step"]
        .as_str()
        .unwrap()
        .contains(&format!("analyze_run(run_id=\"{run_id}\")")));
    let blob = serde_json::to_string(&failed).unwrap();
    assert!(!blob.contains(MCP_KEY));
    assert!(!blob.contains(PRIVATE_ERROR_BODY));

    drop(stdin);
    let status = child.wait().await.unwrap();
    assert_eq!(status.code(), Some(0));

    // Verify BILIBILI_COOKIE offline diagnostics in doctor (missing SESSDATA vs present SESSDATA).
    let mut cookie_env = env.clone();
    cookie_env.insert("BILIBILI_COOKIE".to_string(), "buvid3=abc; bili_jct=def".to_string());
    let no_sess = run_bin(&["doctor"], &cookie_env).await;
    let no_sess_val: Value = serde_json::from_slice(&no_sess.stdout).unwrap();
    assert_eq!(no_sess_val["bilibili_login"]["configured"], json!(true));
    assert_eq!(no_sess_val["bilibili_login"]["has_sessdata"], json!(false));

    cookie_env.insert(
        "BILIBILI_COOKIE".to_string(),
        format!("SESSDATA={COOKIE_SESSDATA}; buvid3=abc"),
    );
    let with_sess = run_bin(&["doctor"], &cookie_env).await;
    let with_sess_raw = String::from_utf8(with_sess.stdout).unwrap();
    assert!(!with_sess_raw.contains(COOKIE_SESSDATA));
    let with_sess_val: Value = serde_json::from_str(&with_sess_raw).unwrap();
    assert_eq!(with_sess_val["bilibili_login"]["configured"], json!(true));
    assert_eq!(with_sess_val["bilibili_login"]["has_sessdata"], json!(true));
}

#[tokio::test]
async fn cli_and_mcp_reject_live_douyin_crawl_and_support_analyze_run_on_persisted_douyin_run() {
    let tmp = TempDir::new().unwrap();
    let runs_dir = tmp.path().join("douyin-cli-mcp-runs");
    let server = spawn_mock_server(bilibili_and_llm_handler()).await;

    let mut env = clean_env();
    env.insert(
        "BILIBILI_AGENT_RUNS_DIR".to_string(),
        runs_dir.to_string_lossy().to_string(),
    );
    env.insert("BILIBILI_API_BASE_URL".to_string(), server.base_url.clone());
    env.insert("BILIBILI_LLM_API_KEY".to_string(), MCP_KEY.to_string());
    env.insert(
        "BILIBILI_LLM_BASE_URL".to_string(),
        format!("{}/v1", server.base_url),
    );
    env.insert("BILIBILI_LLM_MODEL".to_string(), "mock-model".to_string());

    let store = RunStore::new(Some(runs_dir.clone())).unwrap();

    // 1. CLI rejects live Douyin crawl cleanly with INVALID_INPUT and leaves no orphan run dirs.
    for cmd in [
        vec!["crawl-comments", "https://www.douyin.com/video/7401234567890123456"],
        vec!["crawl-and-analyze", "https://v.douyin.com/shortMock123/"],
    ] {
        let out = run_bin(&cmd, &env).await;
        assert_ne!(out.status.code(), Some(0), "cmd={cmd:?} must reject Douyin live crawl");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(combined.contains("INVALID_INPUT"), "output={combined}");
        assert!(combined.contains("不支持抖音交互式爬取"), "output={combined}");
        assert!(
            store.list_runs(20).is_empty(),
            "rejected live Douyin crawl must not leave orphan run dirs"
        );
    }

    // 2. Persist a valid Douyin run manually via RunStore and exercise CLI list-runs + analyze-run.
    let run_id = "20261212-120000-deadbeef";
    store
        .create_run(
            run_id,
            TaskKind::Crawl,
            &json!({
                "url": "https://www.douyin.com/video/7401234567890123456",
                "platform": "douyin",
                "comment_encoding": "douyin_v1",
                "effective_sort": "platform_default",
            }),
        )
        .unwrap();

    let dy_comments = vec![
        Comment {
            comment_id: 7_401_234_567_890_123_456,
            root_id: 7_401_234_567_890_123_456,
            parent_id: Some(0),
            is_reply: false,
            video_oid: 7_401_234_567_890_123_456,
            user_id: None,
            username: "抖音用户1".to_string(),
            user_level: 0,
            content: "持久化抖音评论测试一".to_string(),
            like_count: 25,
            reply_count: 1,
            ctime: 1_735_660_800,
            ctime_text: "2025-01-01 00:00:00".to_string(),
            ip_location: String::new(),
        },
        Comment {
            comment_id: 7_409_876_543_210_987_654,
            root_id: 7_401_234_567_890_123_456,
            parent_id: Some(7_401_234_567_890_123_456),
            is_reply: true,
            video_oid: 7_401_234_567_890_123_456,
            user_id: None,
            username: "抖音用户2".to_string(),
            user_level: 0,
            content: "持久化抖音回复测试二".to_string(),
            like_count: 7,
            reply_count: 0,
            ctime: 1_735_660_900,
            ctime_text: "2025-01-01 00:01:40".to_string(),
            ip_location: String::new(),
        },
    ];
    let artifacts = store
        .save_platform_comments(run_id, CommentEncoding::DouyinV1, &dy_comments)
        .unwrap();
    let mut manifest_patch = serde_json::Map::new();
    manifest_patch.insert("status".to_string(), json!("completed"));
    manifest_patch.insert("stage".to_string(), json!("评论爬取完成"));
    manifest_patch.insert(
        "target".to_string(),
        json!({
            "platform": Platform::Douyin.as_str(),
            "external_id": "7401234567890123456",
            "canonical_url": "https://www.douyin.com/video/7401234567890123456",
            "title": "持久化抖音测试视频",
            "owner": "抖音作者",
            "pubdate": 1_735_660_800i64,
        }),
    );
    manifest_patch.insert(
        "counts".to_string(),
        json!({ "comments": 2, "main_comments": 1, "replies": 1 }),
    );
    manifest_patch.insert("artifacts".to_string(), json!(artifacts));
    store.update_manifest(run_id, manifest_patch).unwrap();

    let list_cli = run_bin(&["list-runs"], &env).await;
    assert_eq!(list_cli.status.code(), Some(0));
    let list_cli_val: Value = serde_json::from_slice(&list_cli.stdout).unwrap();
    assert_eq!(list_cli_val["runs"], json!([run_id]));

    let analyze_cli = run_bin(&["analyze-run", run_id, "--strategy", "all"], &env).await;
    assert_eq!(
        analyze_cli.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&analyze_cli.stderr)
    );
    let analyze_val: Value = serde_json::from_slice(&analyze_cli.stdout).unwrap();
    assert_eq!(analyze_val["status"], json!("completed"));
    assert_eq!(analyze_val["run_id"], json!(run_id));
    for w in analyze_val["warnings"].as_array().unwrap() {
        let s = w.as_str().unwrap();
        assert!(!s.contains("BILIBILI_COOKIE") && !s.contains("SESSDATA") && !s.contains("--cookie"));
    }

    let manifest_after = store.read_manifest(run_id).unwrap();
    assert_eq!(manifest_after["schema_version"], json!(2));
    assert_eq!(manifest_after["platform"], json!("douyin"));
    assert_eq!(manifest_after["comment_encoding"], json!("douyin_v1"));

    // 3. MCP subprocess: list_runs surfaces platform=douyin, rejects live Douyin crawl with INVALID_INPUT,
    //    and succeeds on analyze_run against the persisted Douyin run.
    let mut child = AsyncCommand::new(bin_path())
        .arg("mcp")
        .env_clear()
        .envs(&env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let mut notes = Vec::new();

    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "douyin-e2e", "version": "1.0" }
            }
        }),
    )
    .await;
    let _init = recv_rpc_until_id(&mut lines, &json!(1), &mut notes).await;
    send_rpc(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "list_runs", "arguments": {} }
        }),
    )
    .await;
    let mcp_list = recv_rpc_until_id(&mut lines, &json!(2), &mut notes).await;
    assert_eq!(mcp_list["result"]["isError"], json!(false));
    let items = mcp_list["result"]["structuredContent"]["result"]
        .as_array()
        .unwrap();
    assert_eq!(items[0]["run_id"], json!(run_id));
    assert_eq!(items[0]["platform"], json!("douyin"));

    for (req_id, tool_name, url) in [
        (3, "crawl_comments", "https://www.douyin.com/video/7401234567890123456"),
        (4, "crawl_and_analyze", "https://v.douyin.com/shortMock123/"),
    ] {
        send_rpc(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": { "url": url, "max_pages": 1 }
                }
            }),
        )
        .await;
        let rej = recv_rpc_until_id(&mut lines, &json!(req_id), &mut notes).await;
        assert_eq!(rej["result"]["isError"], json!(true));
        let err_text = rej["result"]["content"][0]["text"].as_str().unwrap();
        assert!(err_text.contains("INVALID_INPUT"), "err={err_text}");
        assert!(err_text.contains("不支持抖音交互式爬取"), "err={err_text}");
        assert_eq!(store.list_runs(20), vec![run_id.to_string()]);
    }

    send_rpc(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "analyze_run",
                "arguments": { "run_id": run_id, "strategy": "all" }
            }
        }),
    )
    .await;
    let mcp_an = recv_rpc_until_id(&mut lines, &json!(5), &mut notes).await;
    assert_eq!(mcp_an["result"]["isError"], json!(false));
    assert_eq!(mcp_an["result"]["structuredContent"]["ok"], json!(true));
    assert_eq!(mcp_an["result"]["structuredContent"]["status"], json!("completed"));
    for w in mcp_an["result"]["structuredContent"]["warnings"].as_array().unwrap() {
        let s = w.as_str().unwrap();
        assert!(!s.contains("BILIBILI_COOKIE") && !s.contains("SESSDATA") && !s.contains("--cookie"));
    }

    drop(stdin);
    let status = child.wait().await.unwrap();
    assert_eq!(status.code(), Some(0));
}
