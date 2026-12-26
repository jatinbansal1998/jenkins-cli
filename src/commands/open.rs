//! `open`: open a Jenkins job or build (or its console logs / test report) in
//! the default browser, or return the resolved URL with `--json`.

use serde::Serialize;

use super::{build_selector, open_session_with_target};
use crate::cli::args::GlobalArgs;
use crate::cli::commands::OpenArgs;
use crate::context::Context;
use crate::error::{CliError, ErrorCode};
use crate::jenkins::models::BuildPermalink;
use crate::jenkins::urls::canonical_job_url;
use crate::output::{emit_json_success, print_hint, print_line, print_ok};
use crate::process::open_in_browser;
use crate::session::{OutputMode, Session};
use crate::targets::{ResolvedTarget, UrlFlag, resolve_build_selector};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenReceipt {
    url: String,
    opened: bool,
}

pub async fn run(ctx: &Context, global: &GlobalArgs, args: &OpenArgs) -> Result<(), CliError> {
    let session = open_session_with_target(
        ctx,
        global,
        "open",
        &[
            (UrlFlag::BuildUrl, args.build_url.build_url.as_deref()),
            (UrlFlag::JobUrl, args.job.job_url.as_deref()),
        ],
    )?;
    if args.logs && args.tests {
        return Err(CliError::usage(
            "Use either --logs or --tests, not both.",
            vec![
                "Choose one destination page, or omit both to open the build or job page."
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
    let url = resolve_open_url(&session, &selector, args.logs, args.tests).await?;
    if session.mode == OutputMode::Json {
        emit_json_success("open", &OpenReceipt { url, opened: false });
        return Ok(());
    }
    if open_in_browser(&url) {
        print_ok(&format!("Opened {url}"));
    } else {
        print_line(&url);
        print_hint("Could not open the browser. Open the URL manually.");
    }
    Ok(())
}

async fn resolve_open_url(
    session: &Session,
    selector: &crate::targets::SelectorArgs,
    logs: bool,
    tests: bool,
) -> Result<String, CliError> {
    let suffix = if logs {
        Some("console")
    } else if tests {
        Some("testReport/")
    } else {
        None
    };
    match resolve_build_selector(session, selector, !session.interactive()).await? {
        ResolvedTarget::Build { build_url, .. } => Ok(append_suffix(&build_url, suffix)),
        ResolvedTarget::Job(target) => {
            if tests {
                let Some(completed) = session
                    .client
                    .get_permalink_build(&target.job_url, BuildPermalink::LastCompletedBuild)
                    .await?
                else {
                    return Err(CliError::new(
                        ErrorCode::NoCompletedBuild,
                        format!("No completed builds found for {}.", target.job_label),
                        vec![
                            "Wait for a build to finish, or omit --tests to open the job page."
                                .to_string(),
                        ],
                    ));
                };
                return Ok(append_suffix(&completed.build_url, suffix));
            }
            if suffix.is_some() {
                let Some(last) = session.client.get_last_build(&target.job_url).await? else {
                    return Err(CliError::new(
                        ErrorCode::NoBuilds,
                        format!("No builds found for {}.", target.job_label),
                        vec![
                            "Trigger a build first, or omit --logs/--tests to open the job page."
                                .to_string(),
                        ],
                    ));
                };
                return Ok(append_suffix(&last.build_url, suffix));
            }
            Ok(canonical_job_url(&target.job_url))
        }
        ResolvedTarget::Queue { .. } => Err(CliError::usage(
            "Open requires a job or build target.",
            vec![],
        )),
    }
}

fn append_suffix(base_url: &str, suffix: Option<&str>) -> String {
    let base = canonical_job_url(base_url);
    match suffix {
        Some(tail) => format!("{base}{tail}"),
        None => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_console_or_test_report_suffix_cleanly() {
        assert_eq!(
            append_suffix("https://ci/job/api/42", None),
            "https://ci/job/api/42/"
        );
        assert_eq!(
            append_suffix("https://ci/job/api/42/", Some("console")),
            "https://ci/job/api/42/console"
        );
        assert_eq!(
            append_suffix("https://ci/job/api/42", Some("testReport/")),
            "https://ci/job/api/42/testReport/"
        );
    }
}
