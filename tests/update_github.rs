//! The updater against GitHub responses recorded by
//! `scripts/record-github-fixtures.ts` into `fixtures/github-recorded/`,
//! served by wiremock (a real HTTP server in this process). A case that needs
//! what an unauthenticated recording cannot show changes the recording in
//! code, as little as the case needs. Every test ends by checking that only
//! repo-ID URLs were used.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use jenkins_cli::error::{ErrorCause, ErrorCode};
use jenkins_cli::logger::Logger;
use jenkins_cli::update::command::{UpdateOptions, run_update_check_json};
use jenkins_cli::update::github::{GITHUB_REPO_ID, GitHub, Release, user_agent};
use jenkins_cli::update::install::{current_asset_name, download_and_install};
use jenkins_cli::update::state::read_update_state;
use jenkins_cli::update::version::Channel;
use serde_json::Value;
use tempfile::TempDir;
use wiremock::matchers::{header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const VERSION: &str = "2.0.0";
const OLD_BINARY: &[u8] = b"old binary, must survive a failed update";
/// The binary is opaque to the updater, which only hashes and writes it, so
/// a few bytes stand in for the real file.
const NEW_BINARY: &[u8] = b"new binary from the release";

fn repo_path(endpoint: &str) -> String {
    format!("/repositories/{GITHUB_REPO_ID}/{endpoint}")
}

/// A recording's `response` object.
fn recorded(name: &str) -> Value {
    let file = format!(
        "{}/tests/fixtures/github-recorded/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let recording: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    recording["response"].clone()
}

fn body(response: &Value) -> &str {
    response["body"].as_str().unwrap()
}

fn json_body(response: &Value) -> Value {
    serde_json::from_str(body(response)).unwrap()
}

/// `response` as recorded, with `body` in place of the recorded body.
fn serve(response: &Value, body: impl Into<Vec<u8>>) -> ResponseTemplate {
    ResponseTemplate::new(response["status"].as_u64().unwrap() as u16)
        .insert_header(
            "content-type",
            response["headers"]["content-type"].as_str().unwrap(),
        )
        .set_body_bytes(body)
}

fn serve_recorded(response: &Value) -> ResponseTemplate {
    serve(response, body(response))
}

/// Fails the test if any request left the repo-ID namespace, e.g. a
/// name-based `/repos/<owner>/<name>/...` URL.
async fn assert_only_repo_id_paths(api: &MockServer) {
    let requests = api.received_requests().await.unwrap();
    assert!(!requests.is_empty(), "the test made no API calls");
    for request in requests {
        let path = request.url.path();
        assert!(
            path.starts_with(&format!("/repositories/{GITHUB_REPO_ID}/"))
                && !path.contains("/repos/"),
            "unexpected API path {path}"
        );
    }
}

#[cfg(unix)]
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// The recorded release's asset id for `name`.
fn asset_id(release: &Value, name: &str) -> u64 {
    release["assets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|asset| asset["name"] == name)
        .unwrap_or_else(|| panic!("the recorded release has no {name}"))["id"]
        .as_u64()
        .unwrap()
}

#[tokio::test]
async fn stable_channel_reads_the_latest_release_by_repo_id() {
    let response = recorded("release-latest");
    let expected = json_body(&response);
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases/latest")))
        .and(header("accept", "application/vnd.github+json"))
        .and(header("user-agent", user_agent(VERSION).as_str()))
        .respond_with(serve_recorded(&response))
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    let release = github.latest_release(Channel::Stable).await.unwrap();
    assert_eq!(release.tag_name, expected["tag_name"]);
    let asset = current_asset_name().unwrap();
    assert_eq!(release.asset(asset).unwrap().id, asset_id(&expected, asset));
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn prerelease_channel_takes_the_newest_non_draft() {
    let response = recorded("releases");
    let mut releases = json_body(&response);
    // GitHub lists drafts only to collaborators, so the recording has none:
    // the newest release becomes one.
    releases[0]["draft"] = true.into();
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases")))
        .and(query_param("per_page", "20"))
        .respond_with(serve(&response, releases.to_string()))
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    let release = github.latest_release(Channel::Prerelease).await.unwrap();
    assert_eq!(release.tag_name, releases[1]["tag_name"]);
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn a_tag_and_the_version_policy_are_read_by_repo_id() {
    let tagged = recorded("release-by-tag");
    let tag = json_body(&tagged)["tag_name"].as_str().unwrap().to_string();
    let policy = recorded("version-policy");
    let expected_policy = json_body(&policy);
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path(&format!("releases/tags/{tag}"))))
        .respond_with(serve_recorded(&tagged))
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(repo_path("contents/version-policy.json")))
        .and(query_param("ref", "main"))
        .and(header("accept", "application/vnd.github.raw+json"))
        .respond_with(serve_recorded(&policy))
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    assert_eq!(github.release_by_tag(&tag).await.unwrap().tag_name, tag);
    let policy = github.version_policy().await.unwrap();
    assert_eq!(
        policy.min_version.as_deref(),
        expected_policy["minVersion"].as_str()
    );
    assert_eq!(
        policy.message.as_deref(),
        expected_policy["message"].as_str()
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn http_errors_fail_with_update_failed() {
    let missing = recorded("release-missing");
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(serve_recorded(&missing))
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    let error = github.latest_release(Channel::Stable).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert_eq!(error.message, "Failed to fetch release info (HTTP 404).");
    assert_eq!(github.version_policy().await, None);
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn check_json_reports_and_saves_the_channel() {
    let response = recorded("releases");
    let newest = json_body(&response)[0]["tag_name"]
        .as_str()
        .unwrap()
        .to_string();
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases")))
        .respond_with(serve_recorded(&response))
        .mount(&api)
        .await;
    let config = TempDir::new().unwrap();
    let logger = Logger::new(config.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();
    let options = UpdateOptions {
        tag: None,
        check: true,
        channel: Some("pre-release".to_string()),
    };

    // Older than every recorded release, so the newest one is an update.
    let check = run_update_check_json(&github, config.path(), "0.0.1", &options)
        .await
        .unwrap();
    assert_eq!(check.latest_version, newest);
    assert!(check.update_available);
    assert_eq!(check.channel, Channel::Prerelease);
    let state = read_update_state(config.path());
    assert_eq!(state.update_channel, Some(Channel::Prerelease));
    assert_eq!(
        state.last_checked_at.as_deref(),
        Some(check.checked_at.as_str())
    );
    assert_only_repo_id_paths(&api).await;
}

/// The recorded checksums file, with this platform's line carrying `hash`.
#[cfg(unix)]
fn checksums_with(hash: &str) -> String {
    let asset = current_asset_name().unwrap();
    let recorded = recorded("checksums-file");
    let mut replaced = 0;
    let lines: Vec<String> = body(&recorded)
        .lines()
        .map(|line| match line.split_once("  ") {
            Some((_, name)) if name == asset => {
                replaced += 1;
                format!("{hash}  {name}")
            }
            _ => line.to_string(),
        })
        .collect();
    assert_eq!(replaced, 1, "the recorded checksums name {asset} once");
    format!("{}\n", lines.join("\n"))
}

/// The recorded API plus two "file storage" servers, one per asset: the
/// asset endpoint answers with the recorded redirect, pointed at a local
/// server, so the redirect is followed for real.
struct Fixture {
    api: MockServer,
    _storage: [MockServer; 2],
    dir: TempDir,
    target: PathBuf,
    release: Release,
}

async fn install_fixture(checksums: String) -> Fixture {
    let latest = recorded("release-latest");
    let release_json = json_body(&latest);
    let redirect = recorded("checksums-redirect");
    let location = url::Url::parse(redirect["headers"]["location"].as_str().unwrap()).unwrap();
    let file = recorded("checksums-file");
    let api = MockServer::start().await;
    let storage = [MockServer::start().await, MockServer::start().await];
    let assets = [
        (current_asset_name().unwrap(), NEW_BINARY.to_vec()),
        ("checksums.txt", checksums.into_bytes()),
    ];
    for ((name, bytes), server) in assets.into_iter().zip(&storage) {
        Mock::given(method("GET"))
            .and(path(repo_path(&format!(
                "releases/assets/{}",
                asset_id(&release_json, name)
            ))))
            .and(header("accept", "application/octet-stream"))
            .respond_with(
                serve_recorded(&redirect)
                    .insert_header("location", format!("{}{}", server.uri(), location.path())),
            )
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path(location.path()))
            .respond_with(serve(&file, bytes))
            .mount(server)
            .await;
    }

    let dir = TempDir::new().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let target = bin.join("jenkins-cli");
    fs::write(&target, OLD_BINARY).unwrap();
    Fixture {
        api,
        _storage: storage,
        dir,
        target,
        release: serde_json::from_value(release_json).unwrap(),
    }
}

impl Fixture {
    async fn install(&self) -> Result<(), jenkins_cli::error::CliError> {
        let logger = Logger::new(self.dir.path().join("logs"), VERSION);
        let github = GitHub::new(&self.api.uri(), VERSION, None, &logger).unwrap();
        download_and_install(
            &github,
            &self.release,
            current_asset_name().unwrap(),
            &self.target,
        )
        .await
    }
}

fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name != "jenkins-cli")
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn a_verified_download_replaces_the_binary() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = install_fixture(checksums_with(&sha256_hex(NEW_BINARY))).await;

    fixture.install().await.unwrap();
    assert_eq!(fs::read(&fixture.target).unwrap(), NEW_BINARY);
    let mode = fs::metadata(&fixture.target).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(
        leftovers(fixture.target.parent().unwrap()),
        Vec::<String>::new()
    );
    assert_only_repo_id_paths(&fixture.api).await;
}

#[tokio::test]
async fn a_checksum_mismatch_leaves_the_binary_untouched() {
    // The recorded file as is: it lists the real release binary's hash.
    let fixture = install_fixture(body(&recorded("checksums-file")).to_string()).await;

    let error = fixture.install().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert!(
        error.message.starts_with("Checksum mismatch"),
        "{}",
        error.message
    );
    assert_eq!(fs::read(&fixture.target).unwrap(), OLD_BINARY);
    assert_eq!(
        leftovers(fixture.target.parent().unwrap()),
        Vec::<String>::new()
    );
    assert_only_repo_id_paths(&fixture.api).await;
}

#[tokio::test]
async fn rate_limit_403_reports_reset_window_and_token_hint() {
    let reset_epoch = Utc::now().timestamp() + 900;
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases")))
        .and(query_param("per_page", "20"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "application/json; charset=utf-8")
                .insert_header("x-ratelimit-limit", "60")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", reset_epoch.to_string())
                .set_body_json(serde_json::json!({
                    "message": "API rate limit exceeded for 203.0.113.10."
                })),
        )
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    let error = github
        .latest_release(Channel::Prerelease)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert!(
        error
            .message
            .starts_with("GitHub API rate limit exceeded while fetching release info; resets in "),
        "{}",
        error.message
    );
    assert!(error.message.ends_with(" UTC)."), "{}", error.message);
    let hints = error.hints.join("\n");
    assert!(hints.contains("60/hour"), "{hints}");
    assert!(
        hints.contains("GITHUB_TOKEN=$(gh auth token) jenkins-cli update"),
        "{hints}"
    );
    assert!(hints.contains("GH_TOKEN"), "{hints}");
    assert!(
        matches!(
            error.cause.as_deref(),
            Some(ErrorCause::Detail(d)) if d.contains("API rate limit exceeded for 203.0.113.10.")
        ),
        "{:?}",
        error.cause
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn secondary_rate_limit_429_uses_retry_after_header() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases/latest")))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("content-type", "application/json")
                .insert_header("retry-after", "90")
                .set_body_json(serde_json::json!({
                    "message": "You have exceeded a secondary rate limit."
                })),
        )
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    let error = github.latest_release(Channel::Stable).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert!(
        error
            .message
            .contains("while fetching release info; resets in 1m 30s ("),
        "{}",
        error.message
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn rate_limit_falls_back_to_token_and_never_sends_it_when_unauthenticated_succeeds() {
    let latest = recorded("release-latest");
    let expected = json_body(&latest);
    let token = "ghp_synthetic_fallback_token";

    // 1) Normal success: token is configured, but unauthenticated succeeds so
    //    no Authorization header is sent.
    {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(repo_path("releases/latest")))
            .respond_with(serve_recorded(&latest))
            .expect(1)
            .mount(&api)
            .await;
        let logs = TempDir::new().unwrap();
        let logger = Logger::new(logs.path().to_path_buf(), VERSION);
        let github = GitHub::new(&api.uri(), VERSION, None, &logger)
            .unwrap()
            .with_token(Some(token));

        let release = github.latest_release(Channel::Stable).await.unwrap();
        assert_eq!(release.tag_name, expected["tag_name"]);
        let requests = api.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            !requests[0].headers.contains_key("authorization"),
            "unauthenticated success must not send Authorization"
        );
    }

    // 2) Unauthenticated request hits 403 rate limit: retries once with Bearer token.
    {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(repo_path("releases/latest")))
            .and(header(
                "authorization",
                "Bearer ghp_synthetic_fallback_token",
            ))
            .respond_with(serve_recorded(&latest))
            .expect(1)
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path(repo_path("releases/latest")))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("content-type", "application/json")
                    .insert_header("x-ratelimit-remaining", "0")
                    .set_body_json(serde_json::json!({
                        "message": "API rate limit exceeded"
                    })),
            )
            .expect(1)
            .mount(&api)
            .await;
        let logs = TempDir::new().unwrap();
        let logger = Logger::new(logs.path().to_path_buf(), VERSION);
        logger.set_debug(true);
        let github = GitHub::new(&api.uri(), VERSION, None, &logger)
            .unwrap()
            .with_token(Some(token));

        let release = github.latest_release(Channel::Stable).await.unwrap();
        assert_eq!(release.tag_name, expected["tag_name"]);
        let requests = api.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].headers.contains_key("authorization"));
        assert_eq!(
            requests[1].headers.get("authorization").unwrap(),
            "Bearer ghp_synthetic_fallback_token"
        );
        // Token must never appear in API logs.
        for entry in fs::read_dir(logs.path()).unwrap() {
            let text = fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!text.contains("ghp_synthetic_fallback_token"), "{text}");
        }
        assert_only_repo_id_paths(&api).await;
    }
}

#[tokio::test]
async fn rate_limit_with_rejected_token_preserves_rate_limit_error_and_reports_retry_status() {
    let reset_epoch = Utc::now().timestamp() + 600;
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases/latest")))
        .and(header_exists("authorization"))
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("content-type", "application/json")
                .set_body_json(serde_json::json!({"message": "Bad credentials"})),
        )
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases/latest")))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "application/json")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", reset_epoch.to_string())
                .set_body_json(serde_json::json!({"message": "API rate limit exceeded"})),
        )
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger)
        .unwrap()
        .with_token(Some("ghp_expired_token"));

    let error = github.latest_release(Channel::Stable).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert!(
        error
            .message
            .starts_with("GitHub API rate limit exceeded while fetching release info; resets in "),
        "{}",
        error.message
    );
    let hints = error.hints.join("\n");
    assert!(
        hints.contains("Tried GITHUB_TOKEN/GH_TOKEN as a fallback, but GitHub returned HTTP 401."),
        "{hints}"
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn asset_download_token_fallback_does_not_leak_authorization_across_redirect() {
    let latest = recorded("release-latest");
    let release_json = json_body(&latest);
    let redirect = recorded("checksums-redirect");
    let location = url::Url::parse(redirect["headers"]["location"].as_str().unwrap()).unwrap();
    let file = recorded("checksums-file");
    let asset = Release {
        tag_name: release_json["tag_name"].as_str().unwrap().to_string(),
        assets: serde_json::from_value(release_json["assets"].clone()).unwrap(),
        prerelease: false,
        draft: false,
    }
    .asset("checksums.txt")
    .unwrap()
    .clone();

    let api = MockServer::start().await;
    let storage = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path(&format!("releases/assets/{}", asset.id))))
        .and(header("authorization", "Bearer ghp_asset_token"))
        .respond_with(
            serve_recorded(&redirect)
                .insert_header("location", format!("{}{}", storage.uri(), location.path())),
        )
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(repo_path(&format!("releases/assets/{}", asset.id))))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "application/json")
                .insert_header("x-ratelimit-remaining", "0")
                .set_body_json(serde_json::json!({"message": "API rate limit exceeded"})),
        )
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(location.path()))
        .respond_with(serve(&file, b"ok".to_vec()))
        .expect(1)
        .mount(&storage)
        .await;

    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger)
        .unwrap()
        .with_token(Some("ghp_asset_token"));

    let response = github.download_asset(&asset).await.unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"ok");
    let storage_requests = storage.received_requests().await.unwrap();
    assert_eq!(storage_requests.len(), 1);
    assert!(
        !storage_requests[0].headers.contains_key("authorization"),
        "Authorization header must not cross origin on redirect"
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn non_rate_limit_403_keeps_http_status_message_and_records_detail_cause() {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path("releases/latest")))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "text/html")
                .set_body_string("<html><head><title>Blocked</title></head><body>Blocked by corporate proxy</body></html>"),
        )
        .expect(1)
        .mount(&api)
        .await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

    let error = github.latest_release(Channel::Stable).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert_eq!(error.message, "Failed to fetch release info (HTTP 403).");
    assert!(
        matches!(
            error.cause.as_deref(),
            Some(ErrorCause::Detail(d)) if d.contains("Blocked by corporate proxy")
        ),
        "{:?}",
        error.cause
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn release_by_tag_rejects_path_traversal_before_calling_github() {
    let api = MockServer::start().await;
    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger)
        .unwrap()
        .with_token(Some("ghp_should_never_be_sent"));

    for bad in ["../user", "v1/../../user", "v1?foo=1", "v1#frag", ".."] {
        let error = github.release_by_tag(bad).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::UpdateFailed);
        assert!(error.message.contains("Invalid release tag"), "{error}");
    }
    assert!(
        api.received_requests().await.unwrap().is_empty(),
        "invalid tags must never issue HTTP requests"
    );
}

#[tokio::test]
async fn storage_origin_429_does_not_trigger_authenticated_api_retry() {
    let latest = recorded("release-latest");
    let release_json = json_body(&latest);
    let redirect = recorded("checksums-redirect");
    let location = url::Url::parse(redirect["headers"]["location"].as_str().unwrap()).unwrap();
    let asset = Release {
        tag_name: release_json["tag_name"].as_str().unwrap().to_string(),
        assets: serde_json::from_value(release_json["assets"].clone()).unwrap(),
        prerelease: false,
        draft: false,
    }
    .asset("checksums.txt")
    .unwrap()
    .clone();

    let api = MockServer::start().await;
    let storage = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path(&format!("releases/assets/{}", asset.id))))
        .respond_with(
            serve_recorded(&redirect)
                .insert_header("location", format!("{}{}", storage.uri(), location.path())),
        )
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(location.path()))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", i64::MAX.to_string())
                .set_body_string("storage throttled"),
        )
        .expect(1)
        .mount(&storage)
        .await;

    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger)
        .unwrap()
        .with_token(Some("ghp_should_not_retry_storage"));

    let error = github.download_asset(&asset).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert_eq!(
        error.message,
        "Failed to download checksums.txt (HTTP 429)."
    );
    let hints = error.hints.join("\n");
    assert!(
        !hints.contains("GITHUB_TOKEN") && !hints.contains("GH_TOKEN"),
        "storage-origin 429 must not suggest GitHub API tokens: {hints}"
    );
    assert!(
        matches!(
            error.cause.as_deref(),
            Some(ErrorCause::Detail(d)) if d.contains("storage throttled")
        ),
        "{:?}",
        error.cause
    );
    let api_requests = api.received_requests().await.unwrap();
    assert_eq!(api_requests.len(), 1);
    assert!(!api_requests[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn storage_origin_429_after_authenticated_api_retry_does_not_blame_token() {
    let latest = recorded("release-latest");
    let release_json = json_body(&latest);
    let redirect = recorded("checksums-redirect");
    let location = url::Url::parse(redirect["headers"]["location"].as_str().unwrap()).unwrap();
    let asset = Release {
        tag_name: release_json["tag_name"].as_str().unwrap().to_string(),
        assets: serde_json::from_value(release_json["assets"].clone()).unwrap(),
        prerelease: false,
        draft: false,
    }
    .asset("checksums.txt")
    .unwrap()
    .clone();

    let api = MockServer::start().await;
    let storage = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(repo_path(&format!("releases/assets/{}", asset.id))))
        .and(header("authorization", "Bearer ghp_retry_then_storage_429"))
        .respond_with(
            serve_recorded(&redirect)
                .insert_header("location", format!("{}{}", storage.uri(), location.path())),
        )
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(repo_path(&format!("releases/assets/{}", asset.id))))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "application/json")
                .insert_header("x-ratelimit-remaining", "0")
                .set_body_json(serde_json::json!({"message": "API rate limit exceeded"})),
        )
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path(location.path()))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "60")
                .set_body_string("storage throttled"),
        )
        .expect(1)
        .mount(&storage)
        .await;

    let logs = TempDir::new().unwrap();
    let logger = Logger::new(logs.path().to_path_buf(), VERSION);
    let github = GitHub::new(&api.uri(), VERSION, None, &logger)
        .unwrap()
        .with_token(Some("ghp_retry_then_storage_429"));

    let error = github.download_asset(&asset).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::UpdateFailed);
    assert_eq!(
        error.message,
        "Failed to download checksums.txt (HTTP 429)."
    );
    let hints = error.hints.join("\n");
    assert!(
        !hints.contains("GITHUB_TOKEN") && !hints.contains("GH_TOKEN"),
        "storage-origin 429 after API fallback must not blame GitHub API tokens: {hints}"
    );
    assert_only_repo_id_paths(&api).await;
}

#[tokio::test]
async fn body_only_403_rate_limit_and_token_retry_rate_limit_and_transport_errors() {
    // 1) Body-only 403 rate limit (no x-ratelimit-remaining / retry-after headers).
    {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(repo_path("releases/latest")))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("content-type", "application/json")
                    .set_body_json(serde_json::json!({
                        "message": "API rate limit exceeded for 203.0.113.10."
                    })),
            )
            .expect(1)
            .mount(&api)
            .await;
        let logs = TempDir::new().unwrap();
        let logger = Logger::new(logs.path().to_path_buf(), VERSION);
        let github = GitHub::new(&api.uri(), VERSION, None, &logger).unwrap();

        let error = github.latest_release(Channel::Stable).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::UpdateFailed);
        assert!(
            error
                .message
                .starts_with("GitHub API rate limit exceeded while fetching release info"),
            "{}",
            error.message
        );
        assert_only_repo_id_paths(&api).await;
    }

    // 2) AuthRetryOutcome::RateLimited: both unauthenticated and token fallback hit rate limits.
    {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(repo_path("releases/latest")))
            .and(header_exists("authorization"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("content-type", "application/json")
                    .insert_header("retry-after", "120")
                    .set_body_json(serde_json::json!({
                        "message": "API rate limit exceeded for authenticated user"
                    })),
            )
            .expect(1)
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path(repo_path("releases/latest")))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("content-type", "application/json")
                    .insert_header("x-ratelimit-remaining", "0")
                    .set_body_json(serde_json::json!({"message": "API rate limit exceeded"})),
            )
            .expect(1)
            .mount(&api)
            .await;
        let logs = TempDir::new().unwrap();
        let logger = Logger::new(logs.path().to_path_buf(), VERSION);
        let github = GitHub::new(&api.uri(), VERSION, None, &logger)
            .unwrap()
            .with_token(Some("ghp_also_limited"));

        let error = github.latest_release(Channel::Stable).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::UpdateFailed);
        assert!(
            error.message.starts_with(
                "GitHub API rate limit exceeded while fetching release info; resets in "
            ),
            "{}",
            error.message
        );
        let hints = error.hints.join("\n");
        assert!(hints.contains("also reached its API rate limit"), "{hints}");
        assert_only_repo_id_paths(&api).await;
    }

    // 3) AuthRetryOutcome::Transport: unauthenticated request hits 403 rate limit,
    //    then the authenticated retry encounters an abrupt socket drop.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            // Request 1: return 403 rate limit with Connection: close.
            let (mut sock1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock1.read(&mut buf).await;
            let body = r#"{"message":"API rate limit exceeded"}"#;
            let resp = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nX-RateLimit-Remaining: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock1.write_all(resp.as_bytes()).await.unwrap();
            drop(sock1);

            // Request 2 (authenticated fallback): accept and close immediately without a response.
            let (mut sock2, _) = listener.accept().await.unwrap();
            let _ = sock2.read(&mut buf).await;
            drop(sock2);
        });

        let logs = TempDir::new().unwrap();
        let logger = Logger::new(logs.path().to_path_buf(), VERSION);
        let github = GitHub::new(&format!("http://{addr}"), VERSION, None, &logger)
            .unwrap()
            .with_token(Some("ghp_transport_retry"));

        let error = github.latest_release(Channel::Stable).await.unwrap_err();
        server_task.await.unwrap();
        assert_eq!(error.code, ErrorCode::UpdateFailed);
        assert!(
            error
                .message
                .starts_with("GitHub API rate limit exceeded while fetching release info"),
            "{}",
            error.message
        );
        let hints = error.hints.join("\n");
        assert!(
            hints.contains("Tried GITHUB_TOKEN/GH_TOKEN as a fallback, but the retry failed:"),
            "{hints}"
        );
    }

    // 4) version_policy() falls back to GITHUB_TOKEN when unauthenticated hits 403 rate limit.
    {
        let policy = recorded("version-policy");
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(repo_path("contents/version-policy.json")))
            .and(header("authorization", "Bearer ghp_policy_token"))
            .respond_with(serve_recorded(&policy))
            .expect(1)
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path(repo_path("contents/version-policy.json")))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("content-type", "application/json")
                    .insert_header("x-ratelimit-remaining", "0")
                    .set_body_json(serde_json::json!({"message": "API rate limit exceeded"})),
            )
            .expect(1)
            .mount(&api)
            .await;
        let logs = TempDir::new().unwrap();
        let logger = Logger::new(logs.path().to_path_buf(), VERSION);
        let github = GitHub::new(&api.uri(), VERSION, None, &logger)
            .unwrap()
            .with_token(Some("ghp_policy_token"));

        assert!(github.version_policy().await.is_some());
        assert_only_repo_id_paths(&api).await;
    }
}
