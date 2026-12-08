//! Configuration constants and endpoint definitions for Bilibili crawler.

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, ORIGIN, REFERER, USER_AGENT};
use std::time::Duration;

// Bilibili comment API endpoints
pub const COMMENT_API_URL: &str = "https://api.bilibili.com/x/v2/reply/main";
pub const COMMENT_WBI_API_URL: &str = "https://api.bilibili.com/x/v2/reply/wbi/main";
pub const REPLY_API_URL: &str = "https://api.bilibili.com/x/v2/reply/reply";
pub const NAV_API_URL: &str = "https://api.bilibili.com/x/web-interface/nav";

// Video info API
pub const VIDEO_INFO_API_URL: &str = "https://api.bilibili.com/x/web-interface/view";

// Dynamic detail API (new version)
pub const DYNAMIC_DETAIL_API_URL: &str = "https://api.bilibili.com/x/polymer/web-dynamic/v1/detail";

// Article info API
pub const ARTICLE_INFO_API_URL: &str = "https://api.bilibili.com/x/article/viewinfo";

// User space dynamics & following feed APIs
pub const SPACE_DYNAMICS_API_URL: &str = "https://api.bilibili.com/x/polymer/web-dynamic/v1/feed/space";
pub const FOLLOWING_FEED_API_URL: &str = "https://api.bilibili.com/x/polymer/web-dynamic/v1/feed/all";
pub const OPUS_BASE_URL: &str = "https://www.bilibili.com/opus";

// QR code login APIs
pub const PASSPORT_QR_GENERATE_URL: &str =
    "https://passport.bilibili.com/x/passport-login/web/qrcode/generate";
pub const PASSPORT_QR_POLL_URL: &str =
    "https://passport.bilibili.com/x/passport-login/web/qrcode/poll";

// Default HTTP headers
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
pub const DEFAULT_REFERER: &str = "https://www.bilibili.com/";
pub const DEFAULT_ACCEPT: &str = "application/json, text/plain, */*";
pub const DEFAULT_ACCEPT_LANGUAGE: &str = "zh-CN,zh;q=0.9,en;q=0.8";
pub const DEFAULT_ORIGIN: &str = "https://www.bilibili.com";

// Request configuration
pub const REQUEST_TIMEOUT: u64 = 10;
pub const REQUEST_DELAY_MIN: f64 = 0.1;
pub const REQUEST_DELAY_MAX: f64 = 2.0;
pub const REQUEST_DELAY_DEFAULT: f64 = 0.15;
pub const MAX_RETRIES: usize = 3;

// Pagination configuration
pub const DEFAULT_PAGE_SIZE: usize = 30;
pub const MAX_PAGES: usize = 1000;
pub const MAX_DYNAMICS_PAGES: usize = 100;

// Concurrency configuration
pub const MAX_REPLY_WORKERS: usize = 4;

// CSV export configuration
pub const CSV_ENCODING: &str = "utf-8-sig";

/// Build the default Bilibili HTTP header map.
pub fn default_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    headers.insert(REFERER, HeaderValue::from_static(DEFAULT_REFERER));
    headers.insert(ACCEPT, HeaderValue::from_static(DEFAULT_ACCEPT));
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static(DEFAULT_ACCEPT_LANGUAGE),
    );
    headers.insert(ORIGIN, HeaderValue::from_static(DEFAULT_ORIGIN));
    headers
}

/// Configurable Bilibili API endpoints (defaults to production Bilibili URLs).
#[derive(Debug, Clone)]
pub struct ApiEndpoints {
    pub comment_api_url: String,
    pub comment_wbi_api_url: String,
    pub reply_api_url: String,
    pub nav_api_url: String,
    pub video_info_api_url: String,
    pub dynamic_detail_api_url: String,
    pub article_info_api_url: String,
    pub space_dynamics_api_url: String,
    pub following_feed_api_url: String,
    pub opus_base_url: String,
    pub passport_qr_generate_url: String,
    pub passport_qr_poll_url: String,
}

impl Default for ApiEndpoints {
    fn default() -> Self {
        Self {
            comment_api_url: COMMENT_API_URL.to_string(),
            comment_wbi_api_url: COMMENT_WBI_API_URL.to_string(),
            reply_api_url: REPLY_API_URL.to_string(),
            nav_api_url: NAV_API_URL.to_string(),
            video_info_api_url: VIDEO_INFO_API_URL.to_string(),
            dynamic_detail_api_url: DYNAMIC_DETAIL_API_URL.to_string(),
            article_info_api_url: ARTICLE_INFO_API_URL.to_string(),
            space_dynamics_api_url: SPACE_DYNAMICS_API_URL.to_string(),
            following_feed_api_url: FOLLOWING_FEED_API_URL.to_string(),
            opus_base_url: OPUS_BASE_URL.to_string(),
            passport_qr_generate_url: PASSPORT_QR_GENERATE_URL.to_string(),
            passport_qr_poll_url: PASSPORT_QR_POLL_URL.to_string(),
        }
    }
}

impl ApiEndpoints {
    /// Point every endpoint at a local/mock HTTP base URL (preserving Bilibili URL paths).
    pub fn with_base_url(base_url: &str) -> Self {
        let base = base_url.trim_end_matches('/');
        Self {
            comment_api_url: format!("{base}/x/v2/reply/main"),
            comment_wbi_api_url: format!("{base}/x/v2/reply/wbi/main"),
            reply_api_url: format!("{base}/x/v2/reply/reply"),
            nav_api_url: format!("{base}/x/web-interface/nav"),
            video_info_api_url: format!("{base}/x/web-interface/view"),
            dynamic_detail_api_url: format!("{base}/x/polymer/web-dynamic/v1/detail"),
            article_info_api_url: format!("{base}/x/article/viewinfo"),
            space_dynamics_api_url: format!("{base}/x/polymer/web-dynamic/v1/feed/space"),
            following_feed_api_url: format!("{base}/x/polymer/web-dynamic/v1/feed/all"),
            opus_base_url: format!("{base}/opus"),
            passport_qr_generate_url: format!("{base}/x/passport-login/web/qrcode/generate"),
            passport_qr_poll_url: format!("{base}/x/passport-login/web/qrcode/poll"),
        }
    }
}

/// Request timing and retry settings for [`crate::api::BilibiliApi`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub timeout: Duration,
    pub delay_min: Duration,
    pub delay_default: Duration,
    pub delay_max: Duration,
    pub max_retries: usize,
    pub retry_base_backoff: Duration,
    pub page_size: usize,
    pub endpoints: ApiEndpoints,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(REQUEST_TIMEOUT),
            delay_min: Duration::from_secs_f64(REQUEST_DELAY_MIN),
            delay_default: Duration::from_secs_f64(REQUEST_DELAY_DEFAULT),
            delay_max: Duration::from_secs_f64(REQUEST_DELAY_MAX),
            max_retries: MAX_RETRIES,
            retry_base_backoff: Duration::from_secs(1),
            page_size: DEFAULT_PAGE_SIZE,
            endpoints: ApiEndpoints::default(),
        }
    }
}
