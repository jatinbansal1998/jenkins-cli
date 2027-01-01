//! `job config`: print a job's or folder's raw config.xml, or replace it with `--apply`.

use serde::Serialize;

use super::{
    check_job_exclusivity, open_session_for_target, read_path_or_stdin, resolve_command_target,
};
use crate::cli::args::GlobalArgs;
use crate::cli::commands::ConfigArgs;
use crate::config::resolve::assert_protected_mutation_allowed;
use crate::context::Context;
use crate::error::CliError;
use crate::output::{emit_json_success, print_ok, write_stdout};
use crate::session::OutputMode;
use crate::targets::{TargetPolicy, resolve_job_target_explicit};

#[derive(Debug, Serialize)]
struct Applied {
    url: String,
}

pub async fn run(
    ctx: &Context,
    global: &GlobalArgs,
    args: &ConfigArgs,
    apply_count: usize,
) -> Result<(), CliError> {
    if apply_count > 1 {
        return Err(CliError::usage(
            "Pass --apply only once.",
            vec!["Remove the extra --apply and try again.".to_string()],
        ));
    }
    let target_args = resolve_command_target(&args.job, None, None, None, TargetPolicy::JobOnly)?;
    let session = open_session_for_target(ctx, global, "job config", &target_args)?;
    check_job_exclusivity(target_args.job.as_deref(), target_args.job_url.as_deref())?;
    let non_interactive = !session.interactive();
    let Some(path) = &args.apply else {
        if session.mode == OutputMode::Json {
            return Err(CliError::usage(
                "job config prints raw XML; --json only works with --apply.",
                vec!["Drop --json to print the config, or pass --apply <file>.".to_string()],
            ));
        }
        let target = resolve_job_target_explicit(
            &session,
            target_args.job.as_deref(),
            target_args.job_url.as_deref(),
            non_interactive,
        )
        .await?;
        let xml = session.client.get_job_config_xml(&target.job_url).await?;
        write_stdout(&if xml.ends_with('\n') {
            xml
        } else {
            format!("{xml}\n")
        });
        return Ok(());
    };
    assert_protected_mutation_allowed(&session.env)?;
    let config_xml = read_config_xml(path, "--apply")?;
    let target = resolve_job_target_explicit(
        &session,
        target_args.job.as_deref(),
        target_args.job_url.as_deref(),
        non_interactive,
    )
    .await?;
    session
        .client
        .update_job_config_xml(&target.job_url, &config_xml)
        .await?;
    if session.mode == OutputMode::Json {
        emit_json_success(
            "job config",
            &Applied {
                url: target.job_url,
            },
        );
    } else {
        print_ok(&format!("Updated config of {}", target.job_url));
    }
    Ok(())
}

/// A config.xml from a file, or from stdin when `path` is `-`.
pub fn read_config_xml(path: &str, flag: &str) -> Result<String, CliError> {
    let text = read_path_or_stdin(path).map_err(|error| {
        CliError::usage(
            format!("Cannot read config file {path}."),
            vec![
                error.to_string(),
                format!("Pass {flag} with a readable config.xml path, or - for stdin."),
            ],
        )
    })?;
    if text.trim().is_empty() {
        let source = if path == "-" {
            "from stdin".to_string()
        } else {
            format!("file {path}")
        };
        return Err(CliError::usage(
            format!("Config {source} is empty."),
            vec![],
        ));
    }
    Ok(text)
}
