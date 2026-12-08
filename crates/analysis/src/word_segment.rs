//! Chinese word segmentation with optional `jieba-rs` (default feature) and regex fallback.
//!
//! Full parity with `LLMAnalysisProcessor._build_word_counts`,
//! `_build_word_counts_by_regex`, and `_clean_word_token`.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::prompt::OrderedCounter;
use crate::types::{AnalysisRecord, ChartDatum};

const STOPWORDS_RAW: &str = include_str!("../resources/stopwords.txt");

/// Embedded stopword set loaded from `resources/stopwords.txt`.
pub fn stopwords() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        STOPWORDS_RAW
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect()
    })
}

fn non_word_only_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\W_]+$").expect("valid non-word regex"))
}

fn digits_only_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+$").expect("valid digits regex"))
}

fn cjk_only_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\u{4e00}-\u{9fff}]+$").expect("valid cjk regex"))
}

fn mixed_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[a-z0-9\u{4e00}-\u{9fff}][a-z0-9\u{4e00}-\u{9fff}_+-]{1,24}$")
            .expect("valid mixed token regex")
    })
}

fn ascii_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9_+-]{1,24}$").expect("valid ascii token regex"))
}

fn chunk_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[\u{4e00}-\u{9fff}]{2,12}|[A-Za-z0-9][A-Za-z0-9_+-]{1,24}")
            .expect("valid chunk regex")
    })
}

fn cjk_chunk_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\u{4e00}-\u{9fff}]{2,12}$").expect("valid cjk chunk regex"))
}

#[cfg(feature = "jieba")]
fn shared_jieba() -> &'static jieba_rs::Jieba {
    static JIEBA: OnceLock<jieba_rs::Jieba> = OnceLock::new();
    JIEBA.get_or_init(jieba_rs::Jieba::new)
}

/// Clean and validate one candidate token matching `_clean_word_token`.
pub fn clean_word_token(token: &str) -> Option<String> {
    let text = token.trim().to_lowercase();
    if text.is_empty() || stopwords().contains(text.as_str()) {
        return None;
    }
    if text.chars().count() < 2 {
        return None;
    }
    if non_word_only_regex().is_match(&text) || digits_only_regex().is_match(&text) {
        return None;
    }
    if cjk_only_regex().is_match(&text)
        || mixed_token_regex().is_match(&text)
        || ascii_token_regex().is_match(&text)
    {
        Some(text)
    } else {
        None
    }
}

/// Build word frequency counts using the pure-regex n-gram fallback
/// matching `LLMAnalysisProcessor._build_word_counts_by_regex`.
pub fn build_word_counts_by_regex<S: AsRef<str>>(texts: &[S]) -> Vec<ChartDatum> {
    let mut counter = OrderedCounter::default();
    let stops = stopwords();

    for content in texts {
        for m in chunk_regex().find_iter(content.as_ref()) {
            let chunk = m.as_str();
            if stops.contains(chunk) {
                continue;
            }
            if cjk_chunk_regex().is_match(chunk) {
                let chars: Vec<char> = chunk.chars().collect();
                if chars.len() <= 4 {
                    if let Some(clean) = clean_word_token(chunk) {
                        counter.inc(clean);
                    }
                } else {
                    for window in chars.windows(2) {
                        let candidate: String = window.iter().collect();
                        if let Some(clean) = clean_word_token(&candidate) {
                            counter.inc(clean);
                        }
                    }
                    for window in chars.windows(3) {
                        let candidate: String = window.iter().collect();
                        if let Some(clean) = clean_word_token(&candidate) {
                            counter.inc(clean);
                        }
                    }
                }
            } else if let Some(clean) = clean_word_token(&chunk.to_lowercase()) {
                counter.inc(clean);
            }
        }
    }

    counter.into_most_common_items()
}

/// Build word frequency counts using `jieba-rs` when the `jieba` feature is enabled,
/// otherwise falling back to `build_word_counts_by_regex`.
pub fn build_word_counts_from_texts<S: AsRef<str>>(texts: &[S]) -> Vec<ChartDatum> {
    #[cfg(feature = "jieba")]
    {
        let mut counter = OrderedCounter::default();
        let joined = texts
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>()
            .join("\n")
            .replace('\u{3000}', " ");
        let jieba = shared_jieba();
        for token in jieba.cut(&joined, true) {
            if let Some(clean) = clean_word_token(token) {
                counter.inc(clean);
            }
        }
        counter.into_most_common_items()
    }

    #[cfg(not(feature = "jieba"))]
    {
        build_word_counts_by_regex(texts)
    }
}

/// Build word frequency counts from normalized `AnalysisRecord`s.
pub fn build_word_counts(records: &[AnalysisRecord]) -> Vec<ChartDatum> {
    let texts: Vec<&str> = records.iter().map(|r| r.content.as_str()).collect();
    build_word_counts_from_texts(&texts)
}
