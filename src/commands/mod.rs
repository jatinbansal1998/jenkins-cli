//! Command handlers, one module per command.

pub mod annotate;
pub mod artifacts;
pub mod auth;
pub mod build;
pub mod cancel;
pub mod changes;
pub mod config;
pub mod create;
pub mod history;
pub mod input;
pub mod lint;
pub mod list;
pub mod logs;
pub mod nodes;
pub mod open;
pub mod params;
pub mod queue;
pub mod refresh_job_cache;
pub mod replay;
pub mod rerun;
pub mod restart;
pub mod status;
pub mod tests;
pub mod trigger;
pub mod wait;

use std::cell::Cell;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::cli::args::{GlobalArgs, JobArgs};
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::flows::{ActionEffect, MenuAction};
use crate::jenkins::models::{BuildPermalink, TriggerBuildResult};
use crate::output::{print_ok, print_warning};
use crate::session::Session;
use crate::targets::{
    RawTargetArgs, ResolvedTarget, ResolvedTargetArgs, SelectorArgs, TargetPolicy,
    resolve_job_target, resolve_target_args,
};
use crate::watch::started_triggered_build;
use input::{PendingInputsTarget, run_pending_inputs_menu};
use trigger::Triggered;
use wait::watch_from_menu;

/// The build a menu's later actions follow: what a trigger returned, then
/// whatever a watch or the history browser moved on to.
#[derive(Debug, Clone)]
pub struct ActiveBuild {
    pub build_url: Option<String>,
    pub build_number: Option<i64>,
    pub queue_url: Option<String>,
    /// The trigger's baseline (`Triggered::baseline`), for finding its build.
    pub baseline: i64,
}

impl ActiveBuild {
    pub fn triggered(triggered: &Triggered) -> ActiveBuild {
        let result = &triggered.result;
        ActiveBuild {
            build_url: result.build_url.clone(),
            build_number: result.build_number,
            queue_url: result.queue_url.clone(),
            baseline: triggered.baseline,
        }
    }

    /// Leaves the build or its queue item known: when neither is, the build
    /// found by the baseline. Never the job: its running build or queue item
    /// may be someone else's.
    pub async fn locate(&mut self, session: &Session, job_url: &str) -> Result<(), CliError> {
        let present = |url: &Option<String>| url.clone().filter(|url| !url.trim().is_empty());
        self.build_url = present(&self.build_url);
        self.queue_url = present(&self.queue_url);
        if self.build_url.is_none() && self.queue_url.is_none() {
            let started = started_triggered_build(&session.client, job_url, self.baseline).await?;
            self.watched(Some(started.build_url), Some(started.build_number));
        }
        Ok(())
    }

    /// `--build-url=…` once the build is known, else `--queue-url=…`.
    pub async fn target_flag(
        &mut self,
        session: &Session,
        job_url: &str,
    ) -> Result<String, CliError> {
        self.locate(session, job_url).await?;
        Ok(match (&self.build_url, &self.queue_url) {
            (Some(url), _) => format!("--build-url={url}"),
            (None, Some(url)) => format!("--queue-url={url}"),
            (None, None) => unreachable!("locate leaves one known"),
        })
    }

    /// Moves on to what a watch learned.
    pub fn watched(&mut self, build_url: Option<String>, build_number: Option<i64>) {
        if build_url.is_some() {
            self.queue_url = None;
            self.build_url = build_url;
        }
        self.build_number = build_number.or(self.build_number);
    }
}

/// A command's arguments parsed from `argv`, so a menu that runs another
/// command gets the same clap defaults as typing it would.
pub fn command_args<T: clap::Args + clap::FromArgMatches>(argv: &[String]) -> T {
    let command = T::augment_args(clap::Command::new("menu").no_binary_name(true));
    command
        .try_get_matches_from(argv)
        .and_then(|matches| T::from_arg_matches(&matches))
        .expect("menu arguments parse")
}

/// The session for a command without `--jsonl`.
pub fn open_session(
    ctx: &Context,
    global: &GlobalArgs,
    command: &str,
) -> Result<Session, CliError> {
    Session::open_with_target(ctx, global, command, false, None)
}

/// The session for a command whose target arguments were resolved by
/// [`resolve_command_target`].
pub fn open_session_for_target(
    ctx: &Context,
    global: &GlobalArgs,
    command: &str,
    target: &ResolvedTargetArgs,
) -> Result<Session, CliError> {
    Session::open_with_target(ctx, global, command, false, target.session_target())
}

/// Classifies any positional HTTP(S) Jenkins resource URL in `job` and
/// reconciles it with explicit `--job`, `--job-url`, `--build-url`, and
/// `--queue-url` flags under `policy`.
pub fn resolve_command_target(
    job: &JobArgs,
    build: Option<&str>,
    build_url: Option<&str>,
    queue_url: Option<&str>,
    policy: TargetPolicy,
) -> Result<ResolvedTargetArgs, CliError> {
    resolve_target_args(
        RawTargetArgs {
            positional: job.job_name.as_deref(),
            job: job.job.as_deref(),
            job_url: job.job_url.as_deref(),
            build,
            build_url,
            queue_url,
        },
        policy,
    )
}

/// Rejects passing both `--job` (or positional) and `--job-url`.
pub fn check_job_exclusivity(job: Option<&str>, job_url: Option<&str>) -> Result<(), CliError> {
    if job.is_some_and(|s| !s.is_empty()) && job_url.is_some_and(|s| !s.is_empty()) {
        return Err(CliError::usage(
            "Provide either --job or --job-url, not both.",
            vec!["Remove one of the flags and try again.".to_string()],
        ));
    }
    Ok(())
}

/// Builds a [`SelectorArgs`] from the common job/build/build-url/queue-url fields.
pub fn build_selector(
    job: &JobArgs,
    build: Option<&str>,
    build_url: Option<&str>,
    queue_url: Option<&str>,
    policy: TargetPolicy,
) -> Result<SelectorArgs, CliError> {
    resolve_command_target(job, build, build_url, queue_url, policy)?.into_selector(build)
}

/// Resolves a `ResolvedTarget` to a completed build URL, label and optional number.
pub async fn resolve_completed_build(
    session: &Session,
    target: ResolvedTarget,
    usage_msg: &str,
) -> Result<(String, String, Option<i64>), CliError> {
    match target {
        ResolvedTarget::Build {
            build_url,
            job_label,
            build_number,
            ..
        } => Ok((
            build_url,
            format!("{job_label} #{build_number}"),
            Some(build_number as i64).filter(|n| *n > 0),
        )),
        ResolvedTarget::Job(target) => {
            match session
                .client
                .get_permalink_build(&target.job_url, BuildPermalink::LastCompletedBuild)
                .await?
            {
                Some(c) => Ok((
                    c.build_url,
                    format!("{} #{}", target.job_label, c.build_number),
                    Some(c.build_number),
                )),
                None => Err(CliError::new(
                    ErrorCode::NoCompletedBuild,
                    format!("No completed builds found for {}.", target.job_label),
                    vec![
                        "Trigger a build first, or pass --build <number> or a Jenkins build URL."
                            .to_string(),
                    ],
                )),
            }
        }
        ResolvedTarget::Queue { .. } => Err(CliError::usage(usage_msg, vec![])),
    }
}

/// Shared menu action dispatch for the `list` and `status` job menus.
pub async fn dispatch_job_menu_action(
    ctx: &Context,
    session: &Session,
    action: MenuAction,
    job_url: &str,
    job_label: &str,
    shown_build_url: Option<&str>,
    exit_code: &Cell<u8>,
) -> Result<ActionEffect, CliError> {
    let flag = [format!("--job-url={job_url}")];
    match action {
        MenuAction::Build => return build::run_from_menu(ctx, session, job_url, exit_code).await,
        MenuAction::ViewParams => params::run_with(session, &command_args(&flag)).await?,
        MenuAction::Status => {
            let target = resolve_job_target(session, None, Some(job_url), true).await?;
            status::show_job(ctx, session, target).await?;
        }
        MenuAction::History => {
            history::run_with(ctx, session, &command_args(&flag)).await?;
        }
        MenuAction::Watch => {
            let waited = watch_from_menu(ctx, session, flag[0].clone()).await?;
            if waited.cancelled {
                return Ok(ActionEffect::WatchCancelled);
            }
        }
        MenuAction::Logs => {
            logs::run_with(ctx, session, &command_args(&flag)).await?;
        }
        MenuAction::PendingInputs => {
            let opened_from = PendingInputsTarget {
                job_url,
                job_label: Some(job_label),
                build_url: shown_build_url,
                queue_url: None,
            };
            run_pending_inputs_menu(ctx, session, opened_from).await?;
        }
        MenuAction::Cancel => cancel::run_with(ctx, session, &command_args(&flag)).await?,
        MenuAction::Rerun => rerun::run_with(session, job_url).await?,
        MenuAction::RerunLast => rerun::run_rerun_last(session, job_url).await?,
        MenuAction::Search | MenuAction::Exit | MenuAction::Done => {
            return Ok(ActionEffect::Error);
        }
    }
    Ok(ActionEffect::Ok)
}

/// Shared `Logs | PendingInputs | Cancel` dispatch on an [`ActiveBuild`].
pub async fn dispatch_active_build_action(
    ctx: &Context,
    session: &Session,
    action: MenuAction,
    job_url: &str,
    job_label: &str,
    active: &mut ActiveBuild,
) -> Result<ActionEffect, CliError> {
    match action {
        MenuAction::Logs => {
            let flag = active.target_flag(session, job_url).await?;
            logs::run_with(ctx, session, &command_args(&[flag])).await?;
        }
        MenuAction::PendingInputs => {
            active.locate(session, job_url).await?;
            let target = PendingInputsTarget {
                job_url,
                job_label: Some(job_label),
                build_url: active.build_url.as_deref(),
                queue_url: active.queue_url.as_deref(),
            };
            run_pending_inputs_menu(ctx, session, target).await?;
        }
        MenuAction::Cancel => {
            let flag = active.target_flag(session, job_url).await?;
            cancel::run_with(ctx, session, &command_args(&[flag])).await?;
        }
        _ => return Ok(ActionEffect::Error),
    }
    Ok(ActionEffect::Ok)
}

/// The text of a file, or of stdin when `path` is `-`.
pub fn read_path_or_stdin(path: &str) -> std::io::Result<String> {
    if path != "-" {
        return std::fs::read_to_string(path);
    }
    std::io::read_to_string(std::io::stdin())
}

/// A positive whole number within JS safe-integer range for CLI flags.
pub fn parse_positive_int(value: f64, flag: &str, hint: &str) -> Result<usize, CliError> {
    if value.fract() != 0.0 || value <= 0.0 || value > 9_007_199_254_740_991.0 {
        return Err(CliError::usage(format!("Invalid {flag} value."), hint));
    }
    Ok(value as usize)
}

pub fn parse_opt_positive_int(
    value: Option<f64>,
    flag: &str,
    hint: &str,
) -> Result<Option<usize>, CliError> {
    value.map(|v| parse_positive_int(v, flag, hint)).transpose()
}

/// `--limit`: a positive whole number.
pub fn parse_limit(value: Option<f64>) -> Result<Option<usize>, CliError> {
    parse_opt_positive_int(
        value,
        "--limit",
        "Provide a positive integer, for example --limit 20.",
    )
}

pub(crate) const LOCATE_TIMEOUT_MS: u64 = 10_000;
const LOCATE_POLL_MS: u64 = 500;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JsonBuildSource {
    pub(crate) build_url: String,
    pub(crate) build_number: i64,
}

/// Captures `(last_build_number, highest_queue_id)` before a non-idempotent
/// restart/replay POST so pre-existing builds and queue items are ignored.
pub(crate) async fn capture_caused_build_baseline(
    session: &Session,
    job_url: &str,
    fallback_build_number: i64,
) -> Result<(i64, i64), CliError> {
    let (last_build, queue_items) = tokio::join!(
        session.client.get_last_build(job_url),
        session.client.list_queue_items(),
    );
    let after_build_number = last_build?.map_or(fallback_build_number, |l| l.build_number);
    let after_queue_id = queue_items?.iter().map(|item| item.id).fold(0, i64::max);
    Ok((after_build_number, after_queue_id))
}

/// Prints the started/queued/timeout follow-up line for a restart or replay.
pub(crate) fn print_caused_build_started(
    action: &str,
    job_url: &str,
    started: Option<&TriggerBuildResult>,
) {
    if let Some(build_url) = started.and_then(|s| s.build_url.as_deref()) {
        print_ok(&format!("Build started at {build_url}."));
    } else if let Some(queue_url) = started.and_then(|s| s.queue_url.as_deref()) {
        print_ok(&format!("Build queued at {queue_url}."));
    } else {
        print_warning(&format!(
            "Jenkins accepted the {action}, but its build did not appear within {}s. Find it with: jenkins-cli history {job_url}",
            LOCATE_TIMEOUT_MS / 1000,
        ));
    }
}

/// Polls `find` until a caused build or queue item appears, or the locate window expires.
pub(crate) async fn locate_caused_build<F, Fut>(
    mut find: F,
) -> Result<Option<TriggerBuildResult>, CliError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<TriggerBuildResult>, CliError>>,
{
    let deadline = Instant::now() + Duration::from_millis(LOCATE_TIMEOUT_MS);
    loop {
        let found = find().await?;
        if found.is_some() || Instant::now() >= deadline {
            return Ok(found);
        }
        tokio::time::sleep(Duration::from_millis(LOCATE_POLL_MS)).await;
    }
}
