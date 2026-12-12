//! `bilibili_crawler_analysis`: Standalone Rust LLM opinion analysis engine.
//!
//! Modules:
//! - [`types`]: Serde-compatible DTOs matching Python `analysis_processor.py` and `desktop/src/types.ts`
//! - [`processor`]: Concurrent bounded-semaphore LLM batch analyzer with shared HTTP/2 `reqwest::Client`
//! - [`prompt`]: Prompt construction, custom module normalization/fencing, JSON extraction, and batch merging
//! - [`aggregation`]: Domestic/overseas region normalization, stratified sampling, and local chart layers
//! - [`word_segment`]: Chinese word segmentation (`jieba-rs` default feature + exact regex fallback)
//! - [`wordcloud_gdi`]: Native Windows GDI + integral-image high-DPI PNG word cloud renderer
//! - [`wordcloud_svg`]: Fast deterministic pure-Rust SVG word cloud using CARTO Prism palette
//! - [`report`]: Markdown opinion analysis report builder with chart links and quote attribution
//! - [`provider_errors`]: Safe HTTP & transport error classification without leaking remote text
//! - [`recovery`]: Actionable CLI/MCP recovery hints for failed analysis runs
//! - [`diagnostics`]: Read-only `doctor` diagnostics with optional `GET /models` probe

pub mod aggregation;
pub mod diagnostics;
pub mod processor;
pub mod prompt;
pub mod provider_errors;
pub mod recovery;
pub mod report;
pub mod types;
pub mod word_segment;
pub mod wordcloud_gdi;
pub mod wordcloud_svg;

pub use aggregation::{
    build_local_layers, build_local_layers_for, build_records, build_records_for,
    build_records_from_values, build_records_from_values_for, chunk_records, comment_to_record,
    comment_to_record_for, location_stats, no_location_warning_for, normalize_region,
    normalize_user_level, select_records, strip_reply_prefix, LocalLayers, LocationStats,
    DOMESTIC_REGIONS, DOUYIN_NO_LOCATION_WARNING, NO_LOCATION_WARNING, REGION_ALIASES,
};
pub use diagnostics::{
    check_provider, diagnose, inspect_runs_directory, login_status, resolve_llm_profile_with_env,
    scrub_text, validate_base_url, DiagnoseOptions, DoctorReport, ProviderDiagnostic, ENV_API_KEY,
    ENV_BASE_URL, ENV_COOKIE, ENV_CREDENTIALS_FILE, ENV_MODEL, RUNS_DIR_ENV,
};
pub use processor::{LlmAnalysisProcessor, ProgressCallback};
pub use prompt::{
    build_prompt, build_prompt_for, compact_analysis_segments, extract_json_text,
    is_valid_custom_module_id, merge_llm_results, normalize_chart_keys, normalize_chart_keys_for,
    normalize_custom_modules, normalize_custom_modules_capped, normalize_source, parse_json_object,
    CUSTOM_MODULE_ACTIVE_LIMIT, CUSTOM_MODULE_FENCE, CUSTOM_MODULE_PROMPT_LIMIT,
    CUSTOM_MODULE_TITLE_LIMIT, SYSTEM_PROMPT_BATCH, SYSTEM_PROMPT_SUMMARY,
};
pub use provider_errors::{
    classify_http_error, classify_transport_error, classify_transport_kind, error_detail,
    retry_after_seconds, safe_token, AnalysisError, ProviderError, TransportErrorKind,
};
pub use recovery::{analysis_recovery_hint, analysis_recovery_hint_with_command};
pub use report::{build_markdown_report, no_region_line, no_region_line_for, quote_line};
pub use types::{
    mark_untrusted, AnalysisMeta, AnalysisParams, AnalysisPlatform, AnalysisRecord, AnalysisResult,
    CancelToken, ChartAssetRef, ChartDatum, CommentInput, CustomAnalysisModule, DeepAnalysis,
    DynamicInput, ErrorCode, LlmConfig, OverviewStats, QuoteSourceRecord, ReportContext, RunStatus,
    TaskSnapshot, AGENT_CHART_KEYS, ALL_CHART_KEYS, DEFAULT_BATCH_SIZE, DEFAULT_LLM_BASE_URL,
    DEFAULT_LLM_MODEL, DEFAULT_MAX_CONCURRENCY, DEFAULT_SAMPLE_SIZE, DOUYIN_UNSUPPORTED_CHART_KEYS,
    DYNAMICS_UNSUPPORTED_CHART_KEYS, UNTRUSTED_CLOSE, UNTRUSTED_OPEN,
};
pub use word_segment::{
    build_word_counts, build_word_counts_by_regex, build_word_counts_from_texts, clean_word_token,
    stopwords,
};
pub use wordcloud_gdi::WordCloudTheme;
#[cfg(windows)]
pub use wordcloud_gdi::{render_word_cloud_png_bytes, render_word_cloud_png_data_url};
pub use wordcloud_svg::{
    render_word_cloud_data_url, render_word_cloud_svg, render_word_cloud_svg_with_options,
    WordCloudOptions, CARTO_PRISM_PALETTE, WORD_CLOUD_HEIGHT, WORD_CLOUD_LIMIT, WORD_CLOUD_WIDTH,
};
