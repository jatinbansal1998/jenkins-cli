//! The GitHub calls behind `update` and the version policy.
//!
//! Every call addresses the repo by its numeric ID, not its name. 1.x used
//! `repos/<owner>/<name>`: if that name were ever claimed by someone else
//! (a re-created repo, or a renamed or deleted account), every install would
//! download their binary. The ID survives renames and cannot be claimed.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::version::Channel;
use crate::error::{CliError, ErrorCode, IntoHints};
use crate::format::format_duration;
use crate::jenkins::http::{
    content_type_lower, error_detail_from_body, header_text, truncate_error_detail,
};
use crate::jenkins::models::lenient;
use crate::logger::{Logger, iso};
use crate::secret::Secret;

/// `gh api repos/jatinbansal1998/jenkins-cli -q .id` (unchanged by repo rename).
pub const GITHUB_REPO_ID: u64 = 1146710815;
pub const GITHUB_API_BASE: &str = "https://api.github.com";
/// For people only (user agent, help): never used to find releases.
pub const GITHUB_REPO_URL: &str = "https://github.com/jatinbansal1998/jenkins-cli";
const MAX_RELEASES_TO_SCAN: u32 = 20;

#[track_caller]
pub(super) fn update_failed(message: impl Into<String>, hints: impl IntoHints) -> CliError {
    CliError::new(ErrorCode::UpdateFailed, message, hints)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleaseAsset {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub assets: Vec<ReleaseAsset>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&ReleaseAsset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionPolicyFile {
    #[serde(default, deserialize_with = "lenient")]
    pub min_version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub message: Option<String>,
}

pub struct GitHub<'a> {
    http: reqwest::Client,
    api_base: String,
    timeout: Option<Duration>,
    token: Option<Secret>,
    logger: &'a Logger,
}

struct ErrorResponse {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl ErrorResponse {
    async fn from_response(response: reqwest::Response) -> ErrorResponse {
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response.text().await.unwrap_or_default();
        ErrorResponse {
            status,
            headers,
            body,
        }
    }

    fn detail(&self) -> Option<String> {
        if let Some(message) = github_error_message(&self.body) {
            return Some(truncate_error_detail(&message));
        }
        let ct = content_type_lower(&self.headers);
        error_detail_from_body(&ct, &self.body)
    }

    fn is_rate_limit(&self) -> bool {
        if self.status == 429 {
            return true;
        }
        if self.status != 403 {
            return false;
        }
        header_text(&self.headers, "x-ratelimit-remaining")
            .as_deref()
            .map(str::trim)
            == Some("0")
            || self.headers.contains_key("retry-after")
            || github_error_message(&self.body)
                .is_some_and(|m| m.to_ascii_lowercase().contains("rate limit"))
    }
}

enum AuthRetryOutcome {
    RateLimited(ErrorResponse),
    Http(ErrorResponse),
    Transport(reqwest::Error),
}

enum SendFailure {
    Transport(reqwest::Error),
    Http(ErrorResponse),
    RateLimitWithTokenRetry {
        initial: ErrorResponse,
        retry: AuthRetryOutcome,
    },
}

impl<'a> GitHub<'a> {
    pub fn new(
        api_base: &str,
        version: &str,
        timeout: Option<Duration>,
        logger: &'a Logger,
    ) -> Result<GitHub<'a>, CliError> {
        let http = reqwest::Client::builder()
            .user_agent(user_agent(version))
            .build()
            .map_err(|e| update_failed(format!("Unable to start the HTTP client: {e}"), ()))?;
        Ok(GitHub {
            http,
            api_base: api_base.trim_end_matches('/').to_string(),
            timeout,
            token: None,
            logger,
        })
    }

    /// Configures an optional GitHub token (`GITHUB_TOKEN` / `GH_TOKEN`) used
    /// only as a fallback if an unauthenticated request hits a rate limit.
    pub fn with_token(mut self, token: Option<&str>) -> Self {
        self.token = token
            .map(str::trim)
            .filter(|trimmed| !trimmed.is_empty())
            .map(|trimmed| {
                self.logger.register_secret(trimmed);
                Secret::from(trimmed)
            });
        self
    }

    fn repo_url(&self, endpoint: &str) -> String {
        format!("{}/repositories/{GITHUB_REPO_ID}/{endpoint}", self.api_base)
    }

    pub fn version_policy_url(&self) -> String {
        self.repo_url("contents/version-policy.json?ref=main")
    }

    pub async fn latest_release(&self, channel: Channel) -> Result<Release, CliError> {
        if channel == Channel::Stable {
            return self.fetch_release("releases/latest").await;
        }
        let releases: Vec<Release> = self
            .get_json(
                &format!("releases?per_page={MAX_RELEASES_TO_SCAN}"),
                "Unexpected releases payload from GitHub.",
            )
            .await?;
        releases
            .into_iter()
            .find(|r| !r.tag_name.is_empty() && !r.draft)
            .ok_or_else(|| {
                update_failed(
                    "No eligible GitHub releases were found.",
                    "Create a release or prerelease in GitHub before updating.",
                )
            })
    }

    pub async fn release_by_tag(&self, tag: &str) -> Result<Release, CliError> {
        self.fetch_release(&format!("releases/tags/{tag}")).await
    }

    async fn fetch_release(&self, endpoint: &str) -> Result<Release, CliError> {
        let msg = "Unexpected release payload from GitHub.";
        let release: Release = self.get_json(endpoint, msg).await?;
        if release.tag_name.is_empty() {
            return Err(update_failed(msg, ()));
        }
        Ok(release)
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        shape_msg: &str,
    ) -> Result<T, CliError> {
        let url = self.repo_url(endpoint);
        let default_hints = [
            "Check your network connection.",
            "GitHub API rate limits can also cause failures.",
        ];
        let response = self
            .send_with_fallback(&url, "application/vnd.github+json", true)
            .await
            .map_err(|failure| {
                failure_to_cli_error(
                    *failure,
                    "fetching release info",
                    |detail| format!("Failed to fetch release info ({detail})."),
                    &default_hints,
                    Utc::now(),
                )
            })?;
        let body = response.bytes().await.map_err(|e| {
            update_failed(
                format!("Failed to fetch release info ({e})."),
                default_hints,
            )
        })?;
        serde_json::from_slice(&body).map_err(|_| update_failed(shape_msg, ()))
    }

    /// Downloads a release asset by ID (no metadata timeout for large binaries).
    pub async fn download_asset(
        &self,
        asset: &ReleaseAsset,
    ) -> Result<reqwest::Response, CliError> {
        let url = self.repo_url(&format!("releases/assets/{}", asset.id));
        let default_hints = ["Check the release assets or try again later."];
        let action = format!("downloading {}", asset.name);
        self.send_with_fallback(&url, "application/octet-stream", false)
            .await
            .map_err(|failure| {
                failure_to_cli_error(
                    *failure,
                    &action,
                    |detail| format!("Failed to download {} ({detail}).", asset.name),
                    &default_hints,
                    Utc::now(),
                )
            })
    }

    pub async fn version_policy(&self) -> Option<VersionPolicyFile> {
        let response = self
            .send_with_fallback(
                &self.version_policy_url(),
                "application/vnd.github.raw+json",
                true,
            )
            .await
            .ok()?;
        serde_json::from_slice(&response.bytes().await.ok()?).ok()
    }

    async fn send_with_fallback(
        &self,
        url: &str,
        accept: &str,
        apply_timeout: bool,
    ) -> Result<reqwest::Response, Box<SendFailure>> {
        let response = self
            .send_once(url, accept, apply_timeout, false)
            .await
            .map_err(|e| Box::new(SendFailure::Transport(e)))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let initial = ErrorResponse::from_response(response).await;
        if !initial.is_rate_limit() || self.token.is_none() {
            return Err(Box::new(SendFailure::Http(initial)));
        }
        match self.send_once(url, accept, apply_timeout, true).await {
            Ok(retry) if retry.status().is_success() => Ok(retry),
            Ok(retry) => {
                let retry_err = ErrorResponse::from_response(retry).await;
                let outcome = if retry_err.is_rate_limit() {
                    AuthRetryOutcome::RateLimited(retry_err)
                } else {
                    AuthRetryOutcome::Http(retry_err)
                };
                Err(Box::new(SendFailure::RateLimitWithTokenRetry {
                    initial,
                    retry: outcome,
                }))
            }
            Err(error) => Err(Box::new(SendFailure::RateLimitWithTokenRetry {
                initial,
                retry: AuthRetryOutcome::Transport(error),
            })),
        }
    }

    async fn send_once(
        &self,
        url: &str,
        accept: &str,
        apply_timeout: bool,
        use_auth: bool,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = self.http.get(url).header(reqwest::header::ACCEPT, accept);
        if use_auth && let Some(token) = &self.token {
            req = req.bearer_auth(token.expose());
        }
        if apply_timeout && let Some(timeout) = self.timeout {
            req = req.timeout(timeout);
        }
        let now = Utc::now();
        let suffix = if use_auth { " (authenticated)" } else { "" };
        self.logger
            .log_api(&[format!("[{}] REQUEST GET {url}{suffix}", iso(now))], now);
        let response = req.send().await?;
        let now = Utc::now();
        self.logger.log_api(
            &[format!(
                "[{}] RESPONSE GET {url} -> {}",
                iso(now),
                response.status().as_u16()
            )],
            now,
        );
        Ok(response)
    }
}

fn failure_to_cli_error(
    failure: SendFailure,
    action: &str,
    default_message: impl FnOnce(String) -> String,
    default_hints: &[&str],
    now: DateTime<Utc>,
) -> CliError {
    match failure {
        SendFailure::Transport(error) => update_failed(
            default_message(error.to_string()),
            default_hints
                .iter()
                .map(|h| (*h).to_string())
                .collect::<Vec<_>>(),
        ),
        SendFailure::Http(resp) if resp.is_rate_limit() => {
            let suffix = rate_limit_reset_suffix(&resp.headers, now);
            let error = update_failed(
                format!("GitHub API rate limit exceeded while {action}{suffix}."),
                [
                    "Unauthenticated GitHub API requests share a 60/hour per-IP limit (common on VPNs and office networks).",
                    "Retry after the reset, or set GITHUB_TOKEN or GH_TOKEN to use an authenticated 5,000/hour limit.",
                ],
            );
            with_response_detail(error, &resp)
        }
        SendFailure::Http(resp) => {
            let error = update_failed(
                default_message(format!("HTTP {}", resp.status)),
                default_hints
                    .iter()
                    .map(|h| (*h).to_string())
                    .collect::<Vec<_>>(),
            );
            with_response_detail(error, &resp)
        }
        SendFailure::RateLimitWithTokenRetry { initial, retry } => match retry {
            AuthRetryOutcome::RateLimited(retry_resp) => {
                let suffix = rate_limit_reset_suffix(&retry_resp.headers, now);
                let error = update_failed(
                    format!("GitHub API rate limit exceeded while {action}{suffix}."),
                    [
                        "The GitHub token in GITHUB_TOKEN/GH_TOKEN has also reached its API rate limit.",
                        "Retry after the rate limit resets.",
                    ],
                );
                with_response_detail(error, &retry_resp)
            }
            AuthRetryOutcome::Http(retry_resp) => {
                let suffix = rate_limit_reset_suffix(&initial.headers, now);
                let error = update_failed(
                    format!("GitHub API rate limit exceeded while {action}{suffix}."),
                    [
                        "Unauthenticated GitHub API requests share a 60/hour per-IP limit (common on VPNs and office networks).".to_string(),
                        format!(
                            "Tried GITHUB_TOKEN/GH_TOKEN as a fallback, but GitHub returned HTTP {}.",
                            retry_resp.status
                        ),
                        "Retry after the reset, or update GITHUB_TOKEN/GH_TOKEN to a valid token with public read access.".to_string(),
                    ],
                );
                with_response_detail(error, &retry_resp)
            }
            AuthRetryOutcome::Transport(retry_err) => {
                let suffix = rate_limit_reset_suffix(&initial.headers, now);
                let error = update_failed(
                    format!("GitHub API rate limit exceeded while {action}{suffix}."),
                    [
                        "Unauthenticated GitHub API requests share a 60/hour per-IP limit (common on VPNs and office networks).".to_string(),
                        format!("Tried GITHUB_TOKEN/GH_TOKEN as a fallback, but the retry failed: {retry_err}"),
                    ],
                );
                with_response_detail(error, &initial)
            }
        },
    }
}

fn with_response_detail(error: CliError, resp: &ErrorResponse) -> CliError {
    match resp.detail() {
        Some(detail) => error.caused_by_detail(format!("GitHub HTTP {}: {detail}", resp.status)),
        None => error,
    }
}

fn github_error_message(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value.get("message")?.as_str()?.trim();
    (!message.is_empty()).then(|| message.to_string())
}

fn rate_limit_reset_suffix(headers: &HeaderMap, now: DateTime<Utc>) -> String {
    if let Some(secs) = header_text(headers, "retry-after")
        .as_deref()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&s| s > 0)
    {
        let reset_at = now + TimeDelta::seconds(secs);
        return format_reset_window(secs, reset_at);
    }
    if let Some(epoch) = header_text(headers, "x-ratelimit-reset")
        .as_deref()
        .and_then(|v| v.trim().parse::<i64>().ok())
        && let Some(reset_at) = DateTime::from_timestamp(epoch, 0)
    {
        let remaining_secs = epoch - now.timestamp();
        if remaining_secs > 0 {
            return format_reset_window(remaining_secs, reset_at);
        }
    }
    String::new()
}

fn format_reset_window(remaining_secs: i64, reset_at: DateTime<Utc>) -> String {
    let wait = format_duration(remaining_secs.saturating_mul(1000));
    format!("; resets in {wait} ({})", reset_at.format("%H:%M:%S UTC"))
}

pub fn user_agent(version: &str) -> String {
    let version = match version.trim() {
        "" => "unknown",
        trimmed => trimmed,
    };
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("jenkins-cli/{version} (+{GITHUB_REPO_URL}; platform={platform}; arch={arch})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_names_version_and_repo() {
        let agent = user_agent(" 2.0.0 ");
        assert!(
            agent.starts_with(
                "jenkins-cli/2.0.0 (+https://github.com/jatinbansal1998/jenkins-cli; platform="
            ),
            "{agent}"
        );
        assert!(agent.contains("; arch="), "{agent}");
        assert!(user_agent("").starts_with("jenkins-cli/unknown "));
    }
}
