//! Douyin domain DTOs, pagination requests, and typed fetch error taxonomy.

use crate::models::{ErrorCode, ServiceError};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Resolved Douyin video metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinVideo {
    pub aweme_id: String,
    pub canonical_url: String,
    pub title: String,
    pub owner: String,
    pub create_time: Option<i64>,
}

/// Raw Douyin comment record keeping all snowflake IDs as exact decimal strings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinComment {
    pub cid: String,
    pub aweme_id: String,
    pub root_cid: String,
    pub parent_cid: Option<String>,
    pub user_id: Option<String>,
    pub nickname: String,
    pub text: String,
    pub like_count: i64,
    pub reply_count: i64,
    pub create_time: i64,
    pub ip_location: Option<String>,
    pub has_non_text_attachment: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_replies: Vec<DouyinComment>,
}

impl DouyinComment {
    /// Returns `true` when this comment carries a sticker/image attachment with no text body.
    pub fn is_pure_non_text(&self) -> bool {
        self.has_non_text_attachment && self.text.trim().is_empty()
    }
}

/// One parsed page of Douyin comments or replies.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DouyinPage {
    pub comments: Vec<DouyinComment>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub skipped_non_text: usize,
}

/// Request payload for fetching a top-level comment page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentPageRequest {
    pub aweme_id: String,
    pub cursor: String,
    pub count: usize,
}

/// Request payload for fetching a sub-reply page under a root comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyPageRequest {
    pub aweme_id: String,
    pub comment_id: String,
    pub cursor: String,
    pub count: usize,
}

/// Structured Douyin fetch/parse error taxonomy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DouyinFetchError {
    LoginRequired,
    VerificationRequired,
    RateLimited(Option<u64>),
    AccessDenied,
    ContentUnavailable,
    SchemaChanged(String),
    Network(String),
    Cancelled,
}

impl DouyinFetchError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    pub fn to_service_error(&self) -> ServiceError {
        let code = match self {
            Self::Cancelled => ErrorCode::Cancelled,
            Self::LoginRequired => ErrorCode::NoCredentials,
            _ => ErrorCode::CrawlFailed,
        };
        ServiceError::new(code, self.to_string())
    }
}

impl fmt::Display for DouyinFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LoginRequired => f.write_str("需要登录抖音账号或补充有效 Cookie"),
            Self::VerificationRequired => f.write_str("触发抖音人机验证/验证码，已停止请求"),
            Self::RateLimited(Some(secs)) => {
                write!(f, "触发抖音请求频率限制，建议等待 {secs} 秒后重试")
            }
            Self::RateLimited(None) => f.write_str("触发抖音请求频率限制，请稍后重试"),
            Self::AccessDenied => f.write_str("抖音访问被拒绝或目标链接不在允许范围"),
            Self::ContentUnavailable => f.write_str("抖音作品或评论不可访问（可能已删除或设为私密）"),
            Self::SchemaChanged(detail) => write!(f, "抖音响应结构异常: {detail}"),
            Self::Network(detail) => write!(f, "抖音网络请求失败: {detail}"),
            Self::Cancelled => f.write_str("抖音爬取已取消"),
        }
    }
}

impl std::error::Error for DouyinFetchError {}
