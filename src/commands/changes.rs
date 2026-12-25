//! Shared build-changes formatting and pagination helpers for `status --changes`.

use serde::Serialize;

use crate::error::{CliError, ErrorCode};
use crate::format::{format_local_timestamp_or, format_table, table_header, truncate_cell};
use crate::jenkins::changes::SelectedChanges;
use crate::jenkins::models::{
    BuildCause, BuildCauseType, BuildChange, BuildChangeSet, BuildChangesReport,
};

const MAX_CHANGES_LIMIT: f64 = 1_000.0;
const SUBJECT_WIDTH: usize = 72;

#[derive(Debug, Serialize)]
pub struct JsonPagination {
    pub limit: u64,
    pub returned: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    pub truncated: bool,
}

pub fn parse_limit(value: f64) -> Result<u64, CliError> {
    if value.fract() != 0.0 || value <= 0.0 || value > MAX_CHANGES_LIMIT {
        return Err(CliError::new(
            ErrorCode::InvalidLimit,
            "Invalid --limit value.",
            vec!["Provide a positive integer up to 1000.".to_string()],
        ));
    }
    Ok(value as u64)
}

pub fn render_changes(report: &BuildChangesReport, selected: &SelectedChanges) -> String {
    let build = report
        .build_number
        .filter(|&n| n != 0)
        .map_or_else(|| report.build_url.clone(), |n| format!("#{n}"));
    let mut lines = vec![format!("Build: {build} ({})", report.build_url)];
    if report.causes.is_empty() {
        lines.push("Caused by: unknown".to_string());
    } else {
        lines.push("Caused by:".to_string());
        lines.extend(
            report
                .causes
                .iter()
                .map(|c| format!("  {}", render_cause(c))),
        );
    }
    lines.push(String::new());
    if selected.change_sets.is_empty() {
        let listed = report.change_sets.iter().any(|s| !s.changes.is_empty());
        lines.push(
            if listed {
                "No changes match the filters."
            } else {
                "No changes in this build."
            }
            .to_string(),
        );
    } else {
        let count = if selected.truncated {
            format!("first {}", selected.returned)
        } else {
            selected.returned.to_string()
        };
        lines.push(format!("Changes ({count}):"));
        for (index, change_set) in selected.change_sets.iter().enumerate() {
            if index > 0 {
                lines.push(String::new());
            }
            lines.push(scm_heading(change_set, index));
            let mut rows = vec![table_header(&["ID", "AUTHOR", "DATE", "SUBJECT"])];
            rows.extend(change_set.changes.iter().map(change_row));
            lines.push(format_table(&rows));
            render_affected_paths(&mut lines, &change_set.changes);
        }
    }
    if selected.truncated {
        lines.push(String::new());
        lines.push(if selected.returned == 0 {
            format!(
                "More changes exist than the {} searched. Raise --limit to search more.",
                selected.searched
            )
        } else {
            format!(
                "More changes exist; showing the first {}. Raise --limit to see more.",
                selected.returned
            )
        });
    }
    format!("{}\n", lines.join("\n"))
}

fn scm_heading(change_set: &BuildChangeSet, index: usize) -> String {
    let scm = match change_set
        .revision
        .as_ref()
        .and_then(|r| r.repo.as_deref())
        .filter(|r| !r.is_empty())
    {
        Some(repo) => format!("SCM: {repo}"),
        None => format!("SCM {}", index + 1),
    };
    format!("{scm} ({})", change_set.source_type)
}

fn short_id(change: &BuildChange) -> String {
    change
        .id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map_or_else(|| "-".to_string(), |id| id.chars().take(12).collect())
}

fn render_affected_paths(lines: &mut Vec<String>, changes: &[BuildChange]) {
    let with_paths: Vec<&BuildChange> = changes
        .iter()
        .filter(|c| c.paths.as_ref().is_some_and(|p| !p.is_empty()))
        .collect();
    if with_paths.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push("Affected paths:".to_string());
    for change in with_paths {
        let paths = change.paths.as_deref().unwrap_or_default();
        lines.push(format!("  {}:", short_id(change)));
        lines.extend(paths.iter().map(|p| format!("    {p}")));
        if change.paths_truncated == Some(true) {
            lines.push(format!(
                "    (more paths exist; showing the first {}; see the build's changes in Jenkins)",
                paths.len()
            ));
        }
    }
}

fn cause_type(kind: BuildCauseType) -> &'static str {
    match kind {
        BuildCauseType::User => "user",
        BuildCauseType::Upstream => "upstream",
        BuildCauseType::Timer => "timer",
        BuildCauseType::Scm => "scm",
        BuildCauseType::Remote => "remote",
        BuildCauseType::Replay => "replay",
        BuildCauseType::Rebuild => "rebuild",
        BuildCauseType::Cli => "cli",
        BuildCauseType::Other => "other",
    }
}

fn render_cause(cause: &BuildCause) -> String {
    let summary = cause.summary.clone().or_else(|| {
        (cause.kind == BuildCauseType::Upstream).then(|| {
            let job = cause.upstream_job.as_deref().filter(|j| !j.is_empty())?;
            let build = cause
                .upstream_build
                .map_or("?".to_string(), |b| b.to_string());
            Some(format!("Upstream {job} #{build}"))
        })?
    });
    match summary {
        Some(summary) => format!("{}: {summary}", cause_type(cause.kind)),
        None => cause_type(cause.kind).to_string(),
    }
}

fn change_row(change: &BuildChange) -> Vec<String> {
    let first_line = change
        .message
        .as_deref()
        .unwrap_or_default()
        .split('\n')
        .next()
        .unwrap_or_default();
    let subject = truncate_cell(first_line, SUBJECT_WIDTH);
    vec![
        short_id(change),
        change.author.clone().unwrap_or_else(|| "-".to_string()),
        format_local_timestamp_or(change.timestamp_ms, "-"),
        if subject.is_empty() {
            "-".to_string()
        } else {
            subject
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jenkins::changes::SelectedChanges;

    #[test]
    fn render_changes_truncation_reports_searched_and_returned_counts() {
        let report = BuildChangesReport {
            build_number: Some(7),
            build_url: "https://ci/job/app/7/".to_string(),
            causes: vec![],
            change_sets: vec![],
        };
        let zero = render_changes(
            &report,
            &SelectedChanges {
                change_sets: vec![],
                returned: 0,
                searched: 200,
                truncated: true,
            },
        );
        assert!(zero.contains("than the 200 searched"), "{zero}");

        let partial = render_changes(
            &report,
            &SelectedChanges {
                change_sets: vec![],
                returned: 5,
                searched: 200,
                truncated: true,
            },
        );
        assert!(partial.contains("showing the first 5."), "{partial}");
    }
}
