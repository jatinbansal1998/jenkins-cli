//! `status`: a job's last build, or one exact build; with `--changes`,
//! includes trigger causes and SCM commits; interactively, several picked jobs
//! and a follow-up menu.

use std::cell::Cell;
use std::collections::HashMap;

use chrono::Utc;
use futures_util::{StreamExt, stream};
use serde::Serialize;

use super::changes::{JsonPagination, parse_limit, render_changes};
use super::{
    build_selector, check_job_exclusivity, dispatch_job_menu_action, job_query,
    open_session_with_target,
};
use crate::cli::args::GlobalArgs;
use crate::cli::commands::StatusArgs;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::flows::{ActionEffect, Terminal, menu_action_result, run_status_flow};
use crate::format::json::{JsonBuild, json_build};
use crate::format::status::{format_status_details, format_status_summary};
use crate::jenkins::changes::{ChangeFilter, select_changes};
use crate::jenkins::client::JENKINS_READ_LIMIT;
use crate::jenkins::models::{BuildCause, BuildChangeSet, BuildChangesReport, BuildStatus};
use crate::jenkins::urls::{normalize_job_url, normalize_optional_job_url};
use crate::jobs::state::{
    known_stage_total, record_known_stage_total, record_recent_job, record_recent_jobs,
};
use crate::output::{emit_json_success, print_hint, print_line, print_ok, write_stdout};
use crate::session::{OutputMode, Session};
use crate::targets::{
    JobTarget, ResolvedTarget, SelectorArgs, UrlFlag, normalize_controller_target_url,
    resolve_build_selector, resolve_job_target, resolve_job_targets,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusJson {
    job: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    job_state: Option<&'static str>,
    build: Option<JsonBuild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    causes: Option<Vec<BuildCause>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change_sets: Option<Vec<BuildChangeSet>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pagination: Option<JsonPagination>,
}

struct ChangesRequest<'a> {
    limit: u64,
    paths: bool,
    filter: &'a ChangeFilter,
}

pub async fn run(
    ctx: &Context,
    global: &GlobalArgs,
    args: &StatusArgs,
    limit_passed: bool,
) -> Result<u8, CliError> {
    let session = &open_session_with_target(
        ctx,
        global,
        "status",
        &[
            (UrlFlag::BuildUrl, args.build_url.build_url.as_deref()),
            (UrlFlag::JobUrl, args.job.job_url.as_deref()),
        ],
    )?;
    let filter = args.filter.filter();
    let wants_changes = args.changes || args.paths || !filter.is_empty();
    if limit_passed && !wants_changes {
        return Err(CliError::usage(
            "--limit requires --changes.",
            vec!["Pass --changes to include build trigger causes and commits.".to_string()],
        ));
    }
    let changes_req = if wants_changes {
        Some(ChangesRequest {
            limit: parse_limit(args.limit)?,
            paths: args.paths,
            filter: &filter,
        })
    } else {
        None
    };
    let selector = build_selector(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        None,
    )?;
    if session.mode == OutputMode::Json {
        return run_json(ctx, session, &selector, changes_req.as_ref())
            .await
            .map(|()| 0);
    }
    let non_interactive = !session.interactive();
    let has_exact = selector.build.is_some()
        || args
            .build_url
            .build_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
    if let Some(req) = &changes_req {
        run_text_with_changes(ctx, session, &selector, req, non_interactive).await?;
        return Ok(0);
    }
    if has_exact {
        run_exact(ctx, session, &selector, non_interactive).await?;
        return Ok(0);
    }
    let job = job_query(&args.job)?;
    check_job_exclusivity(job.as_deref(), args.job.job_url.as_deref())?;
    if !non_interactive {
        return run_interactive(ctx, session, job, args.job.job_url.clone()).await;
    }
    let target =
        resolve_job_target(session, job.as_deref(), args.job.job_url.as_deref(), true).await?;
    show_job(ctx, session, target).await
}

/// The job's last build, once; the list menu's status too.
pub async fn show_job(
    _ctx: &Context,
    session: &Session,
    target: JobTarget,
) -> Result<u8, CliError> {
    let ((), status) = tokio::join!(
        record_recent_job(
            &session.cache_dir,
            &session.env.jenkins_url,
            &target.job_url,
        ),
        session.client.get_job_status(&target.job_url),
    );
    let status = status?;
    render_job_status(session, &target, &status).await;
    Ok(0)
}

async fn render_job_status(
    session: &Session,
    target: &JobTarget,
    status: &BuildStatus,
) -> Option<i64> {
    let state = job_state(status.disabled);
    let label = if target.job_label.is_empty() {
        &target.job_url
    } else {
        &target.job_label
    };
    let Some(build_number) = status.build_number.filter(|&n| n != 0) else {
        print_ok(&append_job_state(
            &format!("No builds found for {label}."),
            state,
        ));
        return None;
    };
    let url = status
        .build_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .unwrap_or(&target.job_url);
    print_status(
        session,
        status,
        &target.job_url,
        url,
        &format_status_summary(label, build_number, &status.result_label(), false),
        state,
    )
    .await;
    Some(build_number)
}

async fn run_interactive(
    ctx: &Context,
    session: &Session,
    job: Option<String>,
    job_url: Option<String>,
) -> Result<u8, CliError> {
    let exit_code = Cell::new(0);
    let mut job_url = normalize_optional_job_url(job_url.as_deref())
        .map(|u| normalize_controller_target_url(&u, &session.env.jenkins_url, UrlFlag::JobUrl))
        .transpose()?;
    let mut job_query = job
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    loop {
        let mut displayed_build_urls: HashMap<String, String> = HashMap::new();
        let targets = match &job_url {
            Some(url) => vec![JobTarget {
                job_url: url.clone(),
                job_label: url.clone(),
            }],
            None => resolve_job_targets(session, Some(&job_query), None, false, true).await?,
        };
        let recent_urls: Vec<&str> = targets.iter().map(|t| t.job_url.as_str()).collect();
        let (reads, ()) = tokio::join!(
            stream::iter(&targets)
                .map(|t| session.client.get_job_status(&t.job_url))
                .buffered(JENKINS_READ_LIMIT)
                .collect::<Vec<_>>(),
            record_recent_jobs(&session.cache_dir, &session.env.jenkins_url, &recent_urls),
        );
        for (index, (target, read)) in targets.iter().zip(reads).enumerate() {
            if targets.len() > 1 && index > 0 {
                print_line("");
                print_line(&"-".repeat(60));
            }
            let status = read?;
            let Some(build_number) = render_job_status(session, target, &status).await else {
                continue;
            };
            displayed_build_urls.insert(
                target.job_url.clone(),
                format!("{}/{build_number}/", normalize_job_url(&target.job_url)),
            );
        }

        let primary = match targets.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        };
        let terminal = run_status_flow(
            primary.as_ref().map(|t| t.job_label.as_str()),
            async |action| {
                let Some(target) = &primary else {
                    return ActionEffect::Error;
                };
                let shown = displayed_build_urls
                    .get(&target.job_url)
                    .map(String::as_str);
                let res = dispatch_job_menu_action(
                    ctx,
                    session,
                    action,
                    &target.job_url,
                    &target.job_label,
                    shown,
                    None,
                    &exit_code,
                )
                .await;
                menu_action_result(ctx, res)
            },
        )
        .await?;
        if terminal != Terminal::Repeat {
            return Ok(exit_code.get());
        }
        job_url = None;
        job_query.clear();
    }
}

async fn fetch_exact_build(
    ctx: &Context,
    session: &Session,
    job_url: &str,
    build_url: &str,
) -> Result<(BuildStatus, Option<&'static str>), CliError> {
    let ((), status, disabled) = tokio::join!(
        record_recent_job(&session.cache_dir, &session.env.jenkins_url, job_url),
        session.client.get_build_status(build_url),
        read_job_disabled(ctx, session, job_url),
    );
    Ok((status?, job_state(disabled)))
}

async fn fetch_changes(
    session: &Session,
    build_url: &str,
    req: &ChangesRequest<'_>,
) -> Result<BuildChangesReport, CliError> {
    session
        .client
        .get_build_changes(build_url, req.filter.fetch_limit(req.limit), req.paths)
        .await
}

fn no_builds_error(job_label: &str) -> CliError {
    CliError::new(
        ErrorCode::NoBuilds,
        format!("No builds found for {job_label}."),
        vec!["Trigger a build first, or pass --build <number> or --build-url <url>.".to_string()],
    )
}

async fn run_json(
    ctx: &Context,
    session: &Session,
    selector: &SelectorArgs,
    changes_req: Option<&ChangesRequest<'_>>,
) -> Result<(), CliError> {
    let (job, job_state, build, report) = match resolve_build_selector(session, selector, true)
        .await?
    {
        ResolvedTarget::Build {
            job_url,
            job_label,
            build_url,
            ..
        } => {
            if let Some(req) = changes_req {
                let (exact, report) = tokio::join!(
                    fetch_exact_build(ctx, session, &job_url, &build_url),
                    fetch_changes(session, &build_url, req),
                );
                let (status, state) = exact?;
                (job_label, state, Some(json_build(&status)), Some(report?))
            } else {
                let (status, state) = fetch_exact_build(ctx, session, &job_url, &build_url).await?;
                (job_label, state, Some(json_build(&status)), None)
            }
        }
        ResolvedTarget::Job(target) => {
            let ((), status) = tokio::join!(
                record_recent_job(
                    &session.cache_dir,
                    &session.env.jenkins_url,
                    &target.job_url,
                ),
                session.client.get_job_status(&target.job_url),
            );
            let status = status?;
            let state = job_state(status.disabled);
            let has_build = status.build_number.filter(|&n| n != 0).is_some();
            if let Some(req) = changes_req {
                if !has_build {
                    return Err(no_builds_error(&target.job_label));
                }
                let build_url = status
                    .build_url
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!(
                            "{}/{}/",
                            normalize_job_url(&target.job_url),
                            status.build_number.unwrap_or(0)
                        )
                    });
                let report = fetch_changes(session, &build_url, req).await?;
                (
                    target.job_label,
                    state,
                    Some(json_build(&status)),
                    Some(report),
                )
            } else {
                (
                    target.job_label,
                    state,
                    has_build.then(|| json_build(&status)),
                    None,
                )
            }
        }
        ResolvedTarget::Queue { .. } => {
            return Err(CliError::usage(
                "Status requires a build or job target.",
                vec![],
            ));
        }
    };
    let (causes, change_sets, pagination) = match (changes_req, report) {
        (Some(req), Some(report)) => {
            let selected = select_changes(&report.change_sets, req.filter, req.limit);
            (
                Some(report.causes),
                Some(selected.change_sets),
                Some(JsonPagination {
                    limit: req.limit,
                    returned: selected.returned,
                    total: (!selected.truncated).then_some(selected.returned),
                    truncated: selected.truncated,
                }),
            )
        }
        _ => (None, None, None),
    };
    emit_json_success(
        "status",
        &StatusJson {
            job,
            job_state,
            build,
            causes,
            change_sets,
            pagination,
        },
    );
    Ok(())
}

async fn run_text_with_changes(
    ctx: &Context,
    session: &Session,
    selector: &SelectorArgs,
    req: &ChangesRequest<'_>,
    non_interactive: bool,
) -> Result<(), CliError> {
    let report = match resolve_build_selector(session, selector, non_interactive).await? {
        ResolvedTarget::Build {
            job_url,
            job_label,
            build_url,
            build_number,
        } => {
            let (exact, report) = tokio::join!(
                fetch_exact_build(ctx, session, &job_url, &build_url),
                fetch_changes(session, &build_url, req),
            );
            let (status, state) = exact?;
            let report = report?;
            let url = status
                .build_url
                .clone()
                .filter(|u| !u.is_empty())
                .unwrap_or(build_url);
            let number = status.build_number.unwrap_or(build_number as i64);
            print_status(
                session,
                &status,
                &job_url,
                &url,
                &format_status_summary(&job_label, number, &status.result_label(), true),
                state,
            )
            .await;
            report
        }
        ResolvedTarget::Job(target) => {
            let ((), status) = tokio::join!(
                record_recent_job(
                    &session.cache_dir,
                    &session.env.jenkins_url,
                    &target.job_url,
                ),
                session.client.get_job_status(&target.job_url),
            );
            let status = status?;
            let Some(build_number) = status.build_number.filter(|&n| n != 0) else {
                return Err(no_builds_error(&target.job_label));
            };
            let build_url = status
                .build_url
                .as_deref()
                .filter(|u| !u.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("{}/{build_number}/", normalize_job_url(&target.job_url))
                });
            let report = fetch_changes(session, &build_url, req).await?;
            render_job_status(session, &target, &status).await;
            report
        }
        ResolvedTarget::Queue { .. } => {
            return Err(CliError::usage(
                "Status requires a build or job target.",
                vec![],
            ));
        }
    };
    let selected = select_changes(&report.change_sets, req.filter, req.limit);
    print_line("");
    write_stdout(&render_changes(&report, &selected));
    Ok(())
}

async fn run_exact(
    ctx: &Context,
    session: &Session,
    selector: &SelectorArgs,
    non_interactive: bool,
) -> Result<String, CliError> {
    let ResolvedTarget::Build {
        job_url,
        job_label,
        build_url,
        build_number,
    } = resolve_build_selector(session, selector, non_interactive).await?
    else {
        return Err(CliError::usage(
            "Status requires an exact build target.",
            vec![],
        ));
    };
    let (status, state) = fetch_exact_build(ctx, session, &job_url, &build_url).await?;
    let url = status
        .build_url
        .clone()
        .filter(|u| !u.is_empty())
        .unwrap_or(build_url);
    let number = status.build_number.unwrap_or(build_number as i64);
    print_status(
        session,
        &status,
        &job_url,
        &url,
        &format_status_summary(&job_label, number, &status.result_label(), true),
        state,
    )
    .await;
    Ok(url)
}

async fn print_status(
    session: &Session,
    status: &BuildStatus,
    job_url: &str,
    url: &str,
    summary: &str,
    job_state: Option<&'static str>,
) {
    let known = known_stage_total(
        &session.cache_dir,
        &session.env.jenkins_url,
        Some(job_url),
        Some(url),
    );
    let details = format_status_details(status, known, url);
    let output = if details.is_empty() {
        summary.to_string()
    } else {
        format!("{summary}\n{details}")
    };
    print_ok(&append_job_state(&output, job_state));
    let result = status.result_label();
    if !status.building && (result == "SUCCESS" || result == "UNSTABLE") {
        let total = status.stages.as_ref().map_or(0, Vec::len);
        record_known_stage_total(
            &session.cache_dir,
            &session.env.jenkins_url,
            Some(job_url),
            Some(url),
            total,
        )
        .await;
    }
}

async fn read_job_disabled(ctx: &Context, session: &Session, job_url: &str) -> Option<bool> {
    match session.client.get_job_disabled(job_url).await {
        Ok(disabled) => disabled,
        Err(error) => {
            ctx.logger.log_cli_error(&error, Utc::now());
            print_hint(&format!("Could not determine job state: {}", error.message));
            None
        }
    }
}

fn job_state(disabled: Option<bool>) -> Option<&'static str> {
    disabled.map(|d| if d { "DISABLED" } else { "ENABLED" })
}

fn append_job_state(output: &str, job_state: Option<&'static str>) -> String {
    match job_state {
        Some(state) => format!("{output}\nJob state: {state}"),
        None => output.to_string(),
    }
}
