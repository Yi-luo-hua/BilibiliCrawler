//! Adaptive Douyin comment & reply crawler with bounded concurrency, inline reply reuse, and partial retention.

use crate::comment_crawler::{CancelToken, ProgressCallback};
use crate::douyin::mapping::{douyin_comment_to_core, douyin_video_to_target_info};
use crate::douyin::models::{
    CommentPageRequest, DouyinComment, DouyinFetchError, DouyinPage, ReplyPageRequest,
};
use crate::douyin::transport::DouyinTransport;
use crate::models::{Comment, CrawlError, TargetInfo};
use crate::platform::{parse_crawl_target, CrawlTarget, Platform};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;

/// Default base pacing delay (ms) between Douyin API requests before adaptive jitter.
pub const DEFAULT_DOUYIN_PAGE_DELAY_MS: u64 = 400;
/// Default maximum sub-reply pages fetched per top-level comment thread.
pub const DEFAULT_DOUYIN_MAX_REPLY_PAGES: usize = 10;
/// Default `count` parameter sent to Douyin comment and reply pagination APIs.
pub const DEFAULT_DOUYIN_PAGE_SIZE: usize = 50;
/// Default bounded concurrency for fetching Douyin sub-reply threads.
pub const DEFAULT_DOUYIN_MAX_REPLY_WORKERS: usize = 2;

const DEFAULT_DOUYIN_RATE_LIMIT_RETRIES: usize = 2;
const MAX_BACKOFF_DELAY_MS: u64 = 4000;
const MAX_RETRY_AFTER_SECS: u64 = 10;
const REPLY_LOG_INTERVAL: Duration = Duration::from_secs(2);
const REPLY_LOG_EVERY_N_ROOTS: usize = 5;

#[derive(Debug)]
struct RateLimitState {
    base_delay: Duration,
    current_delay: Duration,
    min_delay: Duration,
    max_delay: Duration,
    next_allowed: Instant,
    has_started: bool,
}

/// Crawl-wide adaptive jittered rate limiter shared across main-page pagination and sub-reply workers.
#[derive(Debug)]
struct DouyinRateLimiter {
    state: AsyncMutex<RateLimitState>,
}

impl DouyinRateLimiter {
    fn new(base_delay: Duration) -> Self {
        let (min_delay, max_delay) = if base_delay.is_zero() {
            (Duration::ZERO, Duration::ZERO)
        } else {
            let min = base_delay.mul_f64(0.85);
            let max = base_delay
                .saturating_mul(10)
                .max(Duration::from_millis(MAX_BACKOFF_DELAY_MS));
            (min, max)
        };
        Self {
            state: AsyncMutex::new(RateLimitState {
                base_delay,
                current_delay: base_delay,
                min_delay,
                max_delay,
                next_allowed: Instant::now(),
                has_started: false,
            }),
        }
    }

    async fn wait_turn(&self, cancel: &CancelToken) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let target = {
            let mut state = self.state.lock().await;
            if state.base_delay.is_zero() {
                return true;
            }
            let now = Instant::now();
            let target = if !state.has_started {
                state.has_started = true;
                now
            } else {
                state.next_allowed.max(now)
            };
            state.next_allowed = target + apply_jitter(state.current_delay);
            target
        };

        if target > Instant::now() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return false,
                _ = tokio::time::sleep_until(target) => {}
            }
        }
        !cancel.is_cancelled()
    }

    async fn record_success(&self) {
        let mut state = self.state.lock().await;
        if state.base_delay.is_zero() {
            return;
        }
        state.current_delay = state.current_delay.mul_f64(0.85).max(state.min_delay);
    }

    async fn record_rate_limit(&self, retry_after_secs: Option<u64>) -> Duration {
        let mut state = self.state.lock().await;
        if state.base_delay.is_zero() {
            return Duration::ZERO;
        }
        let min_floor = state
            .min_delay
            .max(Duration::from_millis(500))
            .min(state.max_delay);
        state.current_delay = state
            .current_delay
            .saturating_mul(2)
            .clamp(min_floor, state.max_delay);
        let cooldown = retry_after_secs
            .map(|secs| Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)))
            .unwrap_or(state.current_delay)
            .max(state.current_delay);
        state.next_allowed = state.next_allowed.max(Instant::now()) + cooldown;
        cooldown
    }
}

fn apply_jitter(delay: Duration) -> Duration {
    if delay.is_zero() {
        return Duration::ZERO;
    }
    let mut buf = [0u8; 2];
    let pct = match getrandom::getrandom(&mut buf) {
        Ok(()) => 80 + u32::from(u16::from_le_bytes(buf) % 41),
        Err(_) => 100,
    };
    delay
        .mul_f64((pct as f64) / 100.0)
        .max(Duration::from_millis(1))
}

struct ReplyTaskOutcome {
    seq: usize,
    comments: Vec<Comment>,
    skipped_non_text: usize,
    warnings: Vec<String>,
    halted_on_auth_or_verify: bool,
}

/// Adaptive Douyin video comment crawler with bounded sub-reply workers and inline reply reuse.
pub struct DouyinCommentCrawler<T: DouyinTransport> {
    transport: Arc<T>,
    progress_callback: ProgressCallback,
    cancel: CancelToken,
    external_cancel: bool,
    page_delay: Duration,
    max_reply_pages: usize,
    page_size: usize,
    max_reply_workers: usize,
    rate_limit_retries: Option<usize>,
    target_info: Mutex<Option<TargetInfo>>,
    reply_warnings: Mutex<Vec<String>>,
    skipped_non_text: AtomicUsize,
}

impl<T: DouyinTransport> DouyinCommentCrawler<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport: Arc::new(transport),
            progress_callback: Arc::new(|_| {}),
            cancel: CancelToken::new(),
            external_cancel: false,
            page_delay: Duration::from_millis(DEFAULT_DOUYIN_PAGE_DELAY_MS),
            max_reply_pages: DEFAULT_DOUYIN_MAX_REPLY_PAGES,
            page_size: DEFAULT_DOUYIN_PAGE_SIZE,
            max_reply_workers: DEFAULT_DOUYIN_MAX_REPLY_WORKERS,
            rate_limit_retries: None,
            target_info: Mutex::new(None),
            reply_warnings: Mutex::new(Vec::new()),
            skipped_non_text: AtomicUsize::new(0),
        }
    }

    pub fn with_progress_callback<F>(mut self, callback: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.progress_callback = Arc::new(callback);
        self
    }

    pub fn with_cancel_token(mut self, token: CancelToken) -> Self {
        self.cancel = token;
        self.external_cancel = true;
        self
    }

    /// Override base inter-request pacing delay (defaults to 400ms with ±20% jitter; set to `Duration::ZERO` in tests).
    pub fn with_page_delay(mut self, delay: Duration) -> Self {
        self.page_delay = delay;
        self
    }

    /// Override maximum reply pages fetched per root comment (defaults to 10).
    pub fn with_max_reply_pages(mut self, max_pages: usize) -> Self {
        self.max_reply_pages = max_pages.max(1);
        self
    }

    /// Override per-page requested item count (defaults to 50).
    pub fn with_page_size(mut self, count: usize) -> Self {
        self.page_size = count.max(1);
        self
    }

    /// Override maximum concurrent sub-reply workers (defaults to 2).
    pub fn with_max_reply_workers(mut self, workers: usize) -> Self {
        self.max_reply_workers = workers.max(1);
        self
    }

    /// Override automatic retry count when Douyin responds with HTTP/API rate-limiting.
    pub fn with_rate_limit_retries(mut self, retries: usize) -> Self {
        self.rate_limit_retries = Some(retries);
        self
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub fn stop(&self) {
        self.cancel.cancel();
        self.log("正在停止抖音爬取...");
    }

    pub fn target_info(&self) -> Option<TargetInfo> {
        self.target_info.lock().ok().and_then(|g| g.clone())
    }

    pub fn reply_warnings(&self) -> Vec<String> {
        self.reply_warnings
            .lock()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn skipped_non_text(&self) -> usize {
        self.skipped_non_text.load(Ordering::SeqCst)
    }

    fn log(&self, message: &str) {
        log::info!("{message}");
        (self.progress_callback)(message);
    }

    fn store_warnings(&self, warnings: Vec<String>) {
        if warnings.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.reply_warnings.lock() {
            *guard = warnings;
        }
    }
}

impl<T: DouyinTransport + 'static> DouyinCommentCrawler<T> {
    /// Parse and crawl comments from a Douyin link, share text, or 15..=20 digit aweme_id.
    pub async fn crawl_comments(
        &self,
        input: &str,
        include_replies: bool,
        max_pages: i64,
    ) -> Result<Vec<Comment>, CrawlError<Comment>> {
        let target = parse_crawl_target(input, Some(Platform::Douyin))
            .map_err(|err| CrawlError::without_records(err.message))?;
        self.crawl_target(&target, include_replies, max_pages).await
    }

    /// Crawl comments for an already-parsed Douyin [`CrawlTarget`].
    pub async fn crawl_target(
        &self,
        target: &CrawlTarget,
        include_replies: bool,
        max_pages: i64,
    ) -> Result<Vec<Comment>, CrawlError<Comment>> {
        if !self.external_cancel {
            self.cancel.reset();
        }
        self.skipped_non_text.store(0, Ordering::SeqCst);
        if let Ok(mut guard) = self.reply_warnings.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.target_info.lock() {
            *guard = None;
        }

        if target.platform() != Platform::Douyin {
            return Err(CrawlError::without_records(
                "DouyinCommentCrawler 仅支持抖音目标",
            ));
        }

        if self.cancel.is_cancelled() {
            return Ok(Vec::new());
        }

        let video = match self.transport.resolve_video(target, &self.cancel).await {
            Ok(v) => v,
            Err(DouyinFetchError::Cancelled) => {
                self.cancel.cancel();
                return Ok(Vec::new());
            }
            Err(err) => {
                if self.cancel.is_cancelled() {
                    return Ok(Vec::new());
                }
                return Err(CrawlError::without_records(err.to_string()));
            }
        };

        let info = douyin_video_to_target_info(&video);
        if let Ok(mut guard) = self.target_info.lock() {
            *guard = Some(info);
        }

        let aweme_id = video.aweme_id.clone();
        self.log(&format!("开始爬取抖音评论 | aweme_id: {aweme_id}"));

        let mut all_comments: Vec<Comment> = Vec::new();
        let mut seen_cids: HashSet<String> = HashSet::new();
        let mut visited_cursors: HashSet<String> = HashSet::new();
        let mut warnings: Vec<String> = Vec::new();

        let limiter = Arc::new(DouyinRateLimiter::new(self.page_delay));
        let semaphore = Arc::new(Semaphore::new(self.max_reply_workers));
        let effective_rate_limit_retries = self.rate_limit_retries.unwrap_or_else(|| {
            if self.page_delay.is_zero() {
                0
            } else {
                DEFAULT_DOUYIN_RATE_LIMIT_RETRIES
            }
        });

        let mut cursor = "0".to_string();
        visited_cursors.insert(cursor.clone());
        let mut page_num: usize = 1;

        while (max_pages <= 0 || (page_num as i64) <= max_pages) && !self.cancel.is_cancelled() {
            self.log(&format!("正在爬取第 {page_num} 页抖音评论 (cursor={cursor})..."));
            let req = CommentPageRequest {
                aweme_id: aweme_id.clone(),
                cursor: cursor.clone(),
                count: self.page_size,
            };

            let page = match self
                .fetch_comment_page_with_backoff(&req, &limiter, effective_rate_limit_retries)
                .await
            {
                Ok(p) => p,
                Err(DouyinFetchError::Cancelled) => {
                    self.cancel.cancel();
                    break;
                }
                Err(err) => {
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    self.store_warnings(warnings);
                    return Err(CrawlError::new(
                        format!(
                            "第 {page_num} 页抖音评论获取失败（{err}），已保留 {} 条，结果不完整",
                            all_comments.len()
                        ),
                        all_comments,
                    ));
                }
            };

            if page.skipped_non_text > 0 {
                self.skipped_non_text
                    .fetch_add(page.skipped_non_text, Ordering::SeqCst);
            }

            let mut reply_roots: Vec<String> = Vec::new();
            let mut inline_reused_threads = 0usize;
            let mut added_on_page = 0usize;

            for raw_comment in page.comments {
                if self.cancel.is_cancelled() {
                    break;
                }
                if raw_comment.is_pure_non_text() {
                    self.skipped_non_text.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                if !seen_cids.insert(raw_comment.cid.clone()) {
                    continue;
                }
                let mapped = match douyin_comment_to_core(&raw_comment) {
                    Ok(c) => c,
                    Err(err) => {
                        self.store_warnings(warnings);
                        return Err(CrawlError::new(
                            format!(
                                "第 {page_num} 页抖音评论映射失败（{}），已保留 {} 条",
                                err.message,
                                all_comments.len()
                            ),
                            all_comments,
                        ));
                    }
                };
                all_comments.push(mapped);
                added_on_page += 1;

                if include_replies && raw_comment.reply_count > 0 {
                    if let Some((inline_comments, inline_skipped)) =
                        try_extract_complete_inline_replies(&raw_comment)
                    {
                        if inline_skipped > 0 {
                            self.skipped_non_text
                                .fetch_add(inline_skipped, Ordering::SeqCst);
                        }
                        for inline in inline_comments {
                            if seen_cids.insert(inline.comment_id.to_string()) {
                                all_comments.push(inline);
                            }
                        }
                        inline_reused_threads += 1;
                    } else {
                        reply_roots.push(raw_comment.cid);
                    }
                }
            }

            if self.cancel.is_cancelled() {
                break;
            }

            if added_on_page > 0 || inline_reused_threads > 0 || !reply_roots.is_empty() {
                self.log(&format_main_page_summary(
                    page_num,
                    added_on_page,
                    all_comments.len(),
                    inline_reused_threads,
                    reply_roots.len(),
                    self.max_reply_workers,
                ));
            }

            if include_replies && !reply_roots.is_empty() && !self.cancel.is_cancelled() {
                let cancelled = self
                    .fetch_page_replies_concurrently(
                        &aweme_id,
                        reply_roots,
                        &limiter,
                        &semaphore,
                        effective_rate_limit_retries,
                        &mut seen_cids,
                        &mut all_comments,
                        &mut warnings,
                    )
                    .await;
                if cancelled || self.cancel.is_cancelled() {
                    break;
                }
            }

            if added_on_page == 0 && page.skipped_non_text == 0 && !page.has_more {
                self.log(&format!("第 {page_num} 页评论为空，结束爬取"));
                break;
            }

            if !page.has_more {
                self.log("已到达抖音评论最后一页");
                break;
            }

            let Some(next_cursor) = page.next_cursor.filter(|c| !c.trim().is_empty()) else {
                self.log("抖音评论未返回下一页游标，结束分页");
                break;
            };
            if !visited_cursors.insert(next_cursor.clone()) {
                self.log(&format!(
                    "检测到重复游标 ({next_cursor})，提前终止以防止死循环"
                ));
                break;
            }

            cursor = next_cursor;
            page_num += 1;
        }

        if self.cancel.is_cancelled() {
            warnings.clear();
        } else if !warnings.is_empty() {
            self.log(&format!(
                "  {} 条评论的回复未能完整获取，其余结果已保留",
                warnings.len()
            ));
        }
        self.store_warnings(warnings);

        let total = all_comments.len();
        let skipped = self.skipped_non_text();
        self.log(&format!(
            "抖音评论爬取完成！共获取 {total} 条文本评论（跳过纯非文本评论: {skipped}）"
        ));
        Ok(all_comments)
    }

    async fn fetch_comment_page_with_backoff(
        &self,
        req: &CommentPageRequest,
        limiter: &DouyinRateLimiter,
        max_rate_limit_retries: usize,
    ) -> Result<DouyinPage, DouyinFetchError> {
        let mut attempt = 0usize;
        loop {
            if !limiter.wait_turn(&self.cancel).await {
                return Err(DouyinFetchError::Cancelled);
            }
            match self.transport.fetch_comments(req, &self.cancel).await {
                Ok(page) => {
                    limiter.record_success().await;
                    return Ok(page);
                }
                Err(DouyinFetchError::Cancelled) => {
                    self.cancel.cancel();
                    return Err(DouyinFetchError::Cancelled);
                }
                Err(DouyinFetchError::RateLimited(retry_after))
                    if attempt < max_rate_limit_retries =>
                {
                    attempt += 1;
                    let cooldown = limiter.record_rate_limit(retry_after).await;
                    self.log(&format!(
                        "  触发抖音频率限制，自动退避 {:.1} 秒后重试 ({attempt}/{max_rate_limit_retries})...",
                        cooldown.as_secs_f64()
                    ));
                }
                Err(err) => return Err(err),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_page_replies_concurrently(
        &self,
        aweme_id: &str,
        reply_roots: Vec<String>,
        limiter: &Arc<DouyinRateLimiter>,
        semaphore: &Arc<Semaphore>,
        max_rate_limit_retries: usize,
        seen_cids: &mut HashSet<String>,
        all_comments: &mut Vec<Comment>,
        warnings: &mut Vec<String>,
    ) -> bool {
        let total_roots = reply_roots.len();
        let halt_replies = Arc::new(AtomicBool::new(false));
        let mut join_set: JoinSet<ReplyTaskOutcome> = JoinSet::new();

        for (seq, root_cid) in reply_roots.into_iter().enumerate() {
            let transport = Arc::clone(&self.transport);
            let limiter = Arc::clone(limiter);
            let semaphore = Arc::clone(semaphore);
            let cancel = self.cancel.clone();
            let halt = Arc::clone(&halt_replies);
            let progress_cb = Arc::clone(&self.progress_callback);
            let aweme_id = aweme_id.to_string();
            let max_reply_pages = self.max_reply_pages;
            let page_size = self.page_size;

            join_set.spawn(async move {
                crawl_replies_for_root_task(
                    seq,
                    transport,
                    aweme_id,
                    root_cid,
                    page_size,
                    max_reply_pages,
                    max_rate_limit_retries,
                    limiter,
                    semaphore,
                    cancel,
                    halt,
                    progress_cb,
                )
                .await
            });
        }

        let mut page_reply_batches: Vec<ReplyTaskOutcome> = Vec::with_capacity(total_roots);
        let mut completed_roots = 0usize;
        let mut page_fetched_replies = 0usize;
        let mut last_log = Instant::now();

        while !join_set.is_empty() {
            if self.cancel.is_cancelled() {
                drain_aborted_reply_tasks(&mut join_set, &mut page_reply_batches).await;
                break;
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    drain_aborted_reply_tasks(&mut join_set, &mut page_reply_batches).await;
                    break;
                }
                maybe = join_set.join_next() => {
                    let Some(joined) = maybe else { break; };
                    match joined {
                        Ok(outcome) => {
                            completed_roots += 1;
                            page_fetched_replies += outcome.comments.len();
                            page_reply_batches.push(outcome);
                            if !self.cancel.is_cancelled()
                                && (completed_roots == total_roots
                                    || completed_roots.is_multiple_of(REPLY_LOG_EVERY_N_ROOTS)
                                    || last_log.elapsed() >= REPLY_LOG_INTERVAL)
                            {
                                let live_total = all_comments.len() + page_fetched_replies;
                                self.log(&format!(
                                    "  回复拉取进度：{completed_roots}/{total_roots} 条评论已完成（本页回复 +{page_fetched_replies}，累计 {live_total} 条）"
                                ));
                                last_log = Instant::now();
                            }
                        }
                        Err(join_err) => {
                            if !join_err.is_cancelled() && !self.cancel.is_cancelled() {
                                warnings.push(format!("抖音子评论工作任务异常: {join_err}"));
                            }
                        }
                    }
                }
            }
        }

        let interrupted_by_auth = halt_replies.load(Ordering::SeqCst)
            || page_reply_batches
                .iter()
                .any(|b| b.halted_on_auth_or_verify);
        if interrupted_by_auth && !self.cancel.is_cancelled() {
            self.log("  拉取回复时检测到抖音验证/登录状态变更，已暂停本页剩余回复拉取");
        }

        page_reply_batches.sort_by_key(|b| b.seq);
        for batch in page_reply_batches {
            if batch.skipped_non_text > 0 {
                self.skipped_non_text
                    .fetch_add(batch.skipped_non_text, Ordering::SeqCst);
            }
            warnings.extend(batch.warnings);
            for reply in batch.comments {
                if seen_cids.insert(reply.comment_id.to_string()) {
                    all_comments.push(reply);
                }
            }
        }

        self.cancel.is_cancelled()
    }
}

fn format_main_page_summary(
    page_num: usize,
    added_on_page: usize,
    total_so_far: usize,
    inline_reused_threads: usize,
    reply_roots_count: usize,
    workers: usize,
) -> String {
    let mut details = vec![format!("累计 {total_so_far} 条")];
    if inline_reused_threads > 0 {
        details.push(format!("复用 {inline_reused_threads} 条内联回复"));
    }
    let summary = format!(
        "第 {page_num} 页获取到 {added_on_page} 条主评论（{}）",
        details.join("，")
    );
    if reply_roots_count > 0 {
        format!("{summary}，开始并发拉取 {reply_roots_count} 条评论回复 (workers={workers})...")
    } else {
        summary
    }
}

fn try_extract_complete_inline_replies(root: &DouyinComment) -> Option<(Vec<Comment>, usize)> {
    if root.reply_count <= 0 {
        return None;
    }
    let expected = usize::try_from(root.reply_count).ok()?;
    if root.inline_replies.len() < expected {
        return None;
    }

    let mut distinct_cids: HashSet<&str> = HashSet::with_capacity(root.inline_replies.len());
    let mut mapped_replies = Vec::with_capacity(root.inline_replies.len());
    let mut skipped_non_text = 0usize;

    for reply in &root.inline_replies {
        let cid = reply.cid.trim();
        if cid.is_empty() || cid == root.cid || !distinct_cids.insert(cid) {
            continue;
        }
        if reply.is_pure_non_text() {
            skipped_non_text += 1;
            continue;
        }
        let mut normalized = reply.clone();
        if normalized.root_cid.trim().is_empty() || normalized.root_cid == "0" {
            normalized.root_cid = root.cid.clone();
        }
        let mapped = douyin_comment_to_core(&normalized).ok()?;
        mapped_replies.push(mapped);
    }

    if distinct_cids.len() >= expected {
        Some((mapped_replies, skipped_non_text))
    } else {
        None
    }
}

async fn drain_aborted_reply_tasks(
    join_set: &mut JoinSet<ReplyTaskOutcome>,
    batches: &mut Vec<ReplyTaskOutcome>,
) {
    while let Some(joined) = join_set.try_join_next() {
        if let Ok(outcome) = joined {
            batches.push(outcome);
        }
    }
    join_set.abort_all();
    while let Some(joined) = join_set.join_next().await {
        if let Ok(outcome) = joined {
            batches.push(outcome);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn crawl_replies_for_root_task<T: DouyinTransport>(
    seq: usize,
    transport: Arc<T>,
    aweme_id: String,
    root_cid: String,
    page_size: usize,
    max_reply_pages: usize,
    max_rate_limit_retries: usize,
    limiter: Arc<DouyinRateLimiter>,
    semaphore: Arc<Semaphore>,
    cancel: CancelToken,
    halt_replies: Arc<AtomicBool>,
    progress_cb: ProgressCallback,
) -> ReplyTaskOutcome {
    let mut outcome = ReplyTaskOutcome {
        seq,
        comments: Vec::new(),
        skipped_non_text: 0,
        warnings: Vec::new(),
        halted_on_auth_or_verify: false,
    };

    let _permit = tokio::select! {
        biased;
        _ = cancel.cancelled() => return outcome,
        acquired = semaphore.acquire_owned() => match acquired {
            Ok(permit) => permit,
            Err(_) => return outcome,
        }
    };

    if cancel.is_cancelled() || halt_replies.load(Ordering::SeqCst) {
        return outcome;
    }

    let mut local_seen: HashSet<String> = HashSet::new();
    local_seen.insert(root_cid.clone());
    let mut visited_cursors: HashSet<String> = HashSet::new();
    let mut cursor = "0".to_string();
    visited_cursors.insert(cursor.clone());

    for reply_page_num in 1..=max_reply_pages {
        if cancel.is_cancelled() || halt_replies.load(Ordering::SeqCst) {
            break;
        }

        let req = ReplyPageRequest {
            aweme_id: aweme_id.clone(),
            comment_id: root_cid.clone(),
            cursor: cursor.clone(),
            count: page_size,
        };

        let mut attempt = 0usize;
        let page = loop {
            if halt_replies.load(Ordering::SeqCst) || !limiter.wait_turn(&cancel).await {
                return outcome;
            }
            match transport.fetch_replies(&req, &cancel).await {
                Ok(p) => {
                    limiter.record_success().await;
                    break p;
                }
                Err(DouyinFetchError::Cancelled) => {
                    cancel.cancel();
                    return outcome;
                }
                Err(DouyinFetchError::RateLimited(retry_after))
                    if attempt < max_rate_limit_retries =>
                {
                    attempt += 1;
                    let cooldown = limiter.record_rate_limit(retry_after).await;
                    let msg = format!(
                        "  回复请求触发抖音频率限制，自动退避 {:.1} 秒后重试 ({attempt}/{max_rate_limit_retries})...",
                        cooldown.as_secs_f64()
                    );
                    log::info!("{msg}");
                    progress_cb(&msg);
                }
                Err(err) => {
                    if cancel.is_cancelled() {
                        return outcome;
                    }
                    if matches!(
                        err,
                        DouyinFetchError::VerificationRequired | DouyinFetchError::LoginRequired
                    ) {
                        halt_replies.store(true, Ordering::SeqCst);
                        outcome.halted_on_auth_or_verify = true;
                    }
                    outcome.warnings.push(format!(
                        "评论 {root_cid} 的第 {reply_page_num} 页回复获取失败: {err}"
                    ));
                    return outcome;
                }
            }
        };

        if page.skipped_non_text > 0 {
            outcome.skipped_non_text += page.skipped_non_text;
        }

        let mut fresh_on_page = 0usize;
        for mut raw_reply in page.comments {
            if cancel.is_cancelled() {
                return outcome;
            }
            if raw_reply.is_pure_non_text() {
                outcome.skipped_non_text += 1;
                continue;
            }
            if raw_reply.root_cid.trim().is_empty() || raw_reply.root_cid == "0" {
                raw_reply.root_cid = root_cid.clone();
            }
            if !local_seen.insert(raw_reply.cid.clone()) {
                continue;
            }
            match douyin_comment_to_core(&raw_reply) {
                Ok(mapped) => {
                    outcome.comments.push(mapped);
                    fresh_on_page += 1;
                }
                Err(err) => {
                    outcome.warnings.push(format!(
                        "评论 {root_cid} 的回复映射失败: {}",
                        err.message
                    ));
                    return outcome;
                }
            }
        }

        if !page.has_more || (fresh_on_page == 0 && page.skipped_non_text == 0) {
            break;
        }

        let Some(next_cursor) = page.next_cursor.filter(|c| !c.trim().is_empty()) else {
            break;
        };
        if !visited_cursors.insert(next_cursor.clone()) {
            break;
        }
        cursor = next_cursor;
    }

    outcome
}
