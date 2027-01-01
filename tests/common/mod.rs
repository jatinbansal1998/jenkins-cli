#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;

use assert_cmd::Command;
use jenkins_cli::config::resolve::EnvConfig;
use jenkins_cli::jenkins::client::JenkinsClient;
use jenkins_cli::jenkins::http::{Http, HttpOptions};
use jenkins_cli::logger::Logger;
use jenkins_cli::session::{OutputMode, Session};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use wiremock::MockServer;

#[derive(Deserialize, Serialize)]
pub struct GoldenCase {
    pub name: String,
    pub args: Vec<String>,
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn cli_cases_path() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cli-golden/cli-cases.json"
    ))
}

pub fn golden_cases() -> Vec<GoldenCase> {
    serde_json::from_str(&std::fs::read_to_string(cli_cases_path()).unwrap()).unwrap()
}

/// The built binary with no credentials and a clean config/cache directory.
/// Seeds `update-state.json` so no run calls GitHub or leaves a detached
/// worker writing into a deleted `TempDir`.
pub fn anon_cli(home: &TempDir) -> Command {
    let config = home.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        config.join("update-state.json"),
        format!(r#"{{"lastCheckedAt":"{now}","minAllowedFetchedAt":"{now}"}}"#),
    )
    .unwrap();
    let mut command = Command::cargo_bin("jenkins-cli").unwrap();
    command
        .env_clear()
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("NO_COLOR", "1")
        .env("JENKINS_CLI_KEYRING_BACKEND", "null")
        .env("JENKINS_CLI_CONFIG_DIR", config)
        .env("XDG_CACHE_HOME", home.path().join("cache"));
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    command
}

/// A response recorded from the disposable controller by
/// `tests/integration/jenkins-recordings.test.ts`.
pub fn recorded(name: &str) -> serde_json::Value {
    let file = format!(
        "{}/tests/fixtures/jenkins-recorded/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The logger stays silent: debug is off and the client never logs errors
/// itself, so its directory is never created.
pub fn client_with_retries(
    base_url: &str,
    user: &str,
    timeout_ms: u64,
    transport_retries: u64,
    use_crumb: bool,
) -> JenkinsClient {
    let http = Http::new(HttpOptions {
        base_url: base_url.to_string(),
        user: user.to_string(),
        token: Box::new(|| Ok("secret-token".to_string())),
        anonymous: false,
        timeout_ms: Some(timeout_ms),
        transport_retries: Some(transport_retries),
        use_crumb,
        extra_ca_files: vec![],
        logger: Arc::new(Logger::new(
            std::env::temp_dir().join("jenkins-cli-client-tests"),
            "test",
        )),
    })
    .unwrap();
    JenkinsClient::new(http, user, None)
}

pub fn client_with(base_url: &str, user: &str, timeout_ms: u64, use_crumb: bool) -> JenkinsClient {
    client_with_retries(base_url, user, timeout_ms, 0, use_crumb)
}

pub fn client(base_url: &str, user: &str) -> JenkinsClient {
    client_with(base_url, user, 2_000, false)
}

/// A session on `server` for user `ci`, caching under `cache`.
pub fn session(server: &MockServer, cache: &TempDir) -> Session {
    Session {
        env: EnvConfig {
            jenkins_url: server.uri(),
            jenkins_user: "ci".to_string(),
            jenkins_api_token: "secret-token".to_string().into(),
            anonymous: false,
            profile_name: None,
            branch_param_default: "BRANCH".to_string(),
            use_crumb: false,
            folder_depth: 0,
            timeout_ms: None,
            transport_retries: None,
            token_storage: None,
            protected_profile_name: None,
            confirm_protected: false,
        },
        client: client(&server.uri(), "ci"),
        cache_dir: cache.path().to_path_buf(),
        mode: OutputMode::Plain,
        git: std::sync::OnceLock::new(),
    }
}
