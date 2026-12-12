//! Markdown opinion analysis report builder.
//!
//! Full parity with `LLMAnalysisProcessor._build_markdown_report`.

use std::collections::HashMap;

use crate::prompt::{normalize_chart_keys_for, normalize_custom_modules};
use crate::types::{
    AnalysisPlatform, AnalysisResult, ChartDatum, QuoteSourceRecord, ReportContext,
};

fn resolve_report_platform(
    result: &AnalysisResult,
    context: Option<&ReportContext>,
) -> AnalysisPlatform {
    if result.meta.platform == AnalysisPlatform::Douyin
        || context.map(|ctx| ctx.platform) == Some(AnalysisPlatform::Douyin)
    {
        AnalysisPlatform::Douyin
    } else {
        result.meta.platform
    }
}

/// Build the full Markdown report from an `AnalysisResult` and optional provenance/asset context.
pub fn build_markdown_report(result: &AnalysisResult, context: Option<&ReportContext>) -> String {
    let meta = &result.meta;
    let platform = resolve_report_platform(result, context);
    let custom_modules = normalize_custom_modules(&meta.custom_modules);
    let custom_titles: HashMap<String, String> = custom_modules
        .iter()
        .map(|item| (item.id.clone(), item.title.clone()))
        .collect();
    let custom_ids: Vec<String> = custom_modules.iter().map(|item| item.id.clone()).collect();
    let requested_keys = if meta.chart_keys.is_empty() {
        None
    } else {
        Some(meta.chart_keys.as_slice())
    };
    let source_opt = if meta.source.is_empty() {
        None
    } else {
        Some(meta.source.as_str())
    };
    let chart_keys = normalize_chart_keys_for(requested_keys, source_opt, platform, &custom_ids);

    let mut assets_by_key: HashMap<&str, &str> = HashMap::new();
    if let Some(ctx) = context {
        for asset in &ctx.chart_assets {
            if !asset.key.is_empty() && !asset.filename.is_empty() {
                assets_by_key.insert(asset.key.as_str(), asset.filename.as_str());
            }
        }
    }

    let asset_dir_name = context.map(|c| c.asset_dir_name.as_str()).unwrap_or("");
    let source_url = context.map(|c| c.source_url.as_str()).unwrap_or("");
    let source_title = context.map(|c| c.source_title.as_str()).unwrap_or("");
    let source_owner = context.map(|c| c.source_owner.as_str()).unwrap_or("");
    let source_pubdate = context.map(|c| c.source_pubdate.as_str()).unwrap_or("");
    let run_id = context.map(|c| c.run_id.as_str()).unwrap_or("");
    let records: &[QuoteSourceRecord] = context.map(|c| c.records.as_slice()).unwrap_or(&[]);

    let title = if !source_title.is_empty() {
        format!("舆论分析报告：{source_title}")
    } else {
        match platform {
            AnalysisPlatform::Bilibili => "Bilibili 舆论分析报告".to_string(),
            AnalysisPlatform::Douyin => "抖音舆论分析报告".to_string(),
        }
    };

    let ip_total = meta.ip_locations + meta.missing_ip_locations;
    let module_names: Vec<&str> = chart_keys
        .iter()
        .map(|key| {
            custom_titles
                .get(key)
                .map(String::as_str)
                .unwrap_or(key.as_str())
        })
        .collect();

    let mut lines: Vec<String> = vec![
        format!("# {title}"),
        String::new(),
        format!("- 生成时间：{}", meta.generated_at),
        format!("- 数据源：{}", meta.source),
        format!("- 分析策略：{}", meta.strategy),
        format!("- 模型：{}", meta.model),
        format!("- 分析样本：{} / {}", meta.analyzed_records, meta.total_records),
        format!("- IP 属地覆盖：{} / {}", meta.ip_locations, ip_total),
        format!("- 分析模块：{}", module_names.join("、")),
    ];

    if !run_id.is_empty() {
        lines.push(format!("- Run ID：{run_id}"));
    }
    if !source_url.is_empty() || !source_title.is_empty() {
        let suffix = if !source_url.is_empty() && !source_title.is_empty() {
            format!("（{source_title}）")
        } else {
            String::new()
        };
        let primary = if !source_url.is_empty() {
            source_url
        } else {
            source_title
        };
        lines.push(format!("- 数据来源：{primary}{suffix}"));
    }
    if !source_owner.is_empty() {
        let owner_label = match platform {
            AnalysisPlatform::Bilibili => "UP 主",
            AnalysisPlatform::Douyin => "作者",
        };
        lines.push(format!("- {owner_label}：{source_owner}"));
    }
    if !source_pubdate.is_empty() {
        lines.push(format!("- 发布时间：{source_pubdate}"));
    }

    lines.push(String::new());
    lines.push("## 总结".to_string());
    lines.push(result.summary.clone());

    let summary_points: Vec<&str> = result
        .summary_points
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !summary_points.is_empty() {
        lines.push(String::new());
        for point in summary_points {
            lines.push(format!("- {point}"));
        }
    }

    for key in &chart_keys {
        match key.as_str() {
            "sentiment_distribution" => {
                append_chart_section(&mut lines, "情绪分布", key, &assets_by_key, asset_dir_name);
                lines.extend(sentiment_lines(&result.sentiment_counts));
            }
            "topic_ranking" => {
                append_chart_section(&mut lines, "主题排行", key, &assets_by_key, asset_dir_name);
                lines.extend(items_lines(&result.topic_counts));
            }
            "time_trend" => {
                append_chart_section(&mut lines, "时间趋势", key, &assets_by_key, asset_dir_name);
                lines.extend(time_trend_lines(&result.time_series));
            }
            "level_distribution" => {
                append_chart_section(&mut lines, "等级分布", key, &assets_by_key, asset_dir_name);
                lines.extend(items_lines(&result.user_level_counts));
            }
            "region_map" => {
                append_chart_section(&mut lines, "地域分布", key, &assets_by_key, asset_dir_name);
                lines.push(String::new());
                lines.push("### 国内 / 地图数据".to_string());
                let domestic = items_lines(&result.region_counts);
                if domestic.is_empty() {
                    lines.push(no_region_line_for(result, platform));
                } else {
                    lines.extend(domestic);
                }
                lines.push(String::new());
                lines.push("### 海外 / 未知".to_string());
                let overseas = items_lines(&result.overseas_region_counts);
                if overseas.is_empty() {
                    lines.push("- 暂无".to_string());
                } else {
                    lines.extend(overseas);
                }
            }
            "word_cloud" => {
                append_chart_section(&mut lines, "词云图", key, &assets_by_key, asset_dir_name);
                lines.extend(items_lines(&result.word_counts));
            }
            "deep_analysis" => {
                lines.push(String::new());
                lines.push("## 舆论深入剖析".to_string());
                let sociology = if result.deep_analysis.sociology.is_empty() {
                    "暂无剖析"
                } else {
                    result.deep_analysis.sociology.as_str()
                };
                let psychology = if result.deep_analysis.psychology.is_empty() {
                    "暂无剖析"
                } else {
                    result.deep_analysis.psychology.as_str()
                };
                let philosophy = if result.deep_analysis.philosophy.is_empty() {
                    "暂无剖析"
                } else {
                    result.deep_analysis.philosophy.as_str()
                };
                lines.extend([
                    String::new(),
                    "### 社会学视角".to_string(),
                    sociology.to_string(),
                    String::new(),
                    "### 心理学视角".to_string(),
                    psychology.to_string(),
                    String::new(),
                    "### 哲学视角".to_string(),
                    philosophy.to_string(),
                ]);
            }
            other => {
                if let Some(custom_title) = custom_titles.get(other) {
                    let body = result
                        .custom_results
                        .get(other)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("暂无分析");
                    lines.push(String::new());
                    lines.push(format!("## {custom_title}"));
                    lines.push(body.to_string());
                }
            }
        }
    }

    lines.push(String::new());
    lines.push("## 关键洞察".to_string());
    for insight in &result.insights {
        lines.push(format!("- {insight}"));
    }

    lines.push(String::new());
    lines.push("## 风险点".to_string());
    if result.risk_points.is_empty() {
        lines.push("- 暂无明显风险点".to_string());
    } else {
        for risk in &result.risk_points {
            lines.push(format!("- {risk}"));
        }
    }

    lines.push(String::new());
    lines.push("## 代表性评论".to_string());
    for quote in &result.notable_quotes {
        let line = quote_line(quote, records);
        if !line.is_empty() {
            lines.push(line);
        }
    }

    format!("{}\n", lines.join("\n").trim())
}

fn append_chart_section(
    lines: &mut Vec<String>,
    title: &str,
    key: &str,
    assets_by_key: &HashMap<&str, &str>,
    asset_dir_name: &str,
) {
    lines.push(String::new());
    lines.push(format!("## {title}"));
    if let Some(&filename) = assets_by_key.get(key) {
        if !filename.is_empty() && !asset_dir_name.is_empty() {
            lines.push(String::new());
            lines.push(format!("![{title}]({asset_dir_name}/{filename})"));
            lines.push(String::new());
        }
    }
}

fn items_lines(items: &[ChartDatum]) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let val = item.value.or(item.count).unwrap_or(0);
            format!("- {}：{}", item.name, val)
        })
        .collect()
}

fn sentiment_lines(items: &[ChartDatum]) -> Vec<String> {
    let total: i64 = items.iter().map(|item| item.value.unwrap_or(0)).sum();
    items
        .iter()
        .map(|item| {
            let count = item.value.unwrap_or(0);
            let share = if total > 0 {
                format!("（{:.1}%）", (count as f64 / total as f64) * 100.0)
            } else {
                String::new()
            };
            format!("- {}：{}{}", item.name, count, share)
        })
        .collect()
}

fn time_trend_lines(items: &[ChartDatum]) -> Vec<String> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![
        String::new(),
        "| 时间 | 数量 | 点赞 |".to_string(),
        "| --- | --- | --- |".to_string(),
    ];
    for item in items {
        let count = item.count.unwrap_or(0);
        let likes = item.likes.unwrap_or(0);
        lines.push(format!("| {} | {} | {} |", item.name, count, likes));
    }
    lines
}

/// Explanation line rendered when domestic `region_counts` is empty.
pub fn no_region_line(result: &AnalysisResult) -> String {
    no_region_line_for(result, result.meta.platform)
}

/// Platform-aware explanation line rendered when domestic `region_counts` is empty.
pub fn no_region_line_for(result: &AnalysisResult, platform: AnalysisPlatform) -> String {
    let covered = if result.meta.ip_locations > 0 {
        result.meta.ip_locations
    } else {
        result.overview.ip_locations
    };
    if covered > 0 {
        "- 暂无（评论有属地，但没有可归类到国内省份的记录）".to_string()
    } else {
        match platform {
            AnalysisPlatform::Bilibili => "- 暂无：本次运行没有获取到任何评论 IP 属地（B 站只对已登录的请求返回属地，登录后重新爬取可获取）".to_string(),
            AnalysisPlatform::Douyin => "- 暂无：本次运行没有获取到任何评论 IP 属地（部分抖音评论或接口未返回属地信息）".to_string(),
        }
    }
}

/// Render one notable quote, attributed when its source record matches.
pub fn quote_line(quote: &str, records: &[QuoteSourceRecord]) -> String {
    let text = quote.trim();
    if text.is_empty() {
        return String::new();
    }
    for record in records {
        let content = record.content.trim();
        if content.is_empty() {
            continue;
        }
        let matches =
            content.contains(text) || (text.contains(content) && content.chars().count() >= 8);
        if !matches {
            continue;
        }
        let username = record.username.trim();
        let mut attribution: Vec<String> = Vec::new();
        if !username.is_empty() {
            attribution.push(username.to_string());
        }
        if record.like_count > 0 {
            attribution.push(format!("点赞 {}", record.like_count));
        }
        if !attribution.is_empty() {
            return format!("- 「{text}」—— {}", attribution.join("，"));
        }
    }
    format!("- {text}")
}
