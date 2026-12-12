//! URL and ID parsing utilities for videos, dynamics, articles, and user spaces.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::LazyLock;

pub use crate::platform::{
    parse_crawl_target, CommentEncoding, CommentSort, CrawlTarget, Platform,
};

/// Bilibili comment area `type` constants.
pub struct ContentType;

impl ContentType {
    /// Video (`type=1`)
    pub const VIDEO: i64 = 1;
    /// Photo dynamic / album (`type=11`)
    pub const PHOTO_DYNAMIC: i64 = 11;
    /// Column article (`type=12`)
    pub const ARTICLE: i64 = 12;
    /// Text / repost dynamic (`type=17`)
    pub const TEXT_DYNAMIC: i64 = 17;

    /// Human-readable Chinese label for a Bilibili comment `type` ID.
    pub fn label(type_id: i64) -> String {
        match type_id {
            Self::VIDEO => "视频".to_string(),
            Self::PHOTO_DYNAMIC => "图文动态".to_string(),
            Self::ARTICLE => "专栏文章".to_string(),
            Self::TEXT_DYNAMIC => "动态".to_string(),
            other => format!("未知类型({other})"),
        }
    }
}

static RE_BVID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[Bb][Vv]([A-Za-z0-9]{10})").unwrap());
static RE_BVID_EXACT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[Bb][Vv][A-Za-z0-9]{10}$").unwrap());
static RE_AVID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[Aa][Vv](\d+)").unwrap());
static RE_T_DYNAMIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"t\.bilibili\.com/(\d+)").unwrap());
static RE_OPUS_DYNAMIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"bilibili\.com/opus/(\d+)").unwrap());
static RE_CV_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"bilibili\.com/read/[Cc][Vv](\d+)").unwrap());
static RE_CV_EXACT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[Cc][Vv](\d+)$").unwrap());
static RE_SPACE_UID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"space\.bilibili\.com/(\d+)").unwrap());

/// Extract a BV ID (normalized with uppercase `BV` prefix) from a URL or raw string.
pub fn extract_bvid(url_or_id: &str) -> Option<String> {
    RE_BVID
        .captures(url_or_id)
        .and_then(|caps| caps.get(1))
        .map(|m| format!("BV{}", m.as_str()))
}

/// Extract an AV ID integer from a URL or raw string.
pub fn extract_avid(url_or_id: &str) -> Option<i64> {
    RE_AVID
        .captures(url_or_id)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
}

/// Parse video identifiers, returning `(bvid, avid)`.
pub fn parse_video_id(url_or_id: &str) -> (Option<String>, Option<i64>) {
    (extract_bvid(url_or_id), extract_avid(url_or_id))
}

/// Validate that a string is a properly formatted BV ID.
pub fn validate_bvid(bvid: &str) -> bool {
    !bvid.is_empty() && RE_BVID_EXACT.is_match(bvid)
}

/// Extract a dynamic ID from `t.bilibili.com/<id>` or `bilibili.com/opus/<id>`.
pub fn extract_dynamic_id(url_or_id: &str) -> Option<i64> {
    let trimmed = url_or_id.trim();
    if let Some(id) = RE_T_DYNAMIC
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
    {
        return Some(id);
    }
    RE_OPUS_DYNAMIC
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
}

/// Extract an article CV ID from a URL or `cv<digits>`.
pub fn extract_cvid(url_or_id: &str) -> Option<i64> {
    let trimmed = url_or_id.trim();
    if let Some(id) = RE_CV_URL
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
    {
        return Some(id);
    }
    RE_CV_EXACT
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
}

/// Extract a user UID from a space URL or pure numeric string (`< 10^12`).
pub fn extract_uid(url_or_id: &str) -> Option<i64> {
    let trimmed = url_or_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(uid) = RE_SPACE_UID
        .captures(trimmed)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<i64>().ok())
    {
        return Some(uid);
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(uid) = trimmed.parse::<i64>() {
            if uid < 1_000_000_000_000 {
                return Some(uid);
            }
        }
    }
    None
}

/// Unified parsed representation of user target input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedInput {
    pub content_type: Option<i64>,
    pub oid: Option<i64>,
    pub bvid: Option<String>,
    pub uid: Option<i64>,
    pub raw_input: String,
}

impl fmt::Display for ParsedInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(uid) = self.uid {
            write!(f, "ParsedInput(uid={uid})")
        } else {
            let label = self
                .content_type
                .map(ContentType::label)
                .unwrap_or_else(|| "未知类型(None)".to_string());
            write!(
                f,
                "ParsedInput(type={label}, oid={:?}, bvid={:?})",
                self.oid, self.bvid
            )
        }
    }
}

/// Parse arbitrary user input with exact priority: Article > Dynamic > User Space > Video.
pub fn parse_input(url_or_id: &str) -> Option<ParsedInput> {
    let trimmed = url_or_id.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Column article (cvid)
    if let Some(cvid) = extract_cvid(trimmed).filter(|&id| id > 0) {
        return Some(ParsedInput {
            content_type: Some(ContentType::ARTICLE),
            oid: Some(cvid),
            bvid: None,
            uid: None,
            raw_input: trimmed.to_string(),
        });
    }

    // 2. Dynamic (t.bilibili.com or opus)
    if let Some(dynamic_id) = extract_dynamic_id(trimmed).filter(|&id| id > 0) {
        return Some(ParsedInput {
            content_type: Some(ContentType::TEXT_DYNAMIC),
            oid: Some(dynamic_id),
            bvid: None,
            uid: None,
            raw_input: trimmed.to_string(),
        });
    }

    // 3. User space (space.bilibili.com or pure digits < 10^12)
    if let Some(uid) = extract_uid(trimmed).filter(|&id| id > 0) {
        return Some(ParsedInput {
            content_type: None,
            oid: None,
            bvid: None,
            uid: Some(uid),
            raw_input: trimmed.to_string(),
        });
    }

    // 4. Video (BV / AV)
    let (bvid, avid) = parse_video_id(trimmed);
    let avid = avid.filter(|&id| id > 0);
    if bvid.is_some() || avid.is_some() {
        return Some(ParsedInput {
            content_type: Some(ContentType::VIDEO),
            oid: avid,
            bvid,
            uid: None,
            raw_input: trimmed.to_string(),
        });
    }

    None
}
