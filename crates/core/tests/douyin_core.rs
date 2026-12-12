//! Comprehensive unit and integration tests for Douyin core support and Bilibili parity.

use bilibili_crawler_core::comment_codec::{
    deserialize_comments_for_encoding, parse_exact_i64_id, serialize_comments_for_encoding,
};
use bilibili_crawler_core::comment_crawler::CancelToken;
use bilibili_crawler_core::credentials::{
    register_cookie_secrets, resolve_douyin_cookie, scrub, scrub_json_value, ENV_DOUYIN_COOKIE,
    REDACTED,
};
use bilibili_crawler_core::helpers;
use bilibili_crawler_core::douyin::{
    douyin_comment_to_core, douyin_video_to_target_info, extract_douyin_target,
    parse_douyin_comments_json, parse_douyin_replies_json, parse_douyin_video_detail_json,
    resolve_short_link_http, CommentPageRequest, DouyinComment, DouyinCommentCrawler,
    DouyinFetchError, DouyinFuture, DouyinPage, DouyinTransport, DouyinVideo, ReplyPageRequest,
    DEFAULT_DOUYIN_MAX_REPLY_PAGES, DEFAULT_DOUYIN_PAGE_SIZE,
};
use bilibili_crawler_core::exporter::{CommentExportProfile, CsvExporter, UTF8_BOM};
use bilibili_crawler_core::models::{Comment, ErrorCode, RunStatus, TargetInfo, TaskKind};
use bilibili_crawler_core::platform::{parse_crawl_target, CommentEncoding, CrawlTarget, Platform};
use bilibili_crawler_core::run_store::{new_run_id, RunStore};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::{Barrier, Notify};

const ID_A: &str = "7401234567890123456";
const ID_B: &str = "7401234567890123457";
const ID_A_I64: i64 = 7_401_234_567_890_123_456;
const ID_B_I64: i64 = 7_401_234_567_890_123_457;
const VIDEO_ID_STR: &str = "7409876543210987654";
const VIDEO_ID_I64: i64 = 7_409_876_543_210_987_654;

fn sample_douyin_comments() -> Vec<Comment> {
    vec![
        Comment {
            comment_id: ID_A_I64,
            root_id: ID_A_I64,
            parent_id: None,
            is_reply: false,
            video_oid: VIDEO_ID_I64,
            user_id: Some("10086".to_string()),
            username: "@attacker".to_string(),
            user_level: 0,
            content: "=1+1 正常评论".to_string(),
            like_count: 15,
            reply_count: 1,
            ctime: 1_717_200_000,
            ctime_text: "2024-06-01 08:00:00".to_string(),
            ip_location: "北京".to_string(),
        },
        Comment {
            comment_id: ID_B_I64,
            root_id: ID_A_I64,
            parent_id: Some(ID_A_I64),
            is_reply: true,
            video_oid: VIDEO_ID_I64,
            user_id: Some("MS4wLjABAAAAxyz".to_string()),
            username: "路人乙".to_string(),
            user_level: 0,
            content: "+SUM(A1)".to_string(),
            like_count: 3,
            reply_count: 0,
            ctime: 1_717_200_060,
            ctime_text: "2024-06-01 08:01:00".to_string(),
            ip_location: "广东".to_string(),
        },
    ]
}

// ============================================================
//  1. Platform & Target Parsing Tests
// ============================================================

#[test]
fn test_platform_metadata_and_target_parsing() {
    assert_eq!(Platform::Bilibili.as_str(), "bilibili");
    assert_eq!(Platform::Douyin.as_str(), "douyin");
    assert_eq!(Platform::Bilibili.display_name(), "B 站");
    assert_eq!(Platform::Douyin.display_name(), "抖音");
    assert!(Platform::Bilibili.supports_user_level());
    assert!(!Platform::Douyin.supports_user_level());

    // Share text containing Douyin short link
    let share_text = "4.61 复制打开抖音，看看【测试作品】 https://v.douyin.com/iABC123/ 复制此链接，打开Dou音搜索";
    let short_target = parse_crawl_target(share_text, None).unwrap();
    assert_eq!(short_target.platform(), Platform::Douyin);
    assert_eq!(
        short_target,
        CrawlTarget::DouyinShortLink {
            url: "https://v.douyin.com/iABC123/".to_string()
        }
    );

    // Direct video URL, note URL, modal_id URL, mobile/iesdouyin hosts
    assert_eq!(
        parse_crawl_target("https://www.douyin.com/video/7401234567890123456", None).unwrap(),
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );
    assert_eq!(
        parse_crawl_target("https://www.douyin.com/note/7401234567890123457", None).unwrap(),
        CrawlTarget::DouyinVideo {
            aweme_id: ID_B.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_B}"),
        }
    );
    assert_eq!(
        parse_crawl_target(
            "https://www.douyin.com/discover?modal_id=7401234567890123456&tab=1",
            None
        )
        .unwrap(),
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );
    assert_eq!(
        parse_crawl_target(
            "https://www.iesdouyin.com/share/video/7401234567890123456/?region=CN",
            None
        )
        .unwrap(),
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );
    assert_eq!(
        parse_crawl_target(
            "https://m.douyin.com/share/video/7401234567890123456",
            None
        )
        .unwrap(),
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );

    // CRITICAL: Douyin URL containing `av123` / `BV...` in query params NEVER routes to Bilibili!
    let tricked_video = format!(
        "https://www.douyin.com/video/{ID_A}?from=av123&ref=BV1xx411c7mD"
    );
    let parsed_tricked = parse_crawl_target(&tricked_video, None).unwrap();
    assert_eq!(parsed_tricked.platform(), Platform::Douyin);
    assert_eq!(
        parsed_tricked,
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );

    let tricked_short = parse_crawl_target("https://v.douyin.com/iTest/?av123=1", None).unwrap();
    assert_eq!(tricked_short.platform(), Platform::Douyin);

    let tricked_unsupported_douyin_path =
        parse_crawl_target("https://www.douyin.com/user/MS4wLjAB?av123=1", None).unwrap_err();
    assert_eq!(tricked_unsupported_douyin_path.code, ErrorCode::InvalidInput);

    // Pure 15..=20 digits require Douyin platform hint
    assert_eq!(
        parse_crawl_target(ID_A, Some(Platform::Douyin)).unwrap(),
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );
    assert_eq!(
        parse_crawl_target(ID_A, None).unwrap_err().code,
        ErrorCode::InvalidInput
    );
    assert_eq!(
        parse_crawl_target(ID_A, Some(Platform::Bilibili))
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );

    // Platform hint conflicts
    assert_eq!(
        parse_crawl_target(
            "https://www.douyin.com/video/7401234567890123456",
            Some(Platform::Bilibili)
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidInput
    );
    assert_eq!(
        parse_crawl_target("BV1xx411c7mD", Some(Platform::Douyin))
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );
    assert_eq!(
        parse_crawl_target("https://www.bilibili.com/video/BV1xx411c7mD", None)
            .unwrap()
            .platform(),
        Platform::Bilibili
    );

    // Lookalike hosts must never be accepted as Douyin
    assert!(extract_douyin_target("https://v.douyin.com.evil.com/iABC123/").is_none());
    assert!(extract_douyin_target("https://evil.com/video/7401234567890123456").is_none());

    // Re-export from helpers matches platform::parse_crawl_target
    assert_eq!(
        helpers::parse_crawl_target(ID_A, Some(Platform::Douyin)).unwrap(),
        parse_crawl_target(ID_A, Some(Platform::Douyin)).unwrap()
    );

    // TargetInfo backward-compatibility with legacy Bilibili JSON (omitted new fields)
    let legacy_target_val = json!({
        "bvid": "BV1xx411c7mD",
        "aid": 555,
        "title": "旧版视频",
        "owner": "UP主",
        "pubdate": 1700000000
    });
    let parsed_legacy_target: TargetInfo =
        serde_json::from_value(legacy_target_val.clone()).unwrap();
    assert_eq!(parsed_legacy_target.platform, None);
    assert_eq!(parsed_legacy_target.external_id, None);
    assert_eq!(parsed_legacy_target.canonical_url, None);
    assert_eq!(serde_json::to_value(&parsed_legacy_target).unwrap(), legacy_target_val);
}

#[tokio::test]
async fn test_short_link_allowlist_and_https_enforcement() {
    let cancel = CancelToken::new();

    for rejected in [
        "http://v.douyin.com/iABC123/",
        "https://evil.example.com/iABC123/",
        "https://v.douyin.com.evil.com/iABC123/",
        "https://user:pass@v.douyin.com/iABC123/",
        "https://@v.douyin.com/iABC123/",
        "https://v.douyin.com:8443/iABC123/",
        "ftp://v.douyin.com/iABC123/",
    ] {
        let err = resolve_short_link_http(rejected, &cancel).await.unwrap_err();
        assert_eq!(
            err,
            DouyinFetchError::AccessDenied,
            "must reject {rejected} with AccessDenied"
        );
    }

    // Already-resolved video URL returns without hitting network
    let resolved = resolve_short_link_http(
        &format!("https://www.douyin.com/video/{ID_A}"),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(
        resolved,
        CrawlTarget::DouyinVideo {
            aweme_id: ID_A.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{ID_A}"),
        }
    );

    // Pre-cancelled token returns Cancelled promptly
    cancel.cancel();
    let err = resolve_short_link_http("https://v.douyin.com/iABC123/", &cancel)
        .await
        .unwrap_err();
    assert_eq!(err, DouyinFetchError::Cancelled);
}

// ============================================================
//  2. Exact 64-bit IDs, JSON Parsing, Codec & CSV Precision
// ============================================================

#[test]
fn test_exact_19_digit_ids_json_codec_and_overflow_rejection() {
    // 1. parse_exact_i64_id preserves adjacent 19-digit IDs that collide in f64
    let a = parse_exact_i64_id(ID_A).unwrap();
    let b = parse_exact_i64_id(ID_B).unwrap();
    assert_eq!(a, ID_A_I64);
    assert_eq!(b, ID_B_I64);
    assert_ne!(a, b);
    assert_eq!(b - a, 1);

    for invalid in [
        "",
        " 123",
        "123 ",
        "+123",
        "-1",
        "123.0",
        "123abc",
        "9223372036854775808",
        "99999999999999999999",
    ] {
        assert_eq!(
            parse_exact_i64_id(invalid).unwrap_err().code,
            ErrorCode::InvalidInput,
            "should reject {invalid:?}"
        );
    }

    // 2. Raw Douyin JSON parsing with unquoted 19-digit integer IDs + non-text skipping
    let raw_comments_json = format!(
        r#"{{
            "status_code": 0,
            "has_more": 1,
            "cursor": 20,
            "comments": [
                {{
                    "cid": {ID_A},
                    "aweme_id": {VIDEO_ID_STR},
                    "reply_id": 0,
                    "reply_to_reply_id": 0,
                    "text": "第一条文本评论",
                    "digg_count": 42,
                    "reply_comment_total": 1,
                    "create_time": 1717200000,
                    "ip_label": "IP属地：上海",
                    "user": {{ "uid": "12345", "nickname": "用户甲" }}
                }},
                {{
                    "cid": {ID_B},
                    "aweme_id": "{VIDEO_ID_STR}",
                    "reply_id": {ID_A},
                    "reply_to_reply_id": 0,
                    "text": "相邻ID评论",
                    "digg_count": 7,
                    "reply_comment_total": 0,
                    "create_time": 1717200060,
                    "ip_label": "浙江",
                    "user": {{ "sec_uid": "MS4wLjAB_sec", "nickname": "用户乙" }}
                }},
                {{
                    "cid": "7401234567890123499",
                    "aweme_id": "{VIDEO_ID_STR}",
                    "text": "",
                    "sticker": {{ "id": 1 }}
                }}
            ]
        }}"#
    );
    let page = parse_douyin_comments_json(&raw_comments_json, VIDEO_ID_STR).unwrap();
    assert!(page.has_more);
    assert_eq!(page.next_cursor.as_deref(), Some("20"));
    assert_eq!(page.skipped_non_text, 1);
    assert_eq!(page.comments.len(), 2);
    assert_eq!(page.comments[0].cid, ID_A);
    assert_eq!(page.comments[1].cid, ID_B);
    assert_ne!(page.comments[0].cid, page.comments[1].cid);

    let mapped0 = douyin_comment_to_core(&page.comments[0]).unwrap();
    let mapped1 = douyin_comment_to_core(&page.comments[1]).unwrap();
    assert_eq!(mapped0.comment_id, ID_A_I64);
    assert_eq!(mapped1.comment_id, ID_B_I64);
    assert_eq!(mapped0.user_level, 0);
    assert_eq!(mapped0.ip_location, "上海");
    assert!(!mapped0.is_reply);
    assert!(mapped1.is_reply);
    assert_eq!(mapped1.root_id, ID_A_I64);
    assert_eq!(mapped1.user_id.as_deref(), Some("MS4wLjAB_sec"));

    // Reject float/overflow IDs in raw JSON
    let overflow_json = format!(
        r#"{{"status_code": 0, "comments": [{{"cid": 99999999999999999999, "aweme_id": "{VIDEO_ID_STR}"}}]}}"#
    );
    assert!(matches!(
        parse_douyin_comments_json(&overflow_json, VIDEO_ID_STR),
        Err(DouyinFetchError::SchemaChanged(_))
    ));
    let float_json = format!(
        r#"{{"status_code": 0, "comments": [{{"cid": 7401234567890123456.0, "aweme_id": "{VIDEO_ID_STR}"}}]}}"#
    );
    assert!(matches!(
        parse_douyin_comments_json(&float_json, VIDEO_ID_STR),
        Err(DouyinFetchError::SchemaChanged(_))
    ));

    // Genuine empty comments vs captcha/login/status_code != 0
    let empty_page = parse_douyin_comments_json(
        r#"{"status_code": 0, "has_more": 0, "comments": []}"#,
        VIDEO_ID_STR,
    )
    .unwrap();
    assert!(empty_page.comments.is_empty());
    assert!(!empty_page.has_more);

    assert_eq!(
        parse_douyin_comments_json(
            r#"{"status_code": 2154, "status_msg": "请完成验证码验证"}"#,
            VIDEO_ID_STR
        )
        .unwrap_err(),
        DouyinFetchError::VerificationRequired
    );
    assert_eq!(
        parse_douyin_comments_json(
            r#"{"status_code": 8, "status_msg": "请先登录"}"#,
            VIDEO_ID_STR
        )
        .unwrap_err(),
        DouyinFetchError::LoginRequired
    );

    // Video detail & replies parsers
    let detail_json = format!(
        r#"{{
            "status_code": 0,
            "aweme_detail": {{
                "aweme_id": {VIDEO_ID_STR},
                "desc": "测试抖音标题",
                "create_time": 1717200000,
                "author": {{ "nickname": "抖音创作者" }}
            }}
        }}"#
    );
    let video = parse_douyin_video_detail_json(&detail_json).unwrap();
    assert_eq!(video.aweme_id, VIDEO_ID_STR);
    let target_info = douyin_video_to_target_info(&video);
    assert_eq!(target_info.platform, Some(Platform::Douyin));
    assert_eq!(target_info.external_id.as_deref(), Some(VIDEO_ID_STR));
    assert_eq!(
        target_info.canonical_url.as_deref(),
        Some(format!("https://www.douyin.com/video/{VIDEO_ID_STR}").as_str())
    );
    assert_eq!(target_info.aid, 0);
    assert!(target_info.bvid.is_empty());

    let replies_json = format!(
        r#"{{
            "status_code": 0,
            "has_more": false,
            "comments": [
                {{
                    "cid": {ID_B},
                    "text": "回复内容",
                    "digg_count": 2,
                    "create_time": 1717200060,
                    "user": {{ "uid": 999, "nickname": "回复者" }}
                }}
            ]
        }}"#
    );
    let reply_page = parse_douyin_replies_json(&replies_json, VIDEO_ID_STR, ID_A).unwrap();
    assert_eq!(reply_page.comments.len(), 1);
    assert_eq!(reply_page.comments[0].root_cid, ID_A);
    assert_eq!(reply_page.comments[0].aweme_id, VIDEO_ID_STR);

    // 3. comment_codec serialize/deserialize exact precision & null user_level
    let comments = sample_douyin_comments();
    let encoded_douyin =
        serialize_comments_for_encoding(CommentEncoding::DouyinV1, &comments).unwrap();
    assert_eq!(encoded_douyin[0]["comment_id"], json!(ID_A));
    assert_eq!(encoded_douyin[1]["comment_id"], json!(ID_B));
    assert_eq!(encoded_douyin[0]["video_oid"], json!(VIDEO_ID_STR));
    assert_eq!(encoded_douyin[0]["parent_id"], Value::Null);
    assert_eq!(encoded_douyin[1]["parent_id"], json!(ID_A));
    assert_eq!(encoded_douyin[0]["user_level"], Value::Null);

    let decoded_douyin =
        deserialize_comments_for_encoding(CommentEncoding::DouyinV1, &Value::Array(encoded_douyin))
            .unwrap();
    assert_eq!(decoded_douyin, comments);

    // Accepts exact unquoted integer JSON too, rejects float & overflow
    let int_json = json!([{
        "comment_id": ID_A_I64,
        "root_id": ID_A_I64,
        "video_oid": VIDEO_ID_I64,
        "parent_id": null,
        "user_level": null
    }]);
    let decoded_int =
        deserialize_comments_for_encoding(CommentEncoding::DouyinV1, &int_json).unwrap();
    assert_eq!(decoded_int[0].comment_id, ID_A_I64);
    assert_eq!(decoded_int[0].user_level, 0);

    let float_codec_json = json!([{ "comment_id": 7401234567890123456.0_f64 }]);
    assert_eq!(
        deserialize_comments_for_encoding(CommentEncoding::DouyinV1, &float_codec_json)
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );
    let overflow_codec_json = json!([{ "comment_id": "9223372036854775808" }]);
    assert_eq!(
        deserialize_comments_for_encoding(CommentEncoding::DouyinV1, &overflow_codec_json)
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );
}

#[test]
fn test_csv_exporter_douyin_profile_and_bilibili_legacy_parity() {
    let tmp = TempDir::new().unwrap();
    let comments = sample_douyin_comments();

    // Douyin CSV profile: omits user_level, preserves 19-digit IDs & CWE-1236 sanitization
    let dy_csv = tmp.path().join("douyin.csv");
    assert!(CsvExporter::export_comments_with_profile(
        &comments,
        &dy_csv,
        CommentExportProfile::Douyin,
        false
    )
    .unwrap());

    let raw = fs::read(&dy_csv).unwrap();
    assert!(raw.starts_with(UTF8_BOM));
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
            "父评论ID",
            "视频ID",
            "是否回复",
            "用户名",
            "评论内容",
            "点赞数",
            "回复数",
            "发布时间",
            "IP属地",
            "用户ID",
        ]
    );
    assert!(!rows[0].contains(&"用户等级".to_string()));
    assert_eq!(rows[1][0], ID_A);
    assert_eq!(rows[2][0], ID_B);
    assert_eq!(rows[1][2], "");
    assert_eq!(rows[2][2], ID_A);
    assert_eq!(rows[1][3], VIDEO_ID_STR);
    assert_eq!(rows[1][4], "False");
    assert_eq!(rows[2][4], "True");
    assert_eq!(rows[1][5], "'@attacker");
    assert_eq!(rows[1][6], "'=1+1 正常评论");
    assert_eq!(rows[2][6], "'+SUM(A1)");

    // BilibiliLegacy profile must match CsvExporter::export_comments byte-for-byte
    let bili_legacy = tmp.path().join("bili_legacy.csv");
    let bili_profile = tmp.path().join("bili_profile.csv");
    let bili_comments = vec![Comment {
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
        ctime: 1_717_200_000,
        ctime_text: "2024-06-01 08:00:00".to_string(),
        ip_location: "上海".to_string(),
    }];
    assert!(CsvExporter::export_comments(&bili_comments, &bili_legacy, None, false).unwrap());
    assert!(CsvExporter::export_comments_with_profile(
        &bili_comments,
        &bili_profile,
        CommentExportProfile::BilibiliLegacy,
        false
    )
    .unwrap());
    assert_eq!(
        fs::read(&bili_legacy).unwrap(),
        fs::read(&bili_profile).unwrap()
    );
}

// ============================================================
//  3. DouyinCommentCrawler Tests (Mock DouyinTransport)
// ============================================================

struct MockDouyinTransport {
    video: DouyinVideo,
    comment_pages: Mutex<VecDeque<Result<DouyinPage, DouyinFetchError>>>,
    reply_pages: Mutex<VecDeque<Result<DouyinPage, DouyinFetchError>>>,
    seen_comment_cursors: Mutex<Vec<String>>,
    gate_started: Option<Arc<Notify>>,
    gate_release: Option<Arc<Notify>>,
    block_on_comment_call: usize,
    comment_calls: AtomicUsize,
}

impl MockDouyinTransport {
    fn new(
        video: DouyinVideo,
        comment_pages: Vec<Result<DouyinPage, DouyinFetchError>>,
        reply_pages: Vec<Result<DouyinPage, DouyinFetchError>>,
    ) -> Self {
        Self {
            video,
            comment_pages: Mutex::new(comment_pages.into()),
            reply_pages: Mutex::new(reply_pages.into()),
            seen_comment_cursors: Mutex::new(Vec::new()),
            gate_started: None,
            gate_release: None,
            block_on_comment_call: usize::MAX,
            comment_calls: AtomicUsize::new(0),
        }
    }
}

impl DouyinTransport for MockDouyinTransport {
    fn resolve_video<'a>(
        &'a self,
        _target: &'a CrawlTarget,
        _cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinVideo> {
        let video = self.video.clone();
        Box::pin(async move { Ok(video) })
    }

    fn fetch_comments<'a>(
        &'a self,
        req: &'a CommentPageRequest,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let call_idx = self.comment_calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.seen_comment_cursors
            .lock()
            .unwrap()
            .push(req.cursor.clone());
        let next = self
            .comment_pages
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(DouyinPage::default()));
        let gate_started = self.gate_started.clone();
        let gate_release = self.gate_release.clone();
        let should_block = call_idx == self.block_on_comment_call;
        Box::pin(async move {
            if should_block {
                if let Some(started) = gate_started {
                    started.notify_one();
                }
                if let Some(release) = gate_release {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DouyinFetchError::Cancelled),
                        _ = release.notified() => {}
                    }
                }
            }
            next
        })
    }

    fn fetch_replies<'a>(
        &'a self,
        _req: &'a ReplyPageRequest,
        _cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        let next = self
            .reply_pages
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(DouyinPage::default()));
        Box::pin(async move { next })
    }
}

fn mk_dy_comment(cid: &str, root_cid: &str, text: &str, reply_count: i64) -> DouyinComment {
    DouyinComment {
        cid: cid.to_string(),
        aweme_id: VIDEO_ID_STR.to_string(),
        root_cid: root_cid.to_string(),
        parent_cid: None,
        user_id: Some("u1".to_string()),
        nickname: "tester".to_string(),
        text: text.to_string(),
        like_count: 1,
        reply_count,
        create_time: 1_717_200_000,
        ip_location: Some("四川".to_string()),
        has_non_text_attachment: false,
        inline_replies: Vec::new(),
    }
}

#[tokio::test]
async fn test_crawler_repeated_cursor_termination_dedup_and_non_text_skip() {
    let transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            title: "视频标题".to_string(),
            owner: "作者".to_string(),
            create_time: Some(1_717_200_000),
        },
        vec![
            Ok(DouyinPage {
                comments: vec![
                    mk_dy_comment(ID_A, ID_A, "主评A", 2),
                    DouyinComment {
                        cid: "7401234567890123488".to_string(),
                        aweme_id: VIDEO_ID_STR.to_string(),
                        root_cid: "7401234567890123488".to_string(),
                        text: "".to_string(),
                        has_non_text_attachment: true,
                        ..Default::default()
                    },
                ],
                next_cursor: Some("20".to_string()),
                has_more: true,
                skipped_non_text: 2,
            }),
            // Repeated cursor "20" with has_more=true MUST terminate cleanly!
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_A, ID_A, "重复主评A", 0)],
                next_cursor: Some("20".to_string()),
                has_more: true,
                skipped_non_text: 0,
            }),
        ],
        vec![
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_B, ID_A, "回复B", 0)],
                next_cursor: Some("10".to_string()),
                has_more: true,
                skipped_non_text: 0,
            }),
            // Duplicate reply ID_B + fresh reply
            Ok(DouyinPage {
                comments: vec![
                    mk_dy_comment(ID_B, ID_A, "重复回复B", 0),
                    mk_dy_comment("7401234567890123458", ID_A, "回复C", 0),
                ],
                next_cursor: None,
                has_more: false,
                skipped_non_text: 0,
            }),
        ],
    );

    let crawler = DouyinCommentCrawler::new(transport).with_page_delay(Duration::ZERO);
    let results = crawler
        .crawl_comments(&format!("https://www.douyin.com/video/{VIDEO_ID_STR}"), true, 10)
        .await
        .unwrap();

    // Main A + Reply B + Reply C = 3 (duplicate A, duplicate B, and empty sticker skipped)
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].comment_id, ID_A_I64);
    assert_eq!(results[1].comment_id, ID_B_I64);
    assert_eq!(results[2].comment_id, 7_401_234_567_890_123_458);
    // 2 from page.skipped_non_text + 1 empty attachment in page.comments = 3
    assert_eq!(crawler.skipped_non_text(), 3);
    assert_eq!(
        crawler.target_info().unwrap().platform,
        Some(Platform::Douyin)
    );
}

#[tokio::test]
async fn test_crawler_partial_records_on_failure_and_cancellation() {
    // 1. Mid-crawl failure preserves page 1 partial records in CrawlError
    let fail_transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            title: "T".to_string(),
            owner: "O".to_string(),
            create_time: None,
        },
        vec![
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_A, ID_A, "page1", 0)],
                next_cursor: Some("20".to_string()),
                has_more: true,
                skipped_non_text: 0,
            }),
            Err(DouyinFetchError::RateLimited(Some(30))),
        ],
        vec![],
    );
    let crawler = DouyinCommentCrawler::new(fail_transport).with_page_delay(Duration::ZERO);
    let err = crawler
        .crawl_comments(VIDEO_ID_STR, false, 5)
        .await
        .unwrap_err();
    assert_eq!(err.records.len(), 1);
    assert_eq!(err.records[0].comment_id, ID_A_I64);
    assert!(err.message.contains("第 2 页"));

    // 2. Cancellation during page 2 returns promptly with page 1 partial records
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut cancel_transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            title: "T".to_string(),
            owner: "O".to_string(),
            create_time: None,
        },
        vec![
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_A, ID_A, "page1", 0)],
                next_cursor: Some("20".to_string()),
                has_more: true,
                skipped_non_text: 0,
            }),
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_B, ID_B, "page2", 0)],
                next_cursor: None,
                has_more: false,
                skipped_non_text: 0,
            }),
        ],
        vec![],
    );
    cancel_transport.gate_started = Some(started.clone());
    cancel_transport.gate_release = Some(release.clone());
    cancel_transport.block_on_comment_call = 2;

    let token = CancelToken::new();
    let crawler = DouyinCommentCrawler::new(cancel_transport)
        .with_page_delay(Duration::ZERO)
        .with_cancel_token(token.clone());
    let t0 = Instant::now();
    let handle = tokio::spawn(async move { crawler.crawl_comments(VIDEO_ID_STR, false, 5).await });
    started.notified().await;
    token.cancel();
    let partial = handle.await.unwrap().unwrap();
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].comment_id, ID_A_I64);
    release.notify_waiters();
}

#[tokio::test]
async fn test_crawler_default_reply_page_cap_and_reply_warning() {
    // 1. Default per-thread reply page cap is DEFAULT_DOUYIN_MAX_REPLY_PAGES (10) even when has_more stays true
    let make_reply_pages = || {
        (1..=25u64)
            .map(|idx| {
                let cid = format!("{}", 7_401_234_567_890_124_000_u64 + idx);
                Ok(DouyinPage {
                    comments: vec![mk_dy_comment(&cid, ID_A, &format!("reply {idx}"), 0)],
                    next_cursor: Some((idx * 10).to_string()),
                    has_more: true,
                    skipped_non_text: 0,
                })
            })
            .collect::<Vec<_>>()
    };
    let cap_transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            ..Default::default()
        },
        vec![Ok(DouyinPage {
            comments: vec![mk_dy_comment(ID_A, ID_A, "root", 25)],
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        })],
        make_reply_pages(),
    );
    let crawler = DouyinCommentCrawler::new(cap_transport).with_page_delay(Duration::ZERO);
    let results = crawler.crawl_comments(VIDEO_ID_STR, true, 5).await.unwrap();
    // 1 root + 10 default capped reply pages = 11 comments
    assert_eq!(DEFAULT_DOUYIN_MAX_REPLY_PAGES, 10);
    assert_eq!(results.len(), 1 + DEFAULT_DOUYIN_MAX_REPLY_PAGES);

    // Explicitly overriding with_max_reply_pages(20) fetches 1 + 20 = 21 comments
    let custom_cap_transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            ..Default::default()
        },
        vec![Ok(DouyinPage {
            comments: vec![mk_dy_comment(ID_A, ID_A, "root", 25)],
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        })],
        make_reply_pages(),
    );
    let custom_crawler = DouyinCommentCrawler::new(custom_cap_transport)
        .with_page_delay(Duration::ZERO)
        .with_max_reply_pages(20);
    let custom_results = custom_crawler
        .crawl_comments(VIDEO_ID_STR, true, 5)
        .await
        .unwrap();
    assert_eq!(custom_results.len(), 21);

    // 2. Reply failure records warning while keeping partial replies and succeeding overall
    let warn_transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            ..Default::default()
        },
        vec![Ok(DouyinPage {
            comments: vec![mk_dy_comment(ID_A, ID_A, "root", 5)],
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        })],
        vec![
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_B, ID_A, "reply page 1", 0)],
                next_cursor: Some("10".to_string()),
                has_more: true,
                skipped_non_text: 0,
            }),
            Err(DouyinFetchError::VerificationRequired),
        ],
    );
    let warn_crawler = DouyinCommentCrawler::new(warn_transport).with_page_delay(Duration::ZERO);
    let warn_results = warn_crawler
        .crawl_comments(VIDEO_ID_STR, true, 5)
        .await
        .unwrap();
    assert_eq!(warn_results.len(), 2);
    assert_eq!(warn_crawler.reply_warnings().len(), 1);
    assert!(warn_crawler.reply_warnings()[0].contains(ID_A));
}

#[test]
fn test_parse_inline_reply_comment_and_malformed_fallback() {
    let reply_1 = "7401234567890123501";
    let reply_2 = "7401234567890123502";
    let root_null = "7401234567890123510";
    let root_empty = "7401234567890123511";
    let root_malformed = "7401234567890123512";

    let raw = format!(
        r#"{{
            "status_code": 0,
            "has_more": 0,
            "comments": [
                {{
                    "cid": {ID_A},
                    "aweme_id": {VIDEO_ID_STR},
                    "reply_id": 0,
                    "text": "完整内联主评",
                    "digg_count": 5,
                    "reply_comment_total": 2,
                    "create_time": 1717200000,
                    "user": {{ "uid": "10", "nickname": "楼主" }},
                    "reply_comment": [
                        {{
                            "cid": {reply_1},
                            "aweme_id": {VIDEO_ID_STR},
                            "reply_id": {ID_A},
                            "reply_to_reply_id": 0,
                            "text": "内联回复一",
                            "digg_count": 3,
                            "create_time": 1717200010,
                            "ip_label": "IP属地：北京",
                            "user": {{ "uid": "11", "nickname": "路人一" }}
                        }},
                        {{
                            "cid": {reply_2},
                            "aweme_id": {VIDEO_ID_STR},
                            "reply_id": {ID_A},
                            "reply_to_reply_id": {reply_1},
                            "text": "内联回复二",
                            "digg_count": 1,
                            "create_time": 1717200020,
                            "user": {{ "uid": "12", "nickname": "路人二" }}
                        }}
                    ]
                }},
                {{
                    "cid": {root_null},
                    "text": "null inline",
                    "user": {{ "nickname": "用户N" }},
                    "reply_comment": null
                }},
                {{
                    "cid": {root_empty},
                    "text": "empty inline",
                    "user": {{ "nickname": "用户E" }},
                    "reply_comment": []
                }},
                {{
                    "cid": {root_malformed},
                    "text": "malformed stub",
                    "reply_comment_total": 1,
                    "user": {{ "nickname": "用户M" }},
                    "reply_comment": [
                        {{
                            "cid": "7401234567890123599",
                            "text": "缺少昵称的残缺预览",
                            "user": {{ "uid": "99" }}
                        }}
                    ]
                }}
            ]
        }}"#
    );

    let page = parse_douyin_comments_json(&raw, VIDEO_ID_STR).unwrap();
    assert_eq!(page.comments.len(), 4);

    assert_eq!(page.comments[0].inline_replies.len(), 2);
    assert_eq!(page.comments[0].inline_replies[0].cid, reply_1);
    assert_eq!(page.comments[0].inline_replies[0].root_cid, ID_A);
    assert_eq!(page.comments[0].inline_replies[1].cid, reply_2);
    assert_eq!(
        page.comments[0].inline_replies[1].parent_cid.as_deref(),
        Some(reply_1)
    );

    assert!(page.comments[1].inline_replies.is_empty());
    assert!(page.comments[2].inline_replies.is_empty());
    assert!(
        page.comments[3].inline_replies.is_empty(),
        "malformed reply_comment preview must be discarded without failing main page"
    );
}

#[tokio::test]
async fn test_crawler_reuses_complete_inline_replies_and_skips_api() {
    struct CountingTransport {
        video: DouyinVideo,
        comment_pages: Mutex<VecDeque<DouyinPage>>,
        reply_pages: Mutex<VecDeque<DouyinPage>>,
        reply_calls: Arc<AtomicUsize>,
    }

    impl DouyinTransport for CountingTransport {
        fn resolve_video<'a>(
            &'a self,
            _target: &'a CrawlTarget,
            _cancel: &'a CancelToken,
        ) -> DouyinFuture<'a, DouyinVideo> {
            let v = self.video.clone();
            Box::pin(async move { Ok(v) })
        }

        fn fetch_comments<'a>(
            &'a self,
            _req: &'a CommentPageRequest,
            _cancel: &'a CancelToken,
        ) -> DouyinFuture<'a, DouyinPage> {
            let page = self.comment_pages.lock().unwrap().pop_front().unwrap();
            Box::pin(async move { Ok(page) })
        }

        fn fetch_replies<'a>(
            &'a self,
            _req: &'a ReplyPageRequest,
            _cancel: &'a CancelToken,
        ) -> DouyinFuture<'a, DouyinPage> {
            self.reply_calls.fetch_add(1, Ordering::SeqCst);
            let page = self
                .reply_pages
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_default();
            Box::pin(async move { Ok(page) })
        }
    }

    // Case A: complete text inline reply + complete pure-sticker inline reply -> 0 fetch_replies calls
    let reply_calls_a = Arc::new(AtomicUsize::new(0));
    let logs_a: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_a_cb = Arc::clone(&logs_a);

    let root2_cid = "7401234567890123600";
    let inline_text_cid = "7401234567890123601";
    let inline_sticker_cid = "7401234567890123602";

    let mut root1 = mk_dy_comment(ID_A, ID_A, "文本内联主评", 1);
    root1.inline_replies = vec![mk_dy_comment(inline_text_cid, ID_A, "内联回复", 0)];

    let mut root2 = mk_dy_comment(root2_cid, root2_cid, "表情包内联主评", 1);
    root2.inline_replies = vec![DouyinComment {
        cid: inline_sticker_cid.to_string(),
        aweme_id: VIDEO_ID_STR.to_string(),
        root_cid: root2_cid.to_string(),
        parent_cid: None,
        user_id: Some("u2".to_string()),
        nickname: "贴纸用户".to_string(),
        text: String::new(),
        like_count: 0,
        reply_count: 0,
        create_time: 1_717_200_100,
        ip_location: None,
        has_non_text_attachment: true,
        inline_replies: Vec::new(),
    }];

    let transport_a = CountingTransport {
        video: DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            ..Default::default()
        },
        comment_pages: Mutex::new(VecDeque::from([DouyinPage {
            comments: vec![root1, root2],
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        }])),
        reply_pages: Mutex::new(VecDeque::new()),
        reply_calls: Arc::clone(&reply_calls_a),
    };

    let crawler_a = DouyinCommentCrawler::new(transport_a)
        .with_page_delay(Duration::ZERO)
        .with_progress_callback(move |msg| {
            logs_a_cb.lock().unwrap().push(msg.to_string());
        });
    let res_a = crawler_a.crawl_comments(VIDEO_ID_STR, true, 5).await.unwrap();

    assert_eq!(reply_calls_a.load(Ordering::SeqCst), 0);
    assert_eq!(res_a.len(), 3);
    assert_eq!(res_a[0].comment_id, ID_A_I64);
    assert_eq!(res_a[1].comment_id, 7_401_234_567_890_123_601);
    assert_eq!(res_a[2].comment_id, 7_401_234_567_890_123_600);
    assert_eq!(crawler_a.skipped_non_text(), 1);
    assert!(logs_a
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("内联回复")));

    // Case B: incomplete inline preview (reply_count=2, inline=1) -> fetches API once, deduplicates
    let reply_calls_b = Arc::new(AtomicUsize::new(0));
    let mut partial_root = mk_dy_comment(ID_A, ID_A, "部分预览主评", 2);
    partial_root.inline_replies = vec![mk_dy_comment(ID_B, ID_A, "预览回复", 0)];
    let reply_fresh_cid = "7401234567890123701";

    let transport_b = CountingTransport {
        video: DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            ..Default::default()
        },
        comment_pages: Mutex::new(VecDeque::from([DouyinPage {
            comments: vec![partial_root],
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        }])),
        reply_pages: Mutex::new(VecDeque::from([DouyinPage {
            comments: vec![
                mk_dy_comment(ID_B, ID_A, "预览回复", 0),
                mk_dy_comment(reply_fresh_cid, ID_A, "完整第二条回复", 0),
            ],
            next_cursor: None,
            has_more: false,
            skipped_non_text: 0,
        }])),
        reply_calls: Arc::clone(&reply_calls_b),
    };

    let crawler_b = DouyinCommentCrawler::new(transport_b).with_page_delay(Duration::ZERO);
    let res_b = crawler_b.crawl_comments(VIDEO_ID_STR, true, 5).await.unwrap();
    assert_eq!(reply_calls_b.load(Ordering::SeqCst), 1);
    assert_eq!(res_b.len(), 3);
    assert_eq!(res_b[0].comment_id, ID_A_I64);
    assert_eq!(res_b[1].comment_id, ID_B_I64);
    assert_eq!(res_b[2].comment_id, 7_401_234_567_890_123_701);
}

#[tokio::test]
async fn test_crawler_concurrent_reply_workers_default_page_size_and_live_logs() {
    struct ConcurrentBarrierTransport {
        barrier: Arc<Barrier>,
        seen_comment_counts: Arc<Mutex<Vec<usize>>>,
        seen_reply_counts: Arc<Mutex<Vec<usize>>>,
    }

    impl DouyinTransport for ConcurrentBarrierTransport {
        fn resolve_video<'a>(
            &'a self,
            _target: &'a CrawlTarget,
            _cancel: &'a CancelToken,
        ) -> DouyinFuture<'a, DouyinVideo> {
            Box::pin(async move {
                Ok(DouyinVideo {
                    aweme_id: VIDEO_ID_STR.to_string(),
                    canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
                    ..Default::default()
                })
            })
        }

        fn fetch_comments<'a>(
            &'a self,
            req: &'a CommentPageRequest,
            _cancel: &'a CancelToken,
        ) -> DouyinFuture<'a, DouyinPage> {
            self.seen_comment_counts.lock().unwrap().push(req.count);
            Box::pin(async move {
                Ok(DouyinPage {
                    comments: vec![
                        mk_dy_comment(ID_A, ID_A, "root1", 1),
                        mk_dy_comment(ID_B, ID_B, "root2", 1),
                    ],
                    next_cursor: None,
                    has_more: false,
                    skipped_non_text: 0,
                })
            })
        }

        fn fetch_replies<'a>(
            &'a self,
            req: &'a ReplyPageRequest,
            _cancel: &'a CancelToken,
        ) -> DouyinFuture<'a, DouyinPage> {
            self.seen_reply_counts.lock().unwrap().push(req.count);
            let barrier = Arc::clone(&self.barrier);
            let root_cid = req.comment_id.clone();
            Box::pin(async move {
                // Requires 2 concurrent workers to both reach the barrier without deadlocking.
                barrier.wait().await;
                let reply_cid = if root_cid == ID_A {
                    "7401234567890123801"
                } else {
                    "7401234567890123802"
                };
                Ok(DouyinPage {
                    comments: vec![mk_dy_comment(reply_cid, &root_cid, "concurrent reply", 0)],
                    next_cursor: None,
                    has_more: false,
                    skipped_non_text: 0,
                })
            })
        }
    }

    let seen_comment_counts = Arc::new(Mutex::new(Vec::new()));
    let seen_reply_counts = Arc::new(Mutex::new(Vec::new()));
    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_cb = Arc::clone(&logs);

    let transport = ConcurrentBarrierTransport {
        barrier: Arc::new(Barrier::new(2)),
        seen_comment_counts: Arc::clone(&seen_comment_counts),
        seen_reply_counts: Arc::clone(&seen_reply_counts),
    };

    // Intentionally use untouched defaults (page_size=50, max_reply_workers=2, page_delay=400ms).
    let crawler = DouyinCommentCrawler::new(transport).with_progress_callback(move |msg| {
        logs_cb.lock().unwrap().push(msg.to_string());
    });

    let results = tokio::time::timeout(
        Duration::from_secs(3),
        crawler.crawl_comments(VIDEO_ID_STR, true, 5),
    )
    .await
    .expect("2 concurrent reply workers must cross barrier well within 3s")
    .unwrap();

    assert_eq!(DEFAULT_DOUYIN_PAGE_SIZE, 50);
    assert_eq!(
        seen_comment_counts.lock().unwrap().as_slice(),
        &[DEFAULT_DOUYIN_PAGE_SIZE]
    );
    assert_eq!(
        seen_reply_counts.lock().unwrap().as_slice(),
        &[DEFAULT_DOUYIN_PAGE_SIZE, DEFAULT_DOUYIN_PAGE_SIZE]
    );

    // Deterministic order: [root1, root2, reply_of_root1, reply_of_root2]
    assert_eq!(results.len(), 4);
    assert_eq!(results[0].comment_id, ID_A_I64);
    assert_eq!(results[1].comment_id, ID_B_I64);
    assert_eq!(results[2].comment_id, 7_401_234_567_890_123_801);
    assert_eq!(results[3].comment_id, 7_401_234_567_890_123_802);

    let captured_logs = logs.lock().unwrap();
    assert!(captured_logs.iter().any(|l| l.contains("第 1 页获取到")));
    let reply_progress_lines: Vec<&String> = captured_logs
        .iter()
        .filter(|l| l.contains("回复拉取进度"))
        .collect();
    assert!(!reply_progress_lines.is_empty());
    let re_page = Regex::new(r"第\s*\d+\s*页").unwrap();
    for line in reply_progress_lines {
        assert!(
            !re_page.is_match(line),
            "sub-reply progress line must never match RE_PAGE_NUM: {line}"
        );
    }
}

#[tokio::test]
async fn test_crawler_adaptive_rate_limit_backoff_and_retry() {
    let transport = MockDouyinTransport::new(
        DouyinVideo {
            aweme_id: VIDEO_ID_STR.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{VIDEO_ID_STR}"),
            ..Default::default()
        },
        vec![
            Err(DouyinFetchError::RateLimited(Some(0))),
            Ok(DouyinPage {
                comments: vec![mk_dy_comment(ID_A, ID_A, "retried ok", 0)],
                next_cursor: None,
                has_more: false,
                skipped_non_text: 0,
            }),
        ],
        vec![],
    );

    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_cb = Arc::clone(&logs);

    let crawler = DouyinCommentCrawler::new(transport)
        .with_page_delay(Duration::from_millis(10))
        .with_rate_limit_retries(2)
        .with_progress_callback(move |msg| {
            logs_cb.lock().unwrap().push(msg.to_string());
        });

    let results = crawler.crawl_comments(VIDEO_ID_STR, false, 5).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].comment_id, ID_A_I64);
    assert_eq!(results[0].content, "retried ok");

    let captured = logs.lock().unwrap();
    assert!(
        captured
            .iter()
            .any(|l| l.contains("触发抖音频率限制") && l.contains("重试 (1/2)")),
        "expected backoff retry log, got: {captured:?}"
    );
}

// ============================================================
//  4. RunStore Douyin Save/Reload & Legacy Bilibili Parity
// ============================================================

#[test]
fn test_run_store_douyin_roundtrip_schema_v2_untouched_and_legacy_parity() {
    let tmp = TempDir::new().unwrap();
    let store = RunStore::new(Some(tmp.path().to_path_buf())).unwrap();

    // 1. Douyin run with schema_version=2 analysis attempt preserved
    let dy_run = new_run_id();
    store
        .create_run(
            &dy_run,
            TaskKind::CrawlAndAnalyze,
            &json!({"platform": "douyin", "input": VIDEO_ID_STR}),
        )
        .unwrap();

    let dy_comments = sample_douyin_comments();
    let dy_arts = store
        .save_platform_comments(&dy_run, CommentEncoding::DouyinV1, &dy_comments)
        .unwrap();

    // Seed schema_version = 2 via analysis attempt
    let attempt_id = format!("task-{}", new_run_id());
    let ana_arts = store
        .save_analysis(
            &dy_run,
            &json!({"summary": "抖音分析完成", "report_markdown": "# 抖音舆论分析报告"}),
            None,
            Some(&attempt_id),
        )
        .unwrap();
    store
        .update_analysis_attempt(
            &dy_run,
            &json!({
                "attempt_id": attempt_id,
                "started_at": "2026-01-01T00:00:00",
                "finished_at": "2026-01-01T00:00:01",
                "status": RunStatus::COMPLETED,
                "stage": "分析完成",
                "artifacts": ana_arts,
                "counts": {},
                "summary": "抖音分析完成",
                "warnings": [],
                "error": Value::Null,
                "error_code": Value::Null
            }),
            None,
        )
        .unwrap();

    // Verify schema_version == 2 stays untouched and Douyin comments reload accurately
    let manifest = store.read_manifest(&dy_run).unwrap();
    assert_eq!(manifest["schema_version"], json!(2));
    assert_eq!(manifest["platform"], json!("douyin"));
    assert_eq!(manifest["comment_encoding"], json!("douyin_v1"));

    let raw_json: Value =
        serde_json::from_str(&fs::read_to_string(&dy_arts["comments_json"]).unwrap()).unwrap();
    assert_eq!(raw_json[0]["comment_id"], json!(ID_A));
    assert_eq!(raw_json[1]["comment_id"], json!(ID_B));
    assert_eq!(raw_json[0]["user_level"], Value::Null);

    let csv_text = fs::read_to_string(&dy_arts["comments_csv"]).unwrap();
    assert!(!csv_text.contains("用户等级"));
    assert!(csv_text.contains(ID_A));
    assert!(csv_text.contains(ID_B));

    let reloaded_dy = store.load_platform_comments(&dy_run).unwrap();
    assert_eq!(reloaded_dy, dy_comments);

    // 2. Legacy Bilibili run parity (no platform/comment_encoding fields -> defaults to BilibiliV1)
    let bili_run_legacy = new_run_id();
    let bili_run_platform = new_run_id();
    store
        .create_run(&bili_run_legacy, TaskKind::Crawl, &json!({"input": "BV1xx411c7mD"}))
        .unwrap();
    store
        .create_run(&bili_run_platform, TaskKind::Crawl, &json!({"input": "BV1xx411c7mD"}))
        .unwrap();

    let bili_comments = vec![Comment {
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
        ctime: 1_717_200_000,
        ctime_text: "2024-06-01 08:00:00".to_string(),
        ip_location: "上海".to_string(),
    }];
    let arts_legacy = store.save_comments(&bili_run_legacy, &bili_comments).unwrap();
    let arts_platform = store
        .save_platform_comments(&bili_run_platform, CommentEncoding::BilibiliV1, &bili_comments)
        .unwrap();

    assert_eq!(
        fs::read(&arts_legacy["comments_json"]).unwrap(),
        fs::read(&arts_platform["comments_json"]).unwrap()
    );
    assert_eq!(
        fs::read(&arts_legacy["comments_csv"]).unwrap(),
        fs::read(&arts_platform["comments_csv"]).unwrap()
    );
    assert_eq!(
        store.load_platform_comments(&bili_run_legacy).unwrap(),
        bili_comments
    );
    assert_eq!(
        store.load_platform_comments(&bili_run_platform).unwrap(),
        bili_comments
    );
}

// ============================================================
//  5. Douyin Cookie Secret Scrubbing
// ============================================================

#[test]
fn test_douyin_cookie_secrets_scrubbing() {
    assert_eq!(ENV_DOUYIN_COOKIE, "DOUYIN_COOKIE");

    let cookie = "sessionid=dy-sess-canary-1111; sessionid_ss=dy-ss-canary-2222; ttwid=dy-ttwid-canary-3333; passport_csrf_token=dy-csrf-canary-4444; odin_tt=dy-odin-canary-5555; s_v_web_id=public-device-token";
    register_cookie_secrets(cookie);

    for secret in [
        "dy-sess-canary-1111",
        "dy-ss-canary-2222",
        "dy-ttwid-canary-3333",
        "dy-csrf-canary-4444",
        "dy-odin-canary-5555",
    ] {
        let scrubbed = scrub(&format!("leaked {secret} in log"));
        assert!(!scrubbed.contains(secret), "secret {secret} must be scrubbed");
        assert!(scrubbed.contains(REDACTED));
    }

    let val = scrub_json_value(
        &json!({"msg": "ttwid=dy-ttwid-canary-3333; s_v_web_id=public-device-token"}),
    );
    assert!(!val["msg"].as_str().unwrap().contains("dy-ttwid-canary-3333"));
    assert!(val["msg"].as_str().unwrap().contains("public-device-token"));

    let resolved = resolve_douyin_cookie(" sessionid=dy-explicit-canary-9999 ");
    assert_eq!(resolved, "sessionid=dy-explicit-canary-9999");
    assert!(!scrub("err dy-explicit-canary-9999").contains("dy-explicit-canary-9999"));
}
