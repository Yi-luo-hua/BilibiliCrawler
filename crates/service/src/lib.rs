//! `bilibili_crawler_service`: Stateful orchestration layer uniting
//! `bilibili_crawler_core` and `bilibili_crawler_analysis`.
//!
//! Exposes [`AgentService`] (single-active-task slot, cooperative cancellation,
//! `CallerPolicy::agent` vs `CallerPolicy::desktop`, schema v2 re-analysis attempt
//! isolation, restart recovery, and zero-deepcopy `Arc` outcome handoff) plus clean
//! core<->analysis DTO conversion helpers.

pub mod convert;
pub mod douyin_backend;
pub mod service;

pub use convert::{
    comment_to_input, comment_to_input_for, comments_to_inputs, comments_to_inputs_for,
    comments_to_quote_sources, credentials_to_llm_config, dynamic_to_input, dynamics_to_inputs,
    error_code_from_str, format_pubdate, platform_to_analysis, sha1_hex,
    with_generated_module_ids, word_cloud_chart_assets,
};
pub use douyin_backend::DouyinCommentCrawlerBackend;
pub use service::{
    AgentService, AgentServiceBuilder, AnalysisBackend, AnalyzeRequest, CommentCrawlerBackend,
    CrawlAndAnalyzeRequest, CrawlBackendOutput, CrawlRequest, CredentialsResolver,
    DefaultAnalysisBackend, DefaultCommentCrawlerBackend, EventListener, ProgressEvent,
    ServiceOutcome,
};

// Re-export key core & analysis types used directly at the service boundary.
pub use bilibili_crawler_analysis::{
    no_location_warning_for, AnalysisError, AnalysisParams, AnalysisPlatform, AnalysisResult,
    ChartAssetRef, CommentInput, CustomAnalysisModule, DynamicInput, LlmAnalysisProcessor,
    LlmConfig, ReportContext, DOUYIN_NO_LOCATION_WARNING, NO_LOCATION_WARNING,
};
pub use bilibili_crawler_core::{
    new_run_id, parse_crawl_target, scrub, BilibiliApi, CallerPolicy, Comment, CommentEncoding,
    CommentPageRequest, CommentSort, CommentStats, CrawlTarget, DouyinComment,
    DouyinCommentCrawler, DouyinFetchError, DouyinFuture, DouyinPage, DouyinTransport, DouyinVideo,
    Dynamic, ErrorCode, EventKind, LlmCredentials, Platform, ReplyPageRequest, RunStatus, RunStore,
    ServiceError, TargetInfo, TaskEvent, TaskKind, TaskOutcome, TaskSnapshot,
};
