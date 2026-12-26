//! `annotate`: pin a build (`--keep`/`--no-keep`) and set its display name
//! (`--name`) or description (`--description`).

use serde::Serialize;

use super::{build_selector, open_session_with_target, read_path_or_stdin};
use crate::cli::args::GlobalArgs;
use crate::cli::commands::AnnotateArgs;
use crate::config::resolve::assert_protected_mutation_allowed;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::jenkins::models::BuildAnnotations;
use crate::output::{emit_json_success, print_line, print_ok};
use crate::session::{OutputMode, Session};
use crate::targets::{ResolvedTarget, UrlFlag, resolve_build_selector};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnnotateReceipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    build_number: Option<i64>,
    build_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    keep_log: bool,
}

pub async fn run(ctx: &Context, global: &GlobalArgs, args: &AnnotateArgs) -> Result<(), CliError> {
    let session = open_session_with_target(
        ctx,
        global,
        "annotate",
        &[
            (UrlFlag::BuildUrl, args.build_url.build_url.as_deref()),
            (UrlFlag::JobUrl, args.job.job_url.as_deref()),
        ],
    )?;
    if args.name.is_none() && args.description.is_none() && args.keep.is_none() {
        return Err(CliError::usage(
            "Specify at least one change: --name, --description, --keep, or --no-keep.",
            vec![
                "Example: jenkins-cli annotate --job api --build 42 --keep --name \"v2.1.0\""
                    .to_string(),
            ],
        ));
    }
    let selector = build_selector(
        &args.job,
        args.build.build.as_deref(),
        args.build_url.build_url.as_deref(),
        None,
    )?;
    assert_protected_mutation_allowed(&session.env)?;

    let description = match args.description.as_deref() {
        Some("-") => Some(read_path_or_stdin("-").map_err(|e| {
            CliError::usage(
                "Cannot read --description from standard input.",
                vec![e.to_string()],
            )
        })?),
        Some(text) => Some(text.to_string()),
        None => None,
    };

    let (build_url, label) = resolve_annotate_target(&session, &selector).await?;
    let current = session.client.get_build_annotations(&build_url).await?;

    if let Some(name) = args.name.as_deref() {
        let desc = description
            .as_deref()
            .or(current.description.as_deref())
            .unwrap_or("");
        session
            .client
            .set_build_config(&build_url, name, desc)
            .await?;
    } else if let Some(desc) = description.as_deref() {
        session
            .client
            .set_build_description(&build_url, desc)
            .await?;
    }

    if let Some(desired_keep) = args.keep
        && current.keep_log != desired_keep
    {
        session.client.toggle_keep_build(&build_url).await?;
    }

    let updated = session.client.get_build_annotations(&build_url).await?;
    if session.mode == OutputMode::Json {
        emit_json_success(
            "annotate",
            &AnnotateReceipt {
                build_number: updated.build_number,
                build_url: updated.build_url,
                display_name: updated.display_name,
                description: updated.description,
                keep_log: updated.keep_log,
            },
        );
    } else {
        print_annotations(&label, &updated);
    }
    Ok(())
}

async fn resolve_annotate_target(
    session: &Session,
    selector: &crate::targets::SelectorArgs,
) -> Result<(String, String), CliError> {
    match resolve_build_selector(session, selector, !session.interactive()).await? {
        ResolvedTarget::Build {
            build_url,
            job_label,
            build_number,
            ..
        } => Ok((build_url, format!("{job_label} #{build_number}"))),
        ResolvedTarget::Job(target) => {
            let Some(last) = session.client.get_last_build(&target.job_url).await? else {
                return Err(CliError::new(
                    ErrorCode::NoBuilds,
                    format!("No builds found for {}.", target.job_label),
                    vec![
                        "Trigger a build first, or pass --build <number> or --build-url <url>."
                            .to_string(),
                    ],
                ));
            };
            Ok((
                last.build_url,
                format!("{} #{}", target.job_label, last.build_number),
            ))
        }
        ResolvedTarget::Queue { .. } => Err(CliError::usage(
            "Annotating requires a build or job target.",
            vec![],
        )),
    }
}

fn print_annotations(label: &str, updated: &BuildAnnotations) {
    print_ok(&format!("Updated build {label}."));
    print_line(&format!("URL: {}", updated.build_url));
    if let Some(name) = updated.display_name.as_deref() {
        print_line(&format!("Name: {name}"));
    }
    print_line(&format!(
        "Keep forever: {}",
        if updated.keep_log { "yes" } else { "no" }
    ));
    if let Some(desc) = updated.description.as_deref() {
        print_line(&format!("Description: {desc}"));
    }
}
