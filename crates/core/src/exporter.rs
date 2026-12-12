//! UTF-8 with BOM CSV export helpers with CWE-1236 formula injection sanitization.

use crate::models::{Comment, Dynamic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// UTF-8 Byte Order Mark (`\u{FEFF}`) so Excel opens Chinese CSVs without mojibake.
pub const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Exact column key -> Chinese header mapping for comments.
pub const COMMENT_COLUMN_MAPPING: &[(&str, &str)] = &[
    ("comment_id", "评论ID"),
    ("root_id", "根评论ID"),
    ("parent_id", "父评论ID"),
    ("is_reply", "是否为回复"),
    ("video_oid", "视频OID"),
    ("user_id", "用户ID"),
    ("username", "用户名"),
    ("user_level", "用户等级"),
    ("content", "评论内容"),
    ("like_count", "点赞数"),
    ("reply_count", "回复数"),
    ("ctime", "时间戳"),
    ("ctime_text", "时间"),
    ("ip_location", "IP归属地"),
];

/// Default ordered comment CSV columns (`parent_id` and `user_id` stay appended at the tail).
pub const DEFAULT_COMMENT_COLUMNS: &[&str] = &[
    "comment_id",
    "root_id",
    "is_reply",
    "username",
    "user_level",
    "content",
    "like_count",
    "reply_count",
    "ctime_text",
    "ip_location",
    "parent_id",
    "user_id",
];

/// Exact column key -> Chinese header mapping for Douyin comments (no `user_level`).
pub const DOUYIN_COMMENT_COLUMN_MAPPING: &[(&str, &str)] = &[
    ("comment_id", "评论ID"),
    ("root_id", "根评论ID"),
    ("parent_id", "父评论ID"),
    ("video_oid", "视频ID"),
    ("is_reply", "是否回复"),
    ("username", "用户名"),
    ("content", "评论内容"),
    ("like_count", "点赞数"),
    ("reply_count", "回复数"),
    ("ctime_text", "发布时间"),
    ("ip_location", "IP属地"),
    ("user_id", "用户ID"),
];

/// Default ordered Douyin comment CSV columns.
pub const DOUYIN_COMMENT_COLUMNS: &[&str] = &[
    "comment_id",
    "root_id",
    "parent_id",
    "video_oid",
    "is_reply",
    "username",
    "content",
    "like_count",
    "reply_count",
    "ctime_text",
    "ip_location",
    "user_id",
];

/// Platform-specific comment CSV column & formatting profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentExportProfile {
    #[default]
    BilibiliLegacy,
    Douyin,
}

/// Exact column key -> Chinese header mapping for dynamics.
pub const DYNAMIC_COLUMN_MAPPING: &[(&str, &str)] = &[
    ("dynamic_id", "动态ID"),
    ("type", "类型"),
    ("content", "内容"),
    ("username", "用户名"),
    ("timestamp", "时间戳"),
    ("publish_time", "发布时间"),
    ("like_count", "点赞数"),
    ("comment_count", "评论数"),
    ("forward_count", "转发数"),
];

/// Default ordered dynamic CSV columns.
pub const DEFAULT_DYNAMIC_COLUMNS: &[&str] = &[
    "dynamic_id",
    "username",
    "type",
    "content",
    "publish_time",
    "like_count",
    "comment_count",
    "forward_count",
];

/// Cell prefixes that Excel/LibreOffice interpret as formulas (CWE-1236).
pub const UNSAFE_PREFIXES: &[char] = &['=', '+', '-', '@', '\t', '\r'];

/// Prefix formula-triggering string cells with a leading apostrophe (CWE-1236).
pub fn sanitize_cell(value: &str) -> Cow<'_, str> {
    if value
        .chars()
        .next()
        .is_some_and(|ch| UNSAFE_PREFIXES.contains(&ch))
    {
        let mut safe = String::with_capacity(value.len() + 1);
        safe.push('\'');
        safe.push_str(value);
        Cow::Owned(safe)
    } else {
        Cow::Borrowed(value)
    }
}

fn header_for<'a>(col: &'a str, mapping: &[(&str, &'a str)]) -> &'a str {
    mapping
        .iter()
        .find(|(k, _)| *k == col)
        .map(|(_, v)| *v)
        .unwrap_or(col)
}

fn format_json_cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => sanitize_cell(s).into_owned(),
        Some(Value::Bool(b)) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => sanitize_cell(&other.to_string()).into_owned(),
    }
}

/// CSV exporter supporting both typed domain slices and arbitrary JSON rows.
pub struct CsvExporter;

impl CsvExporter {
    /// Export typed [`Comment`] records to a UTF-8 with BOM CSV file.
    /// Returns `Ok(false)` when `comments` is empty.
    pub fn export_comments(
        comments: &[Comment],
        filepath: impl AsRef<Path>,
        columns: Option<&[&str]>,
        include_index: bool,
    ) -> io::Result<bool> {
        let cols = columns.unwrap_or(DEFAULT_COMMENT_COLUMNS);
        Self::export_comments_with_mapping(
            comments,
            filepath,
            cols,
            COMMENT_COLUMN_MAPPING,
            include_index,
            false,
        )
    }

    /// Export typed [`Comment`] records using a platform-specific [`CommentExportProfile`].
    pub fn export_comments_with_profile(
        comments: &[Comment],
        filepath: impl AsRef<Path>,
        profile: CommentExportProfile,
        include_index: bool,
    ) -> io::Result<bool> {
        match profile {
            CommentExportProfile::BilibiliLegacy => {
                Self::export_comments(comments, filepath, None, include_index)
            }
            CommentExportProfile::Douyin => Self::export_comments_with_mapping(
                comments,
                filepath,
                DOUYIN_COMMENT_COLUMNS,
                DOUYIN_COMMENT_COLUMN_MAPPING,
                include_index,
                true,
            ),
        }
    }

    fn export_comments_with_mapping(
        comments: &[Comment],
        filepath: impl AsRef<Path>,
        cols: &[&str],
        mapping: &[(&str, &str)],
        include_index: bool,
        omit_non_positive_parent: bool,
    ) -> io::Result<bool> {
        if comments.is_empty() {
            log::warn!("没有评论数据可导出");
            return Ok(false);
        }
        let file = File::create(filepath.as_ref())?;
        let mut buf = BufWriter::new(file);
        buf.write_all(UTF8_BOM)?;

        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(buf);

        let mut headers: Vec<&str> = Vec::with_capacity(cols.len() + usize::from(include_index));
        if include_index {
            headers.push("index");
        }
        for &col in cols {
            headers.push(header_for(col, mapping));
        }
        writer.write_record(&headers)?;

        let mut row_buf: Vec<String> = Vec::with_capacity(headers.len());
        for (idx, comment) in comments.iter().enumerate() {
            row_buf.clear();
            if include_index {
                row_buf.push(idx.to_string());
            }
            for &col in cols {
                let cell = match col {
                    "comment_id" => comment.comment_id.to_string(),
                    "root_id" => comment.root_id.to_string(),
                    "parent_id" => {
                        let effective = if omit_non_positive_parent {
                            comment.parent_id.filter(|&v| v > 0)
                        } else {
                            comment.parent_id
                        };
                        effective.map(|v| v.to_string()).unwrap_or_default()
                    }
                    "is_reply" => {
                        if comment.is_reply {
                            "True".to_string()
                        } else {
                            "False".to_string()
                        }
                    }
                    "video_oid" => comment.video_oid.to_string(),
                    "user_id" => comment
                        .user_id
                        .as_deref()
                        .map(|s| sanitize_cell(s).into_owned())
                        .unwrap_or_default(),
                    "username" => sanitize_cell(&comment.username).into_owned(),
                    "user_level" => comment.user_level.to_string(),
                    "content" => sanitize_cell(&comment.content).into_owned(),
                    "like_count" => comment.like_count.to_string(),
                    "reply_count" => comment.reply_count.to_string(),
                    "ctime" => comment.ctime.to_string(),
                    "ctime_text" => sanitize_cell(&comment.ctime_text).into_owned(),
                    "ip_location" => sanitize_cell(&comment.ip_location).into_owned(),
                    _ => String::new(),
                };
                row_buf.push(cell);
            }
            writer.write_record(&row_buf)?;
        }

        writer.flush()?;
        let mut inner = writer
            .into_inner()
            .map_err(|err| io::Error::other(err.to_string()))?;
        inner.flush()?;
        log::info!(
            "成功导出 {} 条数据到: {}",
            comments.len(),
            filepath.as_ref().display()
        );
        Ok(true)
    }

    /// Export typed [`Dynamic`] records to a UTF-8 with BOM CSV file.
    /// Returns `Ok(false)` when `dynamics` is empty.
    pub fn export_dynamics(
        dynamics: &[Dynamic],
        filepath: impl AsRef<Path>,
        columns: Option<&[&str]>,
        include_index: bool,
    ) -> io::Result<bool> {
        if dynamics.is_empty() {
            log::warn!("没有动态数据可导出");
            return Ok(false);
        }
        let cols = columns.unwrap_or(DEFAULT_DYNAMIC_COLUMNS);
        let file = File::create(filepath.as_ref())?;
        let mut buf = BufWriter::new(file);
        buf.write_all(UTF8_BOM)?;

        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(buf);

        let mut headers: Vec<&str> = Vec::with_capacity(cols.len() + usize::from(include_index));
        if include_index {
            headers.push("index");
        }
        for &col in cols {
            headers.push(header_for(col, DYNAMIC_COLUMN_MAPPING));
        }
        writer.write_record(&headers)?;

        let mut row_buf: Vec<String> = Vec::with_capacity(headers.len());
        for (idx, dynamic) in dynamics.iter().enumerate() {
            row_buf.clear();
            if include_index {
                row_buf.push(idx.to_string());
            }
            for &col in cols {
                let cell = match col {
                    "dynamic_id" => sanitize_cell(&dynamic.dynamic_id).into_owned(),
                    "type" => sanitize_cell(&dynamic.dynamic_type).into_owned(),
                    "content" => sanitize_cell(&dynamic.content).into_owned(),
                    "username" => sanitize_cell(&dynamic.username).into_owned(),
                    "timestamp" => dynamic.timestamp.to_string(),
                    "publish_time" => sanitize_cell(&dynamic.publish_time).into_owned(),
                    "like_count" => dynamic.like_count.to_string(),
                    "comment_count" => dynamic.comment_count.to_string(),
                    "forward_count" => dynamic.forward_count.to_string(),
                    _ => String::new(),
                };
                row_buf.push(cell);
            }
            writer.write_record(&row_buf)?;
        }

        writer.flush()?;
        let mut inner = writer
            .into_inner()
            .map_err(|err| io::Error::other(err.to_string()))?;
        inner.flush()?;
        log::info!(
            "成功导出 {} 条数据到: {}",
            dynamics.len(),
            filepath.as_ref().display()
        );
        Ok(true)
    }

    /// Export arbitrary JSON object rows (matching Python `CSVExporter._write_csv` column filtering).
    pub fn export_json_rows(
        rows: &[Value],
        filepath: impl AsRef<Path>,
        columns: Option<&[&str]>,
        mapping: &[(&str, &str)],
        include_index: bool,
    ) -> io::Result<bool> {
        if rows.is_empty() {
            log::warn!("没有数据可导出");
            return Ok(false);
        }

        let mut available: Vec<String> = Vec::new();
        if let Some(cols) = columns {
            for &col in cols {
                if rows
                    .iter()
                    .any(|row| row.as_object().is_some_and(|obj| obj.contains_key(col)))
                {
                    available.push(col.to_string());
                }
            }
        } else {
            for row in rows {
                if let Some(obj) = row.as_object() {
                    for key in obj.keys() {
                        if !available.contains(key) {
                            available.push(key.clone());
                        }
                    }
                }
            }
        }
        if available.is_empty() {
            if let Some(obj) = rows[0].as_object() {
                available.extend(obj.keys().cloned());
            }
        }
        if available.is_empty() {
            return Ok(false);
        }

        let file = File::create(filepath.as_ref())?;
        let mut buf = BufWriter::new(file);
        buf.write_all(UTF8_BOM)?;

        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(buf);

        let mut headers: Vec<String> =
            Vec::with_capacity(available.len() + usize::from(include_index));
        if include_index {
            headers.push("index".to_string());
        }
        for col in &available {
            let mapped = mapping
                .iter()
                .find(|(k, _)| *k == col.as_str())
                .map(|(_, v)| (*v).to_string())
                .unwrap_or_else(|| col.clone());
            headers.push(mapped);
        }
        writer.write_record(&headers)?;

        let mut row_buf: Vec<String> = Vec::with_capacity(headers.len());
        for (idx, row) in rows.iter().enumerate() {
            row_buf.clear();
            if include_index {
                row_buf.push(idx.to_string());
            }
            let obj = row.as_object();
            for col in &available {
                let val = obj.and_then(|m| m.get(col));
                row_buf.push(format_json_cell(val));
            }
            writer.write_record(&row_buf)?;
        }

        writer.flush()?;
        let mut inner = writer
            .into_inner()
            .map_err(|err| io::Error::other(err.to_string()))?;
        inner.flush()?;
        Ok(true)
    }
}
