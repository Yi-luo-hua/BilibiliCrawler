//! Douyin transport trait and float-free raw JSON response parsers.

use crate::comment_codec::parse_exact_i64_id;
use crate::comment_crawler::CancelToken;
use crate::douyin::models::{
    CommentPageRequest, DouyinComment, DouyinFetchError, DouyinPage, DouyinVideo, ReplyPageRequest,
};
use crate::platform::CrawlTarget;
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;

/// Boxed `Send` future alias used by [`DouyinTransport`].
pub type DouyinFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, DouyinFetchError>> + Send + 'a>>;

/// Transport abstraction for Douyin video resolution and paginated comment/reply fetching.
pub trait DouyinTransport: Send + Sync {
    fn resolve_video<'a>(
        &'a self,
        target: &'a CrawlTarget,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinVideo>;

    fn fetch_comments<'a>(
        &'a self,
        req: &'a CommentPageRequest,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinPage>;

    fn fetch_replies<'a>(
        &'a self,
        req: &'a ReplyPageRequest,
        cancel: &'a CancelToken,
    ) -> DouyinFuture<'a, DouyinPage>;
}

fn parse_json_object(raw: &str) -> Result<Map<String, Value>, DouyinFetchError> {
    let trimmed = raw.trim_start();
    if trimmed.starts_with('<') {
        let lowered = trimmed.to_ascii_lowercase();
        if lowered.contains("verifycenter")
            || lowered.contains("captcha")
            || trimmed.contains("验证码")
            || trimmed.contains("请完成验证")
        {
            return Err(DouyinFetchError::VerificationRequired);
        }
        if lowered.contains("passport") || trimmed.contains("请先登录") {
            return Err(DouyinFetchError::LoginRequired);
        }
        return Err(DouyinFetchError::SchemaChanged(
            "期望 JSON 响应但收到 HTML 页面".to_string(),
        ));
    }

    let parsed: Value = serde_json::from_str(raw)
        .map_err(|err| DouyinFetchError::SchemaChanged(format!("JSON 解析失败: {err}")))?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(DouyinFetchError::SchemaChanged(
            "Douyin 响应顶层必须是 JSON 对象".to_string(),
        )),
    }
}

fn classify_error_message(status_code: i64, msg: &str) -> DouyinFetchError {
    let lowered = msg.to_ascii_lowercase();
    if lowered.contains("captcha")
        || lowered.contains("verify")
        || msg.contains("验证")
        || status_code == 2154
        || status_code == 10000
    {
        return DouyinFetchError::VerificationRequired;
    }
    if lowered.contains("login")
        || msg.contains("登录")
        || status_code == 8
        || status_code == 2151
        || status_code == 1008
    {
        return DouyinFetchError::LoginRequired;
    }
    if lowered.contains("rate")
        || lowered.contains("limit")
        || lowered.contains("too many")
        || msg.contains("频繁")
    {
        return DouyinFetchError::RateLimited(None);
    }
    if lowered.contains("denied")
        || lowered.contains("forbidden")
        || msg.contains("权限")
        || msg.contains("封禁")
    {
        return DouyinFetchError::AccessDenied;
    }
    if lowered.contains("not found")
        || lowered.contains("deleted")
        || lowered.contains("unavailable")
        || msg.contains("不存在")
        || msg.contains("已删除")
        || msg.contains("私密")
    {
        return DouyinFetchError::ContentUnavailable;
    }
    DouyinFetchError::SchemaChanged(format!("status_code={status_code}: {msg}"))
}

fn check_douyin_api_status(root: &Map<String, Value>) -> Result<(), DouyinFetchError> {
    if root.get("verify_data").is_some_and(|v| !v.is_null())
        || root.get("captcha").is_some_and(|v| !v.is_null())
    {
        return Err(DouyinFetchError::VerificationRequired);
    }

    let msg = root
        .get("status_msg")
        .or_else(|| root.get("message"))
        .or_else(|| root.get("msg"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();

    if let Some(status_val) = root.get("status_code") {
        let Some(code) = status_val.as_i64() else {
            return Err(DouyinFetchError::SchemaChanged(
                "status_code 不是整数".to_string(),
            ));
        };
        if code != 0 {
            return Err(classify_error_message(code, msg));
        }
    }

    if !msg.is_empty() {
        let lowered = msg.to_ascii_lowercase();
        if lowered.contains("captcha")
            || msg.contains("验证码")
            || msg.contains("请完成验证")
        {
            return Err(DouyinFetchError::VerificationRequired);
        }
        if msg.contains("请先登录") || msg.contains("需要登录") {
            return Err(DouyinFetchError::LoginRequired);
        }
    }

    Ok(())
}

/// Extract an exact integer ID as a decimal string without ever going through `f64`.
fn extract_exact_id_string(
    val: Option<&Value>,
    field: &str,
    allow_zero: bool,
) -> Result<String, DouyinFetchError> {
    let Some(val) = val else {
        return Err(DouyinFetchError::SchemaChanged(format!(
            "缺少必填 ID 字段 {field}"
        )));
    };
    let parsed = match val {
        Value::String(s) => parse_exact_i64_id(s)
            .map_err(|e| DouyinFetchError::SchemaChanged(format!("{field}: {}", e.message)))?,
        Value::Number(n) => {
            let Some(i) = n.as_i64() else {
                return Err(DouyinFetchError::SchemaChanged(format!(
                    "{field} 必须是精确 i64 整数（禁止浮点或溢出）"
                )));
            };
            if i < 0 {
                return Err(DouyinFetchError::SchemaChanged(format!(
                    "{field} 不能为负数: {i}"
                )));
            }
            i
        }
        _ => {
            return Err(DouyinFetchError::SchemaChanged(format!(
                "{field} 必须是十进制字符串或精确整数"
            )));
        }
    };
    if !allow_zero && parsed == 0 {
        return Err(DouyinFetchError::SchemaChanged(format!(
            "{field} 不能为 0"
        )));
    }
    Ok(parsed.to_string())
}

fn extract_optional_exact_id_string(
    val: Option<&Value>,
    field: &str,
) -> Result<Option<String>, DouyinFetchError> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(other) => {
            let id = extract_exact_id_string(Some(other), field, true)?;
            if id == "0" {
                Ok(None)
            } else {
                Ok(Some(id))
            }
        }
    }
}

fn extract_opt_i64(val: Option<&Value>, default: i64) -> Result<i64, DouyinFetchError> {
    match val {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| DouyinFetchError::SchemaChanged("整数字段包含非精确数字".to_string())),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(default)
            } else {
                trimmed.parse::<i64>().map_err(|err| {
                    DouyinFetchError::SchemaChanged(format!("整数字段解析失败 ({trimmed:?}): {err}"))
                })
            }
        }
        _ => Err(DouyinFetchError::SchemaChanged(
            "字段类型必须为整数".to_string(),
        )),
    }
}

fn parse_has_more(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "TRUE"),
        _ => false,
    }
}

fn parse_cursor(val: Option<&Value>) -> Result<Option<String>, DouyinFetchError> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(Value::Number(n)) => {
            let Some(i) = n.as_i64() else {
                return Err(DouyinFetchError::SchemaChanged(
                    "cursor 必须是精确整数或字符串".to_string(),
                ));
            };
            Ok(Some(i.to_string()))
        }
        _ => Err(DouyinFetchError::SchemaChanged(
            "cursor 字段格式非法".to_string(),
        )),
    }
}

fn has_non_text_attachment(obj: &Map<String, Value>) -> bool {
    let has_sticker = obj.get("sticker").is_some_and(|v| !v.is_null());
    let has_images = obj
        .get("image_list")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    has_sticker || has_images
}

fn parse_inline_replies(
    obj: &Map<String, Value>,
    aweme_id: &str,
    root_cid: &str,
) -> Vec<DouyinComment> {
    let Some(Value::Array(arr)) = obj.get("reply_comment") else {
        return Vec::new();
    };
    if arr.is_empty() {
        return Vec::new();
    }

    let mut parsed = Vec::with_capacity(arr.len());
    for sub_item in arr {
        let Some(sub_obj) = sub_item.as_object() else {
            return Vec::new();
        };
        let has_nickname = sub_obj
            .get("user")
            .and_then(Value::as_object)
            .and_then(|u| u.get("nickname"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let has_body = sub_obj.get("text").and_then(Value::as_str).is_some()
            || has_non_text_attachment(sub_obj);
        if !has_nickname || !has_body {
            return Vec::new();
        }
        let Ok(comment) = parse_single_douyin_comment(sub_item, aweme_id, Some(root_cid)) else {
            return Vec::new();
        };
        parsed.push(comment);
    }
    parsed
}

fn parse_single_douyin_comment(
    item: &Value,
    default_aweme_id: &str,
    default_root_cid: Option<&str>,
) -> Result<DouyinComment, DouyinFetchError> {
    let Some(obj) = item.as_object() else {
        return Err(DouyinFetchError::SchemaChanged(
            "comments 数组元素必须是 JSON 对象".to_string(),
        ));
    };

    let cid = extract_exact_id_string(obj.get("cid"), "cid", false)?;
    let aweme_id = match extract_optional_exact_id_string(obj.get("aweme_id"), "aweme_id")? {
        Some(id) => id,
        None => default_aweme_id.to_string(),
    };
    let root_cid = match extract_optional_exact_id_string(obj.get("reply_id"), "reply_id")? {
        Some(id) => id,
        None => default_root_cid
            .map(str::to_string)
            .unwrap_or_else(|| cid.clone()),
    };
    let parent_cid =
        extract_optional_exact_id_string(obj.get("reply_to_reply_id"), "reply_to_reply_id")?;

    let user = obj.get("user").and_then(Value::as_object);
    let user_id = user
        .and_then(|u| {
            u.get("uid")
                .and_then(|v| match v {
                    Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                    Value::Number(n) => n
                        .as_i64()
                        .map(|i| i.to_string())
                        .or_else(|| n.as_u64().map(|u| u.to_string())),
                    _ => None,
                })
                .or_else(|| {
                    u.get("sec_uid")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
        });
    let nickname = user
        .and_then(|u| u.get("nickname"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let like_count = extract_opt_i64(obj.get("digg_count"), 0)?;
    let reply_count = extract_opt_i64(obj.get("reply_comment_total"), 0)?;
    let create_time = extract_opt_i64(obj.get("create_time"), 0)?;
    let ip_location = obj
        .get("ip_label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let non_text = has_non_text_attachment(obj);
    let inline_replies = if default_root_cid.is_none() {
        parse_inline_replies(obj, &aweme_id, &cid)
    } else {
        Vec::new()
    };

    Ok(DouyinComment {
        cid,
        aweme_id,
        root_cid,
        parent_cid,
        user_id,
        nickname,
        text,
        like_count,
        reply_count,
        create_time,
        ip_location,
        has_non_text_attachment: non_text,
        inline_replies,
    })
}

fn parse_comment_page_inner(
    raw: &str,
    aweme_id: &str,
    default_root_cid: Option<&str>,
) -> Result<DouyinPage, DouyinFetchError> {
    let valid_aweme_id = parse_exact_i64_id(aweme_id)
        .map_err(|e| DouyinFetchError::SchemaChanged(format!("aweme_id: {}", e.message)))?;
    if valid_aweme_id <= 0 {
        return Err(DouyinFetchError::SchemaChanged(
            "aweme_id 必须为正整数".to_string(),
        ));
    }
    let aweme_id_str = valid_aweme_id.to_string();

    let root = parse_json_object(raw)?;
    check_douyin_api_status(&root)?;

    let has_more = parse_has_more(root.get("has_more"));
    let next_cursor = if has_more {
        parse_cursor(root.get("cursor"))?
    } else {
        None
    };

    let Some(comments_val) = root.get("comments") else {
        return Err(DouyinFetchError::SchemaChanged(
            "Douyin 响应缺少 comments 字段".to_string(),
        ));
    };

    let items = match comments_val {
        Value::Array(arr) => arr.as_slice(),
        Value::Null if !has_more => {
            return Ok(DouyinPage {
                comments: Vec::new(),
                next_cursor: None,
                has_more: false,
                skipped_non_text: 0,
            });
        }
        _ => {
            return Err(DouyinFetchError::SchemaChanged(
                "Douyin 响应 comments 字段不是数组".to_string(),
            ));
        }
    };

    let mut comments = Vec::with_capacity(items.len());
    let mut skipped_non_text = 0usize;
    for item in items {
        let comment = parse_single_douyin_comment(item, &aweme_id_str, default_root_cid)?;
        if comment.is_pure_non_text() {
            skipped_non_text += 1;
            continue;
        }
        comments.push(comment);
    }

    Ok(DouyinPage {
        comments,
        next_cursor,
        has_more,
        skipped_non_text,
    })
}

/// Parse a raw Douyin video detail API JSON string into [`DouyinVideo`].
pub fn parse_douyin_video_detail_json(raw: &str) -> Result<DouyinVideo, DouyinFetchError> {
    let root = parse_json_object(raw)?;
    check_douyin_api_status(&root)?;

    let detail_val = root.get("aweme_detail").or_else(|| root.get("aweme"));

    let detail_obj = match detail_val {
        Some(Value::Null) => return Err(DouyinFetchError::ContentUnavailable),
        Some(Value::Object(obj)) => obj,
        Some(_) => {
            return Err(DouyinFetchError::SchemaChanged(
                "aweme_detail 不是 JSON 对象".to_string(),
            ));
        }
        None if root.contains_key("aweme_id") => &root,
        None => {
            return Err(DouyinFetchError::SchemaChanged(
                "视频详情响应缺少 aweme_detail 字段".to_string(),
            ));
        }
    };

    let aweme_id = extract_exact_id_string(detail_obj.get("aweme_id"), "aweme_id", false)?;
    let title = detail_obj
        .get("desc")
        .and_then(Value::as_str)
        .or_else(|| detail_obj.get("title").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let owner = detail_obj
        .get("author")
        .and_then(Value::as_object)
        .and_then(|a| {
            a.get("nickname")
                .and_then(Value::as_str)
                .or_else(|| a.get("unique_id").and_then(Value::as_str))
        })
        .unwrap_or_default()
        .to_string();
    let create_time = match detail_obj.get("create_time") {
        None | Some(Value::Null) => None,
        Some(v) => Some(extract_opt_i64(Some(v), 0)?).filter(|&t| t > 0),
    };

    Ok(DouyinVideo {
        canonical_url: format!("https://www.douyin.com/video/{aweme_id}"),
        aweme_id,
        title,
        owner,
        create_time,
    })
}

/// Parse a raw Douyin top-level comment list API JSON string into [`DouyinPage`].
pub fn parse_douyin_comments_json(
    raw: &str,
    aweme_id: &str,
) -> Result<DouyinPage, DouyinFetchError> {
    parse_comment_page_inner(raw, aweme_id, None)
}

/// Parse a raw Douyin sub-reply list API JSON string into [`DouyinPage`].
pub fn parse_douyin_replies_json(
    raw: &str,
    aweme_id: &str,
    root_cid: &str,
) -> Result<DouyinPage, DouyinFetchError> {
    let valid_root = parse_exact_i64_id(root_cid)
        .map_err(|e| DouyinFetchError::SchemaChanged(format!("root_cid: {}", e.message)))?;
    if valid_root <= 0 {
        return Err(DouyinFetchError::SchemaChanged(
            "root_cid 必须为正整数".to_string(),
        ));
    }
    let root_cid_str = valid_root.to_string();
    parse_comment_page_inner(raw, aweme_id, Some(&root_cid_str))
}
