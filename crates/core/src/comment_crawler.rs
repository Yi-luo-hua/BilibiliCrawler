//! Async Bilibili comment crawler with pipelined cursor pagination,
//! bounded concurrent sub-reply workers, and inline reply reuse.

use crate::api::BilibiliApi;
use crate::config::MAX_REPLY_WORKERS;
use crate::helpers::{
    parse_input, parse_video_id, validate_bvid, ContentType, ParsedInput,
};
use crate::models::{Comment, CrawlError, TargetInfo};
use crate::platform::Platform;
use chrono::{Local, TimeZone};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;

static RE_IP_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:IP属地|属地|来自)[:：\s]*").unwrap());

/// Lightweight, race-free cancellation token shared across crawler tasks.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Trigger cancellation and wake all awaiting tasks immediately.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Clear the cancellation flag for a fresh run.
    pub fn reset(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }

    /// Check whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Await cancellation without risking a lost wakeup.
    pub async fn cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

/// Callback type for progress log lines.
pub type ProgressCallback = Arc<dyn Fn(&str) + Send + Sync>;

type ReplyTaskOutput = (usize, Result<Vec<Comment>, CrawlError<Comment>>);

/// High-throughput Bilibili comment crawler supporting videos, dynamics, and column articles.
pub struct CommentCrawler {
    api: BilibiliApi,
    progress_callback: ProgressCallback,
    cancel: CancelToken,
    external_cancel: bool,
    max_reply_workers: usize,
    target_info: Mutex<Option<TargetInfo>>,
    reply_warnings: Mutex<Vec<String>>,
}

impl CommentCrawler {
    /// Create a crawler backed by the given [`BilibiliApi`].
    pub fn new(api: BilibiliApi) -> Self {
        Self {
            api,
            progress_callback: Arc::new(|_| {}),
            cancel: CancelToken::new(),
            external_cancel: false,
            max_reply_workers: MAX_REPLY_WORKERS,
            target_info: Mutex::new(None),
            reply_warnings: Mutex::new(Vec::new()),
        }
    }

    /// Attach a thread-safe progress callback receiving verbatim Chinese log lines.
    pub fn with_progress_callback<F>(mut self, callback: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.progress_callback = Arc::new(callback);
        self
    }

    /// Attach an externally managed [`CancelToken`].
    pub fn with_cancel_token(mut self, token: CancelToken) -> Self {
        self.cancel = token;
        self.external_cancel = true;
        self
    }

    /// Override maximum concurrent sub-reply workers (defaults to [`MAX_REPLY_WORKERS`] = 4).
    pub fn with_max_reply_workers(mut self, workers: usize) -> Self {
        self.max_reply_workers = workers.max(1);
        self
    }

    /// Access the crawler's [`CancelToken`] for external cancellation.
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Signal the crawler to stop promptly.
    pub fn stop(&self) {
        self.cancel.cancel();
        self.log("正在停止爬取...");
    }

    /// Read target video metadata captured during target resolution.
    pub fn target_info(&self) -> Option<TargetInfo> {
        self.target_info.lock().ok().and_then(|g| g.clone())
    }

    /// Read per-thread reply failure warnings collected during the most recent crawl.
    pub fn reply_warnings(&self) -> Vec<String> {
        self.reply_warnings
            .lock()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn log(&self, message: &str) {
        log::info!("{message}");
        (self.progress_callback)(message);
    }

    // ============================================================
    //  Target OID Resolution
    // ============================================================

    /// Resolve a video URL/BV/AV, dynamic URL, or article URL/CV into `(content_type, oid)`.
    pub async fn resolve_target(&self, url_or_id: &str) -> Option<ParsedInput> {
        let parsed = match parse_input(url_or_id) {
            Some(p) => p,
            None => {
                self.log("无法识别输入内容，请输入视频链接/BV号、动态链接或文章链接");
                return None;
            }
        };

        match parsed.content_type {
            Some(ContentType::VIDEO) => self.resolve_video(parsed).await,
            Some(ContentType::TEXT_DYNAMIC) => self.resolve_dynamic(parsed).await,
            Some(ContentType::ARTICLE) => {
                self.log(&format!("识别为专栏文章，CV号: {}", parsed.oid.unwrap_or(0)));
                Some(parsed)
            }
            _ => None,
        }
    }

    async fn resolve_video(&self, mut parsed: ParsedInput) -> Option<ParsedInput> {
        if let Some(aid) = parsed.oid {
            self.log(&format!("识别为视频，AV号: {aid}"));
            let video_info = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return None,
                res = self.api.get_video_info(None, Some(aid)) => res,
            };
            if let Some(data) = video_info.as_ref().and_then(|v| v.get("data")) {
                self.remember_video_target(&parsed, data);
            }
            return Some(parsed);
        }

        if let Some(ref bvid) = parsed.bvid {
            if validate_bvid(bvid) {
                self.log(&format!("识别为视频，正在获取信息: {bvid}"));
                let video_info = tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => return None,
                    res = self.api.get_video_info(Some(bvid), None) => res,
                };
                if let Some(data) = video_info.as_ref().and_then(|v| v.get("data")) {
                    if let Some(aid) = json_opt_i64(data.get("aid")).filter(|&a| a > 0) {
                        parsed.oid = Some(aid);
                        self.remember_video_target(&parsed, data);
                        self.log(&format!("成功获取视频OID: {aid}"));
                        return Some(parsed);
                    }
                }
            }
        }

        self.log("无法获取视频OID，请检查输入的视频ID或URL");
        None
    }

    fn remember_video_target(&self, parsed: &ParsedInput, data: &Value) {
        let owner = data
            .get("owner")
            .and_then(|o| o.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let bvid = data
            .get("bvid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| parsed.bvid.clone())
            .unwrap_or_default();
        let aid = json_opt_i64(data.get("aid"))
            .or(parsed.oid)
            .unwrap_or_default();
        let title = data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let pubdate = json_opt_i64(data.get("pubdate")).filter(|&ts| ts > 0);
        let canonical_url = if !bvid.is_empty() {
            Some(format!("https://www.bilibili.com/video/{bvid}"))
        } else if aid > 0 {
            Some(format!("https://www.bilibili.com/video/av{aid}"))
        } else {
            None
        };
        let external_id = if !bvid.is_empty() {
            Some(bvid.clone())
        } else if aid > 0 {
            Some(format!("av{aid}"))
        } else {
            None
        };
        if let Ok(mut guard) = self.target_info.lock() {
            *guard = Some(TargetInfo {
                bvid,
                aid,
                title,
                owner,
                pubdate,
                platform: Some(Platform::Bilibili),
                external_id,
                canonical_url,
            });
        }
    }

    async fn resolve_dynamic(&self, mut parsed: ParsedInput) -> Option<ParsedInput> {
        let dynamic_id = parsed.oid?;
        self.log(&format!("识别为动态，ID: {dynamic_id}，正在获取详情..."));

        let detail = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return None,
            res = self.api.get_dynamic_detail(dynamic_id) => res,
        };
        let Some(data) = detail.as_ref().and_then(|d| d.get("data")) else {
            self.log("无法获取动态详情，将使用默认参数(type=17)尝试");
            parsed.content_type = Some(ContentType::TEXT_DYNAMIC);
            return Some(parsed);
        };

        let basic = data
            .get("item")
            .and_then(|it| it.get("basic"))
            .and_then(Value::as_object);

        if let Some(basic) = basic {
            let comment_id_str = basic
                .get("comment_id_str")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let comment_type = json_opt_i64(basic.get("comment_type")).unwrap_or(0);
            if !comment_id_str.is_empty() && comment_type != 0 {
                if let Ok(comment_oid) = comment_id_str.parse::<i64>() {
                    parsed.oid = Some(comment_oid);
                    parsed.content_type = Some(comment_type);
                    let type_label = ContentType::label(comment_type);
                    self.log(&format!(
                        "动态详情解析成功: type={comment_type}({type_label}), oid={comment_oid}"
                    ));
                    return Some(parsed);
                }
            }
        }

        self.log("动态详情解析失败，使用 dynamic_id 作为 oid (type=17)");
        parsed.content_type = Some(ContentType::TEXT_DYNAMIC);
        parsed.oid = Some(dynamic_id);
        Some(parsed)
    }

    /// Legacy compatibility helper returning the video's AV ID.
    pub async fn get_video_oid(&self, url_or_id: &str) -> Option<i64> {
        let (bvid, avid) = parse_video_id(url_or_id);
        if let Some(aid) = avid.filter(|&a| a > 0) {
            return Some(aid);
        }
        if let Some(bvid) = bvid.filter(|b| validate_bvid(b)) {
            self.log(&format!("正在获取视频信息: {bvid}"));
            if let Some(info) = self.api.get_video_info(Some(&bvid), None).await {
                if let Some(aid) = info
                    .get("data")
                    .and_then(|d| json_opt_i64(d.get("aid")))
                    .filter(|&a| a > 0)
                {
                    self.log(&format!("成功获取视频OID: {aid}"));
                    return Some(aid);
                }
            }
        }
        self.log("无法获取视频OID，请检查输入的视频ID或URL");
        None
    }

    // ============================================================
    //  Main Crawl Entrypoint (Pipelined)
    // ============================================================

    /// Crawl comments for a video, dynamic, or column article.
    ///
    /// - `max_pages <= 0` crawls until `is_end`, empty page, or repeat page.
    /// - `mode`: `3` = newest, `2` = hot.
    /// - Pipelines main-page cursor pagination with ONE shared [`Semaphore`] of bounded sub-reply workers.
    /// - Reuses inline `reply["replies"]` whenever it already contains all `rcount` complete replies.
    pub async fn crawl_comments(
        &self,
        url_or_id: &str,
        include_replies: bool,
        max_pages: i64,
        mode: i64,
    ) -> Result<Vec<Comment>, CrawlError<Comment>> {
        if !self.external_cancel {
            self.cancel.reset();
        }
        if let Ok(mut guard) = self.reply_warnings.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.target_info.lock() {
            *guard = None;
        }

        let target = match self.resolve_target(url_or_id).await {
            Some(t) if t.oid.is_some() => t,
            _ => {
                if self.cancel.is_cancelled() {
                    return Ok(Vec::new());
                }
                return Err(CrawlError::without_records(
                    "无法解析目标内容的OID，请检查链接或网络",
                ));
            }
        };

        let oid = target.oid.unwrap();
        let type_id = target.content_type.unwrap_or(ContentType::VIDEO);
        let type_label = ContentType::label(type_id);

        self.log(&format!(
            "开始爬取评论 | 类型: {type_label} | OID: {oid} | type: {type_id}"
        ));

        let mut all_roots: Vec<Comment> = Vec::new();
        let mut reply_batches: Vec<(usize, Vec<Comment>)> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut seen_comment_ids: HashSet<i64> = HashSet::new();
        let mut next_reply_seq: usize = 0;

        // Shared bounded concurrency semaphore across the ENTIRE crawl (no per-page pool churn).
        let semaphore = Arc::new(Semaphore::new(self.max_reply_workers));
        let max_in_flight = self.max_reply_workers.saturating_mul(8).max(8);
        let mut join_set: JoinSet<ReplyTaskOutput> = JoinSet::new();

        let mut page: usize = 1;
        let mut next_page: i64 = 0;

        while (max_pages <= 0 || (page as i64) <= max_pages) && !self.cancel.is_cancelled() {
            // Non-blockingly harvest completed sub-reply tasks before requesting the next page.
            while let Some(joined) = join_set.try_join_next() {
                handle_reply_join_result(
                    joined,
                    &self.cancel,
                    &mut reply_batches,
                    &mut warnings,
                );
            }

            self.log(&format!("正在爬取第 {page} 页评论..."));

            let comment_data = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    break;
                }
                res = self.api.get_comments(oid, page, mode, type_id, next_page) => res,
            };

            if self.cancel.is_cancelled() {
                break;
            }

            let Some(data) = comment_data
                .as_ref()
                .and_then(|v| v.get("data"))
                .filter(|d| d.is_object())
            else {
                // Main-comment page failed: harvest already-completed sub-replies, abort pending ones,
                // and return CrawlError carrying all partial records collected so far.
                while let Some(joined) = join_set.try_join_next() {
                    handle_reply_join_result(
                        joined,
                        &self.cancel,
                        &mut reply_batches,
                        &mut warnings,
                    );
                }
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                let partial = assemble_comments(all_roots, reply_batches);
                return Err(CrawlError::new(
                    format!(
                        "第 {page} 页评论获取失败，已保留 {} 条，结果不完整",
                        partial.len()
                    ),
                    partial,
                ));
            };

            let replies = match data.get("replies").and_then(Value::as_array) {
                Some(arr) if !arr.is_empty() => arr,
                _ => {
                    self.log(&format!("第 {page} 页评论为空"));
                    break;
                }
            };

            // Deduplicate check against previously seen root comment IDs.
            let current_page_ids: HashSet<i64> = replies
                .iter()
                .filter_map(|r| json_opt_i64(r.get("rpid")).filter(|&id| id != 0))
                .collect();
            if current_page_ids.is_subset(&seen_comment_ids) {
                self.log("检测到重复数据，已到达最后一页");
                break;
            }

            self.log(&format!("第 {page} 页获取到 {} 条评论", replies.len()));

            let mut page_reply_tasks: Vec<(usize, i64)> = Vec::new();
            let mut inline_reused_threads: usize = 0;

            for reply in replies {
                if self.cancel.is_cancelled() {
                    break;
                }
                let rpid = json_opt_i64(reply.get("rpid")).unwrap_or(0);
                if rpid != 0 && seen_comment_ids.contains(&rpid) {
                    continue;
                }
                if rpid != 0 {
                    seen_comment_ids.insert(rpid);
                }
                all_roots.push(process_comment(reply, oid, false, None));

                if include_replies {
                    let rcount = json_opt_i64(reply.get("rcount")).unwrap_or(0);
                    if rcount > 0 && rpid != 0 {
                        let seq = next_reply_seq;
                        next_reply_seq += 1;
                        if let Some(inline) =
                            extract_complete_inline_replies(reply, oid, rpid, rcount)
                        {
                            reply_batches.push((seq, inline));
                            inline_reused_threads += 1;
                        } else {
                            page_reply_tasks.push((seq, rpid));
                        }
                    }
                }
            }

            if inline_reused_threads > 0 {
                self.log(&format!(
                    "  第 {page} 页复用 {inline_reused_threads} 条评论的内联回复"
                ));
            }

            if !page_reply_tasks.is_empty() && !self.cancel.is_cancelled() {
                self.log(&format!(
                    "  并发爬取 {} 条评论的回复 (workers={})...",
                    page_reply_tasks.len(),
                    self.max_reply_workers
                ));
                for (seq, root_rpid) in page_reply_tasks {
                    // Apply backpressure if too many sub-reply tasks are already queued.
                    while join_set.len() >= max_in_flight && !self.cancel.is_cancelled() {
                        tokio::select! {
                            biased;
                            _ = self.cancel.cancelled() => break,
                            maybe = join_set.join_next() => {
                                if let Some(joined) = maybe {
                                    handle_reply_join_result(
                                        joined,
                                        &self.cancel,
                                        &mut reply_batches,
                                        &mut warnings,
                                    );
                                }
                            }
                        }
                    }
                    if self.cancel.is_cancelled() {
                        break;
                    }

                    let api = self.api.clone();
                    let sem = semaphore.clone();
                    let cancel = self.cancel.clone();
                    join_set.spawn(async move {
                        let _permit = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return (seq, Ok(Vec::new())),
                            acquired = sem.acquire_owned() => match acquired {
                                Ok(p) => p,
                                Err(_) => return (seq, Ok(Vec::new())),
                            }
                        };
                        let res = crawl_single_reply(&api, oid, root_rpid, type_id, &cancel).await;
                        (seq, res)
                    });
                }
            }

            // Cursor pagination advance
            let cursor = data.get("cursor").and_then(Value::as_object);
            let is_end = cursor
                .and_then(|c| c.get("is_end"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            next_page = cursor
                .and_then(|c| json_opt_i64(c.get("next")))
                .unwrap_or(0);

            if !is_end && !replies.is_empty() && next_page > 0 {
                page += 1;
            } else {
                self.log("已到达最后一页");
                break;
            }
        }

        // Drain all pipelined sub-reply tasks (respecting cancellation immediately).
        while !join_set.is_empty() {
            if self.cancel.is_cancelled() {
                while let Some(joined) = join_set.try_join_next() {
                    handle_reply_join_result(
                        joined,
                        &self.cancel,
                        &mut reply_batches,
                        &mut warnings,
                    );
                }
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                break;
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    while let Some(joined) = join_set.try_join_next() {
                        handle_reply_join_result(
                            joined,
                            &self.cancel,
                            &mut reply_batches,
                            &mut warnings,
                        );
                    }
                    join_set.abort_all();
                    while join_set.join_next().await.is_some() {}
                    break;
                }
                maybe = join_set.join_next() => {
                    if let Some(joined) = maybe {
                        handle_reply_join_result(
                            joined,
                            &self.cancel,
                            &mut reply_batches,
                            &mut warnings,
                        );
                    }
                }
            }
        }

        if self.cancel.is_cancelled() {
            warnings.clear();
        }

        if !warnings.is_empty() {
            self.log(&format!(
                "  {} 条评论的回复未能获取，其余结果继续保留",
                warnings.len()
            ));
            if let Ok(mut guard) = self.reply_warnings.lock() {
                *guard = warnings;
            }
        }

        let main_count = all_roots.len();
        let all_comments = assemble_comments(all_roots, reply_batches);
        let total_replies = all_comments.len().saturating_sub(main_count);

        self.log(&format!(
            "爬取完成！共获取 {} 条评论（主评论: {}, 回复: {}）",
            all_comments.len(),
            main_count,
            total_replies
        ));
        Ok(all_comments)
    }
}

fn handle_reply_join_result(
    joined: Result<ReplyTaskOutput, tokio::task::JoinError>,
    cancel: &CancelToken,
    reply_batches: &mut Vec<(usize, Vec<Comment>)>,
    warnings: &mut Vec<String>,
) {
    match joined {
        Ok((seq, Ok(replies))) => {
            if !replies.is_empty() {
                reply_batches.push((seq, replies));
            }
        }
        Ok((seq, Err(err))) => {
            if !err.records.is_empty() {
                reply_batches.push((seq, err.records));
            }
            if !cancel.is_cancelled() {
                warnings.push(err.message);
            }
        }
        Err(join_err) => {
            if !join_err.is_cancelled() && !cancel.is_cancelled() {
                warnings.push(format!("子评论工作任务异常: {join_err}"));
            }
        }
    }
}

fn assemble_comments(
    mut all_roots: Vec<Comment>,
    mut reply_batches: Vec<(usize, Vec<Comment>)>,
) -> Vec<Comment> {
    reply_batches.sort_by_key(|(seq, _)| *seq);
    let extra: usize = reply_batches.iter().map(|(_, list)| list.len()).sum();
    all_roots.reserve(extra);
    for (_, batch) in reply_batches {
        all_roots.extend(batch);
    }
    all_roots
}

/// Check if a root comment's inline `reply["replies"]` array already contains all `rcount`
/// sub-replies with the expected fields, allowing us to skip `get_replies` HTTP requests.
pub fn extract_complete_inline_replies(
    root_reply: &Value,
    oid: i64,
    root_rpid: i64,
    rcount: i64,
) -> Option<Vec<Comment>> {
    if rcount <= 0 {
        return None;
    }
    let expected = usize::try_from(rcount).ok()?;
    let inline = root_reply.get("replies").and_then(Value::as_array)?;
    if inline.len() < expected {
        return None;
    }

    let mut seen = HashSet::with_capacity(inline.len());
    let mut processed = Vec::with_capacity(inline.len());

    for item in inline {
        if !item.is_object() {
            return None;
        }
        let rpid = json_opt_i64(item.get("rpid")).filter(|&id| id > 0)?;
        // Verify expected nested fields are present so we never accept stripped preview stubs.
        let has_message = item
            .get("content")
            .and_then(|c| c.get("message"))
            .and_then(Value::as_str)
            .is_some();
        let has_uname = item
            .get("member")
            .and_then(|m| m.get("uname"))
            .and_then(Value::as_str)
            .is_some();
        if !has_message || !has_uname {
            return None;
        }
        if seen.insert(rpid) {
            processed.push(process_comment(item, oid, true, Some(root_rpid)));
        }
    }

    if processed.len() >= expected {
        Some(processed)
    } else {
        None
    }
}

/// Paginate `x/v2/reply/reply` for a single root comment until exhausted.
async fn crawl_single_reply(
    api: &BilibiliApi,
    oid: i64,
    root: i64,
    type_id: i64,
    cancel: &CancelToken,
) -> Result<Vec<Comment>, CrawlError<Comment>> {
    let mut replies: Vec<Comment> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut page: usize = 1;

    while !cancel.is_cancelled() {
        let reply_data = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(replies),
            res = api.get_replies(oid, root, page, type_id) => res,
        };

        if cancel.is_cancelled() {
            return Ok(replies);
        }

        let Some(data) = reply_data
            .as_ref()
            .and_then(|v| v.get("data"))
            .filter(|d| d.is_object())
        else {
            return Err(CrawlError::new(
                format!("评论 {root} 的第 {page} 页回复获取失败"),
                replies,
            ));
        };

        let reply_list = data
            .get("replies")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut fresh_count = 0usize;
        for reply in reply_list {
            let rpid = json_opt_i64(reply.get("rpid")).unwrap_or(0);
            if rpid != 0 && seen.contains(&rpid) {
                continue;
            }
            if rpid != 0 {
                seen.insert(rpid);
            }
            replies.push(process_comment(reply, oid, true, Some(root)));
            fresh_count += 1;
        }

        // An empty page or one containing only repeats ends the thread regardless of paging metadata.
        if fresh_count == 0 {
            break;
        }

        if reply_thread_finished(data, page) {
            break;
        }

        page += 1;
    }

    Ok(replies)
}

/// Decide whether a reply thread has more pages using `page: {num, size, count}` first, then `cursor.is_end`.
pub fn reply_thread_finished(data: &Value, page: usize) -> bool {
    if let Some(info) = data.get("page").and_then(Value::as_object) {
        if let (Some(count), Some(size)) = (
            json_opt_i64(info.get("count")),
            json_opt_i64(info.get("size")),
        ) {
            if count >= 0 && size > 0 {
                return (page as i64).saturating_mul(size) >= count;
            }
        }
    }
    if let Some(cursor) = data.get("cursor").and_then(Value::as_object) {
        if let Some(is_end) = cursor.get("is_end").and_then(Value::as_bool) {
            return is_end;
        }
    }
    false
}

/// Normalize a raw Bilibili comment JSON object into [`Comment`].
pub fn process_comment(
    reply: &Value,
    oid: i64,
    is_reply: bool,
    root_id: Option<i64>,
) -> Comment {
    let member = reply.get("member");
    let content = reply.get("content");
    let rpid = json_opt_i64(reply.get("rpid")).unwrap_or(0);
    let ctime = json_opt_i64(reply.get("ctime")).unwrap_or(0);

    let user_id = member.and_then(|m| m.get("mid")).and_then(|v| match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });

    let username = member
        .and_then(|m| m.get("uname"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let user_level = member
        .and_then(|m| m.get("level_info"))
        .and_then(|li| json_opt_i64(li.get("current_level")))
        .unwrap_or(0);

    let message = content
        .and_then(|c| c.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    Comment {
        comment_id: rpid,
        root_id: root_id.unwrap_or(rpid),
        parent_id: json_opt_i64(reply.get("parent")),
        is_reply,
        video_oid: oid,
        user_id,
        username,
        user_level,
        content: message,
        like_count: json_opt_i64(reply.get("like")).unwrap_or(0),
        reply_count: json_opt_i64(reply.get("rcount")).unwrap_or(0),
        ctime,
        ctime_text: timestamp_to_str(ctime),
        ip_location: extract_ip_location(reply),
    }
}

/// Strip common IP location prefixes (`IP属地：`, `属地：`, `来自：`) and whitespace.
pub fn normalize_ip_location(raw: Option<&str>) -> String {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    RE_IP_PREFIX.replace(trimmed, "").trim().to_string()
}

/// Extract and strip prefix (`IP属地：`, `属地：`, `来自：`) from `reply_control.location`.
pub fn extract_ip_location(reply: &Value) -> String {
    let raw = reply
        .get("reply_control")
        .and_then(|rc| rc.get("location"))
        .and_then(Value::as_str);
    normalize_ip_location(raw)
}

/// Format a Unix timestamp into local `YYYY-MM-DD HH:MM:SS` (empty string for `<= 0`).
pub fn timestamp_to_str(timestamp: i64) -> String {
    if timestamp <= 0 {
        return String::new();
    }
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

pub(crate) fn json_opt_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let trimmed = s.trim();
            trimmed
                .parse::<i64>()
                .ok()
                .or_else(|| trimmed.parse::<f64>().ok().map(|f| f as i64))
        }
        _ => None,
    }
}
