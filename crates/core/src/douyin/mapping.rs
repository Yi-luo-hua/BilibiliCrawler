//! Mapping between Douyin DTOs and shared core [`Comment`] / [`TargetInfo`] models.

use crate::comment_codec::parse_exact_i64_id;
use crate::comment_crawler::{normalize_ip_location, timestamp_to_str};
use crate::douyin::models::{DouyinComment, DouyinVideo};
use crate::models::{Comment, ServiceError, TargetInfo};
use crate::platform::Platform;

/// Strip common IP location prefixes (`IP属地：`, `属地：`, `来自：`) and whitespace.
pub fn normalize_douyin_ip_location(raw: Option<&str>) -> String {
    normalize_ip_location(raw)
}

/// Convert a [`DouyinComment`] into the shared core [`Comment`] record using exact ID parsing.
pub fn douyin_comment_to_core(comment: &DouyinComment) -> Result<Comment, ServiceError> {
    let comment_id = parse_exact_i64_id(&comment.cid)?;
    if comment_id <= 0 {
        return Err(ServiceError::new(
            crate::models::ErrorCode::InvalidInput,
            "Douyin comment cid 必须为正整数",
        ));
    }

    let video_oid = parse_exact_i64_id(&comment.aweme_id)?;
    let parsed_root = if comment.root_cid.trim().is_empty() {
        comment_id
    } else {
        let r = parse_exact_i64_id(&comment.root_cid)?;
        if r <= 0 {
            comment_id
        } else {
            r
        }
    };

    let parent_id = match comment.parent_cid.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let p = parse_exact_i64_id(raw)?;
            if p <= 0 {
                None
            } else {
                Some(p)
            }
        }
        _ => None,
    };

    let is_reply = parsed_root != comment_id || parent_id.is_some();

    Ok(Comment {
        comment_id,
        root_id: parsed_root,
        parent_id,
        is_reply,
        video_oid,
        user_id: comment
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        username: comment.nickname.clone(),
        user_level: 0,
        content: comment.text.clone(),
        like_count: comment.like_count,
        reply_count: comment.reply_count,
        ctime: comment.create_time,
        ctime_text: timestamp_to_str(comment.create_time),
        ip_location: normalize_douyin_ip_location(comment.ip_location.as_deref()),
    })
}

/// Convert a resolved [`DouyinVideo`] into shared core [`TargetInfo`].
pub fn douyin_video_to_target_info(video: &DouyinVideo) -> TargetInfo {
    let canonical_url = if video.canonical_url.trim().is_empty() {
        format!("https://www.douyin.com/video/{}", video.aweme_id)
    } else {
        video.canonical_url.clone()
    };
    TargetInfo {
        bvid: String::new(),
        aid: 0,
        title: video.title.clone(),
        owner: video.owner.clone(),
        pubdate: video.create_time.filter(|&ts| ts > 0),
        platform: Some(Platform::Douyin),
        external_id: Some(video.aweme_id.clone()),
        canonical_url: Some(canonical_url),
    }
}
