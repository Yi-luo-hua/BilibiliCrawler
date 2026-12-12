//! Platform selection, comment encoding, sort options, and unified crawl target parsing.

use crate::douyin::target::{contains_douyin_host_url, extract_douyin_target};
use crate::helpers::{parse_input, ParsedInput};
use crate::models::{ErrorCode, ServiceError};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Supported source platforms.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    #[default]
    Bilibili,
    Douyin,
}

impl Platform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bilibili => "bilibili",
            Self::Douyin => "douyin",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Bilibili => "B 站",
            Self::Douyin => "抖音",
        }
    }

    pub fn supports_user_level(&self) -> bool {
        match self {
            Self::Bilibili => true,
            Self::Douyin => false,
        }
    }

    pub fn default_comment_encoding(&self) -> CommentEncoding {
        CommentEncoding::for_platform(*self)
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = ServiceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bilibili" => Ok(Self::Bilibili),
            "douyin" => Ok(Self::Douyin),
            other => Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("未知平台: {other}"),
            )),
        }
    }
}

/// Persisted comment JSON encoding format version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentEncoding {
    #[default]
    BilibiliV1,
    DouyinV1,
}

impl CommentEncoding {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BilibiliV1 => "bilibili_v1",
            Self::DouyinV1 => "douyin_v1",
        }
    }

    pub fn for_platform(platform: Platform) -> Self {
        match platform {
            Platform::Bilibili => Self::BilibiliV1,
            Platform::Douyin => Self::DouyinV1,
        }
    }
}

impl fmt::Display for CommentEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CommentEncoding {
    type Err = ServiceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bilibili_v1" => Ok(Self::BilibiliV1),
            "douyin_v1" => Ok(Self::DouyinV1),
            other => Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("未知评论编码格式: {other}"),
            )),
        }
    }
}

/// Platform-neutral comment sorting mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentSort {
    #[default]
    PlatformDefault,
    Hot,
    Time,
}

/// Parsed crawl target across supported platforms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrawlTarget {
    Bilibili(ParsedInput),
    DouyinVideo {
        aweme_id: String,
        canonical_url: String,
    },
    DouyinShortLink {
        url: String,
    },
}

impl CrawlTarget {
    pub fn platform(&self) -> Platform {
        match self {
            Self::Bilibili(_) => Platform::Bilibili,
            Self::DouyinVideo { .. } | Self::DouyinShortLink { .. } => Platform::Douyin,
        }
    }
}

fn check_platform_hint(
    detected: Platform,
    platform_hint: Option<Platform>,
) -> Result<(), ServiceError> {
    if let Some(hint) = platform_hint {
        if hint != detected {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!(
                    "输入目标平台为 {}，与指定平台 {} 冲突",
                    detected.display_name(),
                    hint.display_name()
                ),
            ));
        }
    }
    Ok(())
}

/// Parse an arbitrary target string with optional platform hint.
///
/// Priority:
/// 1. Douyin URLs/share text (checked against explicit Douyin hosts BEFORE scanning for Bilibili BV/av substrings)
/// 2. Pure 15..=20 ASCII digits when `platform_hint == Some(Platform::Douyin)`
/// 3. Bilibili target parsing via [`parse_input`]
/// 4. Enforce `platform_hint` consistency if provided
pub fn parse_crawl_target(
    input: &str,
    platform_hint: Option<Platform>,
) -> Result<CrawlTarget, ServiceError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ServiceError::new(
            ErrorCode::InvalidInput,
            "请输入视频链接、分享文案或目标 ID",
        ));
    }

    // 1. Explicit Douyin host / URL / share text matching BEFORE Bilibili BV/av scanning.
    if let Some(target) = extract_douyin_target(trimmed) {
        check_platform_hint(target.platform(), platform_hint)?;
        return Ok(target);
    }
    if contains_douyin_host_url(trimmed) {
        return Err(ServiceError::new(
            ErrorCode::InvalidInput,
            "检测到抖音域名链接，但未能解析有效的抖音作品 ID 或 HTTPS 短链",
        ));
    }

    // 2. Pure 15..=20 ASCII digits with explicit Douyin hint.
    if platform_hint == Some(Platform::Douyin)
        && (15..=20).contains(&trimmed.len())
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && trimmed.bytes().any(|b| b != b'0')
    {
        return Ok(CrawlTarget::DouyinVideo {
            aweme_id: trimmed.to_string(),
            canonical_url: format!("https://www.douyin.com/video/{trimmed}"),
        });
    }

    // 3. Fallback to Bilibili input parser.
    if let Some(parsed) = parse_input(trimmed) {
        check_platform_hint(Platform::Bilibili, platform_hint)?;
        return Ok(CrawlTarget::Bilibili(parsed));
    }

    Err(ServiceError::new(
        ErrorCode::InvalidInput,
        "无法识别输入内容，请输入有效的 B 站或抖音视频链接/ID",
    ))
}
