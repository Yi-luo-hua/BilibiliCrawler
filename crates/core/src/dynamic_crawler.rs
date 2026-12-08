//! Async Bilibili user space dynamic & following feed crawler with bounded OPUS enrichment.

use crate::api::BilibiliApi;
use crate::comment_crawler::{json_opt_i64, timestamp_to_str, CancelToken, ProgressCallback};
use crate::config::MAX_REPLY_WORKERS;
use crate::models::{CrawlError, Dynamic};
use chrono::{Local, TimeZone};
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

static RE_INITIAL_STATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"window\.__INITIAL_STATE__\s*=\s*").unwrap());
static RE_IMG_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://\S+?\.(?:jpg|jpeg|png|webp|gif)(?:\?\S*)?").unwrap()
});

fn ts_range_str(ts: i64) -> String {
    if ts > 0 {
        Local
            .timestamp_opt(ts, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "不限".to_string())
    } else {
        "不限".to_string()
    }
}

/// Async Bilibili dynamic crawler supporting user space feeds, following feeds,
/// time/keyword filters, and bounded concurrent OPUS HTML fallback enrichment.
pub struct DynamicCrawler {
    api: BilibiliApi,
    progress_callback: ProgressCallback,
    cancel: CancelToken,
    external_cancel: bool,
    max_workers: usize,
}

impl DynamicCrawler {
    pub fn new(api: BilibiliApi) -> Self {
        Self {
            api,
            progress_callback: Arc::new(|_| {}),
            cancel: CancelToken::new(),
            external_cancel: false,
            max_workers: MAX_REPLY_WORKERS,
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

    pub fn with_max_workers(mut self, workers: usize) -> Self {
        self.max_workers = workers.max(1);
        self
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub fn stop(&self) {
        self.cancel.cancel();
        self.log("正在停止动态爬取...");
    }

    fn log(&self, message: &str) {
        log::info!("{message}");
        (self.progress_callback)(message);
    }

    /// Crawl a user's space dynamics feed.
    pub async fn crawl_dynamics(
        &self,
        host_mid: i64,
        keyword: &str,
        max_pages: usize,
        start_time: i64,
        end_time: i64,
    ) -> Result<Vec<Dynamic>, CrawlError<Dynamic>> {
        self.crawl_feed(
            FeedSource::UserSpace(host_mid),
            &format!("开始爬取用户 {host_mid} 的空间动态..."),
            "获取用户动态失败，请检查网络、登录状态或风控日志",
            keyword,
            max_pages,
            start_time,
            end_time,
        )
        .await
    }

    /// Crawl the authenticated user's following feed (requires a logged-in Cookie).
    pub async fn crawl_following_feed(
        &self,
        keyword: &str,
        max_pages: usize,
        start_time: i64,
        end_time: i64,
    ) -> Result<Vec<Dynamic>, CrawlError<Dynamic>> {
        self.crawl_feed(
            FeedSource::Following,
            "开始爬取关注页动态流...",
            "获取关注动态失败，请检查网络、登录状态或风控日志",
            keyword,
            max_pages,
            start_time,
            end_time,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn crawl_feed(
        &self,
        source: FeedSource,
        start_message: &str,
        failure_message: &str,
        keyword: &str,
        max_pages: usize,
        start_time: i64,
        end_time: i64,
    ) -> Result<Vec<Dynamic>, CrawlError<Dynamic>> {
        if !self.external_cancel {
            self.cancel.reset();
        }
        let start_time = start_time.max(0);
        let end_time = end_time.max(0);

        let mut all_dynamics: Vec<Dynamic> = Vec::new();
        let mut page: usize = 1;
        let mut offset = String::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        self.log(start_message);
        if !keyword.is_empty() {
            self.log(&format!("关键词过滤: {keyword}"));
        }
        if start_time > 0 || end_time > 0 {
            self.log(&format!(
                "时间范围: {} ~ {}",
                ts_range_str(start_time),
                ts_range_str(end_time)
            ));
        }

        while page <= max_pages && !self.cancel.is_cancelled() {
            self.log(&format!("正在爬取第 {page} 页动态..."));

            let response = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break,
                res = async {
                    match source {
                        FeedSource::UserSpace(mid) => self.api.get_user_dynamics(mid, &offset).await,
                        FeedSource::Following => self.api.get_following_feed(&offset).await,
                    }
                } => res,
            };

            if self.cancel.is_cancelled() {
                break;
            }

            let Some(data) = response
                .as_ref()
                .and_then(|v| v.get("data"))
                .filter(|d| d.is_object())
            else {
                let partial = self
                    .enrich_and_filter(all_dynamics, keyword, start_time, end_time)
                    .await;
                return Err(CrawlError::new(
                    format!(
                        "{failure_message}（第 {page} 页）；已保留 {} 条，结果不完整",
                        partial.len()
                    ),
                    partial,
                ));
            };

            let items = match data.get("items").and_then(Value::as_array) {
                Some(arr) if !arr.is_empty() => arr,
                _ => {
                    self.log("动态列表为空");
                    break;
                }
            };

            let new_items: Vec<&Value> = items
                .iter()
                .filter(|it| {
                    let id = it
                        .get("id_str")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    !seen_ids.contains(id)
                })
                .collect();

            if new_items.is_empty() {
                self.log("检测到重复数据，停止");
                break;
            }

            for it in items {
                if let Some(id) = it.get("id_str").and_then(Value::as_str) {
                    seen_ids.insert(id.to_string());
                }
            }

            let max_ts_seen = new_items
                .iter()
                .filter_map(|it| {
                    let ts = json_opt_i64(
                        it.get("modules")
                            .and_then(|m| m.get("module_author"))
                            .and_then(|a| a.get("pub_ts")),
                    )
                    .unwrap_or(0);
                    if ts > 0 { Some(ts) } else { None }
                })
                .max()
                .unwrap_or(0);

            let before = all_dynamics.len();
            for item in &new_items {
                if self.cancel.is_cancelled() {
                    break;
                }
                if let Some(dynamic) = process_dynamic(item) {
                    all_dynamics.push(dynamic);
                }
            }

            self.log(&format!(
                "第 {page} 页: 获取 {} 条，新增 {} 条",
                new_items.len(),
                all_dynamics.len() - before
            ));

            // Stop early only when every item on this page is older than start_time.
            if start_time > 0 && max_ts_seen > 0 && max_ts_seen < start_time {
                self.log("已到达指定时间范围起点，停止翻页");
                break;
            }

            let has_more = data
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            offset = data
                .get("offset")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();

            if has_more && !offset.is_empty() {
                page += 1;
            } else {
                self.log("已到达最后一页");
                break;
            }
        }

        self.log(&format!("爬取完成！共获取 {} 条动态", all_dynamics.len()));
        let filtered = self
            .enrich_and_filter(all_dynamics, keyword, start_time, end_time)
            .await;
        Ok(filtered)
    }

    async fn enrich_and_filter(
        &self,
        mut dynamics: Vec<Dynamic>,
        keyword: &str,
        start_time: i64,
        end_time: i64,
    ) -> Vec<Dynamic> {
        // 1. Time filter
        if start_time > 0 || end_time > 0 {
            dynamics.retain(|d| {
                if start_time > 0 && d.timestamp < start_time {
                    return false;
                }
                if end_time > 0 && d.timestamp > end_time {
                    return false;
                }
                true
            });
            self.log(&format!("时间过滤后剩余 {} 条", dynamics.len()));
        }

        // 2. Identify dynamics needing OPUS HTML text enrichment
        let empty_ids: Vec<String> = dynamics
            .iter()
            .filter(|d| {
                d.content.is_empty()
                    || d.content == "[无文字内容]"
                    || d.content.starts_with("[图片动态")
            })
            .map(|d| d.dynamic_id.clone())
            .filter(|id| !id.is_empty())
            .collect();

        if !empty_ids.is_empty() && !self.cancel.is_cancelled() {
            self.log(&format!("正在补齐 {} 条动态的文字内容...", empty_ids.len()));
            let enriched = self.enrich_from_opus(&empty_ids).await;
            for d in &mut dynamics {
                if let Some(text) = enriched.get(&d.dynamic_id) {
                    let mut final_text = text.clone();
                    if d.content.starts_with("[图片动态") {
                        let img_urls: Vec<&str> = RE_IMG_URL
                            .find_iter(&d.content)
                            .map(|m| m.as_str())
                            .collect();
                        if !img_urls.is_empty() {
                            final_text.push('\n');
                            final_text.push_str(&img_urls.join(" "));
                        }
                    }
                    d.content = final_text;
                }
            }
        }

        // 3. Keyword filter (case-insensitive)
        if !keyword.is_empty() {
            let kw = keyword.to_lowercase();
            dynamics.retain(|d| d.content.to_lowercase().contains(&kw));
            self.log(&format!("关键词过滤后剩余 {} 条", dynamics.len()));
        }

        dynamics
    }

    async fn enrich_from_opus(&self, dy_ids: &[String]) -> HashMap<String, String> {
        let semaphore = Arc::new(Semaphore::new(self.max_workers));
        let mut join_set: JoinSet<(String, String)> = JoinSet::new();

        for dy_id in dy_ids {
            let api = self.api.clone();
            let sem = semaphore.clone();
            let cancel = self.cancel.clone();
            let id = dy_id.clone();
            join_set.spawn(async move {
                let _permit = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return (id, String::new()),
                    acquired = sem.acquire_owned() => match acquired {
                        Ok(p) => p,
                        Err(_) => return (id, String::new()),
                    }
                };
                let html = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return (id, String::new()),
                    res = api.get_opus_html(&id) => res,
                };
                let text = html
                    .as_deref()
                    .and_then(extract_opus_text_from_html)
                    .unwrap_or_default();
                (id, text)
            });
        }

        let mut result = HashMap::new();
        let mut completed: usize = 0;
        let total = dy_ids.len();

        while !join_set.is_empty() {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    join_set.abort_all();
                    while join_set.join_next().await.is_some() {}
                    break;
                }
                maybe = join_set.join_next() => {
                    if let Some(Ok((dy_id, text))) = maybe {
                        if !text.is_empty() {
                            result.insert(dy_id, text);
                        }
                        completed += 1;
                        if completed.is_multiple_of(50) {
                            self.log(&format!("  文字补齐进度: {completed}/{total}"));
                        }
                    }
                }
            }
        }

        if !result.is_empty() {
            self.log(&format!("成功补齐 {} 条动态文字", result.len()));
        } else {
            self.log("未补齐到新的动态文字，可能为纯图片、转发内容或页面限制");
        }
        result
    }
}

#[derive(Clone, Copy)]
enum FeedSource {
    UserSpace(i64),
    Following,
}

/// Extract the JSON object assigned to `window.__INITIAL_STATE__ = {...}` in OPUS HTML.
pub fn extract_initial_state(html: &str) -> Option<Value> {
    let m = RE_INITIAL_STATE.find(html)?;
    let payload = html[m.end()..].trim_start();
    if !payload.starts_with('{') {
        return None;
    }
    let mut stream = serde_json::Deserializer::from_str(payload).into_iter::<Value>();
    match stream.next() {
        Some(Ok(val @ Value::Object(_))) => Some(val),
        _ => None,
    }
}

/// Extract concatenated paragraph text from OPUS HTML's `window.__INITIAL_STATE__`.
pub fn extract_opus_text_from_html(html: &str) -> Option<String> {
    let state = extract_initial_state(html)?;
    let modules = state
        .get("detail")
        .and_then(|d| d.get("modules"))
        .and_then(Value::as_array)?;

    let mut words = String::new();
    for module in modules {
        let Some(paragraphs) = module
            .get("module_content")
            .and_then(|mc| mc.get("paragraphs"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for paragraph in paragraphs {
            let Some(text_raw) = paragraph.get("text") else {
                continue;
            };
            let owned_parsed: Value;
            let text_obj = match text_raw {
                Value::String(s) => match serde_json::from_str::<Value>(s) {
                    Ok(v) => {
                        owned_parsed = v;
                        &owned_parsed
                    }
                    Err(_) => continue,
                },
                other => other,
            };
            let Some(nodes) = text_obj.get("nodes").and_then(Value::as_array) else {
                continue;
            };
            for node in nodes {
                match node.get("type").and_then(Value::as_str) {
                    Some("TEXT_NODE_TYPE_WORD") => {
                        if let Some(w) = node
                            .get("word")
                            .and_then(|w| w.get("words"))
                            .and_then(Value::as_str)
                        {
                            words.push_str(w);
                        }
                    }
                    Some("TEXT_NODE_TYPE_RICH") => {
                        if let Some(t) = node
                            .get("rich")
                            .and_then(|r| r.get("text"))
                            .and_then(Value::as_str)
                        {
                            words.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if words.is_empty() {
        None
    } else {
        Some(words)
    }
}

fn extract_stat_count(val: Option<&Value>) -> i64 {
    match val {
        Some(Value::Object(map)) => json_opt_i64(map.get("count")).unwrap_or(0),
        other => json_opt_i64(other).unwrap_or(0),
    }
}

/// Normalize a raw Bilibili dynamic feed item JSON object into [`Dynamic`].
pub fn process_dynamic(item: &Value) -> Option<Dynamic> {
    if !item.is_object() {
        return None;
    }
    let id_str = item
        .get("id_str")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let dynamic_type = item
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let modules = item.get("modules");

    let mut content = String::new();
    let mod_dyn = modules.and_then(|m| m.get("module_dynamic"));
    if let Some(text) = mod_dyn
        .and_then(|md| md.get("desc"))
        .and_then(|d| d.get("text"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        content = text.to_string();
    }

    if content.is_empty() {
        if let Some(major) = mod_dyn.and_then(|md| md.get("major")) {
            if let Some(title) = major
                .get("archive")
                .and_then(|a| a.get("title"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                content = title.to_string();
            }
            if content.is_empty() {
                if let Some(text) = major
                    .get("opus")
                    .and_then(|o| o.get("summary"))
                    .and_then(|s| s.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    content = text.to_string();
                }
            }
            if content.is_empty() {
                if let Some(title) = major
                    .get("article")
                    .and_then(|a| a.get("title"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    content = title.to_string();
                }
            }
            if content.is_empty() {
                if let Some(live_rcmd) = major.get("live_rcmd") {
                    let parsed_owned: Option<Value> = match live_rcmd.get("content") {
                        Some(Value::String(raw)) => serde_json::from_str(raw).ok(),
                        Some(v @ Value::Object(_)) => Some(v.clone()),
                        _ => None,
                    };
                    if let Some(live_info) =
                        parsed_owned.as_ref().and_then(|v| v.get("live_play_info"))
                    {
                        let title = live_info
                            .get("title")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                live_info
                                    .get("live_title")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                            })
                            .or_else(|| {
                                live_info
                                    .get("area_name")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                            });
                        if let Some(t) = title {
                            content = t.to_string();
                        }
                    }
                }
            }
            if content.is_empty() {
                if let Some(draw_items) = major
                    .get("draw")
                    .and_then(|d| d.get("items"))
                    .and_then(Value::as_array)
                    .filter(|arr| !arr.is_empty())
                {
                    let mut urls = Vec::new();
                    for img in draw_items {
                        let url = img
                            .get("src")
                            .or_else(|| img.get("url"))
                            .or_else(|| img.get("img_src"))
                            .or_else(|| img.get("picture"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !url.is_empty() {
                            urls.push(url);
                        }
                    }
                    content = if urls.is_empty() {
                        format!("[图片动态×{}]", urls.len())
                    } else {
                        format!("[图片动态×{}] {}", urls.len(), urls.join(" "))
                    };
                }
            }
        }
    }

    if content.is_empty() {
        content = "[无文字内容]".to_string();
    }

    let author = modules.and_then(|m| m.get("module_author"));
    let pub_ts = json_opt_i64(author.and_then(|a| a.get("pub_ts"))).unwrap_or(0);
    let username = author
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let stat = modules.and_then(|m| m.get("module_stat"));

    Some(Dynamic {
        dynamic_id: id_str,
        dynamic_type,
        content,
        username,
        timestamp: pub_ts,
        publish_time: timestamp_to_str(pub_ts),
        like_count: extract_stat_count(stat.and_then(|s| s.get("like"))),
        comment_count: extract_stat_count(stat.and_then(|s| s.get("comment"))),
        forward_count: extract_stat_count(stat.and_then(|s| s.get("forward"))),
    })
}
