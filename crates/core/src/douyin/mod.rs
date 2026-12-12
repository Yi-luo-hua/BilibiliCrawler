//! Douyin comment domain models, URL/short-link handling, JSON parsers, mapping, and crawler.

pub mod crawler;
pub mod mapping;
pub mod models;
pub mod target;
pub mod transport;

pub use crawler::{
    DouyinCommentCrawler, DEFAULT_DOUYIN_MAX_REPLY_PAGES, DEFAULT_DOUYIN_MAX_REPLY_WORKERS,
    DEFAULT_DOUYIN_PAGE_DELAY_MS, DEFAULT_DOUYIN_PAGE_SIZE,
};
pub use mapping::{
    douyin_comment_to_core, douyin_video_to_target_info, normalize_douyin_ip_location,
};
pub use models::{
    CommentPageRequest, DouyinComment, DouyinFetchError, DouyinPage, DouyinVideo, ReplyPageRequest,
};
pub use target::{
    contains_douyin_host_url, extract_douyin_target, resolve_short_link_http, DOUYIN_ALLOWED_HOSTS,
};
pub use transport::{
    parse_douyin_comments_json, parse_douyin_replies_json, parse_douyin_video_detail_json,
    DouyinFuture, DouyinTransport,
};
