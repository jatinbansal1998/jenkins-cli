//! `build --from-stage <stage>`: restart a completed Declarative Pipeline
//! from a named stage, optionally watching it or streaming its logs.

use std::time::{Duration, Instant};

use serde::Serialize;

use super::build::{finish_watch, follow_triggered_build_logs, watch_triggered};
use super::input::{JsonInputAction, json_input_action};
use super::{ActiveBuild, build_selector};
use crate::cli::commands::BuildArgs;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::format::json::{JsonMutationTarget, json_trigger_target};
use crate::jenkins::http::{PostSubmission, RejectionKind, login_redirect_error};
use crate::jenkins::models::{BuildPermalink, TriggerBuildResult};
use crate::jobs::state::record_recent_job;
use crate::output::{emit_json_success, print_ok, print_warning};
use crate::session::{OutputMode, Session};
use crate::targets::{ResolvedTarget, SelectorArgs, resolve_build_selector};

const LOCATE_TIMEOUT_MS: u64 = 10_000;
const LOCATE_POLL_MS: u64 = 500;

struct RestartSource {
    job_url: String,
    job_label: String,
    build_url: String,
    build_number: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonSource {
    build_url: String,
    build_number: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RestartReceipt {
    source: JsonSource,
    stage: String,
    target: JsonMutationTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_inputs: Option<Vec<JsonInputAction>>,
}

pub async fn run_build_restart(
    ctx: &Context,
    session: &Session,
    args: &BuildArgs,
    requested_stage: &str,
    interval_ms: Option<u64>,
) -> Result<u8, CliError> {
    let selector = build_selector(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        None,
    )?;
    let source = resolve_restart_source(session, &selector, !session.interactive()).await?;
    let info = session.client.get_restart_info(&source.build_url).await?;
    if !info.restart_enabled {
        return Err(CliError::new(
            ErrorCode::RestartUnavailable,
            format!(
                "Build {} #{} cannot be restarted from a stage.",
                source.job_label, source.build_number
            ),
            vec![
                "Restart from stage requires a completed Declarative Pipeline build of an enabled job."
                    .to_string(),
            ],
        ));
    }
    let stage = resolve_stage_name(
        requested_stage,
        &info.restartable_stages,
        &format!("{} #{}", source.job_label, source.build_number),
    )?;

    let (last_build, queue_items) = tokio::join!(
        session.client.get_last_build(&source.job_url),
        session.client.list_queue_items(),
    );
    let after_build_number = last_build?.map_or(source.build_number, |l| l.build_number);
    let after_queue_id = queue_items?.iter().map(|item| item.id).fold(0, i64::max);

    let submission = session
        .client
        .restart_from_stage(&source.build_url, &stage)
        .await?;
    match &submission {
        PostSubmission::Rejected {
            kind: RejectionKind::Redirect | RejectionKind::HtmlPage,
            ..
        } => return Err(login_redirect_error("restart pipeline from stage")),
        PostSubmission::Rejected {
            http_status,
            detail,
            kind: RejectionKind::HttpError,
        } if *http_status < 500 => {
            return Err(rejection_error(
                *http_status,
                detail.as_deref(),
                &source,
                &stage,
            ));
        }
        _ => {}
    }

    let started =
        locate_restarted_build(session, &source, &stage, after_build_number, after_queue_id)
            .await?;
    if started.is_none() {
        match &submission {
            PostSubmission::Accepted => {}
            PostSubmission::Rejected {
                http_status,
                detail,
                ..
            } => {
                return Err(rejection_error(
                    *http_status,
                    detail.as_deref(),
                    &source,
                    &stage,
                ));
            }
            PostSubmission::Unconfirmed { reason } => {
                return Err(unknown_outcome_error(reason, &source, &stage));
            }
        }
    }

    record_recent_job(
        &session.cache_dir,
        &session.env.jenkins_url,
        &source.job_url,
    )
    .await;

    let structured = session.mode == OutputMode::Json;
    if !structured {
        print_restart_result(&source, &stage, started.as_ref());
    }

    if args.logs {
        let Some(started) = started else {
            return Err(not_found_to_follow(&source));
        };
        let active = ActiveBuild {
            build_url: started.build_url,
            build_number: started.build_number,
            queue_url: started.queue_url,
            baseline: after_build_number,
        };
        return follow_triggered_build_logs(ctx, session, &source.job_url, &active, interval_ms)
            .await;
    }

    let watch = args.watch == Some(true);
    if !watch {
        if structured {
            let target = started.unwrap_or_else(|| TriggerBuildResult {
                job_url: Some(source.job_url.clone()),
                ..TriggerBuildResult::default()
            });
            emit_json_success(
                "build",
                &RestartReceipt {
                    source: JsonSource {
                        build_url: source.build_url,
                        build_number: source.build_number,
                    },
                    stage,
                    target: json_trigger_target(&target),
                    result: None,
                    pending_inputs: None,
                },
            );
        }
        return Ok(0);
    }

    let Some(started) = started else {
        return Err(not_found_to_follow(&source));
    };
    let active = ActiveBuild {
        build_url: started.build_url.clone(),
        build_number: started.build_number,
        queue_url: started.queue_url.clone(),
        baseline: after_build_number,
    };
    let watched = watch_triggered(
        ctx,
        session,
        &source.job_label,
        &source.job_url,
        &active,
        interval_ms,
        !structured && session.interactive() && ctx.stdout_is_tty,
        structured,
        args.stop_on_input,
    )
    .await?;
    let code = finish_watch(ctx, &source.job_label, &watched)
        .await
        .unwrap_or(0);
    if structured {
        let target = TriggerBuildResult {
            build_url: watched.build_url.or(started.build_url),
            build_number: watched.build_number.or(started.build_number),
            ..started
        };
        let pending_inputs = watched.paused_for_input.then(|| {
            watched
                .pending_inputs
                .iter()
                .map(json_input_action)
                .collect()
        });
        emit_json_success(
            "build",
            &RestartReceipt {
                source: JsonSource {
                    build_url: source.build_url,
                    build_number: source.build_number,
                },
                stage,
                target: json_trigger_target(&target),
                result: Some(watched.result),
                pending_inputs,
            },
        );
    }
    Ok(code)
}

async fn resolve_restart_source(
    session: &Session,
    selector: &SelectorArgs,
    non_interactive: bool,
) -> Result<RestartSource, CliError> {
    match resolve_build_selector(session, selector, non_interactive).await? {
        ResolvedTarget::Build {
            job_url,
            job_label,
            build_url,
            build_number,
        } => Ok(RestartSource {
            job_url,
            job_label,
            build_url,
            build_number: build_number as i64,
        }),
        ResolvedTarget::Job(target) => {
            let Some(completed) = session
                .client
                .get_permalink_build(&target.job_url, BuildPermalink::LastCompletedBuild)
                .await?
            else {
                return Err(CliError::new(
                    ErrorCode::NoCompletedBuild,
                    format!("No completed builds found for {}.", target.job_label),
                    vec![
                        "Run a Declarative Pipeline build to completion first, or pass --build <number> or --build-url <url>."
                            .to_string(),
                    ],
                ));
            };
            Ok(RestartSource {
                job_url: target.job_url,
                job_label: target.job_label,
                build_url: completed.build_url,
                build_number: completed.build_number,
            })
        }
        ResolvedTarget::Queue { .. } => Err(CliError::usage(
            "Restarting from a stage requires a completed build or job target.",
            vec![],
        )),
    }
}

fn resolve_stage_name(
    requested: &str,
    available: &[String],
    source_label: &str,
) -> Result<String, CliError> {
    if let Some(exact) = available.iter().find(|s| s.as_str() == requested) {
        return Ok(exact.clone());
    }
    let ci: Vec<&String> = available
        .iter()
        .filter(|s| s.eq_ignore_ascii_case(requested))
        .collect();
    match ci.as_slice() {
        [only] => Ok((*only).clone()),
        [] => {
            let hint = if available.is_empty() {
                "No restartable stages were reported for this build.".to_string()
            } else {
                format!("Restartable stages: {}.", available.join(", "))
            };
            Err(CliError::new(
                ErrorCode::RestartStageNotFound,
                format!("Stage \"{requested}\" is not restartable on {source_label}."),
                vec![hint],
            ))
        }
        many => Err(CliError::new(
            ErrorCode::AmbiguousStageSelector,
            format!("Stage \"{requested}\" matches multiple restartable stages on {source_label}."),
            vec![format!(
                "Matching stages: {}. Pass the exact stage name.",
                many.iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )],
        )),
    }
}

async fn locate_restarted_build(
    session: &Session,
    source: &RestartSource,
    stage: &str,
    after_build_number: i64,
    after_queue_id: i64,
) -> Result<Option<TriggerBuildResult>, CliError> {
    let deadline = Instant::now() + Duration::from_millis(LOCATE_TIMEOUT_MS);
    loop {
        let found = session
            .client
            .find_restarted_build(
                &source.job_url,
                source.build_number,
                stage,
                after_build_number,
                after_queue_id,
            )
            .await?;
        if found.is_some() || Instant::now() >= deadline {
            return Ok(found);
        }
        tokio::time::sleep(Duration::from_millis(LOCATE_POLL_MS)).await;
    }
}

fn rejection_error(
    http_status: u16,
    detail: Option<&str>,
    source: &RestartSource,
    stage: &str,
) -> CliError {
    let label = format!("{} #{}", source.job_label, source.build_number);
    let tail = detail.map_or(".".to_string(), |d| format!(": {d}"));
    match http_status {
        401 | 403 => CliError::new(
            ErrorCode::JenkinsAuthError,
            format!("Jenkins refused to restart {label} from stage \"{stage}\"{tail}"),
            vec!["Restart from stage requires the Job/Build permission.".to_string()],
        ),
        404 => CliError::new(
            ErrorCode::RestartUnavailable,
            format!("Build {label} cannot be restarted from a stage."),
            vec![
                "Restart from stage works only for completed Declarative Pipeline builds."
                    .to_string(),
            ],
        ),
        _ => CliError::new(
            ErrorCode::RestartRejected,
            format!("Jenkins rejected restarting {label} from stage \"{stage}\"{tail}"),
            vec!["Nothing was queued. Fix the cause and try again.".to_string()],
        ),
    }
}

fn unknown_outcome_error(reason: &str, source: &RestartSource, stage: &str) -> CliError {
    CliError::new(
        ErrorCode::RestartOutcomeUnknown,
        format!(
            "Restarting {} #{} from stage \"{stage}\" could not be confirmed: {reason}",
            source.job_label, source.build_number
        ),
        vec![format!(
            "No restarted build appeared within {}s, but Jenkins may still start one. Check before retrying: jenkins-cli history --job-url {}",
            LOCATE_TIMEOUT_MS / 1000,
            source.job_url
        )],
    )
}

fn not_found_to_follow(source: &RestartSource) -> CliError {
    CliError::new(
        ErrorCode::NoActiveBuild,
        "The restarted build cannot be followed because it was not found.",
        vec![format!(
            "Find it with: jenkins-cli history --job-url {}",
            source.job_url
        )],
    )
}

fn print_restart_result(source: &RestartSource, stage: &str, started: Option<&TriggerBuildResult>) {
    print_ok(&format!(
        "Restarting {} #{} from stage \"{stage}\".",
        source.job_label, source.build_number
    ));
    if let Some(build_url) = started.and_then(|s| s.build_url.as_deref()) {
        print_ok(&format!("Build started at {build_url}."));
    } else if let Some(queue_url) = started.and_then(|s| s.queue_url.as_deref()) {
        print_ok(&format!("Build queued at {queue_url}."));
    } else {
        print_warning(&format!(
            "Jenkins accepted the restart, but its build did not appear within {}s. Find it with: jenkins-cli history --job-url {}",
            LOCATE_TIMEOUT_MS / 1000,
            source.job_url
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_stage_exact_then_unique_case_insensitive() {
        let stages = vec!["Prepare".to_string(), "Deliver".to_string()];
        assert_eq!(
            resolve_stage_name("Deliver", &stages, "app #1").unwrap(),
            "Deliver"
        );
        assert_eq!(
            resolve_stage_name("deliver", &stages, "app #1").unwrap(),
            "Deliver"
        );
        let missing = resolve_stage_name("Missing", &stages, "app #1").unwrap_err();
        assert_eq!(missing.code, ErrorCode::RestartStageNotFound);
        assert!(missing.hints[0].contains("Prepare, Deliver"));
    }

    #[test]
    fn ambiguous_case_insensitive_stage_fails() {
        let stages = vec!["Deploy".to_string(), "deploy".to_string()];
        let err = resolve_stage_name("DEPLOY", &stages, "app #1").unwrap_err();
        assert_eq!(err.code, ErrorCode::AmbiguousStageSelector);
    }
}
