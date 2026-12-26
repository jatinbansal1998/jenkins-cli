//! `cancel`: stop a running build or remove a queued one.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Serialize;

use super::queue::running_build_label;
use super::wait::{WaitOptions, wait_for_build};
use super::{
    build_selector, check_job_exclusivity, open_session_for_target, resolve_command_target,
};
use crate::cli::args::GlobalArgs;
use crate::cli::commands::CancelArgs;
use crate::config::resolve::assert_protected_mutation_allowed;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::jenkins::client::{HistoryDetail, HistoryWindow};
use crate::jenkins::models::RunningBuild;
use crate::jenkins::urls::{
    are_same_job_urls, canonical_job_url, job_url_from_build_url, job_url_key,
};
use crate::output::{emit_json_success, print_error, print_hint, print_ok};
use crate::prompts::{self, PromptOption, operation_cancelled};
use crate::session::{OutputMode, Session};
use crate::targets::{
    ResolvedTarget, SelectorArgs, TargetPolicy, resolve_build_selector, resolve_job_target,
};
use crate::watch::find_queue_item_for_job;
use crate::watch::follow::FollowTarget;

const MULTIPLE_VALUE: &str = "__jenkins_cli_cancel_multiple__";
const ALL_VALUE: &str = "__jenkins_cli_cancel_all__";
const SEARCH_VALUE: &str = "__jenkins_cli_cancel_search__";
const FORCE_ESCALATION_WAIT_MS: u64 = 2_000;
const FORCE_POLL_MS: u64 = 400;
const ACTIVE_HISTORY_SCAN_LIMIT: u64 = 15;

enum CancelTarget {
    Build {
        build_url: String,
        build_number: Option<i64>,
        label: String,
    },
    Queue {
        queue_url: String,
        label: String,
    },
}

impl CancelTarget {
    fn label(&self) -> &str {
        match self {
            CancelTarget::Build { label, .. } | CancelTarget::Queue { label, .. } => label,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopMethod {
    Stop,
    Term,
    Kill,
}

impl StopMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Term => "term",
            Self::Kill => "kill",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelReceipt {
    target_type: &'static str,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelAllReceipt {
    job: String,
    job_url: String,
    cancelled: Vec<CancelReceipt>,
}

pub async fn run(ctx: &Context, global: &GlobalArgs, args: &CancelArgs) -> Result<(), CliError> {
    let target = resolve_command_target(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        args.queue_url.queue_url.as_deref(),
        TargetPolicy::Any,
    )?;
    let session = open_session_for_target(ctx, global, "cancel", &target)?;
    run_with(ctx, &session, args).await
}

/// `run` on an open session, as the interactive menus call it.
pub async fn run_with(ctx: &Context, session: &Session, args: &CancelArgs) -> Result<(), CliError> {
    if args.all {
        return run_cancel_all(ctx, session, args).await;
    }
    let mut selector = build_selector(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        args.queue_url.queue_url.as_deref(),
        TargetPolicy::Any,
    )?;
    selector.allow_queue = true;
    assert_protected_mutation_allowed(&session.env)?;
    if session.mode == OutputMode::Json {
        return run_json(session, &selector, args.force).await;
    }
    let non_interactive = !session.interactive();
    let mut targets = resolve_cancel_targets(session, &selector, non_interactive).await?;
    if targets.len() > 1 {
        return cancel_build_batch(ctx, session, &targets, non_interactive, args.force).await;
    }
    let Some(target) = targets.pop() else {
        return Err(no_target_selected());
    };
    if !non_interactive {
        let message = format!("Cancel {}?", target.label());
        if !prompts::confirm(&message, true)?.ok_or_else(operation_cancelled)? {
            print_ok("Cancel skipped.");
            return Ok(());
        }
    }
    match target {
        CancelTarget::Build {
            build_url, label, ..
        } => {
            let method = stop_build_with_options(session, &build_url, args.force, false).await?;
            print_stop_requested(&build_url, method, args.force);
            // The result is shown; cancel itself succeeded whatever it is.
            wait_for_cancelled(ctx, session, &label, build_url, non_interactive).await?;
        }
        CancelTarget::Queue { queue_url, .. } => {
            cancel_queue_item(session, &queue_url).await?;
            print_ok(&format!("Cancelled queue item: {queue_url}"));
        }
    }
    Ok(())
}

async fn run_json(session: &Session, selector: &SelectorArgs, force: bool) -> Result<(), CliError> {
    let receipt = match resolve_cancel_target(session, selector, true).await? {
        CancelTarget::Build {
            build_url,
            build_number,
            ..
        } => {
            let method = stop_build_with_options(session, &build_url, force, true).await?;
            CancelReceipt {
                target_type: "build",
                url: build_url,
                build_number,
                method: force.then_some(method.as_str()),
            }
        }
        CancelTarget::Queue { queue_url, .. } => {
            cancel_queue_item(session, &queue_url).await?;
            CancelReceipt {
                target_type: "queue",
                url: queue_url,
                build_number: None,
                method: None,
            }
        }
    };
    emit_json_success("cancel", &receipt);
    Ok(())
}

async fn run_cancel_all(
    ctx: &Context,
    session: &Session,
    args: &CancelArgs,
) -> Result<(), CliError> {
    let target_args = resolve_command_target(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        args.queue_url.queue_url.as_deref(),
        TargetPolicy::Any,
    )?;
    let has_specific = args.build.build.is_some()
        || target_args.build_url.is_some()
        || target_args.queue_url.is_some();
    if has_specific {
        return Err(CliError::usage(
            "--all cancels all active builds of a job and cannot be combined with --build, --build-url, or --queue-url.",
            vec![
                "Pass a job name or --job-url with --all, or drop --all to cancel one target."
                    .to_string(),
            ],
        ));
    }
    assert_protected_mutation_allowed(&session.env)?;
    let structured = session.mode == OutputMode::Json;
    let non_interactive = !session.interactive();
    check_job_exclusivity(target_args.job.as_deref(), target_args.job_url.as_deref())?;
    let target = resolve_job_target(
        session,
        target_args.job.as_deref(),
        target_args.job_url.as_deref(),
        non_interactive,
    )
    .await?;

    let (queue_items, running_builds) = collect_active_for_job(session, &target.job_url).await?;
    if queue_items.is_empty() && running_builds.is_empty() {
        if structured {
            emit_json_success(
                "cancel",
                &CancelAllReceipt {
                    job: target.job_label,
                    job_url: canonical_job_url(&target.job_url),
                    cancelled: Vec::new(),
                },
            );
        } else {
            print_ok(&format!(
                "No running or queued builds found for {}.",
                target.job_label
            ));
        }
        return Ok(());
    }

    if !non_interactive {
        let total = queue_items.len() + running_builds.len();
        let message = format!(
            "Cancel {total} active target(s) for {} ({} running, {} queued)?",
            target.job_label,
            running_builds.len(),
            queue_items.len()
        );
        if !prompts::confirm(&message, true)?.ok_or_else(operation_cancelled)? {
            print_ok("Cancel skipped.");
            return Ok(());
        }
    }

    let mut cancelled = Vec::new();
    let mut failed_errors: Vec<String> = Vec::new();
    let mut stopped_builds: Vec<(String, String)> = Vec::new();

    // Cancel queued items first so stopping a running build does not let a
    // queued build start before we remove it.
    for queue_url in queue_items {
        match session.client.cancel_queue_item(&queue_url).await {
            Ok(true) => {
                if !structured {
                    print_ok(&format!("Cancelled queue item: {queue_url}"));
                }
                cancelled.push(CancelReceipt {
                    target_type: "queue",
                    url: queue_url,
                    build_number: None,
                    method: None,
                });
            }
            Ok(false) => {
                // Already left the queue between discovery and cancellation.
            }
            Err(error) => {
                ctx.logger.log_cli_error(&error, Utc::now());
                if !structured {
                    print_error(&format!(
                        "Failed to cancel queue item {queue_url}: {}",
                        error.message
                    ));
                }
                failed_errors.push(format!("{queue_url}: {}", error.message));
            }
        }
    }

    for (build_url, build_number) in running_builds {
        let label = format!("{} #{build_number}", target.job_label);
        match stop_build_with_options(session, &build_url, args.force, structured).await {
            Ok(method) => {
                if !structured {
                    print_stop_requested(&build_url, method, args.force);
                }
                cancelled.push(CancelReceipt {
                    target_type: "build",
                    url: build_url.clone(),
                    build_number: Some(build_number),
                    method: args.force.then_some(method.as_str()),
                });
                stopped_builds.push((build_url, label));
            }
            Err(error) => {
                ctx.logger.log_cli_error(&error, Utc::now());
                if !structured {
                    print_error(&format!("Failed to cancel {label}: {}", error.message));
                }
                failed_errors.push(format!("{build_url}: {}", error.message));
            }
        }
    }

    if !structured {
        for (build_url, label) in stopped_builds {
            if let Err(error) =
                wait_for_cancelled(ctx, session, &label, build_url, non_interactive).await
            {
                ctx.logger.log_cli_error(&error, Utc::now());
                print_error(&format!(
                    "Failed while waiting for {label}: {}",
                    error.message
                ));
                failed_errors.push(format!("{label}: {}", error.message));
            }
        }
        print_ok(&format!(
            "Cancellation summary for {}: {} cancelled, {} failed.",
            target.job_label,
            cancelled.len(),
            failed_errors.len()
        ));
    }

    if !failed_errors.is_empty() {
        return Err(CliError::new(
            ErrorCode::CancelIncomplete,
            format!(
                "Failed to cancel {} target(s) for {}.",
                failed_errors.len(),
                target.job_label
            ),
            failed_errors,
        ));
    }

    if structured {
        emit_json_success(
            "cancel",
            &CancelAllReceipt {
                job: target.job_label,
                job_url: canonical_job_url(&target.job_url),
                cancelled,
            },
        );
    }
    Ok(())
}

async fn collect_active_for_job(
    session: &Session,
    job_url: &str,
) -> Result<(Vec<String>, Vec<(String, i64)>), CliError> {
    let (queue_items, running_res, history_res) = tokio::join!(
        session.client.list_queue_items(),
        session.client.list_running_builds(),
        session.client.list_build_history(
            job_url,
            HistoryWindow {
                offset: 0,
                limit: ACTIVE_HISTORY_SCAN_LIMIT,
            },
            HistoryDetail {
                stages: false,
                change_limit: None,
            },
        ),
    );
    let queued: Vec<String> = queue_items?
        .into_iter()
        .filter(|item| are_same_job_urls(item.job_url.as_deref(), Some(job_url)))
        .map(|item| item.queue_url)
        .collect();

    let mut seen_builds = HashSet::new();
    let mut running: Vec<(String, i64)> = Vec::new();

    if let Ok(exec_builds) = running_res {
        for b in exec_builds {
            let parent = job_url_from_build_url(Some(&b.build_url));
            if are_same_job_urls(parent.as_deref(), Some(job_url))
                && let Some(key) = job_url_key(Some(&b.build_url))
                && seen_builds.insert(key)
            {
                running.push((b.build_url, b.build_number));
            }
        }
    }
    for b in history_res?.builds {
        if b.building
            && let (Some(url), Some(number)) = (b.build_url, b.build_number)
            && let Some(key) = job_url_key(Some(&url))
            && seen_builds.insert(key)
        {
            running.push((url, number));
        }
    }
    running.sort_by_key(|(_, n)| *n);
    Ok((queued, running))
}

async fn stop_build_with_options(
    session: &Session,
    build_url: &str,
    force: bool,
    structured: bool,
) -> Result<StopMethod, CliError> {
    session.client.stop_build(build_url).await?;
    if !force {
        return Ok(StopMethod::Stop);
    }
    if wait_briefly_for_stop(session, build_url).await {
        return Ok(StopMethod::Stop);
    }
    if !session.client.term_build(build_url).await? {
        if !structured {
            print_hint(
                "Controller does not expose /term for this build; waiting for /stop to take effect.",
            );
        }
        return Ok(StopMethod::Stop);
    }
    if wait_briefly_for_stop(session, build_url).await {
        return Ok(StopMethod::Term);
    }
    let killed = session.client.kill_build(build_url).await?;
    Ok(if killed {
        StopMethod::Kill
    } else {
        StopMethod::Term
    })
}

async fn wait_briefly_for_stop(session: &Session, build_url: &str) -> bool {
    let deadline = Instant::now() + Duration::from_millis(FORCE_ESCALATION_WAIT_MS);
    loop {
        if let Ok(status) = session.client.get_build_log_status(build_url).await
            && !status.building
        {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let step = Duration::from_millis(FORCE_POLL_MS).min(deadline - now);
        tokio::time::sleep(step).await;
    }
}

fn print_stop_requested(build_url: &str, method: StopMethod, force: bool) {
    if !force || method == StopMethod::Stop {
        print_ok(&format!("Cancellation requested for build: {build_url}"));
    } else {
        print_ok(&format!(
            "Force cancellation ({}) requested for build: {build_url}",
            method.as_str()
        ));
    }
}

fn no_target_selected() -> CliError {
    CliError::new(
        ErrorCode::NoActiveBuild,
        "No cancellation target selected.",
        vec![],
    )
}

async fn cancel_queue_item(session: &Session, queue_url: &str) -> Result<(), CliError> {
    if session.client.cancel_queue_item(queue_url).await? {
        return Ok(());
    }
    Err(CliError::new(
        ErrorCode::QueueItemNotFound,
        "Queue item not found.",
        vec!["The queue item may have already started or finished.".to_string()],
    ))
}

async fn wait_for_cancelled(
    ctx: &Context,
    session: &Session,
    label: &str,
    build_url: String,
    non_interactive: bool,
) -> Result<(), CliError> {
    wait_for_build(
        ctx,
        session,
        label,
        FollowTarget::Build {
            job_url: None,
            build_url,
            build_number: None,
        },
        &WaitOptions {
            spinner: !non_interactive && ctx.stdout_is_tty,
            ..WaitOptions::default()
        },
    )
    .await?;
    Ok(())
}

/// Without an explicit target, an interactive cancel offers the running
/// builds: one, several, all, or a search of every job.
async fn resolve_cancel_targets(
    session: &Session,
    selector: &SelectorArgs,
    non_interactive: bool,
) -> Result<Vec<CancelTarget>, CliError> {
    if non_interactive || has_explicit_target(selector) {
        return Ok(vec![
            resolve_cancel_target(session, selector, non_interactive).await?,
        ]);
    }
    let running = match session.client.list_running_builds().await {
        Ok(running) => running,
        Err(error) if error.code == ErrorCode::JenkinsAuthError => return Err(error),
        Err(_) => {
            print_hint("Could not load running builds; searching all jobs instead.");
            return Ok(vec![resolve_cancel_target(session, selector, false).await?]);
        }
    };
    if running.is_empty() {
        return Ok(vec![resolve_cancel_target(session, selector, false).await?]);
    }
    let build_options: Vec<PromptOption> = running
        .iter()
        .map(|build| PromptOption::new(&build.build_url, running_build_label(build)))
        .collect();
    let mut options = build_options.clone();
    options.extend([
        PromptOption::new(MULTIPLE_VALUE, "Select multiple running builds"),
        PromptOption::new(ALL_VALUE, "Select all running builds"),
        PromptOption::new(SEARCH_VALUE, "Search all jobs"),
    ]);
    loop {
        let selection = prompts::select("Select a running build to cancel", &options, None)?
            .ok_or_else(operation_cancelled)?;
        match selection.as_str() {
            SEARCH_VALUE => match resolve_cancel_target(session, selector, false).await {
                Err(error) if error.code == ErrorCode::OperationCancelled => continue,
                target => return Ok(vec![target?]),
            },
            ALL_VALUE => return Ok(running.iter().map(running_cancel_target).collect()),
            MULTIPLE_VALUE => {
                let Some(picked) =
                    prompts::multiselect("Select running builds to cancel", &build_options, false)?
                else {
                    continue;
                };
                let picked: Vec<CancelTarget> = running
                    .iter()
                    .filter(|build| picked.contains(&build.build_url))
                    .map(running_cancel_target)
                    .collect();
                if !picked.is_empty() {
                    return Ok(picked);
                }
            }
            url => {
                if let Some(build) = running.iter().find(|build| build.build_url == url) {
                    return Ok(vec![running_cancel_target(build)]);
                }
            }
        }
    }
}

fn has_explicit_target(selector: &SelectorArgs) -> bool {
    let given = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
    given(&selector.job)
        || given(&selector.job_url)
        || selector.build.is_some()
        || given(&selector.build_url)
        || given(&selector.queue_url)
}

fn running_cancel_target(build: &RunningBuild) -> CancelTarget {
    CancelTarget::Build {
        build_url: build.build_url.clone(),
        build_number: Some(build.build_number),
        label: format!("running build for {}", running_build_label(build)),
    }
}

/// Stops every build, then waits for each; one failure does not stop the rest.
async fn cancel_build_batch(
    ctx: &Context,
    session: &Session,
    targets: &[CancelTarget],
    non_interactive: bool,
    force: bool,
) -> Result<(), CliError> {
    let builds: Vec<(&str, &str)> = targets
        .iter()
        .filter_map(|target| match target {
            CancelTarget::Build {
                build_url, label, ..
            } => Some((build_url.as_str(), label.as_str())),
            CancelTarget::Queue { .. } => None,
        })
        .collect();
    let message = format!("Cancel {} running builds?", builds.len());
    if !prompts::confirm(&message, true)?.ok_or_else(operation_cancelled)? {
        print_ok("Cancel skipped.");
        return Ok(());
    }
    let mut requested = Vec::new();
    let mut failed = 0;
    for (build_url, label) in builds {
        match stop_build_with_options(session, build_url, force, false).await {
            Ok(method) => {
                print_stop_requested(build_url, method, force);
                requested.push((build_url, label));
            }
            Err(error) => {
                ctx.logger.log_cli_error(&error, Utc::now());
                failed += 1;
                print_error(&format!("Failed to cancel {label}: {}", error.message));
            }
        }
    }
    let mut succeeded = 0;
    for (build_url, label) in requested {
        match wait_for_cancelled(ctx, session, label, build_url.to_string(), non_interactive).await
        {
            Ok(()) => succeeded += 1,
            Err(error) => {
                ctx.logger.log_cli_error(&error, Utc::now());
                failed += 1;
                print_error(&format!(
                    "Failed while waiting for {label}: {}",
                    error.message
                ));
            }
        }
    }
    print_ok(&format!(
        "Cancellation summary: {succeeded} succeeded, {failed} failed."
    ));
    if failed > 0 {
        return Err(CliError::new(
            ErrorCode::CancelIncomplete,
            "One or more running builds could not be cancelled.",
            vec![],
        ));
    }
    Ok(())
}

/// The selected build or queue item; for a job, its running build, else its
/// newest queue item.
async fn resolve_cancel_target(
    session: &Session,
    selector: &SelectorArgs,
    non_interactive: bool,
) -> Result<CancelTarget, CliError> {
    let job = match resolve_build_selector(session, selector, non_interactive).await? {
        ResolvedTarget::Build {
            build_url,
            build_number,
            ..
        } => {
            return Ok(CancelTarget::Build {
                label: format!("build {build_url}"),
                build_url,
                build_number: Some(build_number as i64),
            });
        }
        ResolvedTarget::Queue { queue_url, .. } => {
            return Ok(CancelTarget::Queue {
                label: format!("queue item {queue_url}"),
                queue_url,
            });
        }
        ResolvedTarget::Job(job) => job,
    };
    if let Some(last) = session.client.get_last_build(&job.job_url).await?
        && last.building
    {
        return Ok(CancelTarget::Build {
            build_url: last.build_url,
            build_number: Some(last.build_number),
            label: format!("running build for {}", job.job_label),
        });
    }
    let items = session.client.list_queue_items().await?;
    if let Some(item) = find_queue_item_for_job(&items, &job.job_url) {
        return Ok(CancelTarget::Queue {
            queue_url: item.queue_url.clone(),
            label: format!("queued build for {}", job.job_label),
        });
    }
    Err(CliError::new(
        ErrorCode::NoActiveBuild,
        format!("No running or queued build found for {}.", job.job_label),
        vec!["Trigger a build first, then try cancelling again.".to_string()],
    ))
}
