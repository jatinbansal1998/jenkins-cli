//! `tests`: a completed build's JUnit summary, optional failing cases
//! (`--failed`), comparison against the previous completed build (`--diff`),
//! and slowest cases (`--slowest <N>`).

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::{build_selector, open_session_with_target};
use crate::cli::args::GlobalArgs;
use crate::cli::commands::TestsArgs;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::format::format_duration;
use crate::jenkins::client::{HistoryDetail, HistoryWindow, TestReportDetail};
use crate::jenkins::models::{
    BuildHistoryPage, BuildPermalink, BuildTestReport, TestCaseSummary, TestFailure,
};
use crate::output::{emit_json_success, write_stdout};
use crate::session::{OutputMode, Session};
use crate::targets::{ResolvedTarget, UrlFlag, resolve_build_selector};

const PREVIOUS_BUILD_SCAN_LIMIT: u64 = 20;
const PREVIOUS_BUILD_MAX_PAGES: u64 = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreviousBuildLookup {
    Found {
        url: String,
        number: i64,
        result: Option<String>,
    },
    None,
    SearchWindowExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct JsonTestsBuild {
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<i64>,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonTestsSummary {
    total: u64,
    passed: u64,
    failed: u64,
    skipped: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TestCaseRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    configuration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suite: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    class_name: Option<String>,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<i64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TestDiff {
    previous_build: Option<JsonTestsBuild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_reason: Option<String>,
    newly_failed: Vec<TestCaseRef>,
    still_failing: Vec<TestCaseRef>,
    newly_fixed: Vec<TestCaseRef>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonTests {
    build: JsonTestsBuild,
    summary: JsonTestsSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    failures: Option<Vec<TestFailure>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slowest: Option<Vec<TestCaseSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<TestDiff>,
    report_url: String,
}

pub async fn run(ctx: &Context, global: &GlobalArgs, args: &TestsArgs) -> Result<(), CliError> {
    let session = open_session_with_target(
        ctx,
        global,
        "tests",
        &[
            (UrlFlag::BuildUrl, args.build_url.build_url.as_deref()),
            (UrlFlag::JobUrl, args.job.job_url.as_deref()),
        ],
    )?;
    let slowest_limit = parse_slowest(args.slowest)?;
    let selector = build_selector(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        None,
    )?;
    let detail = TestReportDetail {
        include_failures: args.failed,
        include_cases: args.diff || slowest_limit.is_some(),
    };
    let target = resolve_build_selector(&session, &selector, !session.interactive()).await?;
    let (job_url, report) = match target {
        ResolvedTarget::Job(job_target) => {
            let Some(completed) = session
                .client
                .get_permalink_build(&job_target.job_url, BuildPermalink::LastCompletedBuild)
                .await?
            else {
                return Err(CliError::new(
                    ErrorCode::NoCompletedBuild,
                    format!("No completed builds found for {}.", job_target.job_label),
                    vec![
                        "Trigger a build first, or pass --build <number> or --build-url <url>."
                            .to_string(),
                    ],
                ));
            };
            let report = if completed.result.is_some() {
                session
                    .client
                    .get_test_report(
                        &completed.build_url,
                        detail,
                        Some(completed.build_number),
                        completed.result,
                    )
                    .await?
            } else {
                let (status, report) = tokio::join!(
                    session.client.get_build_log_status(&completed.build_url),
                    session.client.get_test_report(
                        &completed.build_url,
                        detail,
                        Some(completed.build_number),
                        None,
                    ),
                );
                let status = status?;
                let mut report = report?;
                report.build_number = status.build_number.or(report.build_number);
                report.build_result = status.result.or(report.build_result);
                report
            };
            (job_target.job_url, report)
        }
        ResolvedTarget::Build {
            job_url,
            build_url,
            build_number,
            ..
        } => {
            let number = Some(build_number as i64).filter(|&n| n > 0);
            let (status, report) = tokio::join!(
                session.client.get_build_log_status(&build_url),
                session
                    .client
                    .get_test_report(&build_url, detail, number, None),
            );
            let status = status?;
            let mut report = report?;
            report.build_number = status.build_number.or(number);
            report.build_result = status.result;
            (job_url, report)
        }
        ResolvedTarget::Queue { .. } => {
            return Err(CliError::usage(
                "Tests require a build or job target.",
                vec![],
            ));
        }
    };

    let slowest = slowest_limit.map(|limit| select_slowest(report.cases.as_deref(), limit));
    let diff = if args.diff {
        Some(compute_previous_diff(&session, &job_url, &report).await?)
    } else {
        None
    };

    if session.mode == OutputMode::Json {
        emit_json_success("tests", &json_tests(report, slowest, diff));
    } else {
        write_stdout(&render_test_report(
            &report,
            slowest.as_deref(),
            diff.as_ref(),
        ));
    }
    Ok(())
}

fn parse_slowest(value: Option<f64>) -> Result<Option<usize>, CliError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.fract() != 0.0 || value <= 0.0 || value > 9_007_199_254_740_991.0 {
        return Err(CliError::usage(
            "Invalid --slowest value.",
            vec!["Provide a positive integer, for example --slowest 10.".to_string()],
        ));
    }
    Ok(Some(value as usize))
}

fn select_slowest(cases: Option<&[TestCaseSummary]>, limit: usize) -> Vec<TestCaseSummary> {
    let mut ranked: Vec<TestCaseSummary> = cases
        .unwrap_or_default()
        .iter()
        .filter(|c| c.duration_ms.is_some())
        .cloned()
        .collect();
    ranked.sort_by(|l, r| {
        r.duration_ms
            .cmp(&l.duration_ms)
            .then_with(|| l.configuration.cmp(&r.configuration))
            .then_with(|| l.suite.cmp(&r.suite))
            .then_with(|| l.class_name.cmp(&r.class_name))
            .then_with(|| l.name.cmp(&r.name))
    });
    ranked.truncate(limit);
    ranked
}

async fn compute_previous_diff(
    session: &Session,
    job_url: &str,
    current: &BuildTestReport,
) -> Result<TestDiff, CliError> {
    let Some(current_number) = current.build_number.filter(|&n| n > 1) else {
        return Ok(unavailable_diff("No previous build exists."));
    };
    let (prev_url, prev_number, prev_result) =
        match find_previous_completed_build(session, job_url, current_number).await? {
            PreviousBuildLookup::Found {
                url,
                number,
                result,
            } => (url, number, result),
            PreviousBuildLookup::None => {
                return Ok(unavailable_diff("No previous completed build exists."));
            }
            PreviousBuildLookup::SearchWindowExhausted => {
                return Ok(unavailable_diff(
                    "Could not locate a previous completed build within the history search window.",
                ));
            }
        };
    let previous = match session
        .client
        .get_test_report(
            &prev_url,
            TestReportDetail {
                include_failures: false,
                include_cases: true,
            },
            Some(prev_number),
            prev_result.clone(),
        )
        .await
    {
        Ok(report) => report,
        Err(err) if err.code == ErrorCode::TestReportNotFound => {
            return Ok(TestDiff {
                previous_build: Some(JsonTestsBuild {
                    number: Some(prev_number),
                    url: prev_url,
                    result: prev_result,
                }),
                unavailable_reason: Some(format!(
                    "Previous build #{prev_number} published no test report."
                )),
                newly_failed: Vec::new(),
                still_failing: Vec::new(),
                newly_fixed: Vec::new(),
            });
        }
        Err(err) => return Err(err),
    };
    Ok(diff_test_cases(
        JsonTestsBuild {
            number: previous.build_number,
            url: previous.build_url,
            result: previous.build_result,
        },
        current.cases.as_deref().unwrap_or_default(),
        previous.cases.as_deref().unwrap_or_default(),
    ))
}

async fn find_previous_completed_build(
    session: &Session,
    job_url: &str,
    current_number: i64,
) -> Result<PreviousBuildLookup, CliError> {
    let lookup = locate_previous_completed_build(
        current_number,
        PREVIOUS_BUILD_SCAN_LIMIT,
        PREVIOUS_BUILD_MAX_PAGES,
        |offset, limit| {
            session.client.list_build_history(
                job_url,
                HistoryWindow { offset, limit },
                HistoryDetail {
                    stages: false,
                    change_limit: None,
                },
            )
        },
    )
    .await?;
    if !matches!(lookup, PreviousBuildLookup::SearchWindowExhausted) {
        return Ok(lookup);
    }
    let fallback_number = current_number - 1;
    let fallback_url = format!("{}/{fallback_number}/", job_url.trim_end_matches('/'));
    match session.client.get_build_log_status(&fallback_url).await {
        Ok(status) if !status.building => Ok(PreviousBuildLookup::Found {
            url: fallback_url,
            number: fallback_number,
            result: status.result,
        }),
        Ok(_) => Ok(PreviousBuildLookup::SearchWindowExhausted),
        Err(err) if err.code == ErrorCode::BuildNotFound => {
            Ok(PreviousBuildLookup::SearchWindowExhausted)
        }
        Err(err) => Err(err),
    }
}

async fn locate_previous_completed_build<F, Fut>(
    current_number: i64,
    page_size: u64,
    max_pages: u64,
    mut fetch_page: F,
) -> Result<PreviousBuildLookup, CliError>
where
    F: FnMut(u64, u64) -> Fut,
    Fut: std::future::Future<Output = Result<BuildHistoryPage, CliError>>,
{
    if max_pages == 0 || page_size == 0 {
        return Ok(PreviousBuildLookup::SearchWindowExhausted);
    }
    let mut requests = 1u64;
    let first_page = fetch_page(0, page_size).await?;
    if first_page
        .oldest_retained_build
        .is_some_and(|oldest| oldest >= current_number)
        || first_page.builds.is_empty()
    {
        return Ok(PreviousBuildLookup::None);
    }

    let (mut scan_offset, mut scan_page) = if first_page
        .builds
        .iter()
        .any(|b| b.build_number.is_some_and(|n| n < current_number))
    {
        (0u64, first_page)
    } else {
        if !first_page.has_next {
            return Ok(PreviousBuildLookup::None);
        }
        let Some(last_num) = first_page
            .builds
            .iter()
            .rev()
            .find_map(|b| b.build_number)
            .filter(|&n| n >= current_number)
        else {
            return Ok(PreviousBuildLookup::SearchWindowExhausted);
        };
        let mut lo = first_page.builds.len() as u64;
        let mut hi = lo.saturating_add((last_num - current_number) as u64);
        let mut found_boundary = None;
        while requests < max_pages {
            let probe = if hi.saturating_sub(lo) < page_size {
                lo
            } else {
                lo + (hi - lo) / 2
            };
            let page = fetch_page(probe, page_size).await?;
            requests += 1;

            if page.builds.is_empty() {
                if probe == lo {
                    return Ok(PreviousBuildLookup::None);
                }
                hi = probe;
                continue;
            }
            let first_num = page.builds.iter().find_map(|b| b.build_number);
            let has_older = page
                .builds
                .iter()
                .any(|b| b.build_number.is_some_and(|n| n < current_number));
            if first_num.is_some_and(|n| n < current_number) {
                if probe == lo {
                    found_boundary = Some((probe, page));
                    break;
                }
                hi = probe;
            } else if has_older {
                found_boundary = Some((probe, page));
                break;
            } else {
                if !page.has_next {
                    return Ok(PreviousBuildLookup::None);
                }
                lo = probe.saturating_add(page.builds.len() as u64);
                if let Some(page_last) = page
                    .builds
                    .iter()
                    .rev()
                    .find_map(|b| b.build_number)
                    .filter(|&n| n >= current_number)
                {
                    let tight_hi = lo.saturating_add((page_last - current_number) as u64);
                    hi = if hi < lo { tight_hi } else { hi.min(tight_hi) };
                } else if hi < lo {
                    hi = lo;
                }
            }
        }
        match found_boundary {
            Some(boundary) => boundary,
            None => return Ok(PreviousBuildLookup::SearchWindowExhausted),
        }
    };

    loop {
        if let Some(prev) = scan_page
            .builds
            .iter()
            .find(|b| !b.building && b.build_number.is_some_and(|n| n > 0 && n < current_number))
            && let (Some(url), Some(number)) = (prev.build_url.clone(), prev.build_number)
        {
            return Ok(PreviousBuildLookup::Found {
                url,
                number,
                result: prev.result.clone(),
            });
        }
        if !scan_page.has_next || scan_page.builds.is_empty() {
            return Ok(PreviousBuildLookup::None);
        }
        if requests >= max_pages {
            return Ok(PreviousBuildLookup::SearchWindowExhausted);
        }
        scan_offset = scan_offset.saturating_add(scan_page.builds.len() as u64);
        scan_page = fetch_page(scan_offset, page_size).await?;
        requests += 1;
    }
}

fn unavailable_diff(reason: &str) -> TestDiff {
    TestDiff {
        previous_build: None,
        unavailable_reason: Some(reason.to_string()),
        newly_failed: Vec::new(),
        still_failing: Vec::new(),
        newly_fixed: Vec::new(),
    }
}

fn case_key(case: &TestCaseSummary) -> (&str, &str, &str, &str) {
    (
        case.configuration.as_deref().unwrap_or(""),
        case.suite.as_deref().unwrap_or(""),
        case.class_name.as_deref().unwrap_or(""),
        case.name.as_str(),
    )
}

fn is_case_failed(case: &TestCaseSummary) -> bool {
    case.status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("FAILED") || s.eq_ignore_ascii_case("REGRESSION"))
}

fn is_case_passed(case: &TestCaseSummary) -> bool {
    case.status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("PASSED") || s.eq_ignore_ascii_case("FIXED"))
}

fn case_ref(case: &TestCaseSummary) -> TestCaseRef {
    TestCaseRef {
        configuration: case.configuration.clone(),
        suite: case.suite.clone(),
        class_name: case.class_name.clone(),
        name: case.name.clone(),
        duration_ms: case.duration_ms,
    }
}

fn diff_test_cases(
    previous_build: JsonTestsBuild,
    current_cases: &[TestCaseSummary],
    previous_cases: &[TestCaseSummary],
) -> TestDiff {
    let prev_failed: HashSet<(&str, &str, &str, &str)> = previous_cases
        .iter()
        .filter(|c| is_case_failed(c))
        .map(case_key)
        .collect();
    let mut cur_passed: HashMap<(&str, &str, &str, &str), &TestCaseSummary> = HashMap::new();
    for case in current_cases.iter().filter(|c| is_case_passed(c)) {
        cur_passed.entry(case_key(case)).or_insert(case);
    }

    let mut newly_failed = Vec::new();
    let mut still_failing = Vec::new();
    let mut seen_current_failed = HashSet::new();
    for case in current_cases.iter().filter(|c| is_case_failed(c)) {
        let key = case_key(case);
        if !seen_current_failed.insert(key) {
            continue;
        }
        if prev_failed.contains(&key) {
            still_failing.push(case_ref(case));
        } else {
            newly_failed.push(case_ref(case));
        }
    }

    let mut newly_fixed = Vec::new();
    let mut seen_fixed = HashSet::new();
    for case in previous_cases.iter().filter(|c| is_case_failed(c)) {
        let key = case_key(case);
        if !seen_current_failed.contains(&key)
            && let Some(passed_now) = cur_passed.get(&key)
            && seen_fixed.insert(key)
        {
            newly_fixed.push(case_ref(passed_now));
        }
    }

    TestDiff {
        previous_build: Some(previous_build),
        unavailable_reason: None,
        newly_failed,
        still_failing,
        newly_fixed,
    }
}

fn json_tests(
    report: BuildTestReport,
    slowest: Option<Vec<TestCaseSummary>>,
    diff: Option<TestDiff>,
) -> JsonTests {
    JsonTests {
        build: JsonTestsBuild {
            number: report.build_number,
            url: report.build_url,
            result: report.build_result,
        },
        summary: JsonTestsSummary {
            total: report.total,
            passed: report.passed,
            failed: report.failed,
            skipped: report.skipped,
            duration_ms: report.duration_ms,
        },
        failures: report.failures,
        slowest,
        diff,
        report_url: report.report_url,
    }
}

fn case_identity(
    configuration: Option<&str>,
    suite: Option<&str>,
    class_name: Option<&str>,
    name: &str,
) -> String {
    [configuration, suite, class_name, Some(name)]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" > ")
}

fn render_test_report(
    report: &BuildTestReport,
    slowest: Option<&[TestCaseSummary]>,
    diff: Option<&TestDiff>,
) -> String {
    let build = report
        .build_number
        .filter(|&n| n != 0)
        .map_or_else(|| report.build_url.clone(), |n| format!("#{n}"));
    let result = report
        .build_result
        .as_deref()
        .filter(|r| !r.is_empty())
        .map_or_else(String::new, |r| format!(" ({r})"));
    let mut lines = vec![
        format!("Build: {build}{result}"),
        format!(
            "Tests: {} total | {} passed | {} failed | {} skipped",
            report.total, report.passed, report.failed, report.skipped
        ),
    ];
    if let Some(duration) = report.duration_ms {
        lines.push(format!("Duration: {}", format_duration(duration)));
    }
    lines.push(format!("Report: {}", report.report_url));
    if let Some(diff) = diff {
        lines.push(String::new());
        lines.extend(render_diff(diff));
    }
    if let Some(slowest) = slowest {
        lines.push(String::new());
        lines.extend(render_slowest(slowest));
    }
    if let Some(failures) = &report.failures {
        lines.push(String::new());
        if failures.is_empty() {
            lines.push("No failing tests.".to_string());
        } else {
            for (index, failure) in failures.iter().enumerate() {
                lines.extend(render_failure(failure, index));
            }
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn render_diff(diff: &TestDiff) -> Vec<String> {
    if let Some(reason) = diff.unavailable_reason.as_deref() {
        return vec![format!("Diff: unavailable ({reason})")];
    }
    let prev = diff
        .previous_build
        .as_ref()
        .and_then(|b| b.number)
        .map_or_else(|| "previous build".to_string(), |n| format!("#{n}"));
    let mut lines = vec![format!(
        "Diff vs {prev}: {} newly failed | {} still failing | {} newly fixed",
        diff.newly_failed.len(),
        diff.still_failing.len(),
        diff.newly_fixed.len()
    )];
    for (heading, items) in [
        ("Newly failed:", &diff.newly_failed),
        ("Still failing:", &diff.still_failing),
        ("Newly fixed:", &diff.newly_fixed),
    ] {
        if items.is_empty() {
            continue;
        }
        lines.push(heading.to_string());
        for item in items {
            let id = case_identity(
                item.configuration.as_deref(),
                item.suite.as_deref(),
                item.class_name.as_deref(),
                &item.name,
            );
            lines.push(format!("  - {id}"));
        }
    }
    lines
}

fn render_slowest(cases: &[TestCaseSummary]) -> Vec<String> {
    if cases.is_empty() {
        return vec!["Slowest tests: no timed test cases.".to_string()];
    }
    let mut lines = vec![format!("Slowest tests (top {}):", cases.len())];
    for (index, case) in cases.iter().enumerate() {
        let id = case_identity(
            case.configuration.as_deref(),
            case.suite.as_deref(),
            case.class_name.as_deref(),
            &case.name,
        );
        let duration = case
            .duration_ms
            .map_or_else(|| "-".to_string(), format_duration);
        let status = case
            .status
            .as_deref()
            .filter(|s| !s.is_empty())
            .map_or_else(String::new, |s| format!(", {s}"));
        lines.push(format!("  {}. {id} ({duration}{status})", index + 1));
    }
    lines
}

fn render_failure(failure: &TestFailure, index: usize) -> Vec<String> {
    let identity = case_identity(
        None,
        failure.suite.as_deref(),
        failure.class_name.as_deref(),
        &failure.name,
    );
    let duration = failure
        .duration_ms
        .map_or_else(String::new, |d| format!(" ({})", format_duration(d)));
    let mut lines = vec![format!("FAIL {}: {identity}{duration}", index + 1)];
    if let Some(msg) = failure.message.as_deref().filter(|m| !m.is_empty()) {
        lines.push(msg.to_string());
    }
    if let Some(stack) = failure.stack_trace.as_deref().filter(|s| !s.is_empty()) {
        lines.push(stack.to_string());
    }
    lines.push(String::new());
    lines
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    fn case(name: &str, status: &str, duration_ms: Option<i64>) -> TestCaseSummary {
        TestCaseSummary {
            configuration: None,
            suite: Some("checkout".to_string()),
            class_name: Some("CartTest".to_string()),
            name: name.to_string(),
            duration_ms,
            status: Some(status.to_string()),
        }
    }

    #[test]
    fn diff_classifies_newly_failed_still_failing_and_newly_fixed() {
        let previous = vec![
            case("stays broken", "FAILED", Some(10)),
            case("gets fixed", "REGRESSION", Some(20)),
            case("was green", "PASSED", Some(30)),
        ];
        let current = vec![
            case("stays broken", "FAILED", Some(12)),
            case("gets fixed", "FIXED", Some(18)),
            case("was green", "REGRESSION", Some(35)),
            case("brand new fail", "FAILED", Some(5)),
        ];
        let diff = diff_test_cases(
            JsonTestsBuild {
                number: Some(1),
                url: "https://ci/job/app/1/".to_string(),
                result: Some("UNSTABLE".to_string()),
            },
            &current,
            &previous,
        );
        fn names(v: &[TestCaseRef]) -> Vec<&str> {
            v.iter().map(|c| c.name.as_str()).collect()
        }
        assert_eq!(names(&diff.newly_failed), ["was green", "brand new fail"]);
        assert_eq!(names(&diff.still_failing), ["stays broken"]);
        assert_eq!(names(&diff.newly_fixed), ["gets fixed"]);
        assert_eq!(diff.newly_fixed[0].duration_ms, Some(18));
    }

    #[test]
    fn diff_never_marks_duplicate_key_both_still_failing_and_newly_fixed() {
        let previous = vec![
            case("flaky", "FAILED", Some(10)),
            case("flaky", "PASSED", Some(11)),
        ];
        let current = vec![
            case("flaky", "FAILED", Some(12)),
            case("flaky", "PASSED", Some(13)),
        ];
        let diff = diff_test_cases(
            JsonTestsBuild {
                number: Some(1),
                url: "https://ci/job/app/1/".to_string(),
                result: Some("UNSTABLE".to_string()),
            },
            &current,
            &previous,
        );
        assert_eq!(diff.still_failing.len(), 1);
        assert!(diff.newly_fixed.is_empty());

        // Distinct Matrix configurations stay independent.
        let mut mac_prev = case("cross", "FAILED", Some(10));
        mac_prev.configuration = Some("os=mac".to_string());
        let mut linux_cur = case("cross", "PASSED", Some(9));
        linux_cur.configuration = Some("os=linux".to_string());
        let mut mac_cur = case("cross", "FAILED", Some(14));
        mac_cur.configuration = Some("os=mac".to_string());
        let matrix_diff = diff_test_cases(
            JsonTestsBuild {
                number: Some(1),
                url: "https://ci/job/app/1/".to_string(),
                result: Some("UNSTABLE".to_string()),
            },
            &[linux_cur, mac_cur],
            &[mac_prev],
        );
        assert_eq!(matrix_diff.still_failing.len(), 1);
        assert_eq!(
            matrix_diff.still_failing[0].configuration.as_deref(),
            Some("os=mac")
        );
        assert!(matrix_diff.newly_fixed.is_empty());
    }

    #[test]
    fn slowest_orders_descending_by_duration_and_skips_untimed() {
        let cases = vec![
            case("fast", "PASSED", Some(50)),
            case("untimed", "PASSED", None),
            case("slowest", "FAILED", Some(1200)),
            case("medium", "PASSED", Some(400)),
        ];
        let top = select_slowest(Some(&cases), 2);
        let names: Vec<&str> = top.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["slowest", "medium"]);
    }

    #[tokio::test]
    async fn locate_previous_completed_build_binary_searches_deep_sparse_history() {
        use crate::jenkins::models::BuildStatus;

        // 500 down to 1 with #200..=350 and #99 deleted; selecting #100 must find #98.
        let retained: Vec<BuildStatus> = (1..=500)
            .rev()
            .filter(|n| !(200..=350).contains(n) && *n != 99)
            .map(|n| BuildStatus {
                build_number: Some(n),
                build_url: Some(format!("https://ci/job/app/{n}/")),
                building: false,
                result: Some("SUCCESS".to_string()),
                ..BuildStatus::default()
            })
            .collect();
        let calls = std::cell::Cell::new(0u64);
        let lookup = locate_previous_completed_build(100, 20, 12, |offset, limit| {
            calls.set(calls.get() + 1);
            let start = offset as usize;
            let end = (start + limit as usize).min(retained.len());
            let builds = if start < retained.len() {
                retained[start..end].to_vec()
            } else {
                Vec::new()
            };
            std::future::ready(Ok(BuildHistoryPage {
                builds,
                oldest_retained_build: Some(1),
                offset,
                limit,
                has_previous: offset > 0,
                has_next: end < retained.len(),
            }))
        })
        .await
        .unwrap();
        assert_eq!(
            lookup,
            PreviousBuildLookup::Found {
                url: "https://ci/job/app/98/".to_string(),
                number: 98,
                result: Some("SUCCESS".to_string()),
            }
        );
        assert!(
            calls.get() <= 6,
            "expected <= 6 page fetches, got {}",
            calls.get()
        );

        // Exhausted request budget must not falsely report None.
        let exhausted = locate_previous_completed_build(100, 20, 1, |offset, limit| {
            let start = offset as usize;
            let end = (start + limit as usize).min(retained.len());
            std::future::ready(Ok(BuildHistoryPage {
                builds: retained[start..end].to_vec(),
                oldest_retained_build: Some(1),
                offset,
                limit,
                has_previous: offset > 0,
                has_next: true,
            }))
        })
        .await
        .unwrap();
        assert_eq!(exhausted, PreviousBuildLookup::SearchWindowExhausted);
    }
}
