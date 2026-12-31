//! `JenkinsClient` writes against a fake controller, only for what a real
//! one cannot produce on demand. Everything else is proven against real
//! Jenkins: crumb caching and the 403 crumb refresh by
//! `tests/integration/jenkins-crumbs.test.ts`, `X-Error` details by
//! `jenkins-build-errors.test.ts`.
//!
//! Lost responses are proven by `jenkins-network.test.ts`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use jenkins_cli::error::ErrorCode;
use jenkins_cli::jenkins::client::{InputOperation, JenkinsClient};
use jenkins_cli::jenkins::http::{Http, HttpOptions, PostSubmission, RejectionKind};
use jenkins_cli::jenkins::models::ReplayScripts;
use jenkins_cli::logger::Logger;
use jenkins_cli::session::{OutputMode, Session};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The logger stays silent: debug is off and the client never logs errors
/// itself, so its directory is never created.
fn client_with_retries(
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

fn client_with(base_url: &str, user: &str, timeout_ms: u64, use_crumb: bool) -> JenkinsClient {
    client_with_retries(base_url, user, timeout_ms, 0, use_crumb)
}

fn client(base_url: &str, user: &str) -> JenkinsClient {
    client_with(base_url, user, 2_000, false)
}

/// A session on `server` for user `ci`, caching under `cache`.
fn session(server: &MockServer, cache: &tempfile::TempDir) -> Session {
    Session {
        env: jenkins_cli::config::resolve::EnvConfig {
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
async fn a_redirect_answering_a_config_write_is_reported_as_a_login_redirect() {
    // Jenkins itself answers an unauthorised config.xml POST with 401 or 403;
    // only an SSO realm or a proxy in front of it redirects one to a login
    // page. So the reply is Jenkins' own recorded 302 to a POST
    // (submitDescription), served unchanged at config.xml.
    let reply = &recorded("post-redirect")["response"];
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/job/app/config.xml"))
        .respond_with(
            ResponseTemplate::new(reply["status"].as_u64().unwrap() as u16)
                .insert_header("location", reply["headers"]["location"].as_str().unwrap()),
        )
        .expect(1)
        .mount(&server)
        .await;
    let error = client(&server.uri(), "alice")
        .update_job_config_xml(&format!("{}/job/app/", server.uri()), "<project/>")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::JenkinsLoginRedirect);
}

/// The disposable controller always has the Declarative Pipeline plugin, so
/// one without it is Jenkins' recorded 404 for an unknown action, served at
/// the validator's path.
#[tokio::test]
async fn lint_on_a_controller_without_the_declarative_plugin_is_unavailable() {
    let reply = &recorded("post-missing-action")["response"];
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/pipeline-model-converter/validateJenkinsfile"))
        .and(body_string_contains("jenkinsfile=pipeline"))
        .respond_with(
            ResponseTemplate::new(reply["status"].as_u64().unwrap() as u16)
                .insert_header(
                    "content-type",
                    reply["headers"]["content-type"].as_str().unwrap(),
                )
                .set_body_string(reply["body"].as_str().unwrap()),
        )
        .expect(1)
        .mount(&server)
        .await;
    let error = client(&server.uri(), "alice")
        .validate_jenkinsfile("pipeline { agent any }")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::LintUnavailable);
}

#[tokio::test]
async fn a_crumb_body_that_never_arrives_times_out_before_the_write_is_sent() {
    // A real controller cannot be made to stall mid-response, so a socket
    // sends the crumb status line and headers, then holds the body back.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let posts = Arc::new(AtomicUsize::new(0));
    let counter = posts.clone();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0u8; 4096];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            if buffer[..read].starts_with(b"POST") {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            let _ = tokio::io::AsyncWriteExt::write_all(
                &mut socket,
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 64\r\n\r\n",
            )
            .await;
            held.push(socket);
        }
    });
    let error = client_with(&base, "alice", 300, true)
        .stop_build(&format!("{base}/job/app/1/"))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::JenkinsTimeout);
    assert_eq!(posts.load(Ordering::SeqCst), 0);
}

/// Answers every request with `head` (status line, headers, maybe part of a
/// body) and then holds the connection open without finishing: what a proxy
/// that stalls does, which a real controller cannot be made to do.
async fn stalling_server(head: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, head).await;
            held.push(socket);
        }
    });
    base
}

async fn abort_input_against(base: &str, use_crumb: bool) -> PostSubmission {
    client_with(base, "alice", 300, use_crumb)
        .submit_pending_input(
            &format!("{base}/job/app/1/input/Gate/abort"),
            InputOperation::Abort,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_rejection_whose_body_stalls_is_still_a_rejection_with_its_status() {
    let base = stalling_server(
        b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: 64\r\n\r\nNo",
    )
    .await;
    assert_eq!(
        abort_input_against(&base, false).await,
        PostSubmission::Rejected {
            http_status: 400,
            detail: None,
            kind: RejectionKind::HttpError,
        }
    );
}

#[tokio::test]
async fn headers_that_never_arrive_are_a_request_timeout_not_a_stalled_body() {
    // The resend after a stale-crumb 403 starts its own header wait late, so
    // the submission's overall deadline is what ends it. That is still a
    // request timeout: no response, let alone a body, ever arrived.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut posts = 0;
        let mut held = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            loop {
                let mut buffer = [0u8; 4096];
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                let reply: &[u8] = if buffer.starts_with(b"GET") {
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 49\r\n\r\n{\"crumbRequestField\":\"Jenkins-Crumb\",\"crumb\":\"c\"}"
                } else {
                    posts += 1;
                    if posts > 1 {
                        break;
                    }
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"
                };
                let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, reply).await;
            }
            held.push(socket);
        }
    });
    assert_eq!(
        abort_input_against(&base, true).await,
        PostSubmission::Unconfirmed {
            reason: "Request timed out while trying to abort pending input: Jenkins did not respond within 300ms.".to_string(),
        }
    );
}

#[tokio::test]
async fn a_success_whose_body_stalls_is_unconfirmed() {
    let base = stalling_server(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 64\r\n\r\n{",
    )
    .await;
    assert_eq!(
        abort_input_against(&base, false).await,
        PostSubmission::Unconfirmed {
            reason: "the HTTP 200 response body could not be read while trying to abort pending input (body did not finish within 300ms)".to_string(),
        }
    );
}

/// Jenkins answers an accepted replay with a redirect to `job/x/`, while
/// `replay` holds the job URL without the slash. Against a real controller
/// `replay` still finds the build, so only the classification shows a
/// mismatch; the reply is the recorded one, at the recorded path.
#[tokio::test]
async fn a_replay_redirected_to_its_job_is_accepted() {
    let recording = recorded("replay-run");
    let reply = &recording["response"];
    let server = MockServer::start().await;
    let job_path = reply["headers"]["location"].as_str().unwrap();
    Mock::given(method("POST"))
        .and(path(format!("{job_path}1/replay/run")))
        .respond_with(
            ResponseTemplate::new(reply["status"].as_u64().unwrap() as u16)
                .insert_header("location", job_path),
        )
        .expect(1)
        .mount(&server)
        .await;
    let job_url = format!("{}{}", server.uri(), job_path.trim_end_matches('/'));
    let submission = client(&server.uri(), "alice")
        .replay_build(
            &format!("{job_url}/1/"),
            &job_url,
            &ReplayScripts {
                main_script: "echo 'replayed'".to_string(),
                loaded_scripts: Default::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(submission, PostSubmission::Accepted);
}

/// A fake controller answering with the recorded queue (a replay of build 1
/// waiting behind build 2) and build history (that replay, run as build 3).
/// Returns the job URL, the replaying user and the recorded queue item id.
async fn replay_controller(server: &MockServer) -> (String, String, i64) {
    let mut user = None;
    let mut queue_id = None;
    for name in ["replay-queued", "replay-builds"] {
        let recording = recorded(name);
        let request = recording["source"]["request"]["path"].as_str().unwrap();
        let (request_path, tree) = request.split_once("?tree=").unwrap();
        let body = recording["response"]["body"].as_str().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        if let Some(item) = parsed["items"].get(0) {
            queue_id = item["id"].as_i64();
            user = item["actions"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|action| action["causes"].as_array().cloned().unwrap_or_default())
                .find_map(|cause| cause["userId"].as_str().map(str::to_string));
        }
        Mock::given(method("GET"))
            .and(path(request_path))
            .and(query_param("tree", tree))
            .respond_with(
                ResponseTemplate::new(recording["response"]["status"].as_u64().unwrap() as u16)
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
    let job_url = format!("{}/job/cli-recording-replay-queue/", server.uri());
    (job_url, user.unwrap(), queue_id.unwrap())
}

// The baselines are what tell a replay's build or queue item from an earlier
// replay of the same build by the same user. A real controller shows an
// earlier match only while the new one is not yet visible, a race no
// scenario can arrange, hence the recordings.

#[tokio::test]
async fn a_replay_build_from_before_the_post_is_not_taken_for_the_new_one() {
    let server = MockServer::start().await;
    let (job_url, user, _) = replay_controller(&server).await;
    let client = client(&server.uri(), &user);
    let found = client
        .find_replayed_build(&job_url, 1, 2, i64::MAX)
        .await
        .unwrap();
    assert_eq!(found.and_then(|found| found.build_number), Some(3));
    let found = client
        .find_replayed_build(&job_url, 1, 3, i64::MAX)
        .await
        .unwrap();
    assert_eq!(found, None);
}

#[tokio::test]
async fn a_queued_replay_from_before_the_post_is_not_taken_for_the_new_one() {
    let server = MockServer::start().await;
    let (job_url, user, queue_id) = replay_controller(&server).await;
    let client = client(&server.uri(), &user);
    let found = client
        .find_replayed_build(&job_url, 1, 3, queue_id - 1)
        .await
        .unwrap();
    assert_eq!(found.and_then(|found| found.queue_id), Some(queue_id));
    let found = client
        .find_replayed_build(&job_url, 1, 3, queue_id)
        .await
        .unwrap();
    assert_eq!(found, None);
}

#[tokio::test]
async fn rerun_last_build_triggers_nothing_when_its_parameters_cannot_be_read() {
    // A real controller does not fail a build-details read on demand, so the
    // recorded job status is served and the details read answers 500. The
    // job status reads those details best effort, so the failure must not
    // read as a build without parameters and rerun with the job's defaults.
    let recording = recorded("job-last-build");
    let (job_path, tree) = recording["source"]["request"]["path"]
        .as_str()
        .unwrap()
        .split_once("api/json?tree=")
        .unwrap();
    let body = recording["response"]["body"].as_str().unwrap();
    let last_build =
        serde_json::from_str::<serde_json::Value>(body).unwrap()["lastBuild"]["number"]
            .as_i64()
            .unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{job_path}api/json")))
        .and(query_param("tree", tree))
        .respond_with(
            ResponseTemplate::new(recording["response"]["status"].as_u64().unwrap() as u16)
                .insert_header(
                    "content-type",
                    recording["response"]["headers"]["content-type"]
                        .as_str()
                        .unwrap(),
                )
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{job_path}{last_build}/api/json")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let cache = tempfile::tempdir().unwrap();
    let session = session(&server, &cache);
    let job_url = format!("{}{job_path}", server.uri());

    let Err(error) =
        jenkins_cli::commands::rerun::rerun_last_build(&session, &job_url, "job").await
    else {
        panic!("expected rerun to fail when parameters cannot be read");
    };

    assert_eq!(error.code, ErrorCode::JenkinsHttpError, "{error}");
}

/// The recorded last-build read, answered with build `number`, running.
async fn serve_last_build(
    server: &MockServer,
    number: impl Fn() -> i64 + Send + Sync + 'static,
) -> String {
    let recording = recorded("wait-last-build");
    let (job_path, tree) = recording["source"]["request"]["path"]
        .as_str()
        .unwrap()
        .split_once("api/json?tree=")
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_str(recording["response"]["body"].as_str().unwrap()).unwrap();
    Mock::given(method("GET"))
        .and(path(format!("{job_path}api/json")))
        .and(query_param("tree", tree))
        .respond_with(move |_: &wiremock::Request| {
            let mut answer = body.clone();
            answer["lastBuild"]["number"] = number().into();
            answer["lastBuild"]["building"] = true.into();
            answer["lastBuild"]["result"] = serde_json::Value::Null;
            ResponseTemplate::new(200).set_body_json(answer)
        })
        .mount(server)
        .await;
    format!("{}{job_path}", server.uri())
}

#[tokio::test]
async fn a_trigger_reads_its_baseline_before_the_post() {
    // Jenkins cannot hold a build back until a POST returns, so the fake
    // answers #5 before the POST and #6, as if the build started at once,
    // after it.
    let server = MockServer::start().await;
    let posted = Arc::new(AtomicBool::new(false));
    let seen = posted.clone();
    let job_url = serve_last_build(
        &server,
        move || {
            if seen.load(Ordering::SeqCst) { 6 } else { 5 }
        },
    )
    .await;
    let job_path = job_url.strip_prefix(&server.uri()).unwrap().to_string();
    Mock::given(method("POST"))
        .and(path(format!("{job_path}buildWithParameters")))
        .respond_with(move |_: &wiremock::Request| {
            posted.store(true, Ordering::SeqCst);
            ResponseTemplate::new(201)
        })
        .expect(1)
        .mount(&server)
        .await;
    let cache = tempfile::tempdir().unwrap();
    let session = session(&server, &cache);
    let params = [("BRANCH".to_string(), "main".to_string())]
        .into_iter()
        .collect();

    let triggered = jenkins_cli::commands::trigger::trigger(&session, &job_url, &params, None)
        .await
        .unwrap();

    assert_eq!(triggered.baseline, 5);
}

#[tokio::test]
async fn a_post_build_action_ignores_a_build_running_before_the_trigger() {
    // No queue item and no build known yet: the job's running #5 predates
    // the trigger, so Logs, Cancel and Pending inputs must not act on it;
    // #6 is ours.
    let server = MockServer::start().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let job_url = serve_last_build(&server, move || {
        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            5
        } else {
            6
        }
    })
    .await;
    let cache = tempfile::tempdir().unwrap();
    let session = session(&server, &cache);
    let mut active = jenkins_cli::commands::ActiveBuild {
        build_url: None,
        build_number: None,
        queue_url: None,
        baseline: 5,
    };

    let before_start = active.locate(&session, &job_url).await;
    assert_eq!(before_start.unwrap_err().code, ErrorCode::NoActiveBuild);

    let started = active.target_flag(&session, &job_url).await.unwrap();
    assert_eq!(started, format!("--build-url={job_url}6/"));
    assert_eq!(active.build_number, Some(6));
}

#[tokio::test]
async fn explicit_job_wins_over_git_inference_and_config_never_infers() {
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let base = server.uri();
    let cache_payload = serde_json::json!({
        "jenkinsUrl": base,
        "user": "ci",
        "fetchedAt": "2099-01-01T00:00:00.000Z",
        "folderDepth": 0.0,
        "jobs": [
            {
                "name": "main",
                "fullName": "demo-mb/main",
                "url": format!("{base}/job/demo-mb/job/main"),
                "disabled": false,
                "remotes": ["github.com/acme/demo-app"],
                "lastBuiltBranch": "main",
                "multibranch": true
            },
            {
                "name": "other-job",
                "url": format!("{base}/job/other-job"),
                "disabled": false
            }
        ]
    });
    std::fs::write(
        jenkins_cli::jobs::job_cache_path(cache.path(), &base),
        cache_payload.to_string(),
    )
    .unwrap();

    let session = session(&server, &cache);
    let _ = session.git.set(Some(jenkins_cli::git::GitContext {
        branch: Some("main".to_string()),
        remotes: vec![jenkins_cli::git::GitRemote {
            name: "origin".to_string(),
            normalized: "github.com/acme/demo-app".to_string(),
        }],
        prefix: String::new(),
    }));

    // Explicit --job wins even inside a matching checkout.
    let explicit =
        jenkins_cli::targets::resolve_job_target(&session, Some("other-job"), None, true)
            .await
            .unwrap();
    assert_eq!(explicit.job_label, "other-job");

    // Without --job, resolve_job_target infers the multibranch sub-job.
    let inferred = jenkins_cli::targets::resolve_job_target(&session, None, None, true)
        .await
        .unwrap();
    assert_eq!(inferred.job_label, "demo-mb/main");

    // Commands opted out (config, create) still fail with Missing required --job.
    let opted_out = jenkins_cli::targets::resolve_job_target_explicit(&session, None, None, true)
        .await
        .unwrap_err();
    assert_eq!(opted_out.code, ErrorCode::InvalidUsage);
    assert_eq!(opted_out.message, "Missing required --job.");
}

#[tokio::test]
async fn term_and_kill_report_availability_without_failing_on_404() {
    let server = MockServer::start().await;
    let build_url = format!("{}/job/pipeline/7/", server.uri());
    Mock::given(method("POST"))
        .and(path("/job/pipeline/7/term"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/pipeline/7/kill"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), "alice");
    assert!(c.term_build(&build_url).await.unwrap());
    assert!(!c.kill_build(&build_url).await.unwrap());
}

#[tokio::test]
async fn find_restarted_build_ignores_preexisting_builds_and_matches_stage_and_user() {
    let server = MockServer::start().await;
    let job_url = format!("{}/job/deploy/", server.uri());
    Mock::given(method("GET"))
        .and(path("/job/deploy/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "builds": [
                {
                    "number": 5,
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #1, stage Deliver"
                            },
                            {
                                "_class": "hudson.model.Cause$UserIdCause",
                                "userId": "alice"
                            }
                        ]
                    }]
                },
                {
                    "number": 4,
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #10, stage Deliver"
                            },
                            {
                                "_class": "hudson.model.Cause$UserIdCause",
                                "userId": "alice"
                            }
                        ]
                    }]
                },
                {
                    "number": 3,
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #1, stage Deliver"
                            },
                            {
                                "_class": "hudson.model.Cause$UserIdCause",
                                "userId": "alice"
                            }
                        ]
                    }]
                }
            ]
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri(), "alice");
    // Baseline 3 must ignore #3 (pre-existing) and #4 (build #10 != #1), picking #5.
    let found = c
        .find_restarted_build(&job_url, 1, "Deliver", 3, 0)
        .await
        .unwrap()
        .expect("restarted build #5");
    assert_eq!(found.build_number, Some(5));
    assert_eq!(
        found.build_url.as_deref(),
        Some(format!("{job_url}5/").as_str())
    );
}

#[tokio::test]
async fn restart_from_stage_parses_ok_and_rejected_json_bodies() {
    let server = MockServer::start().await;
    let build_url = format!("{}/job/deploy/1/", server.uri());
    Mock::given(method("POST"))
        .and(path("/job/deploy/1/restart/restartPipeline"))
        .and(query_param("stageName", "Deliver"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "data": { "success": "true", "message": "ok" }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/deploy/1/restart/restartPipeline"))
        .and(query_param("stageName", "Bad"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "data": { "success": "false", "message": "Stage Bad not present" }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), "alice");
    assert_eq!(
        c.restart_from_stage(&build_url, "Deliver").await.unwrap(),
        PostSubmission::Accepted
    );
    assert_eq!(
        c.restart_from_stage(&build_url, "Bad").await.unwrap(),
        PostSubmission::Rejected {
            http_status: 200,
            detail: Some("Stage Bad not present".to_string()),
            kind: RejectionKind::HttpError,
        }
    );
}

#[tokio::test]
async fn build_annotation_and_force_cancel_writes_reject_sso_and_html_redirects() {
    let server = MockServer::start().await;
    let build_url = format!("{}/job/app/3/", server.uri());
    Mock::given(method("POST"))
        .and(path("/job/app/3/toggleLogKeep"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            "https://sso.corp.example/oauth2/authorize?state=1",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/app/3/submitDescription"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html; charset=utf-8")
                .set_body_string("<!doctype html><html><body>Sign in</body></html>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/app/3/term"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "/securityRealm/commenceLogin?from=/job/app/3/"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/app/3/restart/restartPipeline"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            "https://sso.corp.example/login?token=secret-value",
        ))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), "alice");
    assert_eq!(
        c.toggle_keep_build(&build_url).await.unwrap_err().code,
        ErrorCode::JenkinsLoginRedirect
    );
    assert_eq!(
        c.set_build_description(&build_url, "release")
            .await
            .unwrap_err()
            .code,
        ErrorCode::JenkinsLoginRedirect
    );
    assert_eq!(
        c.term_build(&build_url).await.unwrap_err().code,
        ErrorCode::JenkinsLoginRedirect
    );
    let restart = c.restart_from_stage(&build_url, "Deliver").await.unwrap();
    assert_eq!(
        restart,
        PostSubmission::Rejected {
            http_status: 302,
            detail: Some("https://sso.corp.example/login".to_string()),
            kind: RejectionKind::Redirect,
        }
    );
}

#[tokio::test]
async fn find_restarted_build_anchors_stage_name_and_source_number() {
    let server = MockServer::start().await;
    let job_url = format!("{}/job/deploy/", server.uri());
    Mock::given(method("GET"))
        .and(path("/job/deploy/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "builds": [
                {
                    "number": 5,
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #1, stage Test Integration"
                            },
                            { "_class": "hudson.model.Cause$UserIdCause", "userId": "alice" }
                        ]
                    }]
                },
                {
                    "number": 4,
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #2, stage Phase #1"
                            },
                            { "_class": "hudson.model.Cause$UserIdCause", "userId": "alice" }
                        ]
                    }]
                }
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/queue/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": []
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri(), "alice");
    assert!(
        c.find_restarted_build(&job_url, 1, "Test", 3, 0)
            .await
            .unwrap()
            .is_none(),
        "stage prefix 'Test' must not match 'Test Integration'"
    );
    assert!(
        c.find_restarted_build(&job_url, 1, "Phase #1", 3, 0)
            .await
            .unwrap()
            .is_none(),
        "#1 inside stage name must not match source build #1"
    );
}

/// Drops every accepted connection immediately after reading a request so
/// reqwest sees an abrupt EOF/reset. Returns `(base_url, post_count)`.
async fn dropping_post_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let posts = Arc::new(AtomicUsize::new(0));
    let counter = posts.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0u8; 4096];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            if buffer[..read].starts_with(b"POST") {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            drop(socket);
        }
    });
    (base, posts)
}

#[tokio::test]
async fn non_idempotent_restart_and_toggle_keep_never_transport_retry() {
    let (base, posts) = dropping_post_server().await;
    let c = client_with_retries(&base, "alice", 2_000, 2, false);
    let build_url = format!("{base}/job/deploy/1/");

    let submission = c.restart_from_stage(&build_url, "Deliver").await.unwrap();
    assert!(
        matches!(submission, PostSubmission::Unconfirmed { .. }),
        "{submission:?}"
    );
    assert_eq!(
        posts.load(Ordering::SeqCst),
        1,
        "restart_from_stage must never retry a committed POST"
    );

    let err = c.toggle_keep_build(&build_url).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::JenkinsUnreachable);
    assert_eq!(
        posts.load(Ordering::SeqCst),
        2,
        "toggle_keep_build must never retry a non-idempotent toggle POST"
    );
}

#[tokio::test]
async fn restart_from_stage_treats_gateway_503_as_unconfirmed() {
    let server = MockServer::start().await;
    let build_url = format!("{}/job/deploy/1/", server.uri());
    Mock::given(method("POST"))
        .and(path("/job/deploy/1/restart/restartPipeline"))
        .and(query_param("stageName", "Deliver"))
        .respond_with(ResponseTemplate::new(503).set_body_string("Gateway unavailable"))
        .expect(1)
        .mount(&server)
        .await;

    let submission = client(&server.uri(), "alice")
        .restart_from_stage(&build_url, "Deliver")
        .await
        .unwrap();
    assert!(
        matches!(submission, PostSubmission::Unconfirmed { .. }),
        "{submission:?}"
    );
}

#[tokio::test]
async fn find_restarted_build_matches_queued_item_above_baseline() {
    let server = MockServer::start().await;
    let job_url = format!("{}/job/deploy/", server.uri());
    Mock::given(method("GET"))
        .and(path("/job/deploy/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "builds": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/queue/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [
                {
                    "id": 10,
                    "task": { "url": format!("{}/job/deploy/", server.uri()) },
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #1, stage Deliver"
                            },
                            { "_class": "hudson.model.Cause$UserIdCause", "userId": "alice" }
                        ]
                    }]
                },
                {
                    "id": 11,
                    "task": { "url": format!("{}/job/other/", server.uri()) },
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #1, stage Deliver"
                            },
                            { "_class": "hudson.model.Cause$UserIdCause", "userId": "alice" }
                        ]
                    }]
                },
                {
                    "id": 12,
                    "task": { "url": format!("{}/job/deploy/", server.uri()) },
                    "actions": [{
                        "causes": [
                            {
                                "_class": "org.jenkinsci.plugins.pipeline.modeldefinition.causes.RestartDeclarativePipelineCause",
                                "shortDescription": "Restarted from build #1, stage Deliver"
                            },
                            { "_class": "hudson.model.Cause$UserIdCause", "userId": "alice" }
                        ]
                    }]
                }
            ]
        })))
        .mount(&server)
        .await;

    let found = client(&server.uri(), "alice")
        .find_restarted_build(&job_url, 1, "Deliver", 1, 10)
        .await
        .unwrap()
        .expect("queued restart #12");
    assert_eq!(found.queue_id, Some(12));
    assert_eq!(
        found.queue_url.as_deref(),
        Some(format!("{}/queue/item/12/", server.uri()).as_str())
    );
}

#[tokio::test]
async fn cancel_force_escalates_stop_to_term_then_kill_through_the_cli() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        config.join("update-state.json"),
        format!(r#"{{"lastCheckedAt":"{now}","minAllowedFetchedAt":"{now}"}}"#),
    )
    .unwrap();

    Mock::given(method("POST"))
        .and(path("/job/stuck/9/stop"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/stuck/9/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "number": 9,
            "building": true,
            "result": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/stuck/9/term"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/job/stuck/9/kill"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&server)
        .await;

    let build_url = format!("{}/job/stuck/9/", server.uri());
    let output = tokio::task::spawn_blocking(move || {
        let mut command = assert_cmd::Command::cargo_bin("jenkins-cli").unwrap();
        command
            .env_clear()
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("NO_COLOR", "1")
            .env("JENKINS_CLI_KEYRING_BACKEND", "null")
            .env("JENKINS_CLI_CONFIG_DIR", config)
            .env("JENKINS_URL", server.uri())
            .env("JENKINS_USER", "alice")
            .env("JENKINS_API_TOKEN", "secret-token")
            .env("JENKINS_USE_CRUMB", "false");
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command
            .args(["cancel", "--build-url", &build_url, "--force", "--json"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let doc: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    assert_eq!(doc["data"]["targetType"], "build");
    assert_eq!(doc["data"]["buildNumber"], 9);
    assert_eq!(doc["data"]["method"], "kill");
}

#[tokio::test]
async fn list_nodes_fallback_totals_ignore_offline_and_flyweight_executors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/computer/api/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "computer": [
                {
                    "displayName": "Built-In Node",
                    "offline": false,
                    "temporarilyOffline": false,
                    "numExecutors": 1,
                    "executors": [{ "idle": false, "currentExecutable": null }],
                    "oneOffExecutors": [{ "idle": false, "currentExecutable": { "url": "http://ci/job/p/1/" } }]
                },
                {
                    "displayName": "offline-agent",
                    "offline": true,
                    "temporarilyOffline": false,
                    "numExecutors": 4,
                    "executors": []
                },
                {
                    "displayName": "draining-agent",
                    "offline": false,
                    "temporarilyOffline": true,
                    "numExecutors": 2,
                    "executors": [{ "idle": false, "currentExecutable": { "url": "http://ci/job/a/1/" } }]
                }
            ]
        })))
        .mount(&server)
        .await;

    let summary = client(&server.uri(), "alice").list_nodes().await.unwrap();
    assert_eq!(summary.total_nodes, 3);
    assert_eq!(summary.offline_nodes, 2);
    assert_eq!(summary.busy_executors, 1.0);
    assert_eq!(summary.total_executors, 1.0);
    assert_eq!(summary.nodes[0].busy_executors, 1.0);
    assert_eq!(summary.nodes[0].total_executors, 1.0);
}

#[tokio::test]
async fn cancel_queue_item_returns_false_for_started_or_cancelled_left_items() {
    let server = MockServer::start().await;
    let started = recorded("queue-item-started");
    let started_path = started["source"]["request"]["path"]
        .as_str()
        .unwrap()
        .split_once('?')
        .map_or(
            started["source"]["request"]["path"].as_str().unwrap(),
            |(path_only, _)| path_only,
        );
    let started_queue_path = started_path.strip_suffix("api/json").unwrap();
    Mock::given(method("GET"))
        .and(path(started_path))
        .respond_with(
            ResponseTemplate::new(started["response"]["status"].as_u64().unwrap() as u16)
                .set_body_string(started["response"]["body"].as_str().unwrap())
                .insert_header(
                    "content-type",
                    started["response"]["headers"]["content-type"]
                        .as_str()
                        .unwrap(),
                ),
        )
        .mount(&server)
        .await;

    let cancelled = recorded("queue-item-cancelled");
    let cancelled_path = cancelled["source"]["request"]["path"]
        .as_str()
        .unwrap()
        .split_once('?')
        .map_or(
            cancelled["source"]["request"]["path"].as_str().unwrap(),
            |(path_only, _)| path_only,
        );
    let cancelled_queue_path = cancelled_path.strip_suffix("api/json").unwrap();
    Mock::given(method("GET"))
        .and(path(cancelled_path))
        .respond_with(
            ResponseTemplate::new(cancelled["response"]["status"].as_u64().unwrap() as u16)
                .set_body_string(cancelled["response"]["body"].as_str().unwrap())
                .insert_header(
                    "content-type",
                    cancelled["response"]["headers"]["content-type"]
                        .as_str()
                        .unwrap(),
                ),
        )
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/queue/cancelItem"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;

    let c = client(&server.uri(), "alice");
    assert!(
        !c.cancel_queue_item(&format!("{}{started_queue_path}", server.uri()))
            .await
            .unwrap()
    );
    assert!(
        !c.cancel_queue_item(&format!("{}{cancelled_queue_path}", server.uri()))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn write_endpoints_reject_sso_redirects_and_allow_job_named_login() {
    let server = MockServer::start().await;
    let c = client(&server.uri(), "alice");

    // 1. trigger_build rejects 302 SSO redirect
    Mock::given(method("POST"))
        .and(path("/job/sso-build/build"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "https://idp.example/oauth2/authorize"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let err = c
        .trigger_build(
            &format!("{}/job/sso-build/", server.uri()),
            &indexmap::IndexMap::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::JenkinsLoginRedirect);

    // 2. stop_build rejects 200 HTML login page
    Mock::given(method("POST"))
        .and(path("/job/sso-build/3/stop"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<html><body>Login</body></html>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let err = c
        .stop_build(&format!("{}/job/sso-build/3/", server.uri()))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::JenkinsLoginRedirect);

    // 3. A job literally named `login` redirecting back to itself is accepted.
    Mock::given(method("POST"))
        .and(path("/job/login/7/stop"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/job/login/7/", server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    c.stop_build(&format!("{}/job/login/7/", server.uri()))
        .await
        .unwrap();

    // 4. trigger_build accepts Jenkins' same-origin 302 forwardToPreviousPage redirect.
    Mock::given(method("POST"))
        .and(path("/job/login/build"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/job/login/", server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    let triggered = c
        .trigger_build(
            &format!("{}/job/login/", server.uri()),
            &indexmap::IndexMap::new(),
        )
        .await
        .unwrap();
    assert_eq!(triggered.queue_url, None);

    // 5. create_item rejects a 200 HTML SSO login page.
    Mock::given(method("POST"))
        .and(path("/createItem"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<!doctype html><html><body>SSO</body></html>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let create_err = c
        .create_item(
            "new-job",
            None,
            jenkins_cli::jenkins::client::CreateItemSource::ConfigXml("<project/>".to_string()),
        )
        .await
        .unwrap_err();
    assert_eq!(create_err.code, ErrorCode::JenkinsLoginRedirect);

    // 6. download_artifact allows cross-origin 302 redirects (e.g. S3/GCS Artifact Manager).
    let storage = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/signed/build.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("cloud-artifact"))
        .expect(1)
        .mount(&storage)
        .await;
    Mock::given(method("GET"))
        .and(path("/job/app/1/artifact/build.txt"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/signed/build.txt", storage.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("build.txt");
    let bytes = c
        .download_artifact(&format!("{}/job/app/1/", server.uri()), "build.txt", &out)
        .await
        .unwrap();
    assert_eq!(bytes, 14);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "cloud-artifact");

    // 7. A job literally named `commenceLogin` is not rejected as an auth redirect.
    Mock::given(method("GET"))
        .and(path("/job/commenceLogin/config.xml"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string("<project><description>ok</description></project>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let xml = c
        .get_job_config_xml(&format!("{}/job/commenceLogin/", server.uri()))
        .await
        .unwrap();
    assert!(xml.contains("<description>ok</description>"), "{xml}");
}

#[tokio::test]
async fn logs_follow_jsonl_max_bytes_refreshes_result_and_maps_note_stripped_offset() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        config.join("update-state.json"),
        format!(r#"{{"lastCheckedAt":"{now}","minAllowedFetchedAt":"{now}"}}"#),
    )
    .unwrap();

    let build_url = format!("{}/job/stream/7/", server.uri());
    let status_reads = Arc::new(AtomicUsize::new(0));
    let counter = status_reads.clone();
    let build_url_for_mock = build_url.clone();
    Mock::given(method("GET"))
        .and(path("/job/stream/7/api/json"))
        .respond_with(move |_: &wiremock::Request| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "number": 7,
                    "url": build_url_for_mock,
                    "building": true,
                    "result": null
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "number": 7,
                    "url": build_url_for_mock,
                    "building": false,
                    "result": "SUCCESS"
                }))
            }
        })
        .mount(&server)
        .await;

    let raw_chunk = "\x1b[8mha:////AAA\x1b[0mabc\n";
    Mock::given(method("GET"))
        .and(path("/job/stream/7/logText/progressiveText"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("X-Text-Size", raw_chunk.len().to_string())
                .insert_header("X-More-Data", "true")
                .set_body_string(raw_chunk),
        )
        .expect(1)
        .mount(&server)
        .await;

    let cli_build_url = build_url.clone();
    let server_uri = server.uri();
    let output = tokio::task::spawn_blocking(move || {
        let mut command = assert_cmd::Command::cargo_bin("jenkins-cli").unwrap();
        command
            .env_clear()
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("NO_COLOR", "1")
            .env("JENKINS_CLI_KEYRING_BACKEND", "null")
            .env("JENKINS_CLI_CONFIG_DIR", config)
            .env("JENKINS_URL", server_uri)
            .env("JENKINS_USER", "alice")
            .env("JENKINS_API_TOKEN", "secret-token")
            .env("JENKINS_USE_CRUMB", "false");
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command
            .args([
                "logs",
                "--build-url",
                &cli_build_url,
                "--follow",
                "--jsonl",
                "--max-bytes",
                "2",
                "--non-interactive",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 3, "stdout={stdout}");
    assert_eq!(events[0]["type"], "start");
    assert_eq!(events[1]["type"], "chunk");
    assert_eq!(events[1]["text"], "ab");
    assert_eq!(events[1]["nextOffset"], 20);
    assert_eq!(events[2]["type"], "complete");
    assert_eq!(events[2]["offset"], 20);
    assert_eq!(events[2]["truncated"], true);
    assert_eq!(events[2]["result"], "SUCCESS");
    assert_eq!(status_reads.load(Ordering::SeqCst), 2);
}
