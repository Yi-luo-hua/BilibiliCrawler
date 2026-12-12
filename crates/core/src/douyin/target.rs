//! Douyin URL extraction from share text and allowlisted short-link redirect resolution.

use crate::comment_crawler::CancelToken;
use crate::config::{DEFAULT_ACCEPT, DEFAULT_ACCEPT_LANGUAGE, DEFAULT_USER_AGENT};
use crate::douyin::models::DouyinFetchError;
use crate::platform::CrawlTarget;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, LOCATION, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::Client;
use std::sync::LazyLock;
use std::time::Duration;
use url::Url;

/// Exact Douyin host allowlist permitted for target detection and short-link resolution.
pub const DOUYIN_ALLOWED_HOSTS: &[&str] = &[
    "v.douyin.com",
    "www.douyin.com",
    "m.douyin.com",
    "www.iesdouyin.com",
    "iesdouyin.com",
];

const SHORT_LINK_MAX_HOPS: usize = 5;
const SHORT_LINK_TIMEOUT: Duration = Duration::from_secs(10);

static RE_HTTP_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=%]+").unwrap());

fn extract_candidate_urls(input: &str) -> Vec<String> {
    RE_HTTP_URL
        .find_iter(input)
        .map(|m| {
            m.as_str()
                .trim_end_matches(['.', ',', ';', '!', '?', ')', ']', '}', '\'', '"'])
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_allowed_host(host: &str, allowlist: &[&str]) -> bool {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    allowlist.contains(&normalized.as_str())
}

fn has_raw_userinfo(raw: &str) -> bool {
    if let Some((_, after_scheme)) = raw.split_once("://") {
        let authority = after_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        return authority.contains('@');
    }
    false
}

fn is_valid_aweme_digits(raw: &str) -> bool {
    !raw.is_empty()
        && raw.bytes().all(|b| b.is_ascii_digit())
        && raw.bytes().any(|b| b != b'0')
}

fn extract_video_from_douyin_url(url: &Url) -> Option<CrawlTarget> {
    if let Some(segments) = url.path_segments() {
        let segs: Vec<&str> = segments.collect();
        for pair in segs.windows(2) {
            if matches!(pair[0], "video" | "note") && is_valid_aweme_digits(pair[1]) {
                let aweme_id = pair[1].to_string();
                return Some(CrawlTarget::DouyinVideo {
                    canonical_url: format!("https://www.douyin.com/video/{aweme_id}"),
                    aweme_id,
                });
            }
        }
    }

    for (k, v) in url.query_pairs() {
        if k == "modal_id" && is_valid_aweme_digits(v.as_ref()) {
            let aweme_id = v.into_owned();
            return Some(CrawlTarget::DouyinVideo {
                canonical_url: format!("https://www.douyin.com/video/{aweme_id}"),
                aweme_id,
            });
        }
    }

    None
}

/// Returns `true` if `input` contains any HTTP(S) URL whose host is in [`DOUYIN_ALLOWED_HOSTS`].
///
/// Used to prevent Douyin URLs (even unsupported paths or downgraded `http://` links) whose
/// query parameters contain `av123` from falling through to Bilibili parsing.
pub fn contains_douyin_host_url(input: &str) -> bool {
    for candidate in extract_candidate_urls(input) {
        if let Ok(parsed) = Url::parse(&candidate) {
            if parsed
                .host_str()
                .is_some_and(|h| is_allowed_host(h, DOUYIN_ALLOWED_HOSTS))
            {
                return true;
            }
        }
    }
    false
}

/// Extract a Douyin [`CrawlTarget`] from a URL or share text.
pub fn extract_douyin_target(input: &str) -> Option<CrawlTarget> {
    for candidate in extract_candidate_urls(input) {
        if has_raw_userinfo(&candidate) {
            continue;
        }
        let Ok(parsed) = Url::parse(&candidate) else {
            continue;
        };
        if parsed.scheme() != "https" || parsed.port().is_some() {
            continue;
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            continue;
        }
        let Some(host) = parsed.host_str() else {
            continue;
        };
        if !is_allowed_host(host, DOUYIN_ALLOWED_HOSTS) {
            continue;
        }

        if let Some(video) = extract_video_from_douyin_url(&parsed) {
            return Some(video);
        }

        if host.eq_ignore_ascii_case("v.douyin.com") && !parsed.path().trim_matches('/').is_empty()
        {
            return Some(CrawlTarget::DouyinShortLink {
                url: parsed.to_string(),
            });
        }
    }
    None
}

fn validate_url_with_policy(
    raw: &str,
    allow_http: bool,
    allowed_hosts: &[&str],
) -> Result<Url, DouyinFetchError> {
    if has_raw_userinfo(raw) {
        return Err(DouyinFetchError::AccessDenied);
    }
    let parsed = Url::parse(raw)
        .map_err(|err| DouyinFetchError::Network(format!("无效短链 URL ({raw:?}): {err}")))?;
    let scheme_ok = parsed.scheme() == "https" || (allow_http && parsed.scheme() == "http");
    if !scheme_ok {
        return Err(DouyinFetchError::AccessDenied);
    }
    if !allow_http && parsed.port().is_some() {
        return Err(DouyinFetchError::AccessDenied);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DouyinFetchError::AccessDenied);
    }
    let Some(host) = parsed.host_str() else {
        return Err(DouyinFetchError::AccessDenied);
    };
    if !is_allowed_host(host, allowed_hosts) {
        return Err(DouyinFetchError::AccessDenied);
    }
    Ok(parsed)
}

fn short_link_client() -> Result<Client, DouyinFetchError> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    headers.insert(ACCEPT, HeaderValue::from_static(DEFAULT_ACCEPT));
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static(DEFAULT_ACCEPT_LANGUAGE),
    );
    Client::builder()
        .redirect(Policy::none())
        .timeout(SHORT_LINK_TIMEOUT)
        .default_headers(headers)
        .build()
        .map_err(|err| DouyinFetchError::Network(format!("创建短链 HTTP 客户端失败: {err}")))
}

async fn resolve_short_link_with_policy(
    url: &str,
    cancel: &CancelToken,
    client: &Client,
    allow_http: bool,
    allowed_hosts: &[&str],
) -> Result<CrawlTarget, DouyinFetchError> {
    if cancel.is_cancelled() {
        return Err(DouyinFetchError::Cancelled);
    }

    let mut current = validate_url_with_policy(url.trim(), allow_http, allowed_hosts)?;

    for _hop in 0..SHORT_LINK_MAX_HOPS {
        if cancel.is_cancelled() {
            return Err(DouyinFetchError::Cancelled);
        }
        if let Some(video) = extract_video_from_douyin_url(&current) {
            return Ok(video);
        }

        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DouyinFetchError::Cancelled),
            res = client.get(current.as_str()).send() => {
                res.map_err(|err| DouyinFetchError::Network(err.to_string()))?
            }
        };

        let status = response.status();
        if status.is_redirection() {
            let Some(loc_header) = response.headers().get(LOCATION) else {
                return Err(DouyinFetchError::SchemaChanged(
                    "短链重定向缺少 Location 响应头".to_string(),
                ));
            };
            let loc = loc_header.to_str().map_err(|_| {
                DouyinFetchError::SchemaChanged("短链 Location 响应头非 UTF-8".to_string())
            })?;
            let next_url = current.join(loc).map_err(|err| {
                DouyinFetchError::SchemaChanged(format!("短链 Location 解析失败: {err}"))
            })?;
            current = validate_url_with_policy(next_url.as_str(), allow_http, allowed_hosts)?;
            if let Some(video) = extract_video_from_douyin_url(&current) {
                return Ok(video);
            }
            continue;
        }

        match status.as_u16() {
            401 => return Err(DouyinFetchError::LoginRequired),
            403 => return Err(DouyinFetchError::AccessDenied),
            404 | 410 => return Err(DouyinFetchError::ContentUnavailable),
            429 => {
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok());
                return Err(DouyinFetchError::RateLimited(retry_after));
            }
            _ if status.is_success() => {
                let body = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(DouyinFetchError::Cancelled),
                    res = response.text() => {
                        res.map_err(|err| DouyinFetchError::Network(err.to_string()))?
                    }
                };
                let lowered = body.to_ascii_lowercase();
                if lowered.contains("verifycenter")
                    || lowered.contains("captcha")
                    || body.contains("验证码")
                    || body.contains("请完成验证")
                {
                    return Err(DouyinFetchError::VerificationRequired);
                }
                if lowered.contains("passport.douyin.com")
                    || body.contains("请先登录")
                    || body.contains("需要登录")
                {
                    return Err(DouyinFetchError::LoginRequired);
                }
                if let Some(CrawlTarget::DouyinVideo {
                    aweme_id,
                    canonical_url,
                }) = extract_douyin_target(&body)
                {
                    return Ok(CrawlTarget::DouyinVideo {
                        aweme_id,
                        canonical_url,
                    });
                }
                return Err(DouyinFetchError::ContentUnavailable);
            }
            code => return Err(DouyinFetchError::Network(format!("短链请求返回 HTTP {code}"))),
        }
    }

    if let Some(video) = extract_video_from_douyin_url(&current) {
        return Ok(video);
    }

    Err(DouyinFetchError::Network(format!(
        "短链重定向超过最大跳数 ({SHORT_LINK_MAX_HOPS})"
    )))
}

/// Resolve a `v.douyin.com` short link using a dedicated cookieless HTTPS client with manual
/// redirect hopping (max 5 hops, strict HTTPS + exact [`DOUYIN_ALLOWED_HOSTS`] allowlist, 10s timeout).
pub async fn resolve_short_link_http(
    url: &str,
    cancel: &CancelToken,
) -> Result<CrawlTarget, DouyinFetchError> {
    let client = short_link_client()?;
    resolve_short_link_with_policy(url, cancel, &client, false, DOUYIN_ALLOWED_HOSTS).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn test_manual_redirect_loop_and_hop_cap() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let text = String::from_utf8_lossy(&buf);
                    let path = text
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let resp = match path {
                        "/s1" => "HTTP/1.1 302 Found\r\nLocation: /s2\r\nContent-Length: 0\r\n\r\n"
                            .to_string(),
                        "/s2" => format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/video/7401234567890123456\r\nContent-Length: 0\r\n\r\n",
                            addr.port()
                        ),
                        "/evil" => "HTTP/1.1 302 Found\r\nLocation: https://evil.example.com/phish\r\nContent-Length: 0\r\n\r\n"
                            .to_string(),
                        "/loop" => "HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\n\r\n"
                            .to_string(),
                        _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string(),
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });

        let client = short_link_client().unwrap();
        let cancel = CancelToken::new();

        let ok = resolve_short_link_with_policy(
            &format!("http://127.0.0.1:{}/s1", addr.port()),
            &cancel,
            &client,
            true,
            &["127.0.0.1"],
        )
        .await
        .unwrap();
        assert_eq!(
            ok,
            CrawlTarget::DouyinVideo {
                aweme_id: "7401234567890123456".to_string(),
                canonical_url: "https://www.douyin.com/video/7401234567890123456".to_string(),
            }
        );

        let blocked = resolve_short_link_with_policy(
            &format!("http://127.0.0.1:{}/evil", addr.port()),
            &cancel,
            &client,
            true,
            &["127.0.0.1"],
        )
        .await
        .unwrap_err();
        assert_eq!(blocked, DouyinFetchError::AccessDenied);

        let too_many = resolve_short_link_with_policy(
            &format!("http://127.0.0.1:{}/loop", addr.port()),
            &cancel,
            &client,
            true,
            &["127.0.0.1"],
        )
        .await
        .unwrap_err();
        assert!(matches!(too_many, DouyinFetchError::Network(_)));

        server_handle.abort();
    }
}
