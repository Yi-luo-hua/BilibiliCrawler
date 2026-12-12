//! Local record normalization, stratified sampling, and chart aggregation layers.
//!
//! Full parity with `bilibili_crawler/processor/analysis_processor.py`.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use chrono::{Local, TimeZone};
use regex::Regex;
use serde_json::Value;

use crate::prompt::{chart_enabled, OrderedCounter};
use crate::provider_errors::AnalysisError;
use crate::types::{
    value_to_i64, value_to_string, AnalysisPlatform, AnalysisRecord, ChartDatum, CommentInput,
    DynamicInput,
};

/// Exact warning message when no Bilibili comment carries an IP location.
pub const NO_LOCATION_WARNING: &str =
    "所有评论都没有 IP 属地，地域分布没有数据（B 站只对已登录的请求返回属地）。";

/// Exact warning message when no Douyin comment carries an IP location.
pub const DOUYIN_NO_LOCATION_WARNING: &str =
    "所有评论都没有 IP 属地，地域分布没有数据（部分抖音评论或接口未返回 IP 属地）。";

/// Return the platform-specific warning message when all comments lack IP location.
pub fn no_location_warning_for(platform: AnalysisPlatform) -> &'static str {
    match platform {
        AnalysisPlatform::Bilibili => NO_LOCATION_WARNING,
        AnalysisPlatform::Douyin => DOUYIN_NO_LOCATION_WARNING,
    }
}

/// All 34 normalized domestic province/municipality/SAR names.
pub const DOMESTIC_REGIONS: &[&str] = &[
    "北京",
    "天津",
    "上海",
    "重庆",
    "河北",
    "山西",
    "辽宁",
    "吉林",
    "黑龙江",
    "江苏",
    "浙江",
    "安徽",
    "福建",
    "江西",
    "山东",
    "河南",
    "湖北",
    "湖南",
    "广东",
    "海南",
    "四川",
    "贵州",
    "云南",
    "陕西",
    "甘肃",
    "青海",
    "台湾",
    "内蒙古",
    "广西",
    "西藏",
    "宁夏",
    "新疆",
    "香港",
    "澳门",
];

/// Exact alias table mapping full administrative names to canonical short region names.
pub const REGION_ALIASES: &[(&str, &str)] = &[
    ("广西壮族自治区", "广西"),
    ("内蒙古自治区", "内蒙古"),
    ("宁夏回族自治区", "宁夏"),
    ("新疆维吾尔自治区", "新疆"),
    ("西藏自治区", "西藏"),
    ("香港特别行政区", "香港"),
    ("澳门特别行政区", "澳门"),
    ("中国香港", "香港"),
    ("中国澳门", "澳门"),
    ("中国台湾", "台湾"),
];

fn reply_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^回复\s*@.{1,64}?\s*[:：]\s*").expect("valid reply prefix regex"))
}

fn region_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:IP属地|属地|来自)[:：\s]*").expect("valid region prefix regex"))
}

fn lookup_alias(text: &str) -> &str {
    REGION_ALIASES
        .iter()
        .find_map(|&(alias, canonical)| (alias == text).then_some(canonical))
        .unwrap_or(text)
}

fn is_domestic_region(text: &str) -> bool {
    DOMESTIC_REGIONS.contains(&text)
}

/// Drop Bilibili's `"回复 @someone :"` lead-in from nested replies.
pub fn strip_reply_prefix(value: &str) -> String {
    let trimmed = value.trim();
    reply_prefix_regex()
        .replace(trimmed, "")
        .trim()
        .to_string()
}

/// Normalize Bilibili user level (valid integer 1..=6 only).
pub fn normalize_user_level(value: &Value) -> Option<u8> {
    let level: i64 = match value {
        Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => return None,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).ok()?
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() || f.fract() != 0.0 {
                    return None;
                }
                f as i64
            } else {
                return None;
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            let numeric: f64 = trimmed.parse().ok()?;
            if !numeric.is_finite() || numeric.fract() != 0.0 {
                return None;
            }
            numeric as i64
        }
    };
    if (1..=6).contains(&level) {
        Some(level as u8)
    } else {
        None
    }
}

/// Normalize an IP location into `(canonical_name, is_domestic)`.
///
/// Exact parity with `LLMAnalysisProcessor._normalize_region`.
pub fn normalize_region(value: Option<&str>) -> (String, bool) {
    let raw = value.unwrap_or("").trim();
    if raw.is_empty() {
        return ("未知".to_string(), false);
    }
    let stripped = region_prefix_regex().replace(raw, "");
    let text = stripped.trim();
    if text.is_empty() {
        return (String::new(), false);
    }

    let aliased = lookup_alias(text);
    if is_domestic_region(aliased) {
        return (aliased.to_string(), true);
    }
    for &region in DOMESTIC_REGIONS {
        if aliased.starts_with(region) {
            return (region.to_string(), true);
        }
    }
    for suffix in ["省", "市", "自治区", "特别行政区"] {
        if let Some(prefix) = aliased.strip_suffix(suffix) {
            let candidate = lookup_alias(prefix);
            if is_domestic_region(candidate) {
                return (candidate.to_string(), true);
            }
        }
    }
    (aliased.to_string(), false)
}

/// Convert a `CommentInput` into a normalized `AnalysisRecord` (defaults to Bilibili).
pub fn comment_to_record(comment: &CommentInput) -> AnalysisRecord {
    comment_to_record_for(comment, AnalysisPlatform::Bilibili)
}

/// Convert a `CommentInput` into a platform-aware normalized `AnalysisRecord`.
pub fn comment_to_record_for(
    comment: &CommentInput,
    platform: AnalysisPlatform,
) -> AnalysisRecord {
    let raw_content = value_to_string(&comment.content);
    let content = match platform {
        AnalysisPlatform::Bilibili => strip_reply_prefix(&raw_content),
        AnalysisPlatform::Douyin => raw_content.trim().to_string(),
    };
    let user_level = if platform.supports_user_level() {
        normalize_user_level(&comment.user_level)
    } else {
        None
    };
    AnalysisRecord {
        id: value_to_string(&comment.comment_id),
        record_type: if comment.is_reply {
            "comment_reply".to_string()
        } else {
            "comment".to_string()
        },
        content,
        likes: value_to_i64(&comment.like_count),
        replies: value_to_i64(&comment.reply_count),
        timestamp: value_to_i64(&comment.ctime),
        time_text: value_to_string(&comment.ctime_text),
        ip_location: value_to_string(&comment.ip_location),
        user_level,
        username: value_to_string(&comment.username),
        forwards: 0,
    }
}

/// Convert a `DynamicInput` into a normalized `AnalysisRecord`.
pub fn dynamic_to_record(dynamic: &DynamicInput) -> AnalysisRecord {
    let dyn_type = {
        let s = value_to_string(&dynamic.dynamic_type);
        if s.is_empty() {
            "unknown".to_string()
        } else {
            s
        }
    };
    AnalysisRecord {
        id: value_to_string(&dynamic.dynamic_id),
        record_type: format!("dynamic:{dyn_type}"),
        content: value_to_string(&dynamic.content).trim().to_string(),
        likes: value_to_i64(&dynamic.like_count),
        replies: value_to_i64(&dynamic.comment_count),
        timestamp: value_to_i64(&dynamic.timestamp),
        time_text: value_to_string(&dynamic.publish_time),
        ip_location: String::new(),
        user_level: None,
        username: value_to_string(&dynamic.username),
        forwards: value_to_i64(&dynamic.forward_count),
    }
}

/// Build filtered non-empty `AnalysisRecord`s from typed comments and dynamics (defaults to Bilibili).
pub fn build_records(
    comments: &[CommentInput],
    dynamics: &[DynamicInput],
    source: &str,
) -> Result<Vec<AnalysisRecord>, AnalysisError> {
    build_records_for(comments, dynamics, source, AnalysisPlatform::Bilibili)
}

/// Build platform-aware filtered non-empty `AnalysisRecord`s from typed comments and dynamics.
pub fn build_records_for(
    comments: &[CommentInput],
    dynamics: &[DynamicInput],
    source: &str,
    platform: AnalysisPlatform,
) -> Result<Vec<AnalysisRecord>, AnalysisError> {
    if !matches!(source, "comments" | "dynamics" | "all") {
        return Err(AnalysisError::failed("未知分析数据源"));
    }
    let mut records = Vec::new();
    if matches!(source, "comments" | "all") {
        records.extend(
            comments
                .iter()
                .map(|comment| comment_to_record_for(comment, platform)),
        );
    }
    if matches!(source, "dynamics" | "all") {
        records.extend(dynamics.iter().map(dynamic_to_record));
    }
    records.retain(|item| !item.content.is_empty());
    Ok(records)
}

/// Build records directly from raw JSON `Value` slices (defaults to Bilibili).
pub fn build_records_from_values(
    comments: &[Value],
    dynamics: &[Value],
    source: &str,
) -> Result<Vec<AnalysisRecord>, AnalysisError> {
    build_records_from_values_for(comments, dynamics, source, AnalysisPlatform::Bilibili)
}

/// Build platform-aware records directly from raw JSON `Value` slices.
pub fn build_records_from_values_for(
    comments: &[Value],
    dynamics: &[Value],
    source: &str,
    platform: AnalysisPlatform,
) -> Result<Vec<AnalysisRecord>, AnalysisError> {
    let typed_comments: Vec<CommentInput> = comments
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    let typed_dynamics: Vec<DynamicInput> = dynamics
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    build_records_for(&typed_comments, &typed_dynamics, source, platform)
}

fn record_dedupe_key(item: &AnalysisRecord) -> String {
    let prefix: String = item.content.chars().take(24).collect();
    format!("{}:{}:{prefix}", item.record_type, item.id)
}

/// Stratified sample selection matching `LLMAnalysisProcessor._select_records`
/// (45% heat, 35% recency, 20% main comments, deduplicated, backfilled in order).
pub fn select_records(records: &[AnalysisRecord], sample_size: usize) -> Vec<AnalysisRecord> {
    if records.len() <= sample_size {
        return records.to_vec();
    }

    let mut by_heat: Vec<&AnalysisRecord> = records.iter().collect();
    by_heat.sort_by(|a, b| {
        let ka = (a.likes * 2 + a.replies, a.timestamp);
        let kb = (b.likes * 2 + b.replies, b.timestamp);
        kb.cmp(&ka)
    });

    let mut by_time: Vec<&AnalysisRecord> = records.iter().collect();
    by_time.sort_by_key(|item| std::cmp::Reverse(item.timestamp));

    let main: Vec<&AnalysisRecord> = records
        .iter()
        .filter(|item| item.record_type == "comment")
        .collect();

    let heat_take = ((sample_size as f64) * 0.45).ceil() as usize;
    let time_take = ((sample_size as f64) * 0.35).ceil() as usize;
    let main_take = ((sample_size as f64) * 0.20).ceil() as usize;

    let mut selected: Vec<AnalysisRecord> = Vec::with_capacity(sample_size);
    let mut seen: HashSet<String> = HashSet::new();

    for bucket in [
        &by_heat[..heat_take.min(by_heat.len())],
        &by_time[..time_take.min(by_time.len())],
        &main[..main_take.min(main.len())],
    ] {
        for &item in bucket {
            let key = record_dedupe_key(item);
            if seen.insert(key) {
                selected.push(item.clone());
                if selected.len() >= sample_size {
                    return selected;
                }
            }
        }
    }

    for item in records {
        if selected.len() >= sample_size {
            break;
        }
        let key = record_dedupe_key(item);
        if seen.insert(key) {
            selected.push(item.clone());
        }
    }

    selected
}

/// Partition records into sequential batches of size `batch_size`.
pub fn chunk_records(records: &[AnalysisRecord], batch_size: usize) -> Vec<Vec<AnalysisRecord>> {
    let size = batch_size.max(1);
    records.chunks(size).map(|chunk| chunk.to_vec()).collect()
}

/// Format the daily bucket label (`MM-DD` for valid Unix timestamps).
pub fn day_label(item: &AnalysisRecord) -> String {
    if item.timestamp > 0 {
        if let Some(dt) = Local.timestamp_opt(item.timestamp, 0).single() {
            return dt.format("%m-%d").to_string();
        }
    }
    if !item.time_text.is_empty() {
        return item.time_text.chars().take(10).collect();
    }
    Local::now().format("%m-%d").to_string()
}

/// IP location coverage statistics across comment records.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LocationStats {
    pub ip_locations: usize,
    pub missing_ip_locations: usize,
    pub ip_location_coverage: f64,
}

pub fn location_stats(records: &[AnalysisRecord]) -> LocationStats {
    let mut total = 0usize;
    let mut covered = 0usize;
    for item in records {
        if item.is_comment() {
            total += 1;
            if !item.ip_location.trim().is_empty() {
                covered += 1;
            }
        }
    }
    let coverage = if total > 0 {
        ((covered as f64 / total as f64) * 10_000.0).round() / 10_000.0
    } else {
        0.0
    };
    LocationStats {
        ip_locations: covered,
        missing_ip_locations: total.saturating_sub(covered),
        ip_location_coverage: coverage,
    }
}

/// All local deterministic chart aggregation layers.
#[derive(Debug, Clone, Default)]
pub struct LocalLayers {
    pub time_series: Vec<ChartDatum>,
    pub region_counts: Vec<ChartDatum>,
    pub overseas_region_counts: Vec<ChartDatum>,
    pub user_level_counts: Vec<ChartDatum>,
    pub content_type_counts: Vec<ChartDatum>,
    pub engagement_items: Vec<ChartDatum>,
}

/// Compute local chart layers matching `LLMAnalysisProcessor._build_local_layers`.
pub fn build_local_layers(
    records: &[AnalysisRecord],
    selected: &[AnalysisRecord],
    chart_keys: &[String],
) -> LocalLayers {
    build_local_layers_for(records, selected, chart_keys, AnalysisPlatform::Bilibili)
}

/// Platform-aware local chart aggregation layers.
pub fn build_local_layers_for(
    records: &[AnalysisRecord],
    selected: &[AnalysisRecord],
    chart_keys: &[String],
    platform: AnalysisPlatform,
) -> LocalLayers {
    let mut time_buckets: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut region = OrderedCounter::default();
    let mut overseas_region = OrderedCounter::default();
    let mut user_levels = OrderedCounter::default();
    let mut content_types = OrderedCounter::default();
    let supports_levels = platform.supports_user_level();
    let mut has_user_levels = false;

    for item in records {
        let day = day_label(item);
        let entry = time_buckets.entry(day).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += item.likes;

        if item.is_comment() {
            let (normalized, is_domestic) = normalize_region(Some(&item.ip_location));
            if !normalized.is_empty() {
                if is_domestic {
                    region.inc(normalized);
                } else {
                    overseas_region.inc(normalized);
                }
            }
        }

        if supports_levels {
            if let Some(level) = item.user_level {
                if (1..=6).contains(&level) {
                    has_user_levels = true;
                    user_levels.inc(format!("Lv{level}"));
                }
            }
        }

        content_types.inc(item.record_type.clone());
    }

    let mut ranked_selected: Vec<&AnalysisRecord> = selected.iter().collect();
    ranked_selected.sort_by(|a, b| {
        let sa = a.likes * 2 + a.replies + a.forwards;
        let sb = b.likes * 2 + b.replies + b.forwards;
        sb.cmp(&sa)
    });

    let engagement_items = ranked_selected
        .into_iter()
        .take(10)
        .map(|item| {
            ChartDatum::engagement(
                item.content.clone(),
                item.likes,
                item.replies,
                item.record_type.clone(),
            )
        })
        .collect();

    let level_order = ["Lv1", "Lv2", "Lv3", "Lv4", "Lv5", "Lv6"];

    LocalLayers {
        time_series: if chart_enabled(chart_keys, "time_trend") {
            time_buckets
                .into_iter()
                .map(|(name, (count, likes))| ChartDatum::time_bucket(name, count, likes))
                .collect()
        } else {
            Vec::new()
        },
        region_counts: if chart_enabled(chart_keys, "region_map") {
            region.into_most_common_items()
        } else {
            Vec::new()
        },
        overseas_region_counts: if chart_enabled(chart_keys, "region_map") {
            overseas_region.into_most_common_items()
        } else {
            Vec::new()
        },
        user_level_counts: if has_user_levels && chart_enabled(chart_keys, "level_distribution") {
            user_levels.to_ordered_items(&level_order, true)
        } else {
            Vec::new()
        },
        content_type_counts: content_types.into_most_common_items(),
        engagement_items,
    }
}
