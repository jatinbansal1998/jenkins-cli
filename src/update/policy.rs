//! The minimum-version policy.
//! `version-policy.json` on `main` names the oldest version allowed to run.
//! A detached worker caches it in `update-state.json` at most hourly, and
//! every start checks the cached copy, so a command never waits on GitHub.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{TimeDelta, Utc};

use super::command::{UpdateOptions, run_update};
use super::github::{GITHUB_API_BASE, GitHub, VersionPolicyFile};
use super::install::preferred_update_command;
use super::state::{UpdateState, is_due, read_update_state, update_update_state};
use super::version::{compare_versions, normalize_version_tag};
use crate::cli::startup::StartupFlags;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::logger::iso;
use crate::process::spawn_detached;
use crate::session::{ModeFlags, OutputMode};
use crate::util::{acquire_refresh_marker, create_private_dir};

/// The hidden command the detached worker runs.
pub const REFRESH_COMMAND: &str = "refresh-version-policy";
const REFRESH_MARKER_NAME: &str = "version-policy.refreshing";
/// A refresh marker older than this belongs to a worker that died.
const REFRESH_MARKER_TTL_MS: i64 = 60_000;
const REFRESH_INTERVAL: TimeDelta = TimeDelta::hours(1);
const FETCH_TIMEOUT: Duration = Duration::from_millis(800);

struct MarkerCleanup(PathBuf);

impl Drop for MarkerCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn refresh_marker_path(config_dir: &Path) -> PathBuf {
    config_dir.join(REFRESH_MARKER_NAME)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinimumVersionPolicy {
    /// Always `v`-prefixed strict SemVer.
    pub min_version: String,
    pub message: Option<String>,
}

pub fn parse_policy(file: VersionPolicyFile) -> Option<MinimumVersionPolicy> {
    let min_version = normalize_version_tag(file.min_version.as_deref()?);
    compare_versions(&min_version, "0.0.0")?;
    let message = file
        .message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    Some(MinimumVersionPolicy {
        min_version,
        message,
    })
}

pub fn minimum_version_error(
    current_version: &str,
    state: &UpdateState,
    update_command: &str,
) -> Option<CliError> {
    let min_version = state
        .min_allowed_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())?;
    if compare_versions(current_version, min_version)? != Ordering::Less {
        return None;
    }
    let message = match state
        .min_allowed_message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(m) => format!(
            "{m} (current: {current_version}, required: {min_version}, update: {update_command})"
        ),
        None => format!(
            "Minimum supported jenkins-cli version is {min_version}. Current version is {current_version}. Run `{update_command}` to update."
        ),
    };
    Some(CliError::new(
        ErrorCode::VersionUnsupported,
        message,
        [
            format!("Current version: {current_version}."),
            format!("Minimum required version: {min_version}."),
            format!("Run `{update_command}` to update."),
        ],
    ))
}

pub async fn enforce(
    ctx: &Context,
    current_version: &str,
    args: &[String],
    startup: &StartupFlags,
    state: &UpdateState,
) -> Result<(), CliError> {
    if matches!(
        startup.positionals.first().map(String::as_str),
        Some("update" | REFRESH_COMMAND)
    ) {
        return Ok(());
    }
    let Some(error) = minimum_version_error(current_version, state, preferred_update_command())
    else {
        return Ok(());
    };
    let mode = OutputMode::decide(
        ModeFlags {
            non_interactive: args
                .iter()
                .any(|a| a == "--non-interactive" || a == "--nonInteractive"),
            quiet: startup.quiet,
            json: startup.json,
            jsonl: startup.jsonl,
        },
        ctx.stdin_is_tty,
        ctx.stdout_is_tty,
    );
    if mode != OutputMode::Interactive {
        return Err(error);
    }
    let github = GitHub::new(GITHUB_API_BASE, current_version, None, &ctx.logger)
        .map_err(|_| error.clone())?
        .with_token(ctx.env.github_token());
    run_update(
        &github,
        &ctx.paths.config_dir,
        current_version,
        &UpdateOptions::default(),
    )
    .await
    .map_err(|_| error)
}

fn should_skip_refresh(args: &[String], startup: &StartupFlags) -> bool {
    args.iter()
        .any(|a| matches!(a.as_str(), "--help" | "-h" | "--version" | "-v"))
        || matches!(
            startup.positionals.first().map(String::as_str),
            Some("help" | REFRESH_COMMAND)
        )
}

pub fn kick_off_refresh(
    config_dir: &Path,
    args: &[String],
    startup: &StartupFlags,
    state: &UpdateState,
) {
    if should_skip_refresh(args, startup)
        || !is_due(
            state.min_allowed_fetched_at.as_deref(),
            Utc::now(),
            REFRESH_INTERVAL,
        )
    {
        return;
    }
    let marker = refresh_marker_path(config_dir);
    if create_private_dir(config_dir).is_err()
        || !acquire_refresh_marker(&marker, REFRESH_MARKER_TTL_MS)
    {
        return;
    }
    if spawn_detached(&[REFRESH_COMMAND]).is_err() {
        let _ = fs::remove_file(&marker);
    }
}

pub async fn refresh(ctx: &Context, current_version: &str) {
    let config_dir = &ctx.paths.config_dir;
    let _cleanup = MarkerCleanup(refresh_marker_path(config_dir));
    if !is_due(
        read_update_state(config_dir)
            .min_allowed_fetched_at
            .as_deref(),
        Utc::now(),
        REFRESH_INTERVAL,
    ) {
        return;
    }
    let Ok(github) = GitHub::new(
        GITHUB_API_BASE,
        current_version,
        Some(FETCH_TIMEOUT),
        &ctx.logger,
    ) else {
        return;
    };
    let github = github.with_token(ctx.env.github_token());
    let Some(policy) = github.version_policy().await.and_then(parse_policy) else {
        return;
    };
    let source_url = github.version_policy_url();
    let _ = update_update_state(config_dir, |s| {
        s.min_allowed_version = Some(policy.min_version);
        s.min_allowed_message = policy.message;
        s.min_allowed_fetched_at = Some(iso(Utc::now()));
        s.min_allowed_source_url = Some(source_url);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(min: Option<&str>, message: Option<&str>) -> Option<MinimumVersionPolicy> {
        parse_policy(VersionPolicyFile {
            min_version: min.map(str::to_string),
            message: message.map(str::to_string),
        })
    }

    #[test]
    fn policy_needs_a_strict_semver_minimum() {
        assert_eq!(
            policy(Some(" 1.1.0 "), Some("  Please update.  ")),
            Some(MinimumVersionPolicy {
                min_version: "v1.1.0".to_string(),
                message: Some("Please update.".to_string()),
            })
        );
        assert_eq!(policy(Some("v2.0.0"), Some("  ")).unwrap().message, None);
        assert_eq!(policy(Some("1.1"), None), None);
        assert_eq!(policy(Some(""), None), None);
        assert_eq!(policy(None, Some("x")), None);
        let parsed = |json: &str| parse_policy(serde_json::from_str(json).unwrap());
        assert_eq!(
            parsed(r#"{"minVersion":"2.0.0","message":42}"#),
            Some(MinimumVersionPolicy {
                min_version: "v2.0.0".to_string(),
                message: None,
            })
        );
        assert_eq!(parsed(r#"{"minVersion":2,"message":"x"}"#), None);
    }

    fn state(min: Option<&str>, message: Option<&str>) -> UpdateState {
        UpdateState {
            min_allowed_version: min.map(str::to_string),
            min_allowed_message: message.map(str::to_string),
            ..UpdateState::default()
        }
    }

    #[test]
    fn only_an_older_version_is_refused() {
        let cmd = "jenkins-cli update";
        assert!(minimum_version_error("1.1.1", &state(None, None), cmd).is_none());
        assert!(minimum_version_error("1.1.1", &state(Some("v1.1.0"), None), cmd).is_none());
        assert!(minimum_version_error("1.1.1", &state(Some("v1.1.1"), None), cmd).is_none());
        assert!(minimum_version_error("1.1.1", &state(Some("bogus"), None), cmd).is_none());

        let error = minimum_version_error("1.1.1", &state(Some("v2.0.0"), None), cmd).unwrap();
        assert_eq!(error.code, ErrorCode::VersionUnsupported);
        assert_eq!(error.exit_code(), 1);
        assert_eq!(
            error.message,
            "Minimum supported jenkins-cli version is v2.0.0. Current version is 1.1.1. Run `jenkins-cli update` to update."
        );
        assert_eq!(
            error.hints,
            [
                "Current version: 1.1.1.",
                "Minimum required version: v2.0.0.",
                "Run `jenkins-cli update` to update."
            ]
        );

        let custom = minimum_version_error(
            "1.1.1",
            &state(
                Some("v2.0.0"),
                Some("Please update jenkins-cli to continue."),
            ),
            cmd,
        )
        .unwrap();
        assert_eq!(
            custom.message,
            "Please update jenkins-cli to continue. (current: 1.1.1, required: v2.0.0, update: jenkins-cli update)"
        );
    }

    #[test]
    fn refresh_marker_blocks_duplicate_policy_workers_and_clears_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let marker = refresh_marker_path(dir.path());
        assert!(acquire_refresh_marker(&marker, REFRESH_MARKER_TTL_MS));
        assert!(
            !acquire_refresh_marker(&marker, REFRESH_MARKER_TTL_MS),
            "second concurrent caller must not start another refresh worker"
        );
        {
            let _cleanup = MarkerCleanup(marker.clone());
            assert!(marker.exists());
        }
        assert!(!marker.exists(), "MarkerCleanup must clear the marker");
        assert!(acquire_refresh_marker(&marker, REFRESH_MARKER_TTL_MS));
    }

    #[test]
    fn kick_off_refresh_skips_refresh_command_even_with_leading_flags() {
        let dir = tempfile::tempdir().unwrap();
        let args = vec!["--debug".to_string(), REFRESH_COMMAND.to_string()];
        let startup = StartupFlags::scan(&args);
        assert!(should_skip_refresh(&args, &startup));
        kick_off_refresh(dir.path(), &args, &startup, &UpdateState::default());
        assert!(
            !refresh_marker_path(dir.path()).exists(),
            "leading-flag refresh-version-policy must not spawn a duplicate worker"
        );

        let build_args = vec!["--debug".to_string(), "build".to_string()];
        assert!(!should_skip_refresh(
            &build_args,
            &StartupFlags::scan(&build_args)
        ));
    }
}
