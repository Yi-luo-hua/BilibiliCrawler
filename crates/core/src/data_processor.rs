//! Data cleaning, filtering, and statistics aggregation for comments and dynamics.

use crate::models::{Comment, CommentStats, Dynamic};

/// Filter criteria for [`DataProcessor::filter_comments`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommentFilter {
    pub min_likes: Option<i64>,
    pub min_level: Option<i64>,
    pub keyword: Option<String>,
}

/// Comment & dynamic cleaner, filter, and statistics calculator.
pub struct DataProcessor;

impl DataProcessor {
    /// Remove empty comments, normalize whitespace, and ensure default values are populated.
    pub fn clean_comments(comments: Vec<Comment>) -> Vec<Comment> {
        let mut cleaned = Vec::with_capacity(comments.len());
        for mut comment in comments {
            if comment.content.trim().is_empty() {
                continue;
            }
            comment.content = comment
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if comment.parent_id.is_none() {
                comment.parent_id = Some(0);
            }
            if comment.user_id.is_none() {
                comment.user_id = Some("0".to_string());
            }
            cleaned.push(comment);
        }
        cleaned
    }

    /// Filter comments by minimum likes, minimum user level, and case-insensitive keyword.
    pub fn filter_comments(comments: &[Comment], filter: &CommentFilter) -> Vec<Comment> {
        let keyword_lower = filter
            .keyword
            .as_deref()
            .filter(|k| !k.is_empty())
            .map(str::to_lowercase);

        comments
            .iter()
            .filter(|comment| {
                if let Some(min_likes) = filter.min_likes {
                    if comment.like_count < min_likes {
                        return false;
                    }
                }
                if let Some(min_level) = filter.min_level {
                    if comment.user_level < min_level {
                        return false;
                    }
                }
                if let Some(ref kw) = keyword_lower {
                    if !comment.content.to_lowercase().contains(kw) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    /// Filter dynamics by case-insensitive keyword substring.
    pub fn filter_dynamics(dynamics: &[Dynamic], keyword: &str) -> Vec<Dynamic> {
        if keyword.is_empty() {
            return dynamics.to_vec();
        }
        let kw = keyword.to_lowercase();
        dynamics
            .iter()
            .filter(|d| d.content.to_lowercase().contains(&kw))
            .cloned()
            .collect()
    }

    /// Compute summary statistics over crawled comments matching Python `DataProcessor.get_statistics`.
    pub fn get_statistics(comments: &[Comment]) -> CommentStats {
        if comments.is_empty() {
            return CommentStats::default();
        }

        let total = comments.len();
        let mut main_comments = 0usize;
        let mut replies = 0usize;
        let mut total_likes = 0i64;
        let mut total_replies = 0i64;
        let mut ip_locations = 0usize;

        for c in comments {
            if c.is_reply {
                replies += 1;
            } else {
                main_comments += 1;
                total_replies += c.reply_count;
            }
            total_likes += c.like_count;
            if !c.ip_location.trim().is_empty() {
                ip_locations += 1;
            }
        }

        let missing_ip_locations = total - ip_locations;
        let avg_likes = ((total_likes as f64 / total as f64) * 100.0).round() / 100.0;
        let ip_location_coverage =
            ((ip_locations as f64 / total as f64) * 10000.0).round() / 10000.0;

        CommentStats {
            total,
            main_comments,
            replies,
            total_likes,
            avg_likes,
            total_replies,
            ip_locations,
            missing_ip_locations,
            ip_location_coverage,
        }
    }
}
