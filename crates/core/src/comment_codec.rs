//! Platform-aware JSON codec for comment persistence without float precision loss.

use crate::models::{Comment, ErrorCode, ServiceError};
use crate::platform::CommentEncoding;
use serde_json::Value;

/// Parse a strict non-negative ASCII decimal string into an exact `i64`.
///
/// Rejects empty strings, signs (`+`/`-`), whitespace, decimal points, non-digits,
/// and values exceeding `i64::MAX`. Never converts through `f64`.
pub fn parse_exact_i64_id(raw: &str) -> Result<i64, ServiceError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ServiceError::new(
            ErrorCode::InvalidInput,
            format!("ID 必须为非空纯 ASCII 十进制数字: {raw:?}"),
        ));
    }
    raw.parse::<i64>().map_err(|err| {
        ServiceError::new(
            ErrorCode::InvalidInput,
            format!("ID 超出 i64 精确范围或格式不合法 ({raw:?}): {err}"),
        )
    })
}

fn parse_exact_json_id(value: &Value, field: &str, allow_zero: bool) -> Result<i64, ServiceError> {
    let parsed = match value {
        Value::String(s) => parse_exact_i64_id(s)?,
        Value::Number(n) => {
            let Some(v) = n.as_i64() else {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!("{field} 必须是精确整数或十进制数字字符串，禁止浮点或溢出"),
                ));
            };
            if v < 0 {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!("{field} 不能为负数: {v}"),
                ));
            }
            v
        }
        _ => {
            return Err(ServiceError::new(
                ErrorCode::InvalidInput,
                format!("{field} 必须是精确整数或十进制数字字符串"),
            ));
        }
    };
    if !allow_zero && parsed == 0 {
        return Err(ServiceError::new(
            ErrorCode::InvalidInput,
            format!("{field} 不能为 0"),
        ));
    }
    Ok(parsed)
}

fn parse_exact_json_i64_value(value: &Value, field: &str) -> Result<i64, ServiceError> {
    match value {
        Value::Number(n) => n.as_i64().ok_or_else(|| {
            ServiceError::new(
                ErrorCode::InvalidInput,
                format!("{field} 必须是精确 i64 整数"),
            )
        }),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!("{field} 不能为空字符串"),
                ));
            }
            trimmed.parse::<i64>().map_err(|err| {
                ServiceError::new(
                    ErrorCode::InvalidInput,
                    format!("{field} 无法解析为精确 i64 整数 ({trimmed:?}): {err}"),
                )
            })
        }
        _ => Err(ServiceError::new(
            ErrorCode::InvalidInput,
            format!("{field} 必须是整数"),
        )),
    }
}

fn parse_optional_string(value: Option<&Value>, field: &str) -> Result<String, ServiceError> {
    match value {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(ServiceError::new(
            ErrorCode::InvalidInput,
            format!("{field} 必须是字符串"),
        )),
    }
}

/// Serialize typed comments according to the target [`CommentEncoding`].
pub fn serialize_comments_for_encoding(
    encoding: CommentEncoding,
    comments: &[Comment],
) -> Result<Vec<Value>, ServiceError> {
    match encoding {
        CommentEncoding::BilibiliV1 => comments
            .iter()
            .map(|c| {
                serde_json::to_value(c)
                    .map_err(|err| ServiceError::new(ErrorCode::InvalidInput, err.to_string()))
            })
            .collect(),
        CommentEncoding::DouyinV1 => {
            let mut out = Vec::with_capacity(comments.len());
            for comment in comments {
                let mut value = serde_json::to_value(comment)
                    .map_err(|err| ServiceError::new(ErrorCode::InvalidInput, err.to_string()))?;
                let obj = value.as_object_mut().ok_or_else(|| {
                    ServiceError::new(ErrorCode::InvalidInput, "Comment 未序列化为 JSON 对象")
                })?;
                obj.insert(
                    "comment_id".to_string(),
                    Value::String(comment.comment_id.to_string()),
                );
                obj.insert(
                    "root_id".to_string(),
                    Value::String(comment.root_id.to_string()),
                );
                obj.insert(
                    "video_oid".to_string(),
                    Value::String(comment.video_oid.to_string()),
                );
                obj.insert(
                    "parent_id".to_string(),
                    match comment.parent_id {
                        Some(id) if id > 0 => Value::String(id.to_string()),
                        _ => Value::Null,
                    },
                );
                obj.insert(
                    "user_level".to_string(),
                    if comment.user_level <= 0 {
                        Value::Null
                    } else {
                        Value::from(comment.user_level)
                    },
                );
                out.push(value);
            }
            Ok(out)
        }
    }
}

/// Deserialize a JSON comment array according to the specified [`CommentEncoding`].
pub fn deserialize_comments_for_encoding(
    encoding: CommentEncoding,
    raw: &Value,
) -> Result<Vec<Comment>, ServiceError> {
    let Some(items) = raw.as_array() else {
        return Err(ServiceError::new(
            ErrorCode::InvalidInput,
            "评论 JSON 顶层必须是数组",
        ));
    };

    match encoding {
        CommentEncoding::BilibiliV1 => serde_json::from_value(raw.clone()).map_err(|err| {
            ServiceError::new(ErrorCode::InvalidInput, format!("B 站评论数据解析失败: {err}"))
        }),
        CommentEncoding::DouyinV1 => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let Some(obj) = item.as_object() else {
                    return Err(ServiceError::new(
                        ErrorCode::InvalidInput,
                        format!("第 {idx} 条评论不是 JSON 对象"),
                    ));
                };

                let comment_id = match obj.get("comment_id") {
                    None => 0,
                    Some(v) => parse_exact_json_id(v, "comment_id", true)?,
                };
                let root_id = match obj.get("root_id") {
                    None => 0,
                    Some(v) => parse_exact_json_id(v, "root_id", true)?,
                };
                let video_oid = match obj.get("video_oid") {
                    None => 0,
                    Some(v) => parse_exact_json_id(v, "video_oid", true)?,
                };
                let parent_id = match obj.get("parent_id") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let parsed = parse_exact_json_id(v, "parent_id", true)?;
                        if parsed <= 0 {
                            None
                        } else {
                            Some(parsed)
                        }
                    }
                };
                let is_reply = match obj.get("is_reply") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => {
                        return Err(ServiceError::new(
                            ErrorCode::InvalidInput,
                            "is_reply 必须是布尔值",
                        ));
                    }
                };
                let user_id = match obj.get("user_id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => {
                        if s.is_empty() {
                            None
                        } else {
                            Some(s.clone())
                        }
                    }
                    Some(Value::Number(n)) => {
                        if let Some(i) = n.as_i64() {
                            Some(i.to_string())
                        } else if let Some(u) = n.as_u64() {
                            Some(u.to_string())
                        } else {
                            return Err(ServiceError::new(
                                ErrorCode::InvalidInput,
                                "user_id 数字格式不支持浮点数",
                            ));
                        }
                    }
                    Some(_) => {
                        return Err(ServiceError::new(
                            ErrorCode::InvalidInput,
                            "user_id 必须是字符串或整数",
                        ));
                    }
                };
                let username = parse_optional_string(obj.get("username"), "username")?;
                let user_level = match obj.get("user_level") {
                    None | Some(Value::Null) => 0,
                    Some(v) => parse_exact_json_i64_value(v, "user_level")?,
                };
                let content = parse_optional_string(obj.get("content"), "content")?;
                let like_count = match obj.get("like_count") {
                    None | Some(Value::Null) => 0,
                    Some(v) => parse_exact_json_i64_value(v, "like_count")?,
                };
                let reply_count = match obj.get("reply_count") {
                    None | Some(Value::Null) => 0,
                    Some(v) => parse_exact_json_i64_value(v, "reply_count")?,
                };
                let ctime = match obj.get("ctime") {
                    None | Some(Value::Null) => 0,
                    Some(v) => parse_exact_json_i64_value(v, "ctime")?,
                };
                let ctime_text = parse_optional_string(obj.get("ctime_text"), "ctime_text")?;
                let ip_location = parse_optional_string(obj.get("ip_location"), "ip_location")?;

                out.push(Comment {
                    comment_id,
                    root_id,
                    parent_id,
                    is_reply,
                    video_oid,
                    user_id,
                    username,
                    user_level,
                    content,
                    like_count,
                    reply_count,
                    ctime,
                    ctime_text,
                    ip_location,
                });
            }
            Ok(out)
        }
    }
}
