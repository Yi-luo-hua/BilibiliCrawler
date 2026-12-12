//! Type conversions between `bilibili_crawler_core` and `bilibili_crawler_analysis`,
//! plus deterministic custom module ID hashing (pure-Rust FIPS 180-4 SHA-1) and date formatting.

use std::collections::HashSet;

use bilibili_crawler_analysis::types::{
    AnalysisPlatform, ChartAssetRef, CommentInput, CustomAnalysisModule, DynamicInput, LlmConfig,
    QuoteSourceRecord,
};
use bilibili_crawler_core::credentials::LlmCredentials;
use bilibili_crawler_core::models::{Comment, Dynamic, ErrorCode};
use bilibili_crawler_core::platform::Platform;
use chrono::{Local, TimeZone};
use serde_json::Value;

/// Map core [`Platform`] into analysis [`AnalysisPlatform`].
pub fn platform_to_analysis(platform: Platform) -> AnalysisPlatform {
    match platform {
        Platform::Bilibili => AnalysisPlatform::Bilibili,
        Platform::Douyin => AnalysisPlatform::Douyin,
    }
}

/// Convert a single core [`Comment`] into an analysis [`CommentInput`].
pub fn comment_to_input(comment: &Comment) -> CommentInput {
    CommentInput {
        comment_id: Value::from(comment.comment_id),
        is_reply: comment.is_reply,
        username: Value::String(comment.username.clone()),
        user_level: Value::from(comment.user_level),
        content: Value::String(comment.content.clone()),
        like_count: Value::from(comment.like_count),
        reply_count: Value::from(comment.reply_count),
        ctime: Value::from(comment.ctime),
        ctime_text: Value::String(comment.ctime_text.clone()),
        ip_location: Value::String(comment.ip_location.clone()),
    }
}

/// Convert a single core [`Comment`] into a platform-aware analysis [`CommentInput`].
pub fn comment_to_input_for(platform: Platform, comment: &Comment) -> CommentInput {
    match platform {
        Platform::Bilibili => comment_to_input(comment),
        Platform::Douyin => CommentInput {
            comment_id: Value::String(comment.comment_id.to_string()),
            is_reply: comment.is_reply,
            username: Value::String(comment.username.clone()),
            user_level: if !platform.supports_user_level() || comment.user_level <= 0 {
                Value::Null
            } else {
                Value::from(comment.user_level)
            },
            content: Value::String(comment.content.clone()),
            like_count: Value::from(comment.like_count),
            reply_count: Value::from(comment.reply_count),
            ctime: Value::from(comment.ctime),
            ctime_text: Value::String(comment.ctime_text.clone()),
            ip_location: Value::String(comment.ip_location.clone()),
        },
    }
}

/// Convert a slice of core [`Comment`] records into analysis [`CommentInput`] records.
pub fn comments_to_inputs(comments: &[Comment]) -> Vec<CommentInput> {
    comments.iter().map(comment_to_input).collect()
}

/// Convert a slice of core [`Comment`] records into platform-aware analysis [`CommentInput`] records.
pub fn comments_to_inputs_for(platform: Platform, comments: &[Comment]) -> Vec<CommentInput> {
    comments
        .iter()
        .map(|comment| comment_to_input_for(platform, comment))
        .collect()
}

/// Convert a single core [`Dynamic`] into an analysis [`DynamicInput`].
pub fn dynamic_to_input(dynamic: &Dynamic) -> DynamicInput {
    DynamicInput {
        dynamic_id: Value::String(dynamic.dynamic_id.clone()),
        dynamic_type: Value::String(dynamic.dynamic_type.clone()),
        content: Value::String(dynamic.content.clone()),
        like_count: Value::from(dynamic.like_count),
        comment_count: Value::from(dynamic.comment_count),
        forward_count: Value::from(dynamic.forward_count),
        timestamp: Value::from(dynamic.timestamp),
        publish_time: Value::String(dynamic.publish_time.clone()),
        username: Value::String(dynamic.username.clone()),
    }
}

/// Convert a slice of core [`Dynamic`] records into analysis [`DynamicInput`] records.
pub fn dynamics_to_inputs(dynamics: &[Dynamic]) -> Vec<DynamicInput> {
    dynamics.iter().map(dynamic_to_input).collect()
}

/// Extract lightweight [`QuoteSourceRecord`] entries from core comments for Markdown quote attribution.
pub fn comments_to_quote_sources(comments: &[Comment]) -> Vec<QuoteSourceRecord> {
    comments
        .iter()
        .map(|c| QuoteSourceRecord {
            content: c.content.clone(),
            username: c.username.clone(),
            like_count: c.like_count,
        })
        .collect()
}

/// Convert core [`LlmCredentials`] into analysis [`LlmConfig`].
pub fn credentials_to_llm_config(credentials: &LlmCredentials) -> LlmConfig {
    LlmConfig {
        api_key: credentials.api_key.clone(),
        base_url: credentials.base_url.clone(),
        model: credentials.model.clone(),
    }
}

/// Map an analysis string error code (from `bilibili_crawler_analysis`) to core [`ErrorCode`].
pub fn error_code_from_str(code: &str) -> ErrorCode {
    match code {
        "BUSY" => ErrorCode::Busy,
        "NOT_FOUND" => ErrorCode::NotFound,
        "INVALID_INPUT" => ErrorCode::InvalidInput,
        "NO_CREDENTIALS" => ErrorCode::NoCredentials,
        "CONFIG_INVALID" => ErrorCode::ConfigInvalid,
        "CRAWL_FAILED" => ErrorCode::CrawlFailed,
        "ANALYSIS_FAILED" => ErrorCode::AnalysisFailed,
        "LLM_AUTH" => ErrorCode::LlmAuth,
        "LLM_MODEL" => ErrorCode::LlmModel,
        "LLM_ENDPOINT" => ErrorCode::LlmEndpoint,
        "LLM_NETWORK" => ErrorCode::LlmNetwork,
        "LLM_TLS" => ErrorCode::LlmTls,
        "LLM_TIMEOUT" => ErrorCode::LlmTimeout,
        "LLM_RATE_LIMIT" => ErrorCode::LlmRateLimit,
        "LLM_UNAVAILABLE" => ErrorCode::LlmUnavailable,
        "LLM_RESPONSE_INVALID" => ErrorCode::LlmResponseInvalid,
        "LLM_REQUEST_INVALID" => ErrorCode::LlmRequestInvalid,
        "CANCELLED" => ErrorCode::Cancelled,
        _ => ErrorCode::AnalysisFailed,
    }
}

/// Build the `word_cloud` [`ChartAssetRef`] list matching both SVG and PNG data URLs.
pub fn word_cloud_chart_assets(word_cloud_image: Option<&str>) -> Vec<ChartAssetRef> {
    let Some(data_url) = word_cloud_image else {
        return Vec::new();
    };
    if !data_url.starts_with("data:image/") {
        return Vec::new();
    }
    let filename = if data_url.starts_with("data:image/svg+xml") {
        "word_cloud.svg"
    } else {
        "word_cloud.png"
    };
    vec![ChartAssetRef {
        key: "word_cloud".to_string(),
        filename: filename.to_string(),
        title: String::new(),
    }]
}

/// Format a Unix timestamp from target metadata as `YYYY-MM-DD` (local timezone), or `""` if unusable.
pub fn format_pubdate(value: Option<i64>) -> String {
    let Some(stamp) = value else {
        return String::new();
    };
    if stamp <= 0 {
        return String::new();
    }
    match Local.timestamp_opt(stamp, 0).earliest() {
        Some(dt) => dt.format("%Y-%m-%d").to_string(),
        None => String::new(),
    }
}

/// Assign deterministic `custom_<6hex>` IDs (derived from `sha1(title + "\n" + prompt)[:6]`)
/// to any custom module whose `id` is empty/whitespace.
///
/// Modules that already carry an ID (valid or not) pass through unchanged so the
/// analysis processor's normalizer judges them, matching Python `_with_module_ids`.
pub fn with_generated_module_ids(
    modules: &[CustomAnalysisModule],
) -> (Vec<CustomAnalysisModule>, HashSet<String>) {
    let mut generated = HashSet::new();
    let mut result = Vec::with_capacity(modules.len());

    for item in modules {
        if item.id.trim().is_empty() {
            let title = item.title.trim();
            let prompt = item.prompt.trim();
            let payload = format!("{title}\n{prompt}");
            let digest = sha1_hex(payload.as_bytes());
            let module_id = format!("custom_{}", &digest[..6]);
            generated.insert(module_id.clone());
            result.push(CustomAnalysisModule {
                id: module_id,
                title: item.title.clone(),
                prompt: item.prompt.clone(),
            });
        } else {
            result.push(item.clone());
        }
    }

    (result, generated)
}

/// Pure-Rust FIPS 180-4 SHA-1 lowercase hex digest (40 hex chars, zero external dependencies).
pub fn sha1_hex(input: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let base = i * 4;
            *word = u32::from_be_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let mut a = h0;
        let mut b = h1;
        let mut c = h2;
        let mut d = h3;
        let mut e = h4;

        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_rfc3174_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            sha1_hex(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn generated_module_id_is_deterministic() {
        let input = vec![CustomAnalysisModule {
            id: String::new(),
            title: "价格吐槽".to_string(),
            prompt: "统计大家对价格的看法".to_string(),
        }];
        let (out, generated) = with_generated_module_ids(&input);
        assert_eq!(out.len(), 1);
        assert!(out[0].id.starts_with("custom_"));
        assert_eq!(out[0].id.len(), 13);
        assert!(generated.contains(&out[0].id));
    }

    #[test]
    fn word_cloud_chart_assets_detects_svg_and_png() {
        let svg = word_cloud_chart_assets(Some("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="));
        assert_eq!(svg.len(), 1);
        assert_eq!(svg[0].key, "word_cloud");
        assert_eq!(svg[0].filename, "word_cloud.svg");

        let png = word_cloud_chart_assets(Some("data:image/png;base64,iVBORw0KGgo="));
        assert_eq!(png.len(), 1);
        assert_eq!(png[0].filename, "word_cloud.png");

        assert!(word_cloud_chart_assets(Some("not-a-data-url")).is_empty());
        assert!(word_cloud_chart_assets(None).is_empty());
    }
}
