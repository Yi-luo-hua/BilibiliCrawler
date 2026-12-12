//! Recovery guidance shared by CLI and MCP adapters.

use bilibili_crawler_analysis::recovery::analysis_recovery_hint_with_command;
use bilibili_crawler_analysis::types::TaskSnapshot as AnalysisTaskSnapshot;
use bilibili_crawler_core::TaskSnapshot;

use crate::PROGRAM_NAME;

/// Build an actionable recovery hint when analysis failed after comments were saved.
pub fn analysis_recovery_hint(snapshot: &TaskSnapshot, cli: bool) -> String {
    let command = if cli {
        format!("{PROGRAM_NAME} analyze-run {}", snapshot.run_id)
    } else {
        format!("analyze_run(run_id=\"{}\")", snapshot.run_id)
    };
    let adapted = AnalysisTaskSnapshot {
        task_id: snapshot.task_id.clone(),
        run_id: snapshot.run_id.clone(),
        kind: snapshot.kind.as_str().to_string(),
        status: snapshot.status.as_str().to_string(),
        stage: snapshot.stage.clone(),
        percent: snapshot.percent,
        counts: snapshot.counts.clone(),
        summary: snapshot.summary.clone(),
        artifacts: snapshot.artifacts.clone(),
        warnings: snapshot.warnings.clone(),
        error: snapshot.error.clone(),
        error_code: snapshot.error_code.map(|c| c.as_str().to_string()),
    };
    analysis_recovery_hint_with_command(&adapted, &command)
}

#[cfg(test)]
mod tests {
    use super::analysis_recovery_hint;
    use bilibili_crawler_core::{ErrorCode, RunStatus, TaskKind, TaskSnapshot};
    use std::collections::BTreeMap;

    #[test]
    fn douyin_recovery_hint_contains_no_bilibili_cookie_advice() {
        let mut counts = BTreeMap::new();
        counts.insert("comments".to_string(), 12);
        let mut artifacts = BTreeMap::new();
        artifacts.insert("comments_json".to_string(), "comments.json".to_string());
        let mut snapshot = TaskSnapshot {
            task_id: "task-dy-1".to_string(),
            run_id: "20261212-120000-douyin01".to_string(),
            kind: TaskKind::CrawlAndAnalyze,
            status: RunStatus::Failed,
            stage: "分析失败".to_string(),
            percent: 70,
            counts,
            summary: String::new(),
            artifacts,
            warnings: vec!["本次评论的 IP 属地全部为空，地域分布将没有数据。".to_string()],
            error: Some("LLM timeout".to_string()),
            error_code: Some(ErrorCode::AnalysisFailed),
        };

        let cli_hint = analysis_recovery_hint(&snapshot, true);
        assert!(cli_hint.contains("analyze-run 20261212-120000-douyin01"));
        assert!(!cli_hint.contains("BILIBILI_COOKIE"));
        assert!(!cli_hint.contains("SESSDATA"));
        assert!(!cli_hint.contains("--cookie"));

        let mcp_hint = analysis_recovery_hint(&snapshot, false);
        assert!(mcp_hint.contains("analyze_run(run_id=\"20261212-120000-douyin01\")"));
        assert!(!mcp_hint.contains("BILIBILI_COOKIE"));
        assert!(!mcp_hint.contains("SESSDATA"));
        assert!(!mcp_hint.contains("--cookie"));

        snapshot.error_code = Some(ErrorCode::CrawlFailed);
        assert!(analysis_recovery_hint(&snapshot, true).is_empty());
    }
}
