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
