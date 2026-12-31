//! The built binary against a fake Jenkins, only for what a real controller
//! cannot produce: an artifact whose `relativePath` escapes `--dest`, an
//! error page where a queue item should be, a history request whose range
//! Jenkins ignored, and a triggered build whose queue item is already gone.
//! The normal paths are proven by the real-Jenkins suites; following a
//! build, by `tests/build_follower.rs`.

use std::time::Duration;

use assert_cmd::Command;
use tempfile::TempDir;
use wiremock::matchers::{method, path, path_regex, query_param, query_param_contains};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The binary with only synthetic credentials in a clean environment.
/// Seeds `update-state.json` via `anon_cli` so no test spawns a detached
/// version-policy refresh against live GitHub while its `TempDir` is dropped.
fn cli(home: &TempDir, server: &MockServer) -> Command {
    let mut command = anon_cli(home);
    command
        .env("JENKINS_URL", server.uri())
        .env("JENKINS_USER", "ci")
        .env("JENKINS_API_TOKEN", "synthetic-token");
    command
}

/// A response recorded from the disposable controller by
/// `tests/integration/jenkins-recordings.test.ts`.
fn recorded(name: &str) -> serde_json::Value {
    let file = format!(
        "{}/tests/fixtures/jenkins-recorded/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[tokio::test]
async fn an_artifact_path_outside_dest_is_refused_before_it_is_downloaded() {
    let recording = recorded("build-artifacts");
    let request_path = recording["source"]["request"]["path"].as_str().unwrap();
    let (listing_path, query) = request_path.split_once("?tree=").unwrap();
    let build_path = listing_path.strip_suffix("api/json").unwrap();
    // Jenkins never lists a path outside the workspace, so the recorded
    // listing gets the smallest change that makes one: `../` before the
    // first artifact's path.
    let mut listing: serde_json::Value =
        serde_json::from_str(recording["response"]["body"].as_str().unwrap()).unwrap();
    let first = &mut listing["artifacts"][0]["relativePath"];
    *first = format!("../{}", first.as_str().unwrap()).into();
    let escaping = first.as_str().unwrap().to_string();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(listing_path))
        .and(query_param("tree", query))
        .respond_with(
            ResponseTemplate::new(recording["response"]["status"].as_u64().unwrap() as u16)
                .set_body_string(listing.to_string())
                .insert_header(
                    "content-type",
                    recording["response"]["headers"]["content-type"]
                        .as_str()
                        .unwrap(),
                ),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("/artifact/"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let home = TempDir::new().unwrap();
    let dest = home.path().join("out");
    let output = cli(&home, &server)
        .args([
            "artifacts",
            "--non-interactive",
            "--download",
            "--build-url",
        ])
        .arg(format!("{}{build_path}", server.uri()))
        .arg("--dest")
        .arg(&dest)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(&format!("ERROR: Unsafe artifact path: {escaping}.")),
        "{stderr}"
    );
}

/// Answers every GET of `path` with `body` and the recorded content type.
async fn serve(
    server: &MockServer,
    path_only: &str,
    status: u16,
    recording: &serde_json::Value,
    body: String,
) {
    Mock::given(method("GET"))
        .and(path(path_only))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_string(body)
                .insert_header(
                    "content-type",
                    recording["response"]["headers"]["content-type"]
                        .as_str()
                        .unwrap(),
                ),
        )
        .mount(server)
        .await;
}

/// #205: only a 404 means a queue item is gone. Any other failure is an
/// error, or `wait` and `logs` would fall back to a build that is not the
/// queued one and `cancel` would report the item as already gone.
#[tokio::test]
async fn a_queue_item_answered_with_an_error_page_is_an_error_not_gone() {
    // Jenkins' own page for a queue item it does not know, served with the
    // smallest change that makes the failure: its status, 500 for a broken
    // controller and 200 for a proxy that answers with an HTML page.
    let recording = recorded("queue-item-missing");
    let request_path = recording["source"]["request"]["path"].as_str().unwrap();
    let (item_path, _) = request_path.split_once("api/json").unwrap();
    let page = recording["response"]["body"].as_str().unwrap();
    let mut failures = Vec::new();
    for status in [500, 200] {
        let server = MockServer::start().await;
        serve(
            &server,
            &format!("{item_path}api/json"),
            status,
            &recording,
            page.to_string(),
        )
        .await;
        let queue_url = format!("{}{item_path}", server.uri());
        let home = TempDir::new().unwrap();
        for command in [
            vec!["wait", "--timeout", "10s"],
            vec!["logs"],
            vec!["cancel"],
        ] {
            let output = cli(&home, &server)
                .args(&command)
                .args(["--non-interactive", "--queue-url", &queue_url])
                // Bounds the run should a regression leave a command polling.
                .timeout(Duration::from_secs(30))
                .output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            if output.status.code() != Some(6)
                || !stderr.contains("while trying to fetch queue item")
            {
                failures.push(format!(
                    "HTTP {status}, {}: exit {:?}, {stderr}",
                    command[0],
                    output.status.code()
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The recorded builds of a job with four, newest first: what a controller
/// or proxy that ignores the `{start,end}` range of a history request
/// answers with, whatever range the request asks for.
fn recorded_history() -> (serde_json::Value, Vec<serde_json::Value>) {
    let recording = recorded("history-whole");
    let body: serde_json::Value =
        serde_json::from_str(recording["response"]["body"].as_str().unwrap()).unwrap();
    let builds = body["builds"].as_array().unwrap().clone();
    assert_eq!(builds.len(), 4, "the cases assume four builds");
    (recording, builds)
}

fn build_numbers(builds: &[serde_json::Value]) -> Vec<i64> {
    builds
        .iter()
        .map(|build| build["number"].as_i64().unwrap())
        .collect()
}

/// Runs `history` against a server that answers with `builds` in place of
/// the recorded ones; returns its header line and the table's build numbers.
async fn history_page(
    recording: &serde_json::Value,
    builds: Vec<serde_json::Value>,
    offset: u64,
    limit: u64,
) -> (String, Vec<i64>) {
    let request_path = recording["source"]["request"]["path"].as_str().unwrap();
    let (api_path, _) = request_path.split_once('?').unwrap();
    let mut body: serde_json::Value =
        serde_json::from_str(recording["response"]["body"].as_str().unwrap()).unwrap();
    body["builds"] = builds.into();
    let server = MockServer::start().await;
    serve(&server, api_path, 200, recording, body.to_string()).await;
    let job_url = format!(
        "{}{}",
        server.uri(),
        api_path.strip_suffix("api/json").unwrap()
    );
    let home = TempDir::new().unwrap();
    let output = cli(&home, &server)
        .args(["history", "--non-interactive", "--job-url", &job_url])
        .args([
            "--offset",
            &offset.to_string(),
            "--limit",
            &limit.to_string(),
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let header = stdout.lines().next().unwrap_or_default().to_string();
    let numbers = stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect();
    (header, numbers)
}

/// #146/#147: when Jenkins ignores the requested range, `history`
/// windows the whole list itself. With exactly one page plus the lookahead
/// build, only `lastBuild` shows the range was ignored.
#[tokio::test]
async fn history_pages_correctly_when_jenkins_ignores_the_requested_range() {
    let (recording, builds) = recorded_history();
    let numbers = build_numbers(&builds);
    for (offset, limit, more) in [(1, 1, " (more available)"), (1, 3, "")] {
        let (header, shown) = history_page(&recording, builds.clone(), offset, limit).await;
        assert_eq!(
            shown,
            numbers[offset as usize..(offset + limit) as usize],
            "offset {offset} limit {limit}"
        );
        assert!(
            header.starts_with(&format!(
                "OK: Showing builds {}-{} for ",
                offset + 1,
                offset + limit
            )) && header.ends_with(&format!("{more}.")),
            "offset {offset} limit {limit}: {header}"
        );
    }
}

/// #147: a malformed build entry is dropped only after the page is
/// windowed, so it neither hides the next page nor pulls the lookahead build
/// into this one.
#[tokio::test]
async fn a_malformed_build_neither_hides_the_next_page_nor_joins_this_one() {
    let (recording, mut builds) = recorded_history();
    let numbers = build_numbers(&builds);
    // The smallest change that makes an entry malformed: no build number.
    builds[1]["number"] = serde_json::Value::Null;
    // Four builds are a page of three plus the lookahead build, so at offset
    // 0 they read as a range Jenkins honoured.
    let (header, shown) = history_page(&recording, builds, 0, 3).await;
    assert_eq!(shown, [numbers[0], numbers[2]]);
    assert!(header.ends_with(" (more available)."), "{header}");
}

/// A recorded GET, mounted for its path and `tree` query with `body`.
async fn serve_recorded(
    server: &MockServer,
    recording: &serde_json::Value,
    request_path: &str,
    body: &serde_json::Value,
    times: Option<u64>,
) {
    let (path_only, tree) = request_path.split_once("?tree=").unwrap();
    let mock = Mock::given(method("GET"))
        .and(path(path_only))
        .and(query_param("tree", tree))
        .respond_with(
            ResponseTemplate::new(recording["response"]["status"].as_u64().unwrap() as u16)
                .insert_header(
                    "content-type",
                    recording["response"]["headers"]["content-type"]
                        .as_str()
                        .unwrap(),
                )
                .set_body_string(body.to_string()),
        );
    match times {
        // Mounted first and ranked first, so later reads fall through.
        Some(times) => mock.up_to_n_times(times).with_priority(1),
        None => mock,
    }
    .mount(server)
    .await;
}

/// Jenkins keeps the queue item a trigger created for minutes after the
/// build starts, so only a fake can name one that is already gone and leave
/// the watch to find the build by the job's builds. Before the trigger
/// someone else's build #5 is running; the watch must ignore it and follow
/// #6, the newest build above the baseline `build` read before the POST.
/// `tests/build_follower.rs` covers the follower's rules; this checks that
/// the trigger hands its baseline to the watch.
async fn trigger_with_a_gone_queue_item(server: &MockServer) -> String {
    let last_build = recorded("wait-last-build");
    let last_path = last_build["source"]["request"]["path"]
        .as_str()
        .unwrap()
        .to_string();
    let job_path = last_path.split_once("api/json").unwrap().0.to_string();
    let recorded_body: serde_json::Value =
        serde_json::from_str(last_build["response"]["body"].as_str().unwrap()).unwrap();
    // The baseline read and the first poll see #5 running; later polls #6.
    for (number, building, times) in [(5, true, Some(2)), (6, false, None)] {
        let mut answer = recorded_body.clone();
        answer["lastBuild"]["number"] = number.into();
        answer["lastBuild"]["building"] = building.into();
        answer["lastBuild"]["result"] = if building {
            serde_json::Value::Null
        } else {
            "SUCCESS".into()
        };
        serve_recorded(server, &last_build, &last_path, &answer, times).await;
    }
    // No parameter definitions: the trigger posts to `build`.
    Mock::given(method("GET"))
        .and(path(format!("{job_path}api/json")))
        .and(query_param_contains("tree", "parameterDefinitions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "_class": "hudson.model.FreeStyleProject",
            "property": []
        })))
        .mount(server)
        .await;
    let missing = recorded("queue-item-missing");
    let request_path = missing["source"]["request"]["path"].as_str().unwrap();
    let (item_path, _) = request_path.split_once("api/json").unwrap();
    let page = missing["response"]["body"].as_str().unwrap();
    serve(
        server,
        &format!("{item_path}api/json"),
        404,
        &missing,
        page.to_string(),
    )
    .await;
    let created = ResponseTemplate::new(201).insert_header("location", item_path);
    Mock::given(method("POST"))
        .and(path(format!("{job_path}build")))
        .respond_with(created)
        .expect(1)
        .mount(server)
        .await;

    let status = recorded("build-status");
    let status_body: serde_json::Value =
        serde_json::from_str(status["response"]["body"].as_str().unwrap()).unwrap();
    for (number, building) in [(5, true), (6, false)] {
        let mut answer = status_body.clone();
        answer["number"] = number.into();
        answer["building"] = building.into();
        answer["result"] = if building {
            serde_json::Value::Null
        } else {
            "SUCCESS".into()
        };
        Mock::given(method("GET"))
            .and(path(format!("{job_path}{number}/api/json")))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .mount(server)
            .await;
    }
    format!("{}{job_path}", server.uri())
}

#[tokio::test]
async fn a_build_watch_whose_queue_item_is_gone_ignores_a_build_running_before_the_trigger() {
    let server = MockServer::start().await;
    let job_url = trigger_with_a_gone_queue_item(&server).await;
    let home = TempDir::new().unwrap();
    let output = cli(&home, &server)
        .env("JENKINS_USE_CRUMB", "false")
        .args([
            "build",
            "--non-interactive",
            "--watch",
            "--interval",
            "50ms",
        ])
        .args(["--job-url", &job_url])
        .timeout(Duration::from_secs(30))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout {stdout}, stderr {stderr}");
    assert!(stdout.contains("#6 SUCCESS"), "{stdout}");
    assert!(!stdout.contains("#5"), "{stdout}");
}

/// The binary with no credentials and a clean config/cache directory.
fn anon_cli(home: &TempDir) -> Command {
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

#[tokio::test]
async fn anonymous_read_commands_work_without_credentials_or_authorization_header() {
    let server = MockServer::start().await;
    let uri = server.uri();

    let status_recording = recorded("build-status");
    let mut build_status: serde_json::Value =
        serde_json::from_str(status_recording["response"]["body"].as_str().unwrap()).unwrap();
    build_status["number"] = 42.into();
    build_status["building"] = false.into();
    build_status["result"] = "SUCCESS".into();
    build_status["url"] = format!("{uri}/job/app/42/").into();

    Mock::given(method("GET"))
        .and(path("/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jobs": [
                {
                    "_class": "hudson.model.FreeStyleProject",
                    "name": "app",
                    "fullName": "app",
                    "url": format!("{uri}/job/app/"),
                    "disabled": false,
                    "lastBuild": {
                        "number": 42,
                        "url": format!("{uri}/job/app/42/"),
                        "result": "SUCCESS",
                        "building": false
                    }
                }
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(build_status.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/jenkins/job/app/42/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json({
            let mut prefixed = build_status.clone();
            prefixed["url"] = format!("{uri}/jenkins/job/app/42/").into();
            prefixed
        }))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/jenkins/job/app/42/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/logText/progressiveText"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-text-size", "12")
                .set_body_string("hello world\n"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/testReport/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "passCount": 3,
            "failCount": 0,
            "skipCount": 0,
            "duration": 1.25,
            "suites": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "app",
            "fullName": "app",
            "url": format!("{uri}/job/app/"),
            "property": [],
            "builds": [build_status],
            "lastBuild": {
                "number": 42,
                "url": format!("{uri}/job/app/42/"),
                "result": "SUCCESS",
                "building": false
            }
        })))
        .mount(&server)
        .await;
    let queue_empty = recorded("queue-empty");
    serve(
        &server,
        "/queue/api/json",
        queue_empty["response"]["status"].as_u64().unwrap() as u16,
        &queue_empty,
        queue_empty["response"]["body"]
            .as_str()
            .unwrap()
            .to_string(),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/computer/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "totalExecutors": 2,
            "busyExecutors": 0,
            "computer": [
                {
                    "displayName": "Built-In Node",
                    "offline": false,
                    "temporarilyOffline": false,
                    "numExecutors": 2,
                    "executors": [{}, {}],
                    "assignedLabels": []
                }
            ]
        })))
        .mount(&server)
        .await;

    let home = TempDir::new().unwrap();
    let build_url = format!("{uri}/job/app/42/");
    let prefixed_build_url = format!("{uri}/jenkins/job/app/42/");
    let job_url = format!("{uri}/job/app/");

    let cases: &[Vec<&str>] = &[
        vec!["list", "--url", &uri, "--json"],
        vec!["queue", "--url", &uri, "--json"],
        vec!["nodes", "--url", &uri, "--json"],
        vec!["status", "--build-url", &build_url, "--json"],
        vec!["status", "--build-url", &prefixed_build_url, "--json"],
        vec!["wait", "--build-url", &build_url, "--json"],
        vec!["logs", "--build-url", &build_url, "--no-follow"],
        vec!["history", "--job-url", &job_url, "--limit", "1", "--json"],
        vec!["tests", "--build-url", &build_url, "--json"],
        vec!["job", "params", "--job-url", &job_url, "--json"],
        vec!["open", "--build-url", &build_url, "--json"],
    ];

    for args in cases {
        let output = anon_cli(&home)
            .args(args)
            .timeout(Duration::from_secs(15))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "args={args:?} exit={:?}\nstdout={stdout}\nstderr={stderr}",
            output.status.code()
        );
    }

    // Verify no Authorization header was ever sent.
    let received = server.received_requests().await.unwrap();
    assert!(!received.is_empty());
    for req in received {
        assert!(
            req.headers.get("authorization").is_none(),
            "unexpected Authorization header on {} {}",
            req.method,
            req.url
        );
    }
}

#[tokio::test]
async fn anonymous_reads_report_clear_auth_errors_on_403_redirect_and_commence_login() {
    let home = TempDir::new().unwrap();
    let commence_login_html = "<html><head><meta http-equiv='refresh' content='1;url=/securityRealm/commenceLogin?from=%2Fjob%2Fgradle-check%2F82497%2Fapi%2Fjson'/></head><body>Authentication required</body></html>";

    // 1) HTTP 403 HTML login page (like build.ci.opensearch.org).
    {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/job/gradle-check/82497/api/json"))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("content-type", "text/html;charset=utf-8")
                    .set_body_string(commence_login_html),
            )
            .mount(&server)
            .await;
        let build_url = format!("{}/job/gradle-check/82497/", server.uri());
        let output = anon_cli(&home)
            .args(["wait", "--build-url", &build_url, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "JENKINS_AUTH_ERROR", "{doc}");
        assert!(
            doc["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Authentication required"),
            "{doc}"
        );
        let hints = doc["error"]["hints"].to_string();
        assert!(hints.contains("jenkins-cli auth login"), "{doc}");
        assert!(hints.contains("requires authentication"), "{doc}");
    }

    // 2) HTTP 302 redirect to /securityRealm/commenceLogin.
    {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/job/gradle-check/api/json"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                "/securityRealm/commenceLogin?from=%2Fjob%2Fgradle-check%2Fapi%2Fjson",
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/securityRealm/commenceLogin"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html")
                    .set_body_string("<html>Login</html>"),
            )
            .mount(&server)
            .await;
        let job_url = format!("{}/job/gradle-check/", server.uri());
        let output = anon_cli(&home)
            .args(["status", "--job-url", &job_url, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "JENKINS_LOGIN_REDIRECT", "{doc}");
        assert!(
            doc["error"]["hints"]
                .to_string()
                .contains("jenkins-cli auth login"),
            "{doc}"
        );
    }

    // 3) HTTP 200 HTML /securityRealm/commenceLogin bounce from a proxy (status, tests, replay).
    {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/job/gradle-check/82497/api/json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html;charset=utf-8")
                    .set_body_string(commence_login_html),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/job/gradle-check/82497/replay/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html;charset=utf-8")
                    .set_body_string(commence_login_html),
            )
            .mount(&server)
            .await;
        let build_url = format!("{}/job/gradle-check/82497/", server.uri());
        let output = anon_cli(&home)
            .args(["status", "--build-url", &build_url, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "JENKINS_LOGIN_REDIRECT", "{doc}");

        let replay = anon_cli(&home)
            .args(["replay", "--build-url", &build_url, "--print-script"])
            .output()
            .unwrap();
        assert_eq!(replay.status.code(), Some(3));
        let stderr = String::from_utf8_lossy(&replay.stderr);
        assert!(stderr.contains("jenkins-cli auth login"), "{stderr}");
    }

    // 4) Public build status + HTTP 200 HTML login bounce on testReport/api/json.
    {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/job/gradle-check/82497/api/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "number": 82497,
                "building": false,
                "result": "SUCCESS",
                "url": format!("{}/job/gradle-check/82497/", server.uri())
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/job/gradle-check/82497/testReport/api/json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html;charset=utf-8")
                    .set_body_string(commence_login_html),
            )
            .mount(&server)
            .await;
        let build_url = format!("{}/job/gradle-check/82497/", server.uri());
        let output = anon_cli(&home)
            .args(["tests", "--build-url", &build_url, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "JENKINS_LOGIN_REDIRECT", "{doc}");
    }
}

#[tokio::test]
async fn mutating_commands_refuse_anonymous_sessions_before_contacting_jenkins() {
    let server = MockServer::start().await;
    let uri = server.uri();
    let job_url = format!("{uri}/job/api/");
    let build_url = format!("{uri}/job/api/42/");
    let home = TempDir::new().unwrap();

    let cases: &[Vec<&str>] = &[
        vec!["build", "api", "--url", &uri, "--without-params", "--json"],
        vec!["build", "--job-url", &job_url, "--without-params", "--json"],
        vec!["build", "--rerun", "--build-url", &build_url, "--json"],
        vec![
            "build",
            "--from-stage",
            "Deploy",
            "--build-url",
            &build_url,
            "--json",
        ],
        vec!["cancel", "--build-url", &build_url, "--json"],
        vec!["annotate", "--build-url", &build_url, "--keep", "--json"],
        vec![
            "job",
            "create",
            "new-job",
            "--url",
            &uri,
            "--copy-from",
            "api",
            "--json",
        ],
        vec![
            "job",
            "config",
            "--job-url",
            &job_url,
            "--apply",
            "-",
            "--json",
        ],
        vec![
            "replay",
            "--build-url",
            &build_url,
            "--script",
            "-",
            "--json",
        ],
        vec![
            "input",
            "approve",
            "--build-url",
            &build_url,
            "--yes",
            "--json",
        ],
        vec![
            "input",
            "abort",
            "--build-url",
            &build_url,
            "--yes",
            "--json",
        ],
    ];

    for args in cases {
        let output = anon_cli(&home)
            .args(args)
            .write_stdin("<project/>")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(3),
            "args={args:?} stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            doc["error"]["code"], "CREDENTIALS_MISSING",
            "{args:?}: {doc}"
        );
        assert_eq!(
            doc["error"]["message"], "Authentication is required for this command.",
            "{args:?}: {doc}"
        );
    }

    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "mutating commands must not contact Jenkins in anonymous mode"
    );
}

#[tokio::test]
async fn url_first_resolution_auto_matches_profiles_and_keeps_public_urls_anonymous() {
    let status_recording = recorded("build-status");
    let build_body = |number: i64, url: String| {
        let mut body: serde_json::Value =
            serde_json::from_str(status_recording["response"]["body"].as_str().unwrap()).unwrap();
        body["number"] = number.into();
        body["building"] = false.into();
        body["result"] = "SUCCESS".into();
        body["url"] = url.into();
        body.to_string()
    };

    let public_server = MockServer::start().await;
    let public_uri = public_server.uri();
    serve(
        &public_server,
        "/job/app/42/api/json",
        status_recording["response"]["status"].as_u64().unwrap() as u16,
        &status_recording,
        build_body(42, format!("{public_uri}/job/app/42/")),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&public_server)
        .await;

    let staging_server = MockServer::start().await;
    let staging_uri = staging_server.uri();
    serve(
        &staging_server,
        "/job/api/7/api/json",
        status_recording["response"]["status"].as_u64().unwrap() as u16,
        &status_recording,
        build_body(7, format!("{staging_uri}/job/api/7/")),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/job/api/7/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&staging_server)
        .await;

    let home = TempDir::new().unwrap();
    let config_dir = home.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("jenkins-cli-config.json"),
        serde_json::json!({
            "version": 2,
            "defaultProfile": "work",
            "profiles": {
                "work": {
                    "jenkinsUrl": "https://work.internal.example",
                    "jenkinsUser": "alice",
                    "jenkinsApiToken": "work-secret-token"
                },
                "staging": {
                    "jenkinsUrl": staging_uri,
                    "jenkinsUser": "bob",
                    "jenkinsApiToken": "staging-secret-token"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let public_build_url = format!("{public_uri}/job/app/42/");
    let staging_build_url = format!("{staging_uri}/job/api/7/");

    // 1) Unmatched public --build-url runs anonymously without --url and never leaks work/staging creds.
    let public_ok = anon_cli(&home)
        .args(["status", "--build-url", &public_build_url, "--json"])
        .output()
        .unwrap();
    assert!(
        public_ok.status.success(),
        "{}",
        String::from_utf8_lossy(&public_ok.stderr)
    );
    let public_reqs = public_server.received_requests().await.unwrap();
    assert!(!public_reqs.is_empty());
    for req in public_reqs {
        assert!(req.headers.get("authorization").is_none());
    }

    // 2) Non-default profile URL auto-selects staging without passing --profile staging.
    let staging_ok = anon_cli(&home)
        .args(["status", "--build-url", &staging_build_url, "--json"])
        .output()
        .unwrap();
    assert!(
        staging_ok.status.success(),
        "{}",
        String::from_utf8_lossy(&staging_ok.stderr)
    );
    let staging_reqs = staging_server.received_requests().await.unwrap();
    assert!(!staging_reqs.is_empty());
    for req in staging_reqs {
        let auth = req
            .headers
            .get("authorization")
            .expect("staging credentials sent")
            .to_str()
            .unwrap();
        assert!(auth.starts_with("Basic "), "{auth}");
        // Must be bob:staging-secret-token, never alice:work-secret-token.
        assert_eq!(
            auth, "Basic Ym9iOnN0YWdpbmctc2VjcmV0LXRva2Vu",
            "wrong credentials sent to staging"
        );
    }

    // 3) Explicit --profile work stays pinned and refuses cross-controller URLs.
    let blocked = anon_cli(&home)
        .args([
            "status",
            "--profile",
            "work",
            "--build-url",
            &public_build_url,
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(blocked.status.code(), Some(2));
    let doc: serde_json::Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "CROSS_CONTROLLER_URL", "{doc}");
    assert!(
        doc["error"]["hints"]
            .to_string()
            .contains(&format!("--url {public_uri} (without --profile)")),
        "{doc}"
    );
}

#[tokio::test]
async fn positional_resource_urls_auto_detect_kind_resolve_profiles_and_reject_conflicts() {
    let public_server = MockServer::start().await;
    let public_uri = public_server.uri();

    let status_recording = recorded("build-status");
    let mut build_status: serde_json::Value =
        serde_json::from_str(status_recording["response"]["body"].as_str().unwrap()).unwrap();
    build_status["number"] = 42.into();
    build_status["building"] = false.into();
    build_status["result"] = "SUCCESS".into();
    build_status["url"] = format!("{public_uri}/job/app/42/").into();

    // Standard job + build.
    Mock::given(method("GET"))
        .and(path("/job/app/42/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(build_status.clone()))
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/logText/progressiveText"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-text-size", "12")
                .set_body_string("hello world\n"),
        )
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/42/testReport/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "passCount": 2,
            "failCount": 0,
            "skipCount": 0,
            "duration": 0.5,
            "suites": []
        })))
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "app",
            "fullName": "app",
            "url": format!("{public_uri}/job/app/"),
            "property": [],
            "builds": [build_status],
            "lastBuild": {
                "number": 42,
                "url": format!("{public_uri}/job/app/42/"),
                "result": "SUCCESS",
                "building": false
            }
        })))
        .mount(&public_server)
        .await;

    // Context-prefixed nested folder build (`/jenkins/job/team/job/api/42/`).
    let mut prefixed_status = build_status.clone();
    prefixed_status["url"] = format!("{public_uri}/jenkins/job/team/job/api/42/").into();
    Mock::given(method("GET"))
        .and(path("/jenkins/job/team/job/api/42/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(prefixed_status))
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/jenkins/job/team/job/api/42/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&public_server)
        .await;

    // Numeric job name (`/job/42/`) and its build #1 (`/job/42/1/`).
    let mut numeric_build = build_status.clone();
    numeric_build["number"] = 1.into();
    numeric_build["url"] = format!("{public_uri}/job/42/1/").into();
    Mock::given(method("GET"))
        .and(path("/job/42/1/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(numeric_build.clone()))
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/42/1/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&public_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/42/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "name": "42",
            "fullName": "42",
            "url": format!("{public_uri}/job/42/"),
            "property": [],
            "builds": [numeric_build],
            "lastBuild": {
                "number": 1,
                "url": format!("{public_uri}/job/42/1/"),
                "result": "SUCCESS",
                "building": false
            }
        })))
        .mount(&public_server)
        .await;

    // Queue item that already transitioned to build #42 (rebased from recorded fixture).
    let started_recording = recorded("queue-item-started");
    let mut started_item: serde_json::Value =
        serde_json::from_str(started_recording["response"]["body"].as_str().unwrap()).unwrap();
    started_item["id"] = 9.into();
    started_item["task"]["name"] = "app".into();
    started_item["task"]["url"] = format!("{public_uri}/job/app/").into();
    started_item["executable"]["number"] = 42.into();
    started_item["executable"]["url"] = format!("{public_uri}/job/app/42/").into();
    serve(
        &public_server,
        "/queue/item/9/api/json",
        started_recording["response"]["status"].as_u64().unwrap() as u16,
        &started_recording,
        started_item.to_string(),
    )
    .await;

    // Separate staging controller matched via saved profile.
    let staging_server = MockServer::start().await;
    let staging_uri = staging_server.uri();
    let mut staging_status: serde_json::Value =
        serde_json::from_str(status_recording["response"]["body"].as_str().unwrap()).unwrap();
    staging_status["number"] = 7.into();
    staging_status["building"] = false.into();
    staging_status["result"] = "SUCCESS".into();
    staging_status["url"] = format!("{staging_uri}/job/api/7/").into();
    serve(
        &staging_server,
        "/job/api/7/api/json",
        status_recording["response"]["status"].as_u64().unwrap() as u16,
        &status_recording,
        staging_status.to_string(),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/job/api/7/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&staging_server)
        .await;

    let home = TempDir::new().unwrap();
    let config_dir = home.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("jenkins-cli-config.json"),
        serde_json::json!({
            "version": 2,
            "defaultProfile": "work",
            "profiles": {
                "work": {
                    "jenkinsUrl": "https://work.internal.example",
                    "jenkinsUser": "alice",
                    "jenkinsApiToken": "work-secret-token"
                },
                "staging": {
                    "jenkinsUrl": staging_uri,
                    "jenkinsUser": "bob",
                    "jenkinsApiToken": "staging-secret-token"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let build_url = format!("{public_uri}/job/app/42/");
    let prefixed_build_url = format!("{public_uri}/jenkins/job/team/job/api/42/");
    let job_url = format!("{public_uri}/job/app/");
    let numeric_job_url = format!("{public_uri}/job/42/");
    let numeric_build_url = format!("{public_uri}/job/42/1/");
    let queue_url = format!("{public_uri}/queue/item/9/");
    let staging_build_url = format!("{staging_uri}/job/api/7/");

    // 1) Positional build, job, numeric-job, context-prefixed, and queue URLs work anonymously.
    let ok_cases: &[Vec<&str>] = &[
        vec!["wait", &build_url, "--json"],
        vec!["status", &build_url, "--json"],
        vec!["status", &build_url, "--non-interactive"],
        vec!["status", &prefixed_build_url, "--json"],
        vec!["logs", &build_url, "--no-follow"],
        vec!["tests", &build_url, "--json"],
        vec!["open", &build_url, "--json"],
        vec!["status", &job_url, "--json"],
        vec!["status", &job_url, "--non-interactive"],
        vec!["history", &job_url, "--limit", "1", "--json"],
        vec!["job", "params", &job_url, "--json"],
        vec!["open", &job_url, "--json"],
        vec!["history", &numeric_job_url, "--limit", "1", "--json"],
        vec!["status", &numeric_job_url, "--build", "1", "--json"],
        vec!["status", &numeric_build_url, "--json"],
        vec!["wait", &queue_url, "--json"],
        vec!["logs", &queue_url, "--no-follow"],
    ];

    for args in ok_cases {
        let output = anon_cli(&home)
            .args(args)
            .timeout(Duration::from_secs(15))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "args={args:?} exit={:?}\nstdout={}\nstderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let public_reqs = public_server.received_requests().await.unwrap();
    assert!(!public_reqs.is_empty());
    for req in public_reqs {
        assert!(
            req.headers.get("authorization").is_none(),
            "unmatched positional URL must not send saved profile credentials"
        );
    }

    // 2) Positional URL matching a non-default profile auto-selects it without --profile.
    let staging_ok = anon_cli(&home)
        .args(["status", &staging_build_url, "--json"])
        .output()
        .unwrap();
    assert!(
        staging_ok.status.success(),
        "{}",
        String::from_utf8_lossy(&staging_ok.stderr)
    );
    let staging_reqs = staging_server.received_requests().await.unwrap();
    assert!(!staging_reqs.is_empty());
    for req in staging_reqs {
        assert_eq!(
            req.headers
                .get("authorization")
                .expect("staging auth header")
                .to_str()
                .unwrap(),
            "Basic Ym9iOnN0YWdpbmctc2VjcmV0LXRva2Vu"
        );
    }

    // 3) Malformed / non-resource URLs fail with INVALID_BUILD_SELECTOR (exit 2), never fuzzy search.
    let bad_root = format!("{public_uri}/");
    let bad_subpage = format!("{public_uri}/job/app/42/console");
    let bad_view = format!("{public_uri}/view/All/");
    for bad in [&bad_root, &bad_subpage, &bad_view] {
        let out = anon_cli(&home)
            .args(["wait", bad, "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad}");
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "INVALID_BUILD_SELECTOR", "{doc}");
    }

    // 4) Conflicting combinations with flags fail with INVALID_BUILD_SELECTOR (exit 2),
    //    even on mutating commands without credentials.
    let conflict_cases: &[Vec<&str>] = &[
        vec!["status", &build_url, "--job", "app", "--json"],
        vec!["status", &build_url, "--job-url", &job_url, "--json"],
        vec!["status", &build_url, "--build-url", &build_url, "--json"],
        vec!["status", &build_url, "--build", "42", "--json"],
        vec!["status", &job_url, "--job", "app", "--json"],
        vec!["status", &job_url, "--job-url", &job_url, "--json"],
        vec!["wait", &queue_url, "--job", "app", "--json"],
        vec!["wait", &queue_url, "--queue-url", &queue_url, "--json"],
        vec!["wait", &queue_url, "--build", "42", "--json"],
        vec!["annotate", &build_url, "--build", "2", "--keep", "--json"],
        vec!["cancel", &queue_url, "--build", "2", "--json"],
        vec![
            "input", "approve", &build_url, "--build", "2", "--yes", "--json",
        ],
        vec![
            "replay",
            &build_url,
            "--build",
            "2",
            "--script",
            "nonexistent.groovy",
            "--json",
        ],
    ];
    for args in conflict_cases {
        let out = anon_cli(&home).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            doc["error"]["code"], "INVALID_BUILD_SELECTOR",
            "args={args:?}: {doc}"
        );
    }

    // 5) Positional queue URL rejected on every command that does not accept queue URLs.
    let no_queue_commands: &[Vec<&str>] = &[
        vec!["status", &queue_url, "--json"],
        vec!["tests", &queue_url, "--json"],
        vec!["artifacts", &queue_url, "--json"],
        vec!["history", &queue_url, "--json"],
        vec!["job", "params", &queue_url, "--json"],
        vec!["job", "config", &queue_url, "--non-interactive"],
        vec!["open", &queue_url, "--json"],
        vec!["replay", &queue_url, "--print-script"],
        vec!["input", "list", &queue_url, "--json"],
        vec!["build", &queue_url, "--without-params", "--json"],
        vec!["annotate", &queue_url, "--keep", "--json"],
    ];
    for args in no_queue_commands {
        let out = anon_cli(&home).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("Queue item URLs are not supported by this command."),
            "args={args:?}: {combined}"
        );
    }

    // 6) Positional build URL rejected on job-only commands, plain build, and cancel --all.
    for args in [
        vec!["history", &build_url, "--json"],
        vec!["job", "params", &build_url, "--json"],
        vec!["job", "config", &build_url, "--non-interactive"],
    ] {
        let out = anon_cli(&home).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("Build URLs are not supported by this command."),
            "args={args:?}: {combined}"
        );
    }

    let plain_build = anon_cli(&home)
        .args(["build", &build_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(plain_build.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&plain_build.stdout)
            .contains("A build URL requires --rerun or --from-stage.")
    );

    for args in [
        vec!["cancel", &build_url, "--all", "--json"],
        vec!["cancel", &queue_url, "--all", "--json"],
    ] {
        let out = anon_cli(&home).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "args={args:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains("--all cancels all active builds of a job"),
            "args={args:?}"
        );
    }
}

#[tokio::test]
async fn view_prefixed_job_urls_cancel_matching_queued_builds() {
    let server = MockServer::start().await;
    let uri = server.uri();

    Mock::given(method("GET"))
        .and(path("/crumbIssuer/api/json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/queue/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [
                {
                    "id": 9,
                    "url": "queue/item/9/",
                    "cancelled": false,
                    "task": {
                        "name": "api",
                        "url": format!("{uri}/job/api/")
                    }
                }
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/api/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "_class": "hudson.model.FreeStyleProject",
            "name": "api",
            "fullName": "api",
            "url": format!("{uri}/job/api/"),
            "lastBuild": null,
            "builds": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/queue/item/9/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 9,
            "cancelled": false,
            "task": {
                "name": "api",
                "url": format!("{uri}/job/api/")
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/queue/cancelItem"))
        .and(query_param("id", "9"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&server)
        .await;

    let home = TempDir::new().unwrap();
    let view_job_url = format!("{uri}/view/All/job/api/");

    let cancel_all = cli(&home, &server)
        .args(["cancel", &view_job_url, "--all", "--json"])
        .output()
        .unwrap();
    assert!(
        cancel_all.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&cancel_all.stdout),
        String::from_utf8_lossy(&cancel_all.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&cancel_all.stdout).unwrap();
    assert_eq!(doc["data"]["jobUrl"], format!("{uri}/job/api/"));
    assert_eq!(doc["data"]["cancelled"].as_array().unwrap().len(), 1);
    assert_eq!(doc["data"]["cancelled"][0]["targetType"], "queue");

    let cancel_one = cli(&home, &server)
        .args(["cancel", &view_job_url, "--json"])
        .output()
        .unwrap();
    assert!(
        cancel_one.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&cancel_one.stdout),
        String::from_utf8_lossy(&cancel_one.stderr)
    );
    let one_doc: serde_json::Value = serde_json::from_slice(&cancel_one.stdout).unwrap();
    assert_eq!(one_doc["data"]["targetType"], "queue");
}

#[tokio::test]
async fn proxy_waf_403_decodes_entities_explains_proxy_block_and_logs_command() {
    let akamai_html = r#"<HTML><HEAD>
<TITLE>Access Denied</TITLE>
</HEAD><BODY>
<H1>Access Denied</H1>
You don't have permission to access "http&#58;&#47;&#47;jenkins&#46;example&#46;org&#47;api&#47;json&#63;" on this server.<P>
Reference&#32;&#35;18&#46;54f5d217&#46;1798366163&#46;333b66e4<BR>
https&#58;&#47;&#47;errors&#46;edgesuite&#46;net&#47;18&#46;54f5d217&#46;1798366163&#46;333b66e4
</BODY>
</HTML>"#;

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/json"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "text/html")
                .insert_header("server", "AkamaiGHost")
                .set_body_string(akamai_html),
        )
        .mount(&server)
        .await;

    let home = TempDir::new().unwrap();
    let output = cli(&home, &server)
        .args(["list", "--refresh", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "JENKINS_AUTH_ERROR", "{doc}");
    let message = doc["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            "A proxy or firewall in front of Jenkins returned HTTP 403 while trying to list jobs: "
        ),
        "{message}"
    );
    assert!(
        message.contains("http://jenkins.example.org/api/json?"),
        "{message}"
    );
    assert!(
        message.contains("Reference #18.54f5d217.1798366163.333b66e4"),
        "{message}"
    );
    assert!(
        message.contains("https://errors.edgesuite.net/18.54f5d217.1798366163.333b66e4"),
        "{message}"
    );
    assert!(!message.contains("&#58;"), "{message}");
    assert!(
        !message.contains("Access Denied Access Denied"),
        "{message}"
    );
    let hints = doc["error"]["hints"].to_string();
    assert!(hints.contains("WAF, CDN, or IP allowlist"), "{hints}");
    assert!(hints.contains("VPN"), "{hints}");

    // Verify error-*.log records the subcommand name cleanly.
    let log_dir = home.path().join("config");
    let log_file = std::fs::read_dir(&log_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("error-") && n.ends_with(".log"))
        })
        .expect("error log written");
    let log_text = std::fs::read_to_string(log_file).unwrap();
    assert!(log_text.contains("\n  command: list\n"), "{log_text}");
}

#[tokio::test]
async fn real_jenkins_403_with_x_jenkins_header_is_not_misclassified_as_proxy_block() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/json"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "text/html")
                .insert_header("x-jenkins", "2.479.1")
                .set_body_string(
                    "<html><head><title>Access Denied</title></head><body><h1>Access Denied</h1><p>ci is missing the Overall/Read permission (Reference #42)</p></body></html>",
                ),
        )
        .mount(&server)
        .await;

    let home = TempDir::new().unwrap();
    let output = cli(&home, &server)
        .args(["list", "--refresh", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "JENKINS_AUTH_ERROR", "{doc}");
    let message = doc["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("Jenkins returned HTTP 403 while trying to list jobs: "),
        "{message}"
    );
    assert!(
        !message.contains("Access Denied Access Denied"),
        "{message}"
    );
}

#[tokio::test]
async fn body_only_akamai_403_without_server_header_and_anonymous_waf_are_classified_as_proxy_blocks()
 {
    // No `Server: AkamaiGHost` header: exercises the body-only Akamai fallback
    // (`errors.edgesuite.net` / `Access Denied` + `Reference #`) and verifies
    // multi-word subcommands are logged cleanly.
    let body_only_html = "<HTML><HEAD><TITLE>Access Denied</TITLE></HEAD><BODY><H1>Access Denied</H1>Reference&#32;&#35;18&#46;abcd<BR>https&#58;&#47;&#47;errors&#46;edgesuite&#46;net&#47;18&#46;abcd</BODY></HTML>";
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("GET"))
        .and(path("/job/app/api/json"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "text/html")
                .set_body_string(body_only_html),
        )
        .mount(&server)
        .await;

    // 1) Authenticated multi-word command (`job params`): body-only Akamai 403
    //    must still be reported as a proxy/WAF block and logged as `job params`.
    let auth_home = TempDir::new().unwrap();
    let job_url = format!("{uri}/job/app/");
    let auth_out = cli(&auth_home, &server)
        .args(["job", "params", &job_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(auth_out.status.code(), Some(3));
    let auth_doc: serde_json::Value = serde_json::from_slice(&auth_out.stdout).unwrap();
    let auth_msg = auth_doc["error"]["message"].as_str().unwrap();
    assert!(
        auth_msg.starts_with("A proxy or firewall in front of Jenkins returned HTTP 403"),
        "{auth_msg}"
    );
    assert!(auth_msg.contains("Reference #18.abcd"), "{auth_msg}");
    let log_dir = auth_home.path().join("config");
    let log_file = std::fs::read_dir(&log_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("error-") && n.ends_with(".log"))
        })
        .expect("error log written");
    let log_text = std::fs::read_to_string(log_file).unwrap();
    assert!(log_text.contains("\n  command: job params\n"), "{log_text}");

    // 2) Anonymous request hitting a WAF 403 must surface VPN/WAF hints, not
    //    tell the user to run `auth login`.
    let anon_home = TempDir::new().unwrap();
    let anon_out = anon_cli(&anon_home)
        .args(["job", "params", &job_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(anon_out.status.code(), Some(3));
    let anon_doc: serde_json::Value = serde_json::from_slice(&anon_out.stdout).unwrap();
    let anon_msg = anon_doc["error"]["message"].as_str().unwrap();
    let anon_hints = anon_doc["error"]["hints"].to_string();
    assert!(
        anon_msg.starts_with("A proxy or firewall in front of Jenkins returned HTTP 403"),
        "{anon_msg}"
    );
    assert!(
        anon_hints.contains("WAF, CDN, or IP allowlist"),
        "{anon_hints}"
    );
    assert!(!anon_hints.contains("auth login"), "{anon_hints}");
}

#[tokio::test]
async fn positional_url_enforces_cross_controller_profile_and_protected_profile_guards() {
    let status_recording = recorded("build-status");
    let protected_server = MockServer::start().await;
    let protected_uri = protected_server.uri();
    let mut protected_status: serde_json::Value =
        serde_json::from_str(status_recording["response"]["body"].as_str().unwrap()).unwrap();
    protected_status["number"] = 12.into();
    protected_status["building"] = false.into();
    protected_status["result"] = "SUCCESS".into();
    protected_status["url"] = format!("{protected_uri}/job/prod/12/").into();
    serve(
        &protected_server,
        "/job/prod/12/api/json",
        status_recording["response"]["status"].as_u64().unwrap() as u16,
        &status_recording,
        protected_status.to_string(),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/job/prod/12/wfapi/describe"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&protected_server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&protected_server)
        .await;

    let home = TempDir::new().unwrap();
    let config_dir = home.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("jenkins-cli-config.json"),
        serde_json::json!({
            "version": 2,
            "defaultProfile": "work",
            "profiles": {
                "work": {
                    "jenkinsUrl": "https://work.internal.example",
                    "jenkinsUser": "alice",
                    "jenkinsApiToken": "work-token"
                },
                "prod": {
                    "jenkinsUrl": protected_uri,
                    "jenkinsUser": "ops",
                    "jenkinsApiToken": "prod-token",
                    "protected": true
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let prod_build_url = format!("{protected_uri}/job/prod/12/");

    // 1) Explicit `--profile work` with a positional URL on another controller is rejected.
    let mismatch = anon_cli(&home)
        .args(["status", "--profile", "work", &prod_build_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(mismatch.status.code(), Some(2));
    let mismatch_doc: serde_json::Value = serde_json::from_slice(&mismatch.stdout).unwrap();
    assert_eq!(
        mismatch_doc["error"]["code"], "CROSS_CONTROLLER_URL",
        "{mismatch_doc}"
    );

    // 2) Positional URL auto-matches the read-only `prod` profile: reads succeed,
    //    writes are refused with exit 5 (`PROFILE_PROTECTED`) before any POST.
    let read_ok = anon_cli(&home)
        .args(["status", &prod_build_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(
        read_ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&read_ok.stderr)
    );
    let cancel_blocked = anon_cli(&home)
        .args(["cancel", &prod_build_url, "--json"])
        .output()
        .unwrap();
    assert_eq!(cancel_blocked.status.code(), Some(5));
    let cancel_doc: serde_json::Value = serde_json::from_slice(&cancel_blocked.stdout).unwrap();
    assert_eq!(
        cancel_doc["error"]["code"], "PROFILE_PROTECTED",
        "{cancel_doc}"
    );
}
