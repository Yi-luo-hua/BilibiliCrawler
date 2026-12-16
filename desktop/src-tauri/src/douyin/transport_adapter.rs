//! Desktop WebView2 adapter bridging core [`DouyinTransport`] and [`DouyinSessionController`]
//! onto [`DouyinSessionCoordinator`].

use std::sync::Arc;

use bilibili_crawler_core::comment_crawler::CancelToken;
use bilibili_crawler_core::douyin::{
    parse_douyin_comments_json, parse_douyin_replies_json, parse_douyin_video_detail_json,
    resolve_short_link_http, CommentPageRequest, DouyinFetchError, DouyinFuture, DouyinPage,
    DouyinTransport, DouyinVideo, ReplyPageRequest,
};
use bilibili_crawler_core::platform::CrawlTarget;
use tauri::Url;

use crate::backend::{BoxFuture, DouyinSessionController};
use crate::douyin::{
    DouyinBridgeError, DouyinSessionCoordinator, DouyinSessionSnapshot, DouyinSessionStatus,
};

impl DouyinSessionController for DouyinSessionCoordinator {
    fn open_session<'a>(&'a self) -> BoxFuture<'a, Result<DouyinSessionSnapshot, String>> {
        Box::pin(DouyinSessionCoordinator::open_session(self))
    }

    fn check_status<'a>(&'a self) -> BoxFuture<'a, DouyinSessionSnapshot> {
        Box::pin(DouyinSessionCoordinator::check_status(self))
    }

    fn close_session<'a>(&'a self) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(DouyinSessionCoordinator::close_session(self))
    }

    fn restore_session_silently<'a>(&'a self) -> BoxFuture<'a, Option<DouyinSessionSnapshot>> {
        Box::pin(DouyinSessionCoordinator::restore_session_silently(self))
    }

    fn logout_session<'a>(&'a self) -> BoxFuture<'a, Result<DouyinSessionSnapshot, String>> {
        Box::pin(DouyinSessionCoordinator::logout_session(self))
    }
}

/// [`DouyinTransport`] backed by an isolated same-origin WebView2 session.
#[derive(Clone)]
pub struct DouyinWebviewTransport {
    coordinator: Arc<DouyinSessionCoordinator>,
}

impl DouyinWebviewTransport {
    pub fn new(coordinator: Arc<DouyinSessionCoordinator>) -> Self {
        Self { coordinator }
    }

    async fn maybe_open_interactive_session(&self, err: &DouyinFetchError, cancel: &CancelToken) {
        if cancel.is_cancelled() {
            return;
        }
        if matches!(
            err,
            DouyinFetchError::LoginRequired | DouyinFetchError::VerificationRequired
        ) {
            let _ = self.coordinator.open_session().await;
        }
    }

    async fn fetch_same_origin_json_text(
        &self,
        path_and_query: &str,
        cancel: &CancelToken,
    ) -> Result<String, DouyinFetchError> {
        if cancel.is_cancelled() {
            return Err(DouyinFetchError::Cancelled);
        }

        let response = match self
            .coordinator
            .fetch_same_origin_text(path_and_query, cancel)
            .await
        {
            Ok(pair) => pair,
            Err(DouyinBridgeError::WindowClosed) if !cancel.is_cancelled() => {
                // Reopen silently when persisted cookies are valid, or interactively if login/verification is required.
                let snapshot = self
                    .coordinator
                    .ensure_session_for_crawl()
                    .await
                    .map_err(|err| DouyinFetchError::Network(format!("无法打开抖音会话窗口: {err}")))?;
                match snapshot.status {
                    DouyinSessionStatus::Ready if snapshot.logged_in => self
                        .coordinator
                        .fetch_same_origin_text(path_and_query, cancel)
                        .await
                        .map_err(map_bridge_error)?,
                    DouyinSessionStatus::AwaitingVerification => {
                        return Err(DouyinFetchError::VerificationRequired);
                    }
                    _ => return Err(DouyinFetchError::LoginRequired),
                }
            }
            Err(err) => {
                let mapped = map_bridge_error(err);
                self.maybe_open_interactive_session(&mapped, cancel).await;
                return Err(mapped);
            }
        };

        match map_http_response(response.0, response.1) {
            Ok(body) => Ok(body),
            Err(err) => {
                self.maybe_open_interactive_session(&err, cancel).await;
                Err(err)
            }
        }
    }
}

impl DouyinTransport for DouyinWebviewTransport {
    fn resolve_video<'a>(
        &'a self,
        target: &'a CrawlTarget,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinVideo> {
        Box::pin(async move {
            let resolved = match target {
                CrawlTarget::DouyinShortLink { url } => resolve_short_link_http(url, cancel).await?,
                other => other.clone(),
            };
            let aweme_id = match resolved {
                CrawlTarget::DouyinVideo { aweme_id, .. } => aweme_id,
                CrawlTarget::Bilibili(_) | CrawlTarget::DouyinShortLink { .. } => {
                    return Err(DouyinFetchError::ContentUnavailable);
                }
            };

            let path = video_detail_path(&aweme_id)?;
            let body = self.fetch_same_origin_json_text(&path, cancel).await?;
            match parse_douyin_video_detail_json(&body) {
                Ok(video) => Ok(video),
                Err(err) => {
                    self.maybe_open_interactive_session(&err, cancel).await;
                    Err(err)
                }
            }
        })
    }

    fn fetch_comments<'a>(
        &'a self,
        req: &'a CommentPageRequest,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        Box::pin(async move {
            let path = comments_page_path(req)?;
            let body = self.fetch_same_origin_json_text(&path, cancel).await?;
            match parse_douyin_comments_json(&body, &req.aweme_id) {
                Ok(page) => Ok(page),
                Err(err) => {
                    self.maybe_open_interactive_session(&err, cancel).await;
                    Err(err)
                }
            }
        })
    }

    fn fetch_replies<'a>(
        &'a self,
        req: &'a ReplyPageRequest,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinPage> {
        Box::pin(async move {
            let path = replies_page_path(req)?;
            let body = self.fetch_same_origin_json_text(&path, cancel).await?;
            match parse_douyin_replies_json(&body, &req.aweme_id, &req.comment_id) {
                Ok(page) => Ok(page),
                Err(err) => {
                    self.maybe_open_interactive_session(&err, cancel).await;
                    Err(err)
                }
            }
        })
    }
}

fn validate_ascii_id<'a>(value: &'a str, field: &str) -> Result<&'a str, DouyinFetchError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(DouyinFetchError::SchemaChanged(format!(
            "非法抖音 {field} 参数"
        )));
    }
    Ok(trimmed)
}

fn build_same_origin_path(base_path: &str, pairs: &[(&str, &str)]) -> Result<String, DouyinFetchError> {
    let base = format!("https://www.douyin.com{base_path}");
    let mut url = Url::parse(&base).map_err(|err| {
        DouyinFetchError::SchemaChanged(format!("构造抖音请求 URL 失败: {err}"))
    })?;
    {
        let mut qp = url.query_pairs_mut();
        for (k, v) in pairs {
            qp.append_pair(k, v);
        }
    }
    let query = url.query().unwrap_or("");
    Ok(if query.is_empty() {
        url.path().to_string()
    } else {
        format!("{}?{}", url.path(), query)
    })
}

pub fn video_detail_path(aweme_id: &str) -> Result<String, DouyinFetchError> {
    let aweme_id = validate_ascii_id(aweme_id, "aweme_id")?;
    build_same_origin_path(
        "/aweme/v1/web/aweme/detail/",
        &[
            ("aweme_id", aweme_id),
            ("aid", "6383"),
            ("device_platform", "webapp"),
        ],
    )
}

pub fn comments_page_path(req: &CommentPageRequest) -> Result<String, DouyinFetchError> {
    let aweme_id = validate_ascii_id(&req.aweme_id, "aweme_id")?;
    let cursor = if req.cursor.trim().is_empty() {
        "0"
    } else {
        req.cursor.trim()
    };
    let count = req.count.to_string();
    build_same_origin_path(
        "/aweme/v1/web/comment/list/",
        &[
            ("device_platform", "webapp"),
            ("aid", "6383"),
            ("aweme_id", aweme_id),
            ("cursor", cursor),
            ("count", &count),
            ("item_type", "0"),
        ],
    )
}

pub fn replies_page_path(req: &ReplyPageRequest) -> Result<String, DouyinFetchError> {
    let aweme_id = validate_ascii_id(&req.aweme_id, "aweme_id")?;
    let comment_id = validate_ascii_id(&req.comment_id, "comment_id")?;
    let cursor = if req.cursor.trim().is_empty() {
        "0"
    } else {
        req.cursor.trim()
    };
    let count = req.count.to_string();
    build_same_origin_path(
        "/aweme/v1/web/comment/list/reply/",
        &[
            ("device_platform", "webapp"),
            ("aid", "6383"),
            ("item_id", aweme_id),
            ("comment_id", comment_id),
            ("cursor", cursor),
            ("count", &count),
            ("item_type", "0"),
        ],
    )
}

pub fn map_bridge_error(err: DouyinBridgeError) -> DouyinFetchError {
    match err {
        DouyinBridgeError::LoginRequired | DouyinBridgeError::WindowClosed => {
            DouyinFetchError::LoginRequired
        }
        DouyinBridgeError::VerificationRequired => DouyinFetchError::VerificationRequired,
        DouyinBridgeError::Cancelled => DouyinFetchError::Cancelled,
        DouyinBridgeError::Timeout => DouyinFetchError::Network("请求抖音页面超时".to_string()),
        DouyinBridgeError::NavigationChanged => {
            DouyinFetchError::Network("抖音会话页面发生跳转，请重试".to_string())
        }
        DouyinBridgeError::NotReady(msg) => {
            DouyinFetchError::Network(format!("抖音会话未就绪: {msg}"))
        }
        DouyinBridgeError::EvalFailed(msg) => {
            DouyinFetchError::Network(format!("抖音页面脚本执行失败: {msg}"))
        }
        DouyinBridgeError::PayloadInvalid(msg) => {
            DouyinFetchError::SchemaChanged(format!("抖音同源响应格式无效: {msg}"))
        }
    }
}

pub fn map_http_response(status: u16, body: String) -> Result<String, DouyinFetchError> {
    match status {
        200..=299 => Ok(body),
        401 => Err(DouyinFetchError::LoginRequired),
        403 => {
            let lowered = body.to_ascii_lowercase();
            if lowered.contains("verifycenter")
                || lowered.contains("captcha")
                || body.contains("验证码")
                || body.contains("请完成验证")
            {
                Err(DouyinFetchError::VerificationRequired)
            } else {
                Err(DouyinFetchError::AccessDenied)
            }
        }
        404 | 410 => Err(DouyinFetchError::ContentUnavailable),
        429 => Err(DouyinFetchError::RateLimited(None)),
        other => Err(DouyinFetchError::Network(format!(
            "抖音接口返回 HTTP {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        comments_page_path, map_bridge_error, map_http_response, replies_page_path,
        video_detail_path,
    };
    use crate::douyin::DouyinBridgeError;
    use bilibili_crawler_core::douyin::{CommentPageRequest, DouyinFetchError, ReplyPageRequest};

    #[test]
    fn endpoint_paths_build_expected_query_and_reject_invalid_ids() {
        assert_eq!(
            video_detail_path("7401234567890123456").unwrap(),
            "/aweme/v1/web/aweme/detail/?aweme_id=7401234567890123456&aid=6383&device_platform=webapp"
        );
        assert_eq!(
            comments_page_path(&CommentPageRequest {
                aweme_id: "7401234567890123456".to_string(),
                cursor: "20".to_string(),
                count: 20,
            })
            .unwrap(),
            "/aweme/v1/web/comment/list/?device_platform=webapp&aid=6383&aweme_id=7401234567890123456&cursor=20&count=20&item_type=0"
        );
        assert_eq!(
            replies_page_path(&ReplyPageRequest {
                aweme_id: "7401234567890123456".to_string(),
                comment_id: "7409876543210987654".to_string(),
                cursor: "".to_string(),
                count: 10,
            })
            .unwrap(),
            "/aweme/v1/web/comment/list/reply/?device_platform=webapp&aid=6383&item_id=7401234567890123456&comment_id=7409876543210987654&cursor=0&count=10&item_type=0"
        );

        assert!(matches!(
            video_detail_path("74012345&evil=1"),
            Err(DouyinFetchError::SchemaChanged(_))
        ));
    }

    #[test]
    fn bridge_and_http_errors_map_to_expected_taxonomy() {
        assert_eq!(
            map_bridge_error(DouyinBridgeError::LoginRequired),
            DouyinFetchError::LoginRequired
        );
        assert_eq!(
            map_bridge_error(DouyinBridgeError::VerificationRequired),
            DouyinFetchError::VerificationRequired
        );
        assert_eq!(
            map_bridge_error(DouyinBridgeError::Cancelled),
            DouyinFetchError::Cancelled
        );
        assert!(matches!(
            map_bridge_error(DouyinBridgeError::Timeout),
            DouyinFetchError::Network(_)
        ));
        assert!(matches!(
            map_bridge_error(DouyinBridgeError::PayloadInvalid("bad".into())),
            DouyinFetchError::SchemaChanged(_)
        ));

        assert_eq!(
            map_http_response(200, "{\"ok\":true}".into()).unwrap(),
            "{\"ok\":true}"
        );
        assert_eq!(
            map_http_response(401, String::new()),
            Err(DouyinFetchError::LoginRequired)
        );
        assert_eq!(
            map_http_response(403, "<div>verifycenter</div>".into()),
            Err(DouyinFetchError::VerificationRequired)
        );
        assert_eq!(
            map_http_response(403, "blocked".into()),
            Err(DouyinFetchError::AccessDenied)
        );
        assert_eq!(
            map_http_response(404, String::new()),
            Err(DouyinFetchError::ContentUnavailable)
        );
        assert_eq!(
            map_http_response(429, String::new()),
            Err(DouyinFetchError::RateLimited(None))
        );
    }
}
