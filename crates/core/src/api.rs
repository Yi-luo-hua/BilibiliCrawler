//! Async Bilibili HTTP API client with WBI signing, adaptive rate limiting, and SVG QR rendering.

use crate::config::{default_headers, ApiEndpoints, ClientConfig};
use crate::credentials::register_cookie_secrets;
use crate::models::{ErrorCode, ServiceError};
use base64::Engine;
use md5::{Digest, Md5};
use qrcode::render::svg;
use qrcode::QrCode;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderValue, COOKIE, REFERER, SET_COOKIE};
use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Exact Bilibili WBI mixin key permutation table.
pub const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32,
    15, 50, 10, 31, 58, 3, 45, 35,
    27, 43, 5, 49, 33, 9, 42, 19,
    29, 28, 14, 39, 12, 38, 41, 13,
    37, 48, 7, 16, 24, 55, 40, 61,
    26, 17, 0, 1, 60, 51, 30, 4,
    22, 25, 54, 21, 56, 59, 6, 63,
    57, 62, 11, 36, 20, 34, 44, 52,
];

const WBI_CACHE_TTL: Duration = Duration::from_secs(3600);
const QR_COOKIE_NAMES: &[&str] = &["SESSDATA", "bili_jct", "DedeUserID", "sid"];

static RE_WBI_KEY_PART: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/([^/]+)\.(?:png|jpg|jpeg|webp)").unwrap());

/// Derive the 32-character WBI mixin key from `img_url` and `sub_url`.
pub fn derive_wbi_mixin_key(img_url: &str, sub_url: &str) -> Option<String> {
    let combined = format!("{img_url}{sub_url}");
    let mut raw_key = String::new();
    for caps in RE_WBI_KEY_PART.captures_iter(&combined) {
        if let Some(part) = caps.get(1) {
            raw_key.push_str(part.as_str());
        }
    }
    let chars: Vec<char> = raw_key.chars().collect();
    if chars.len() < 64 {
        return None;
    }
    let mixin: String = MIXIN_KEY_ENC_TAB
        .iter()
        .take(32)
        .map(|&idx| chars[idx])
        .collect();
    Some(mixin)
}

/// Percent-encode a string matching Python's `urllib.parse.quote_plus`.
fn quote_plus(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push('%');
                out.push_str(&format!("{other:02X}"));
            }
        }
    }
    out
}

/// Encode query pairs in lexicographic key order matching Python `urllib.parse.urlencode(dict(sorted(...)))`.
pub fn urlencode_sorted(params: &BTreeMap<String, String>) -> String {
    let mut encoded = String::new();
    for (idx, (k, v)) in params.iter().enumerate() {
        if idx > 0 {
            encoded.push('&');
        }
        encoded.push_str(&quote_plus(k));
        encoded.push('=');
        encoded.push_str(&quote_plus(v));
    }
    encoded
}

/// Sign Bilibili WBI parameters with an explicit Unix timestamp `wts`.
pub fn sign_wbi_params_with_ts(
    params: &[(String, String)],
    mixin_key: &str,
    wts: i64,
) -> Vec<(String, String)> {
    let mut sorted: BTreeMap<String, String> = params.iter().cloned().collect();
    sorted.insert("wts".to_string(), wts.to_string());
    let encoded = urlencode_sorted(&sorted);

    let mut hasher = Md5::new();
    hasher.update(encoded.as_bytes());
    hasher.update(mixin_key.as_bytes());
    let digest = hasher.finalize();
    let mut w_rid = String::with_capacity(32);
    for byte in digest {
        w_rid.push_str(&format!("{byte:02x}"));
    }

    let mut signed: Vec<(String, String)> = sorted.into_iter().collect();
    signed.push(("w_rid".to_string(), w_rid));
    signed
}

/// Sign Bilibili WBI parameters using the current Unix timestamp.
pub fn sign_wbi_params(params: &[(String, String)], mixin_key: &str) -> Vec<(String, String)> {
    let wts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    sign_wbi_params_with_ts(params, mixin_key, wts)
}

/// Render a QR code URL into a standalone pure-Rust SVG document (zero image/Pillow deps).
pub fn render_qrcode_svg(url: &str) -> Result<String, ServiceError> {
    let code = QrCode::new(url.as_bytes()).map_err(|err| {
        ServiceError::new(ErrorCode::InvalidInput, format!("生成二维码失败: {err}"))
    })?;
    let svg_xml = code
        .render::<svg::Color<'_>>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(svg_xml)
}

/// Render a QR code URL directly as a `data:image/svg+xml;base64,...` data URI.
pub fn render_qrcode_data_url(url: &str) -> Result<String, ServiceError> {
    let svg_xml = render_qrcode_svg(url)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(svg_xml.as_bytes());
    Ok(format!("data:image/svg+xml;base64,{encoded}"))
}

/// Thread-safe adaptive rate limiter shared across concurrent Tokio tasks.
#[derive(Debug, Clone)]
pub struct AdaptiveRateLimiter {
    state: Arc<Mutex<RateLimitState>>,
}

#[derive(Debug)]
struct RateLimitState {
    current_delay: Duration,
    min_delay: Duration,
    max_delay: Duration,
    next_allowed: Instant,
    has_started: bool,
}

impl AdaptiveRateLimiter {
    pub fn new(min_delay: Duration, default_delay: Duration, max_delay: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(RateLimitState {
                current_delay: default_delay,
                min_delay,
                max_delay,
                next_allowed: Instant::now(),
                has_started: false,
            })),
        }
    }

    /// Wait until this request's paced slot arrives, backing off cleanly on 412 rate limits.
    pub async fn wait_turn(&self, was_rate_limited: bool) {
        let sleep_until = {
            let mut state = self.state.lock().await;
            if state.max_delay.is_zero() {
                return;
            }
            if was_rate_limited {
                let doubled = state.current_delay.mul_f64(2.0);
                state.current_delay = doubled.min(state.max_delay).max(state.min_delay);
            } else {
                let decayed = state.current_delay.mul_f64(0.8);
                state.current_delay = decayed.max(state.min_delay);
            }
            let now = Instant::now();
            let target = if was_rate_limited {
                state.next_allowed.max(now) + state.current_delay
            } else if state.has_started {
                state.next_allowed.max(now)
            } else {
                state.has_started = true;
                now
            };
            state.next_allowed = target + state.current_delay;
            target
        };

        let now = Instant::now();
        if sleep_until > now {
            tokio::time::sleep_until(sleep_until).await;
        }
    }

    /// Inspect current adaptive delay (useful for diagnostics and tests).
    pub async fn current_delay(&self) -> Duration {
        self.state.lock().await.current_delay
    }
}

#[derive(Debug, Clone)]
struct WbiCacheEntry {
    mixin_key: String,
    fetched_at: Instant,
}

struct BilibiliApiInner {
    client: Client,
    config: ClientConfig,
    cookie: RwLock<Option<String>>,
    wbi_cache: Mutex<Option<WbiCacheEntry>>,
    rate_limiter: AdaptiveRateLimiter,
}

/// Shared, cheaply cloneable async Bilibili HTTP API client.
#[derive(Clone)]
pub struct BilibiliApi {
    inner: Arc<BilibiliApiInner>,
}

impl Default for BilibiliApi {
    fn default() -> Self {
        Self::new().expect("default reqwest native-tls client should build")
    }
}

impl BilibiliApi {
    /// Create a client with default headers, native TLS (Schannel on Windows), HTTP/2, and no system proxy.
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::with_config(ClientConfig::default(), None)
    }

    /// Create a client with custom [`ClientConfig`] and optional extra default headers.
    pub fn with_config(
        config: ClientConfig,
        extra_headers: Option<HeaderMap>,
    ) -> Result<Self, reqwest::Error> {
        let mut headers = default_headers();
        if let Some(extra) = extra_headers {
            for (name, value) in extra.iter() {
                headers.insert(name.clone(), value.clone());
            }
        }
        let client = Client::builder()
            .default_headers(headers)
            .timeout(config.timeout)
            .no_proxy()
            .build()?;

        let rate_limiter = AdaptiveRateLimiter::new(
            config.delay_min,
            config.delay_default,
            config.delay_max,
        );

        Ok(Self {
            inner: Arc::new(BilibiliApiInner {
                client,
                config,
                cookie: RwLock::new(None),
                wbi_cache: Mutex::new(None),
                rate_limiter,
            }),
        })
    }

    /// Access the configured API endpoints.
    pub fn endpoints(&self) -> &ApiEndpoints {
        &self.inner.config.endpoints
    }

    /// Access the underlying shared [`reqwest::Client`].
    pub fn client(&self) -> &Client {
        &self.inner.client
    }

    /// Access the shared adaptive rate limiter.
    pub fn rate_limiter(&self) -> &AdaptiveRateLimiter {
        &self.inner.rate_limiter
    }

    /// Set or clear the `Cookie` header used for authenticated Bilibili requests.
    pub fn set_cookie(&self, cookie: impl Into<String>) {
        let cookie_str = cookie.into();
        let trimmed = cookie_str.trim();
        if !trimmed.is_empty() {
            register_cookie_secrets(trimmed);
        }
        if let Ok(mut guard) = self.inner.cookie.write() {
            *guard = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
    }

    /// Read the currently configured `Cookie` header value, if any.
    pub fn get_cookie(&self) -> Option<String> {
        self.inner.cookie.read().ok().and_then(|g| g.clone())
    }

    fn build_get(&self, url: &str) -> reqwest::RequestBuilder {
        let mut builder = self.inner.client.get(url);
        if let Some(cookie) = self.get_cookie() {
            if let Ok(header_val) = HeaderValue::from_str(&cookie) {
                builder = builder.header(COOKIE, header_val);
            }
        }
        builder
    }

    /// Perform a rate-limited, iterative-retry Bilibili JSON GET request.
    pub async fn request_json(&self, url: &str, params: &[(String, String)]) -> Option<Value> {
        let mut rate_limited = false;
        let max_retries = self.inner.config.max_retries;

        for attempt in 0..=max_retries {
            self.inner.rate_limiter.wait_turn(rate_limited).await;
            rate_limited = false;

            let response = match self.build_get(url).query(params).send().await {
                Ok(resp) => resp,
                Err(err) => {
                    if attempt < max_retries {
                        let shift = attempt.min(10) as u32;
                        let wait = self.inner.config.retry_base_backoff * (1u32 << shift);
                        if err.is_timeout() {
                            log::warn!(
                                "请求超时，{:?} 后重试 ({}/{})",
                                wait,
                                attempt + 1,
                                max_retries
                            );
                        } else {
                            log::warn!("请求失败 ({}/{}): {}", attempt + 1, max_retries, err);
                        }
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    log::error!("请求失败，已达到最大重试次数: {err}");
                    return None;
                }
            };

            let status = response.status();
            if status.as_u16() == 412 {
                log::warn!("触发风控(HTTP 412)，第 {} 次重试...", attempt + 1);
                rate_limited = true;
                continue;
            }

            if !status.is_success() {
                if attempt < max_retries {
                    let shift = attempt.min(10) as u32;
                    let wait = self.inner.config.retry_base_backoff * (1u32 << shift);
                    log::warn!(
                        "HTTP 状态异常 {} ({}/{}), {:?} 后重试",
                        status,
                        attempt + 1,
                        max_retries,
                        wait
                    );
                    tokio::time::sleep(wait).await;
                    continue;
                }
                log::error!("HTTP 状态异常 {status}，已达到最大重试次数");
                return None;
            }

            let data: Value = match response.json().await {
                Ok(v) => v,
                Err(err) => {
                    log::error!("JSON解析错误: {err}");
                    return None;
                }
            };

            let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if code == 0 {
                return Some(data);
            }
            if code == -412 {
                log::warn!("触发风控(code=-412)，第 {} 次重试...", attempt + 1);
                rate_limited = true;
                continue;
            }

            log::warn!(
                "API返回错误: code={}, message={}",
                code,
                data.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            );
            return None;
        }

        None
    }

    /// Retrieve and cache the WBI mixin key for 1 hour.
    pub async fn get_wbi_mixin_key(&self) -> Option<String> {
        let mut guard = self.inner.wbi_cache.lock().await;
        if let Some(entry) = guard.as_ref() {
            if entry.fetched_at.elapsed() < WBI_CACHE_TTL && !entry.mixin_key.is_empty() {
                return Some(entry.mixin_key.clone());
            }
        }

        let nav_url = &self.inner.config.endpoints.nav_api_url;
        let response = match self.build_get(nav_url).send().await {
            Ok(resp) => resp,
            Err(err) => {
                log::warn!("获取 WBI key 异常: {err}");
                return None;
            }
        };
        if !response.status().is_success() {
            log::warn!("获取 WBI key HTTP 异常: {}", response.status());
            return None;
        }
        let data: Value = match response.json().await {
            Ok(v) => v,
            Err(err) => {
                log::warn!("解析 WBI nav JSON 异常: {err}");
                return None;
            }
        };

        let wbi_img = data
            .get("data")
            .and_then(|d| d.get("wbi_img"))
            .and_then(Value::as_object);
        let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 && wbi_img.is_none() {
            log::warn!(
                "获取 WBI key 失败: code={}, message={}",
                code,
                data.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            );
            return None;
        }
        let wbi_img = wbi_img?;
        let img_url = wbi_img
            .get("img_url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let sub_url = wbi_img
            .get("sub_url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mixin_key = match derive_wbi_mixin_key(img_url, sub_url) {
            Some(k) => k,
            None => {
                log::warn!("WBI key 长度异常，无法签名评论接口");
                return None;
            }
        };

        *guard = Some(WbiCacheEntry {
            mixin_key: mixin_key.clone(),
            fetched_at: Instant::now(),
        });
        Some(mixin_key)
    }

    async fn request_wbi(&self, url: &str, params: &[(String, String)]) -> Option<Value> {
        let mixin_key = self.get_wbi_mixin_key().await?;
        let signed = sign_wbi_params(params, &mixin_key);
        self.request_json(url, &signed).await
    }

    // ============================================================
    //  Video / Dynamic / Article Info
    // ============================================================

    /// Fetch basic video info by `aid` (if provided) or `bvid`.
    pub async fn get_video_info(&self, bvid: Option<&str>, aid: Option<i64>) -> Option<Value> {
        let params = if let Some(aid) = aid {
            vec![("aid".to_string(), aid.to_string())]
        } else {
            vec![("bvid".to_string(), bvid.unwrap_or_default().to_string())]
        };
        self.request_json(&self.inner.config.endpoints.video_info_api_url, &params)
            .await
    }

    /// Fetch dynamic detail to discover the comment area `oid` and `comment_type`.
    pub async fn get_dynamic_detail(&self, dynamic_id: i64) -> Option<Value> {
        let params = vec![
            ("id".to_string(), dynamic_id.to_string()),
            ("timezone_offset".to_string(), "-480".to_string()),
        ];
        self.request_json(&self.inner.config.endpoints.dynamic_detail_api_url, &params)
            .await
    }

    /// Fetch column article metadata.
    pub async fn get_article_info(&self, cvid: i64) -> Option<Value> {
        let params = vec![("id".to_string(), cvid.to_string())];
        self.request_json(&self.inner.config.endpoints.article_info_api_url, &params)
            .await
    }

    // ============================================================
    //  Comments & Replies
    // ============================================================

    /// Fetch one page of root comments (tries WBI endpoint first, then falls back to legacy endpoint).
    pub async fn get_comments(
        &self,
        oid: i64,
        page: usize,
        mode: i64,
        type_id: i64,
        next_page: i64,
    ) -> Option<Value> {
        let params = vec![
            ("oid".to_string(), oid.to_string()),
            ("type".to_string(), type_id.to_string()),
            ("mode".to_string(), mode.to_string()),
            ("pn".to_string(), page.to_string()),
            ("ps".to_string(), self.inner.config.page_size.to_string()),
            ("next".to_string(), next_page.to_string()),
            ("plat".to_string(), "1".to_string()),
            ("web_location".to_string(), "1315875".to_string()),
        ];
        if let Some(data) = self
            .request_wbi(&self.inner.config.endpoints.comment_wbi_api_url, &params)
            .await
        {
            return Some(data);
        }
        self.request_json(&self.inner.config.endpoints.comment_api_url, &params)
            .await
    }

    /// Fetch one page of sub-replies for a root comment (tries WBI signed first, then unsigned fallback).
    pub async fn get_replies(
        &self,
        oid: i64,
        root: i64,
        page: usize,
        type_id: i64,
    ) -> Option<Value> {
        let params = vec![
            ("oid".to_string(), oid.to_string()),
            ("type".to_string(), type_id.to_string()),
            ("root".to_string(), root.to_string()),
            ("pn".to_string(), page.to_string()),
            ("ps".to_string(), self.inner.config.page_size.to_string()),
            ("web_location".to_string(), "1315875".to_string()),
        ];
        if let Some(data) = self
            .request_wbi(&self.inner.config.endpoints.reply_api_url, &params)
            .await
        {
            return Some(data);
        }
        self.request_json(&self.inner.config.endpoints.reply_api_url, &params)
            .await
    }

    // ============================================================
    //  User Space Dynamics & Following Feed & OPUS HTML
    // ============================================================

    /// Fetch one page of a user's space dynamics.
    pub async fn get_user_dynamics(&self, host_mid: i64, offset: &str) -> Option<Value> {
        let mut params = vec![
            ("host_mid".to_string(), host_mid.to_string()),
            ("timezone_offset".to_string(), "-480".to_string()),
        ];
        if !offset.is_empty() {
            params.push(("offset".to_string(), offset.to_string()));
        }
        self.request_json(&self.inner.config.endpoints.space_dynamics_api_url, &params)
            .await
    }

    /// Fetch one page of the authenticated following feed.
    pub async fn get_following_feed(&self, offset: &str) -> Option<Value> {
        let mut params = vec![("timezone_offset".to_string(), "-480".to_string())];
        if !offset.is_empty() {
            params.push(("offset".to_string(), offset.to_string()));
        }
        self.request_json(&self.inner.config.endpoints.following_feed_api_url, &params)
            .await
    }

    /// Fetch raw HTML for a Bilibili OPUS dynamic page (`https://www.bilibili.com/opus/<dy_id>`).
    pub async fn get_opus_html(&self, dy_id: &str) -> Option<String> {
        let base = self.inner.config.endpoints.opus_base_url.trim_end_matches('/');
        let url = format!("{base}/{dy_id}");
        let response = self
            .build_get(&url)
            .header(REFERER, HeaderValue::from_static("https://www.bilibili.com/"))
            .send()
            .await
            .ok()?;
        if response.status().as_u16() != 200 {
            return None;
        }
        response.text().await.ok()
    }

    // ============================================================
    //  QR Code Login
    // ============================================================

    /// Request a new login QR URL and `qrcode_key`.
    pub async fn generate_qrcode(&self) -> Option<(String, String)> {
        let response = match self
            .build_get(&self.inner.config.endpoints.passport_qr_generate_url)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                log::error!("获取二维码异常: {err}");
                return None;
            }
        };
        let data: Value = match response.json().await {
            Ok(v) => v,
            Err(err) => {
                log::error!("获取二维码 JSON 解析异常: {err}");
                return None;
            }
        };
        if data.get("code").and_then(Value::as_i64) == Some(0) {
            let inner = data.get("data")?;
            let url = inner.get("url")?.as_str()?.to_string();
            let key = inner.get("qrcode_key")?.as_str()?.to_string();
            return Some((url, key));
        }
        log::error!(
            "获取二维码失败: code={:?}, msg={:?}",
            data.get("code"),
            data.get("message")
        );
        None
    }

    /// Poll QR login status.
    ///
    /// Returns `(status_code, Option<cookies>)`:
    /// - `0`: success (cookies extracted & installed on this API client)
    /// - `86101`: not yet scanned
    /// - `86090`: scanned, waiting confirmation
    /// - `86038`: expired
    pub async fn poll_qrcode(
        &self,
        qrcode_key: &str,
    ) -> (i64, Option<BTreeMap<String, String>>) {
        let response = match self
            .build_get(&self.inner.config.endpoints.passport_qr_poll_url)
            .query(&[("qrcode_key", qrcode_key)])
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                log::error!("轮询扫码状态异常: {err}");
                return (-1, None);
            }
        };
        let set_cookies: Vec<String> = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(|s| s.to_string()))
            .collect();

        let data: Value = match response.json().await {
            Ok(v) => v,
            Err(err) => {
                log::error!("轮询扫码状态 JSON 解析异常: {err}");
                return (-1, None);
            }
        };

        let inner = data.get("data").cloned().unwrap_or(Value::Null);
        let status_code = inner
            .get("code")
            .and_then(Value::as_i64)
            .or_else(|| data.get("code").and_then(Value::as_i64))
            .unwrap_or(-1);

        if status_code == 0 {
            let cookies = extract_login_cookies(&set_cookies, &inner);
            let cookie_str = cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ");
            if !cookie_str.is_empty() {
                self.set_cookie(cookie_str);
            }
            return (0, Some(cookies));
        }
        (status_code, None)
    }

    /// Check whether a candidate `Cookie` header is still logged in via `/x/web-interface/nav`
    /// without mutating this client's in-memory cookie state.
    pub async fn verify_cookie(&self, cookie: &str) -> BilibiliLoginCheck {
        let trimmed = cookie.trim();
        if trimmed.is_empty() {
            return BilibiliLoginCheck::Invalid;
        }
        register_cookie_secrets(trimmed);
        let Ok(header_val) = HeaderValue::from_str(trimmed) else {
            return BilibiliLoginCheck::Invalid;
        };

        let response = match self
            .inner
            .client
            .get(&self.inner.config.endpoints.nav_api_url)
            .header(COOKIE, header_val)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                return BilibiliLoginCheck::Indeterminate(format!("网络异常: {err}"));
            }
        };

        if !response.status().is_success() {
            return BilibiliLoginCheck::Indeterminate(format!(
                "HTTP {}",
                response.status().as_u16()
            ));
        }

        let data: Value = match response.json().await {
            Ok(v) => v,
            Err(_) => {
                return BilibiliLoginCheck::Indeterminate("响应解析失败".to_string());
            }
        };

        let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let is_login = data
            .get("data")
            .and_then(|d| d.get("isLogin"))
            .and_then(Value::as_bool);

        if code == 0 && is_login == Some(true) {
            BilibiliLoginCheck::Valid
        } else if code == -101 || is_login == Some(false) {
            BilibiliLoginCheck::Invalid
        } else {
            BilibiliLoginCheck::Indeterminate(format!("code={code}"))
        }
    }
}

/// Result of checking a saved Bilibili cookie against `/x/web-interface/nav`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BilibiliLoginCheck {
    Valid,
    Invalid,
    Indeterminate(String),
}

/// Extract login cookies from HTTP `Set-Cookie` headers and JSON `cookie_info` / `token_info`.
pub fn extract_login_cookies(set_cookie_headers: &[String], payload: &Value) -> BTreeMap<String, String> {
    let mut cookies = BTreeMap::new();

    // 1. From Set-Cookie headers
    for header in set_cookie_headers {
        let first_pair = header.split(';').next().unwrap_or_default().trim();
        if let Some((raw_name, raw_value)) = first_pair.split_once('=') {
            let name = raw_name.trim();
            let value = raw_value.trim();
            if QR_COOKIE_NAMES.contains(&name) && !value.is_empty() {
                cookies.insert(name.to_string(), value.to_string());
            }
        }
    }

    // 2. From payload.cookie_info.cookies
    if let Some(items) = payload
        .get("cookie_info")
        .and_then(|ci| ci.get("cookies"))
        .and_then(Value::as_array)
    {
        for item in items {
            let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
            let value = item.get("value").and_then(Value::as_str).unwrap_or_default();
            if !name.is_empty() && !value.is_empty() {
                cookies.insert(name.to_string(), value.to_string());
            }
        }
    }

    // 3. From payload.token_info
    if let Some(token_info) = payload.get("token_info").and_then(Value::as_object) {
        for &name in QR_COOKIE_NAMES {
            let val = token_info
                .get(name)
                .or_else(|| token_info.get(&name.to_lowercase()))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !val.is_empty() {
                cookies.insert(name.to_string(), val.to_string());
            }
        }
    }

    cookies
}
