//! `bilibili_crawler_service`: Stateful orchestration layer uniting
//! `bilibili_crawler_core` and `bilibili_crawler_analysis`.
//!
//! Exposes [`AgentService`] (single-active-task slot, cooperative cancellation,
//! `CallerPolicy::agent` vs `CallerPolicy::desktop`, schema v2 re-analysis attempt
//! isolation, restart recovery, and zero-deepcopy `Arc` outcome handoff) plus clean
//! core<->analysis DTO conversion helpers.

pub mod convert;
pub mod service;

pub use convert::{
    comment_to_input, comments_to_inputs, comments_to_quote_sources, credentials_to_llm_config,
    dynamic_to_input, dynamics_to_inputs, error_code_from_str, format_pubdate, sha1_hex,
    with_generated_module_ids, word_cloud_chart_assets,
};
pub use service::{
    AgentService, AgentServiceBuilder, AnalysisBackend, AnalyzeRequest, CommentCrawlerBackend,
    CrawlAndAnalyzeRequest, CrawlBackendOutput, CrawlRequest, CredentialsResolver,
    DefaultAnalysisBackend, DefaultCommentCrawlerBackend, EventListener, ProgressEvent,
    ServiceOutcome,
};

// Re-export key core & analysis types used directly at the service boundary.
pub use bilibili_crawler_analysis::{
    AnalysisError, AnalysisParams, AnalysisResult, ChartAssetRef, CommentInput,
    CustomAnalysisModule, DynamicInput, LlmAnalysisProcessor, LlmConfig, ReportContext,
    NO_LOCATION_WARNING,
};
pub use bilibili_crawler_core::{
    new_run_id, scrub, BilibiliApi, CallerPolicy, Comment, CommentStats, Dynamic, ErrorCode,
    EventKind, LlmCredentials, RunStatus, RunStore, ServiceError, TargetInfo, TaskEvent, TaskKind,
    TaskOutcome, TaskSnapshot,
};
