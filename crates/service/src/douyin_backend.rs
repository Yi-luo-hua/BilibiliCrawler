//! Douyin comment crawler backend adapter implementing [`CommentCrawlerBackend`].

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use bilibili_crawler_core::comment_crawler::{
    CancelToken as CrawlCancelToken, ProgressCallback as CrawlProgressCallback,
};
use bilibili_crawler_core::douyin::{DouyinCommentCrawler, DouyinTransport};

use crate::service::{CommentCrawlerBackend, CrawlBackendOutput};

/// Adapter wrapping [`DouyinCommentCrawler`] over an arbitrary [`DouyinTransport`]
/// to satisfy [`CommentCrawlerBackend`].
pub struct DouyinCommentCrawlerBackend<T: DouyinTransport + Clone + Send + Sync + 'static> {
    transport: T,
    page_delay: Option<Duration>,
    max_reply_pages: Option<usize>,
    page_size: Option<usize>,
    max_reply_workers: Option<usize>,
}

impl<T: DouyinTransport + Clone + Send + Sync + 'static> DouyinCommentCrawlerBackend<T> {
    /// Create a backend using [`DouyinCommentCrawler`]'s default pacing and pagination settings.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            page_delay: None,
            max_reply_pages: None,
            page_size: None,
            max_reply_workers: None,
        }
    }

    /// Override inter-page pacing delay (e.g. `Duration::ZERO` in tests).
    pub fn with_page_delay(mut self, delay: Duration) -> Self {
        self.page_delay = Some(delay);
        self
    }

    /// Override maximum reply pages fetched per root comment.
    pub fn with_max_reply_pages(mut self, max_pages: usize) -> Self {
        self.max_reply_pages = Some(max_pages.max(1));
        self
    }

    /// Override per-page requested item count.
    pub fn with_page_size(mut self, count: usize) -> Self {
        self.page_size = Some(count.max(1));
        self
    }

    /// Override maximum concurrent sub-reply workers.
    pub fn with_max_reply_workers(mut self, workers: usize) -> Self {
        self.max_reply_workers = Some(workers.max(1));
        self
    }
}

impl<T: DouyinTransport + Clone + Send + Sync + 'static> CommentCrawlerBackend
    for DouyinCommentCrawlerBackend<T>
{
    fn crawl<'a>(
        &'a self,
        url: &'a str,
        include_replies: bool,
        max_pages: i64,
        _sort_mode: i64,
        progress: CrawlProgressCallback,
        cancel: CrawlCancelToken,
    ) -> Pin<Box<dyn Future<Output = CrawlBackendOutput> + Send + 'a>> {
        Box::pin(async move {
            let mut crawler = DouyinCommentCrawler::new(self.transport.clone())
                .with_progress_callback(move |msg| progress(msg))
                .with_cancel_token(cancel);
            if let Some(delay) = self.page_delay {
                crawler = crawler.with_page_delay(delay);
            }
            if let Some(max_reply_pages) = self.max_reply_pages {
                crawler = crawler.with_max_reply_pages(max_reply_pages);
            }
            if let Some(page_size) = self.page_size {
                crawler = crawler.with_page_size(page_size);
            }
            if let Some(workers) = self.max_reply_workers {
                crawler = crawler.with_max_reply_workers(workers);
            }

            let res = crawler.crawl_comments(url, include_replies, max_pages).await;
            let target_info = crawler.target_info();
            let reply_warnings = crawler.reply_warnings();
            match res {
                Ok(comments) => CrawlBackendOutput {
                    comments,
                    target_info,
                    reply_warnings,
                    error: None,
                },
                Err(err) => CrawlBackendOutput {
                    comments: err.records,
                    target_info,
                    reply_warnings,
                    error: Some(err.message),
                },
            }
        })
    }
}
