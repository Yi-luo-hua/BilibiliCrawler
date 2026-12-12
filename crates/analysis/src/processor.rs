//! High-performance concurrent LLM opinion analysis engine.
//!
//! Improvements over Python's `analysis_processor.py`:
//! - Reuses ONE shared `reqwest::Client` (native-tls + HTTP/2 + gzip) across all
//!   batch and summary requests instead of opening a new Session per request.
//! - Executes batches concurrently under a bounded `tokio::sync::Semaphore`
//!   (default 4 concurrent batches) while merging results in deterministic
//!   batch-index order.
//! - Prompt cooperative cancellation via `CancelToken` / `Arc<AtomicBool>`
//!   across semaphore waits, HTTP sends, body reads, and retry backoffs.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Map, Value};
use tokio::sync::Semaphore;

use crate::aggregation::{
    build_local_layers_for, build_records_for, build_records_from_values_for, chunk_records,
    location_stats, no_location_warning_for, select_records,
};
use crate::prompt::{
    build_prompt_for, chart_enabled, fallback_summary_points, json_strings, merge_llm_results,
    normalize_chart_keys_for, normalize_custom_modules, normalize_custom_modules_capped,
    normalize_source, parse_json_object, CUSTOM_MODULE_ACTIVE_LIMIT, SYSTEM_PROMPT_BATCH,
    SYSTEM_PROMPT_SUMMARY,
};
use crate::provider_errors::{
    classify_http_error, classify_transport_error, AnalysisError, ProviderError,
};
use crate::report::build_markdown_report;
use crate::types::{
    value_to_string, AnalysisMeta, AnalysisParams, AnalysisPlatform, AnalysisRecord,
    AnalysisResult, CancelToken, CommentInput, CustomAnalysisModule, DynamicInput, ErrorCode,
    DEFAULT_BATCH_SIZE, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_LLM_BASE_URL, DEFAULT_LLM_MODEL,
    DEFAULT_MAX_CONCURRENCY, DEFAULT_PROGRESS_INTERVAL_MS, DEFAULT_READ_TIMEOUT_SECS,
    DEFAULT_SAMPLE_SIZE,
};
use crate::word_segment::build_word_counts;
use crate::wordcloud_svg::render_word_cloud_data_url;

/// Thread-safe progress callback: `(stage_message, percent)`.
pub type ProgressCallback = Arc<dyn Fn(&str, u8) + Send + Sync>;

type RequestProgressCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Maximum HTTP error body bytes read for structured error classification.
const MAX_ERROR_BODY_BYTES: usize = 512 * 1024;

#[derive(Clone)]
struct ProgressEmitter {
    callback: Option<ProgressCallback>,
    cancel: CancelToken,
    lock: Arc<Mutex<()>>,
}

impl ProgressEmitter {
    fn new(callback: Option<ProgressCallback>, cancel: CancelToken) -> Self {
        Self {
            callback,
            cancel,
            lock: Arc::new(Mutex::new(())),
        }
    }

    fn emit(&self, message: &str, percent: u8) {
        let Some(cb) = &self.callback else {
            return;
        };
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancel.is_cancelled() {
            return;
        }
        cb(message, percent);
    }
}

#[derive(Clone, Copy)]
struct RequestTimeouts {
    connect_secs: u64,
    read_secs: u64,
    progress_interval_ms: u64,
}

/// Concurrent LLM opinion analysis processor holding a single shared HTTP client.
#[derive(Clone)]
pub struct LlmAnalysisProcessor {
    client: reqwest::Client,
    connect_timeout_secs: u64,
    read_timeout_secs: u64,
}

impl Default for LlmAnalysisProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmAnalysisProcessor {
    /// Create a processor with the default 90s connect / 90s read timeouts.
    pub fn new() -> Self {
        Self::with_timeouts(DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_READ_TIMEOUT_SECS)
            .expect("default reqwest client configuration must succeed")
    }

    /// Create a processor with explicit connect and read timeouts.
    pub fn with_timeouts(
        connect_timeout_secs: u64,
        read_timeout_secs: u64,
    ) -> Result<Self, AnalysisError> {
        let client = build_http_client(connect_timeout_secs, read_timeout_secs)?;
        Ok(Self {
            client,
            connect_timeout_secs,
            read_timeout_secs,
        })
    }

    /// Access the shared `reqwest::Client` (useful for diagnostics or reuse).
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Run full concurrent opinion analysis over typed comment and dynamic inputs.
    pub async fn analyze(
        &self,
        comments: &[CommentInput],
        dynamics: &[DynamicInput],
        params: &AnalysisParams,
        progress: Option<ProgressCallback>,
        cancel: Option<CancelToken>,
    ) -> Result<AnalysisResult, AnalysisError> {
        let source = normalize_source(comments.len(), dynamics.len(), params.source.as_deref());
        let records = build_records_for(comments, dynamics, &source, params.platform)?;
        self.analyze_records(
            records,
            comments.len(),
            dynamics.len(),
            source,
            params,
            progress,
            cancel,
        )
        .await
    }

    /// Run full concurrent opinion analysis over raw JSON `Value` slices.
    pub async fn analyze_values(
        &self,
        comments: &[Value],
        dynamics: &[Value],
        params: &AnalysisParams,
        progress: Option<ProgressCallback>,
        cancel: Option<CancelToken>,
    ) -> Result<AnalysisResult, AnalysisError> {
        let source = normalize_source(comments.len(), dynamics.len(), params.source.as_deref());
        let records = build_records_from_values_for(comments, dynamics, &source, params.platform)?;
        self.analyze_records(
            records,
            comments.len(),
            dynamics.len(),
            source,
            params,
            progress,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn analyze_records(
        &self,
        records: Vec<AnalysisRecord>,
        total_comments: usize,
        total_dynamics: usize,
        source: String,
        params: &AnalysisParams,
        progress: Option<ProgressCallback>,
        cancel: Option<CancelToken>,
    ) -> Result<AnalysisResult, AnalysisError> {
        let started_at = Instant::now();
        let cancel_token = cancel.unwrap_or_default();
        let emitter = ProgressEmitter::new(progress, cancel_token.clone());

        let strategy = params
            .strategy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("sample")
            .to_string();
        let sample_size = params
            .sample_size
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_SAMPLE_SIZE);
        let batch_size = params
            .batch_size
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_BATCH_SIZE);

        let raw_custom = params.custom_modules.as_deref().unwrap_or(&[]);
        let custom_modules = if params.enforce_custom_module_limits {
            normalize_custom_modules_capped(raw_custom, CUSTOM_MODULE_ACTIVE_LIMIT)
        } else {
            normalize_custom_modules(raw_custom)
        };
        let platform = params.platform;
        let custom_ids: Vec<String> = custom_modules.iter().map(|m| m.id.clone()).collect();
        let chart_keys = normalize_chart_keys_for(
            params.chart_keys.as_deref(),
            Some(&source),
            platform,
            &custom_ids,
        );
        let active_modules: Vec<CustomAnalysisModule> = custom_modules
            .into_iter()
            .filter(|item| chart_enabled(&chart_keys, &item.id))
            .collect();

        if records.is_empty() {
            return Err(AnalysisError::failed(
                "没有可分析的数据，请先完成评论或动态爬取",
            ));
        }

        let api_key = params.llm_config.api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(AnalysisError::failed("缺少 LLM API Key"));
        }
        let model = {
            let trimmed = params.llm_config.model.trim();
            if trimmed.is_empty() {
                DEFAULT_LLM_MODEL.to_string()
            } else {
                trimmed.to_string()
            }
        };
        let base_url = {
            let trimmed = params.llm_config.base_url.trim();
            if trimmed.is_empty() {
                DEFAULT_LLM_BASE_URL.to_string()
            } else {
                trimmed.to_string()
            }
        };

        let connect_secs = params
            .connect_timeout_secs
            .filter(|&v| v > 0)
            .unwrap_or(self.connect_timeout_secs);
        let read_secs = params
            .read_timeout_secs
            .filter(|&v| v > 0)
            .unwrap_or(self.read_timeout_secs);
        let progress_interval_ms = params
            .progress_interval_ms
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_PROGRESS_INTERVAL_MS);

        // Reuse the processor's shared client whenever timeouts match; otherwise build ONE
        // client for this run and share it across all concurrent batches + summary pass.
        let run_client = if connect_secs == self.connect_timeout_secs
            && read_secs == self.read_timeout_secs
        {
            self.client.clone()
        } else {
            build_http_client(connect_secs, read_secs)?
        };

        let timeouts = RequestTimeouts {
            connect_secs,
            read_secs,
            progress_interval_ms,
        };

        check_cancelled(&cancel_token)?;
        emitter.emit("正在准备分析样本", 8);

        let selected = if strategy == "sample" {
            select_records(&records, sample_size)
        } else {
            records.clone()
        };
        let batches = chunk_records(&selected, batch_size);
        let batch_count = batches.len();

        let concurrency = params
            .max_concurrency
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_MAX_CONCURRENCY);
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let sibling_abort = CancelToken::new();

        let mut handles = Vec::with_capacity(batch_count);
        for (index, batch) in batches.into_iter().enumerate() {
            let display_idx = index + 1;
            let percent = (10 + ((display_idx * 70) / batch_count.max(1))) as u8;
            let sem = Arc::clone(&semaphore);
            let client = run_client.clone();
            let base_url = base_url.clone();
            let api_key = api_key.clone();
            let model = model.clone();
            let source = source.clone();
            let strategy = strategy.clone();
            let chart_keys = chart_keys.clone();
            let active_modules = active_modules.clone();
            let user_cancel = cancel_token.clone();
            let abort_token = sibling_abort.clone();
            let emitter = emitter.clone();

            handles.push(tokio::spawn(async move {
                if user_cancel.is_cancelled() || abort_token.is_cancelled() {
                    return (index, Err(AnalysisError::cancelled("分析已被取消")));
                }

                let permit = tokio::select! {
                    biased;
                    _ = user_cancel.cancelled() => {
                        return (index, Err(AnalysisError::cancelled("分析已被取消")));
                    }
                    _ = abort_token.cancelled() => {
                        return (index, Err(AnalysisError::cancelled("分析已被取消")));
                    }
                    acquired = sem.acquire_owned() => match acquired {
                        Ok(p) => p,
                        Err(_) => return (index, Err(AnalysisError::cancelled("分析已被取消"))),
                    }
                };
                let _permit = permit;

                if user_cancel.is_cancelled() || abort_token.is_cancelled() {
                    return (index, Err(AnalysisError::cancelled("分析已被取消")));
                }

                emitter.emit(
                    &format!("正在调用 LLM 分析第 {display_idx}/{batch_count} 批"),
                    percent,
                );

                let batch_cancel = CancelToken::new();
                let watcher_user = user_cancel.clone();
                let watcher_abort = abort_token.clone();
                let watcher_target = batch_cancel.clone();
                let watcher = tokio::spawn(async move {
                    tokio::select! {
                        _ = watcher_user.cancelled() => watcher_target.cancel(),
                        _ = watcher_abort.cancelled() => watcher_target.cancel(),
                    }
                });

                let progress_fn: RequestProgressCallback = {
                    let emitter = emitter.clone();
                    Arc::new(move |msg: &str| {
                        let elapsed = started_at.elapsed().as_secs();
                        emitter.emit(
                            &format!(
                                "第 {display_idx}/{batch_count} 批 · 已用时 {elapsed}s · {msg}"
                            ),
                            percent,
                        );
                    })
                };

                let result = call_batch_llm(
                    &client,
                    &base_url,
                    &api_key,
                    &model,
                    &batch,
                    &source,
                    &strategy,
                    &chart_keys,
                    &active_modules,
                    platform,
                    timeouts,
                    &batch_cancel,
                    Some(progress_fn),
                )
                .await;

                watcher.abort();
                if result.is_err() && !user_cancel.is_cancelled() {
                    abort_token.cancel();
                }
                (index, result)
            }));
        }

        let mut ordered: Vec<Option<Result<Map<String, Value>, AnalysisError>>> =
            (0..batch_count).map(|_| None).collect();

        for handle in handles {
            match handle.await {
                Ok((index, res)) => {
                    ordered[index] = Some(res);
                }
                Err(_) => {
                    if cancel_token.is_cancelled() {
                        return Err(AnalysisError::cancelled("分析已被取消"));
                    }
                    return Err(AnalysisError::failed("LLM 并发批次任务异常中止"));
                }
            }
        }

        check_cancelled(&cancel_token)?;

        // When a later batch fails with a provider error while an earlier batch is still
        // in flight, sibling_abort cancels the earlier batch; surface the earliest real
        // (non-cancelled) provider error instead of reporting sibling cancellation.
        if let Some(first_real_err) = ordered.iter().find_map(|slot| match slot {
            Some(Err(err)) if !err.is_cancelled() => Some(err.clone()),
            _ => None,
        }) {
            return Err(first_real_err);
        }

        let mut batch_results: Vec<Map<String, Value>> = Vec::with_capacity(batch_count);
        for slot in ordered {
            match slot {
                Some(Ok(map)) => batch_results.push(map),
                Some(Err(err)) => return Err(err),
                None => return Err(AnalysisError::failed("LLM 批次结果缺失")),
            }
        }

        check_cancelled(&cancel_token)?;

        let mut merged = merge_llm_results(
            &batch_results,
            selected.len(),
            records.len(),
            total_comments,
            total_dynamics,
            &strategy,
            &chart_keys,
            &active_modules,
        );

        if batch_results.len() > 1 {
            emitter.emit("正在整合分批总结", 84);
        }

        let summary_progress: RequestProgressCallback = {
            let emitter = emitter.clone();
            Arc::new(move |msg: &str| {
                let elapsed = started_at.elapsed().as_secs();
                emitter.emit(&format!("总结整合 · 已用时 {elapsed}s · {msg}"), 84);
            })
        };

        integrate_summary(
            &run_client,
            &base_url,
            &api_key,
            &model,
            &batch_results,
            &mut merged,
            &strategy,
            records.len(),
            selected.len(),
            timeouts,
            &cancel_token,
            Some(summary_progress),
        )
        .await?;

        check_cancelled(&cancel_token)?;
        emitter.emit("正在汇总分析结果", 86);

        let local_layers = build_local_layers_for(&records, &selected, &chart_keys, platform);
        check_cancelled(&cancel_token)?;

        let loc_stats = location_stats(&records);
        merged.overview.ip_locations = loc_stats.ip_locations;
        merged.overview.missing_ip_locations = loc_stats.missing_ip_locations;
        merged.overview.ip_location_coverage = loc_stats.ip_location_coverage;

        if chart_enabled(&chart_keys, "region_map") && loc_stats.ip_locations == 0 {
            merged
                .warnings
                .push(no_location_warning_for(platform).to_string());
        }
        if chart_enabled(&chart_keys, "word_cloud") && merged.word_counts.is_empty() {
            merged.word_counts = build_word_counts(&selected);
        }

        check_cancelled(&cancel_token)?;

        let elapsed_seconds = (started_at.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        let meta = AnalysisMeta {
            schema_version: 1,
            platform,
            source,
            strategy,
            model,
            total_records: records.len(),
            analyzed_records: selected.len(),
            batch_count,
            generated_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            elapsed_seconds,
            chart_keys: chart_keys.clone(),
            custom_modules: active_modules,
            ip_locations: loc_stats.ip_locations,
            missing_ip_locations: loc_stats.missing_ip_locations,
            ip_location_coverage: loc_stats.ip_location_coverage,
        };

        let mut result = AnalysisResult {
            summary: merged.summary,
            summary_points: merged.summary_points,
            overview: merged.overview,
            sentiment_counts: merged.sentiment_counts,
            topic_counts: merged.topic_counts,
            word_counts: merged.word_counts,
            word_cloud_image: None,
            word_cloud_image_path: None,
            risk_points: merged.risk_points,
            insights: merged.insights,
            notable_quotes: merged.notable_quotes,
            time_series: local_layers.time_series,
            region_counts: local_layers.region_counts,
            overseas_region_counts: local_layers.overseas_region_counts,
            user_level_counts: local_layers.user_level_counts,
            content_type_counts: local_layers.content_type_counts,
            engagement_items: local_layers.engagement_items,
            deep_analysis: merged.deep_analysis,
            custom_results: merged.custom_results,
            warnings: merged.warnings,
            report_markdown: String::new(),
            meta,
        };

        let generate_wc = params.generate_word_cloud_image.unwrap_or(true);
        if chart_enabled(&chart_keys, "word_cloud") && generate_wc {
            emitter.emit("正在生成词云图", 88);
            check_cancelled(&cancel_token)?;
            let data_url = render_word_cloud_for_platform(
                &result.word_counts,
                params.word_cloud_theme.as_deref(),
            )
            .await;
            if !data_url.is_empty() {
                result.word_cloud_image = Some(data_url);
            }
            check_cancelled(&cancel_token)?;
            emitter.emit("词云图已生成", 92);
        }

        emitter.emit("正在生成分析报告", 95);
        result.report_markdown = build_markdown_report(&result, None);
        check_cancelled(&cancel_token)?;
        emitter.emit("分析结果已就绪", 98);

        Ok(result)
    }

    /// Low-level single-batch LLM call (exposed for testing & custom orchestrators).
    #[allow(clippy::too_many_arguments)]
    pub async fn call_llm(
        &self,
        base_url: &str,
        api_key: &str,
        model: &str,
        records: &[AnalysisRecord],
        source: &str,
        strategy: &str,
        chart_keys: &[String],
        custom_modules: &[CustomAnalysisModule],
        cancel: Option<&CancelToken>,
    ) -> Result<Map<String, Value>, AnalysisError> {
        self.call_llm_for(
            base_url,
            api_key,
            model,
            records,
            source,
            strategy,
            chart_keys,
            custom_modules,
            AnalysisPlatform::Bilibili,
            cancel,
        )
        .await
    }

    /// Platform-aware low-level single-batch LLM call.
    #[allow(clippy::too_many_arguments)]
    pub async fn call_llm_for(
        &self,
        base_url: &str,
        api_key: &str,
        model: &str,
        records: &[AnalysisRecord],
        source: &str,
        strategy: &str,
        chart_keys: &[String],
        custom_modules: &[CustomAnalysisModule],
        platform: AnalysisPlatform,
        cancel: Option<&CancelToken>,
    ) -> Result<Map<String, Value>, AnalysisError> {
        let fallback_cancel = CancelToken::new();
        let cancel_ref = cancel.unwrap_or(&fallback_cancel);
        let timeouts = RequestTimeouts {
            connect_secs: self.connect_timeout_secs,
            read_secs: self.read_timeout_secs,
            progress_interval_ms: DEFAULT_PROGRESS_INTERVAL_MS,
        };
        call_batch_llm(
            &self.client,
            base_url,
            api_key,
            model,
            records,
            source,
            strategy,
            chart_keys,
            custom_modules,
            platform,
            timeouts,
            cancel_ref,
            None,
        )
        .await
    }
}

pub(crate) fn build_http_client(
    connect_timeout_secs: u64,
    read_timeout_secs: u64,
) -> Result<reqwest::Client, AnalysisError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(connect_timeout_secs.max(1)))
        .read_timeout(Duration::from_secs(read_timeout_secs.max(1)))
        .build()
        .map_err(|_| AnalysisError::new(ErrorCode::LLM_NETWORK, "无法初始化 HTTP 客户端"))
}

fn check_cancelled(cancel: &CancelToken) -> Result<(), AnalysisError> {
    if cancel.is_cancelled() {
        Err(AnalysisError::cancelled("分析已被取消"))
    } else {
        Ok(())
    }
}

async fn render_word_cloud_for_platform(
    word_counts: &[crate::types::ChartDatum],
    word_cloud_theme: Option<&str>,
) -> String {
    #[cfg(windows)]
    {
        let theme = crate::wordcloud_gdi::WordCloudTheme::resolve(word_cloud_theme, None);
        let words = word_counts.to_vec();
        match tokio::task::spawn_blocking(move || {
            crate::wordcloud_gdi::render_word_cloud_png_data_url(&words, theme)
        })
        .await
        {
            Ok(Ok(data_url)) => data_url,
            Ok(Err(_)) | Err(_) => render_word_cloud_data_url(word_counts),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = word_cloud_theme;
        render_word_cloud_data_url(word_counts)
    }
}

#[allow(clippy::too_many_arguments)]
async fn call_batch_llm(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    records: &[AnalysisRecord],
    source: &str,
    strategy: &str,
    chart_keys: &[String],
    custom_modules: &[CustomAnalysisModule],
    platform: AnalysisPlatform,
    timeouts: RequestTimeouts,
    cancel: &CancelToken,
    request_progress: Option<RequestProgressCallback>,
) -> Result<Map<String, Value>, AnalysisError> {
    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let user_prompt =
        build_prompt_for(records, source, strategy, chart_keys, custom_modules, platform);
    let mut payload = Map::new();
    payload.insert("model".to_string(), json!(model));
    payload.insert(
        "messages".to_string(),
        json!([
            {"role": "system", "content": SYSTEM_PROMPT_BATCH},
            {"role": "user", "content": user_prompt},
        ]),
    );
    payload.insert("temperature".to_string(), json!(0.2));
    payload.insert(
        "response_format".to_string(),
        json!({"type": "json_object"}),
    );

    let data = post_chat_completion(
        client,
        &endpoint,
        api_key,
        payload,
        timeouts,
        cancel,
        "LLM 请求失败",
        "LLM 返回不是有效 JSON 响应",
        request_progress,
    )
    .await?;

    let content = extract_choice_content(&data)
        .ok_or_else(|| AnalysisError::new(ErrorCode::LLM_RESPONSE_INVALID, "LLM 响应缺少 choices[0].message.content"))?;
    parse_json_object(&content)
}

#[allow(clippy::too_many_arguments)]
async fn integrate_summary(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    batch_results: &[Map<String, Value>],
    merged: &mut crate::prompt::MergedLlmOutput,
    strategy: &str,
    total_records: usize,
    analyzed: usize,
    timeouts: RequestTimeouts,
    cancel: &CancelToken,
    request_progress: Option<RequestProgressCallback>,
) -> Result<(), AnalysisError> {
    let fallback_points = fallback_summary_points(batch_results, merged);
    if batch_results.len() <= 1 {
        merged.summary_points = fallback_points;
        return Ok(());
    }

    match call_summary_llm(
        client,
        base_url,
        api_key,
        model,
        batch_results,
        merged,
        strategy,
        total_records,
        analyzed,
        timeouts,
        cancel,
        request_progress,
    )
    .await
    {
        Ok((summary, points)) => {
            if !summary.is_empty() {
                merged.summary = summary;
            }
            merged.summary_points = if points.is_empty() {
                fallback_points
            } else {
                points
            };
            Ok(())
        }
        Err(err) if err.is_cancelled() => Err(err),
        Err(err) => {
            merged.warnings.push(format!(
                "总结整合未完成（{}），使用已完成批次的总结。",
                err.code()
            ));
            merged.summary_points = fallback_points.clone();
            if !fallback_points.is_empty() {
                merged.summary = fallback_points
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("；");
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn call_summary_llm(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    batch_results: &[Map<String, Value>],
    merged: &crate::prompt::MergedLlmOutput,
    strategy: &str,
    total_records: usize,
    analyzed: usize,
    timeouts: RequestTimeouts,
    cancel: &CancelToken,
    request_progress: Option<RequestProgressCallback>,
) -> Result<(String, Vec<String>), AnalysisError> {
    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let batch_summaries: Vec<String> = batch_results
        .iter()
        .filter_map(|item| item.get("summary").map(value_to_string))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let prompt_payload = json!({
        "strategy": strategy,
        "total_records": total_records,
        "analyzed_records": analyzed,
        "batch_summaries": batch_summaries,
        "insights": merged.insights,
        "risk_points": merged.risk_points,
        "notable_quotes": merged.notable_quotes,
    });
    let payload_str = serde_json::to_string(&prompt_payload).unwrap_or_else(|_| "{}".to_string());
    let user_content = format!(
        "请把以下分批舆论分析结果整合为总总结。返回 JSON 对象，字段：summary 字符串（一句话总体概括）；summary_points 数组（4-7 条短句，分点清晰，不要出现批次编号）。数据如下：{payload_str}"
    );

    let mut payload = Map::new();
    payload.insert("model".to_string(), json!(model));
    payload.insert(
        "messages".to_string(),
        json!([
            {"role": "system", "content": SYSTEM_PROMPT_SUMMARY},
            {"role": "user", "content": user_content},
        ]),
    );
    payload.insert("temperature".to_string(), json!(0.18));
    payload.insert(
        "response_format".to_string(),
        json!({"type": "json_object"}),
    );

    let data = post_chat_completion(
        client,
        &endpoint,
        api_key,
        payload,
        timeouts,
        cancel,
        "LLM 总结整合失败",
        "LLM 总结整合返回不是有效 JSON 响应",
        request_progress,
    )
    .await?;

    let content = extract_choice_content(&data).ok_or_else(|| {
        AnalysisError::new(
            ErrorCode::LLM_RESPONSE_INVALID,
            "LLM 总结整合响应缺少 choices[0].message.content",
        )
    })?;
    let parsed = parse_json_object(&content)?;
    let mut summary = parsed
        .get("summary")
        .map(value_to_string)
        .unwrap_or_default()
        .trim()
        .to_string();
    let points = json_strings(parsed.get("summary_points"));
    if summary.is_empty() && !points.is_empty() {
        summary = points[0].clone();
    }
    if summary.is_empty() {
        return Err(AnalysisError::new(
            ErrorCode::LLM_RESPONSE_INVALID,
            "LLM 总结整合缺少 summary",
        ));
    }
    Ok((summary, points))
}

fn extract_choice_content(data: &Map<String, Value>) -> Option<String> {
    let content = data
        .get("choices")?
        .as_array()?
        .first()?
        .as_object()?
        .get("message")?
        .as_object()?
        .get("content")?;
    Some(value_to_string(content))
}

fn build_auth_headers(api_key: &str) -> Result<HeaderMap, AnalysisError> {
    let mut headers = HeaderMap::new();
    let bearer = HeaderValue::from_str(&format!("Bearer {api_key}")).map_err(|_| {
        AnalysisError::new(
            ErrorCode::LLM_REQUEST_INVALID,
            "LLM 请求头编码无效，请检查 API Key。",
        )
    })?;
    headers.insert(AUTHORIZATION, bearer);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

fn format_delay(seconds: f64) -> String {
    if (seconds - seconds.round()).abs() < 1e-6 {
        format!("{}", seconds.round() as i64)
    } else {
        format!("{seconds:.1}")
    }
}

#[allow(clippy::too_many_arguments)]
async fn post_chat_completion(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &str,
    mut request_payload: Map<String, Value>,
    timeouts: RequestTimeouts,
    cancel: &CancelToken,
    request_error: &str,
    invalid_json_error: &str,
    request_progress: Option<RequestProgressCallback>,
) -> Result<Map<String, Value>, AnalysisError> {
    let headers = build_auth_headers(api_key)?;
    let heartbeat_dur = Duration::from_millis(timeouts.progress_interval_ms.max(50));

    let emit = |msg: &str| {
        if let Some(cb) = &request_progress {
            if !cancel.is_cancelled() {
                cb(msg);
            }
        }
    };

    for attempt in 0..3usize {
        check_cancelled(cancel)?;
        let waiting_msg = format!(
            "等待 LLM 响应 · 请求 {}/3（重试 {}） · 连接/读取超时 {}/{}s（非任务总时限）",
            attempt + 1,
            attempt,
            timeouts.connect_secs,
            timeouts.read_secs
        );
        emit(&waiting_msg);

        let send_fut = client
            .post(endpoint)
            .headers(headers.clone())
            .json(&request_payload)
            .send();

        let response_res = await_with_cancel_and_heartbeat(
            send_fut,
            cancel,
            heartbeat_dur,
            &waiting_msg,
            request_progress.as_ref(),
        )
        .await?;

        let failure: ProviderError = match response_res {
            Ok(mut response) => {
                check_cancelled(cancel)?;
                let status = response.status().as_u16();
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);

                if (200..300).contains(&status) {
                    let body_res = await_with_cancel_and_heartbeat(
                        response.bytes(),
                        cancel,
                        heartbeat_dur,
                        &waiting_msg,
                        request_progress.as_ref(),
                    )
                    .await?;
                    check_cancelled(cancel)?;
                    match body_res {
                        Ok(bytes) => {
                            let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| {
                                AnalysisError::new(
                                    ErrorCode::LLM_RESPONSE_INVALID,
                                    invalid_json_error,
                                )
                            })?;
                            return match parsed {
                                Value::Object(map) => Ok(map),
                                _ => Err(AnalysisError::new(
                                    ErrorCode::LLM_RESPONSE_INVALID,
                                    invalid_json_error,
                                )),
                            };
                        }
                        Err(err) => classify_transport_error(&err),
                    }
                } else {
                    // Read bounded error body for structured code/param classification only.
                    let mut buf = Vec::new();
                    let read_err_body = async {
                        while let Some(chunk) = response.chunk().await? {
                            let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
                            if remaining == 0 {
                                break;
                            }
                            let take = chunk.len().min(remaining);
                            buf.extend_from_slice(&chunk[..take]);
                        }
                        Ok::<(), reqwest::Error>(())
                    };
                    let _ = await_with_cancel_and_heartbeat(
                        read_err_body,
                        cancel,
                        heartbeat_dur,
                        &waiting_msg,
                        request_progress.as_ref(),
                    )
                    .await?;
                    classify_http_error(status, &buf, retry_after.as_deref())
                }
            }
            Err(err) => classify_transport_error(&err),
        };

        check_cancelled(cancel)?;

        if attempt < 2
            && failure.drop_response_format
            && request_payload.contains_key("response_format")
        {
            emit(&format!(
                "格式兼容降级 · 即将请求 {}/3（重试 {}）",
                attempt + 2,
                attempt + 1
            ));
            request_payload.remove("response_format");
            continue;
        }

        if attempt < 2 && failure.drop_temperature && request_payload.contains_key("temperature") {
            emit(&format!(
                "采样参数兼容降级 · 即将请求 {}/3（重试 {}）",
                attempt + 2,
                attempt + 1
            ));
            request_payload.remove("temperature");
            continue;
        }

        let delay = failure.retry_after.unwrap_or((attempt + 1) as f64);
        if !failure.retryable || attempt == 2 || delay > 10.0 {
            return Err(AnalysisError::new(
                failure.code,
                format!("{request_error}: {}", failure.message),
            ));
        }

        let backoff_msg = format!(
            "{} · 退避中（间隔 {}s） · 下次请求 {}/3（重试 {}）",
            failure.code,
            format_delay(delay),
            attempt + 2,
            attempt + 1
        );
        emit(&backoff_msg);

        if delay > 0.0 {
            let sleep_fut = tokio::time::sleep(Duration::from_secs_f64(delay));
            await_with_cancel_and_heartbeat(
                sleep_fut,
                cancel,
                heartbeat_dur,
                &backoff_msg,
                request_progress.as_ref(),
            )
            .await?;
        }
    }

    Err(AnalysisError::new(
        ErrorCode::LLM_RESPONSE_INVALID,
        invalid_json_error,
    ))
}

async fn await_with_cancel_and_heartbeat<F, T>(
    fut: F,
    cancel: &CancelToken,
    interval: Duration,
    message: &str,
    progress: Option<&RequestProgressCallback>,
) -> Result<T, AnalysisError>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(fut);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip the immediate first tick so we wait one full interval before refreshing.
    ticker.tick().await;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(AnalysisError::cancelled("分析已被取消"));
            }
            output = &mut fut => {
                return Ok(output);
            }
            _ = ticker.tick() => {
                if let Some(cb) = progress {
                    if !cancel.is_cancelled() {
                        cb(message);
                    }
                }
            }
        }
    }
}
