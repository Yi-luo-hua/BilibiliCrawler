//! Core crawler library (`bilibili_crawler_core`).
//!
//! Provides high-performance async Bilibili & Douyin crawler support, WBI signing,
//! adaptive rate limiting, pipelined comment & dynamic crawlers, UTF-8 BOM CSV export,
//! credential & path resolution, domain models, pure-Rust SVG QR rendering, and atomic
//! on-disk `RunStore` persistence.

pub mod api;
pub mod comment_codec;
pub mod comment_crawler;
pub mod config;
pub mod credentials;
pub mod data_processor;
pub mod douyin;
pub mod dynamic_crawler;
pub mod exporter;
pub mod helpers;
pub mod models;
pub mod paths;
pub mod platform;
pub mod run_store;

// Ergonomic crate-root re-exports for downstream workspace crates.
pub use api::{
    derive_wbi_mixin_key, extract_login_cookies, render_qrcode_data_url, render_qrcode_svg,
    sign_wbi_params, sign_wbi_params_with_ts, AdaptiveRateLimiter, BilibiliApi, BilibiliLoginCheck,
    MIXIN_KEY_ENC_TAB,
};
pub use comment_codec::{
    deserialize_comments_for_encoding, parse_exact_i64_id, serialize_comments_for_encoding,
};
pub use comment_crawler::{CancelToken, CommentCrawler, ProgressCallback};
pub use config::{ApiEndpoints, ClientConfig};
pub use credentials::{
    cookie_status, has_llm_credentials, parse_cookie_header, register_cookie_secrets,
    register_env_secrets, register_secret, resolve_bilibili_cookie, resolve_douyin_cookie,
    resolve_llm_credentials, resolve_llm_profile, scrub, scrub_json_value, CookieStatus,
    LlmCredentials, LlmProfile, ENV_COOKIE, ENV_DOUYIN_COOKIE,
};
pub use data_processor::{CommentFilter, DataProcessor};
pub use douyin::{
    douyin_comment_to_core, douyin_video_to_target_info, extract_douyin_target,
    normalize_douyin_ip_location, parse_douyin_comments_json, parse_douyin_replies_json,
    parse_douyin_video_detail_json, resolve_short_link_http, CommentPageRequest, DouyinComment,
    DouyinCommentCrawler, DouyinFetchError, DouyinFuture, DouyinPage, DouyinTransport, DouyinVideo,
    ReplyPageRequest, DOUYIN_ALLOWED_HOSTS,
};
pub use dynamic_crawler::DynamicCrawler;
pub use exporter::{
    sanitize_cell, CommentExportProfile, CsvExporter, DOUYIN_COMMENT_COLUMNS,
    DOUYIN_COMMENT_COLUMN_MAPPING,
};
pub use helpers::{
    extract_avid, extract_bvid, extract_cvid, extract_dynamic_id, extract_uid, parse_input,
    parse_video_id, validate_bvid, ContentType, ParsedInput,
};
pub use models::{
    mark_untrusted, CallerPolicy, Comment, CommentStats, CrawlError, Dynamic, ErrorCode, EventKind,
    RunStatus, ServiceError, TargetInfo, TaskEvent, TaskKind, TaskOutcome, TaskSnapshot,
};
pub use platform::{parse_crawl_target, CommentEncoding, CommentSort, CrawlTarget, Platform};
pub use run_store::{new_run_id, sanitize_params, validate_png_bytes, RunStore};
