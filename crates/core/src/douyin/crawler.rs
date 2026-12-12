//! Serialized Douyin comment & reply crawler with pacing, cycle detection, and partial retention.

use crate::comment_crawler::{CancelToken, ProgressCallback};
use crate::douyin::mapping::{douyin_comment_to_core, douyin_video_to_target_info};
use crate::douyin::models::{
    CommentPageRequest, DouyinComment, DouyinFetchError, ReplyPageRequest,
};
use crate::douyin::transport::DouyinTransport;
use crate::models::{Comment, CrawlError, TargetInfo};
use crate::platform::{parse_crawl_target, CrawlTarget, Platform};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_PAGE_DELAY_MS: u64 = 1500;
const DEFAULT_MAX_REPLY_PAGES: usize = 20;
const DEFAULT_PAGE_SIZE: usize = 20;

/// Conservative serialized crawler for Douyin video comments and nested sub-replies.
pub struct DouyinCommentCrawler<T: DouyinTransport> {
    transport: T,
    progress_callback: ProgressCallback,
    cancel: CancelToken,
    external_cancel: bool,
    page_delay: Duration,
    max_reply_pages: usize,
    page_size: usize,
    target_info: Mutex<Option<TargetInfo>>,
    reply_warnings: Mutex<Vec<String>>,
    skipped_non_text: AtomicUsize,
}

impl<T: DouyinTransport> DouyinCommentCrawler<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            progress_callback: Arc::new(|_| {}),
            cancel: CancelToken::new(),
            external_cancel: false,
            page_delay: Duration::from_millis(DEFAULT_PAGE_DELAY_MS),
            max_reply_pages: DEFAULT_MAX_REPLY_PAGES,
            page_size: DEFAULT_PAGE_SIZE,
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

    /// Override inter-page pacing delay (defaults to 1500ms; set to `Duration::ZERO` in tests).
    pub fn with_page_delay(mut self, delay: Duration) -> Self {
        self.page_delay = delay;
        self
    }

    /// Override maximum reply pages fetched per root comment (defaults to 20).
    pub fn with_max_reply_pages(mut self, max_pages: usize) -> Self {
        self.max_reply_pages = max_pages.max(1);
        self
    }

    /// Override per-page requested item count (defaults to 20).
    pub fn with_page_size(mut self, count: usize) -> Self {
        self.page_size = count.max(1);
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

    async fn pace_before_next_request(&self) -> bool {
        if self.cancel.is_cancelled() {
            return false;
        }
        if self.page_delay.is_zero() {
            return true;
        }
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => false,
            _ = tokio::time::sleep(self.page_delay) => true,
        }
    }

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

        let mut cursor = "0".to_string();
        visited_cursors.insert(cursor.clone());
        let mut page_num: usize = 1;
        let mut has_made_request = false;

        while (max_pages <= 0 || (page_num as i64) <= max_pages) && !self.cancel.is_cancelled() {
            if has_made_request && !self.pace_before_next_request().await {
                break;
            }
            has_made_request = true;

            self.log(&format!("正在爬取第 {page_num} 页抖音评论 (cursor={cursor})..."));
            let req = CommentPageRequest {
                aweme_id: aweme_id.clone(),
                cursor: cursor.clone(),
                count: self.page_size,
            };

            let page = match self.transport.fetch_comments(&req, &self.cancel).await {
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

            let mut reply_roots: Vec<DouyinComment> = Vec::new();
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
                if include_replies && raw_comment.reply_count > 0 {
                    reply_roots.push(raw_comment);
                }
                all_comments.push(mapped);
                added_on_page += 1;
            }

            if include_replies && !reply_roots.is_empty() && !self.cancel.is_cancelled() {
                for root in reply_roots {
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    let cancelled = self
                        .crawl_replies_for_root(
                            &aweme_id,
                            &root.cid,
                            &mut seen_cids,
                            &mut all_comments,
                            &mut warnings,
                            &mut has_made_request,
                        )
                        .await;
                    if cancelled {
                        break;
                    }
                }
            }

            if self.cancel.is_cancelled() {
                break;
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
        }
        self.store_warnings(warnings);

        let total = all_comments.len();
        let skipped = self.skipped_non_text();
        self.log(&format!(
            "抖音评论爬取完成！共获取 {total} 条文本评论（跳过纯非文本评论: {skipped}）"
        ));
        Ok(all_comments)
    }

    async fn crawl_replies_for_root(
        &self,
        aweme_id: &str,
        root_cid: &str,
        seen_cids: &mut HashSet<String>,
        all_comments: &mut Vec<Comment>,
        warnings: &mut Vec<String>,
        has_made_request: &mut bool,
    ) -> bool {
        let mut visited_cursors: HashSet<String> = HashSet::new();
        let mut cursor = "0".to_string();
        visited_cursors.insert(cursor.clone());

        for reply_page_num in 1..=self.max_reply_pages {
            if *has_made_request && !self.pace_before_next_request().await {
                return true;
            }
            *has_made_request = true;

            let req = ReplyPageRequest {
                aweme_id: aweme_id.to_string(),
                comment_id: root_cid.to_string(),
                cursor: cursor.clone(),
                count: self.page_size,
            };

            let page = match self.transport.fetch_replies(&req, &self.cancel).await {
                Ok(p) => p,
                Err(DouyinFetchError::Cancelled) => {
                    self.cancel.cancel();
                    return true;
                }
                Err(err) => {
                    if self.cancel.is_cancelled() {
                        return true;
                    }
                    warnings.push(format!(
                        "评论 {root_cid} 的第 {reply_page_num} 页回复获取失败: {err}"
                    ));
                    return false;
                }
            };

            if page.skipped_non_text > 0 {
                self.skipped_non_text
                    .fetch_add(page.skipped_non_text, Ordering::SeqCst);
            }

            let mut fresh_on_page = 0usize;
            for mut raw_reply in page.comments {
                if self.cancel.is_cancelled() {
                    return true;
                }
                if raw_reply.is_pure_non_text() {
                    self.skipped_non_text.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                if raw_reply.root_cid.trim().is_empty() || raw_reply.root_cid == "0" {
                    raw_reply.root_cid = root_cid.to_string();
                }
                if !seen_cids.insert(raw_reply.cid.clone()) {
                    continue;
                }
                match douyin_comment_to_core(&raw_reply) {
                    Ok(mapped) => {
                        all_comments.push(mapped);
                        fresh_on_page += 1;
                    }
                    Err(err) => {
                        warnings.push(format!("评论 {root_cid} 的回复映射失败: {}", err.message));
                        return false;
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

        false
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
