// Standalone micro-benchmark binary, not part of the CLI surface.
#![allow(clippy::disallowed_macros)]

use std::hint::black_box;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use clap::{CommandFactory, FromArgMatches};
use jenkins_cli::cli::commands::Cli;
use jenkins_cli::cli::help::{HelpContext, help_catalog, render_help};
use jenkins_cli::cli::startup::StartupFlags;
use jenkins_cli::cli::usage::ArgScan;
use jenkins_cli::commands::logs::filters::{
    filter_timestamped_log, iter_log_lines, strip_line_ending, tail_log_lines, transform_log_body,
};
use jenkins_cli::format::locale_compare;
use jenkins_cli::git::{self, GitContext, GitRemote};
use jenkins_cli::jenkins::models::JenkinsJob;
use jenkins_cli::jobs::fuzzy::{rank_jobs, sort_jobs_by_display_name};
use jenkins_cli::jobs::infer::rank_for_git;
use jenkins_cli::jobs::{JobCache, job_cache_path, read_job_cache};
use jenkins_cli::output::json_success_line;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchResult {
    name: String,
    iterations: usize,
    min_us: f64,
    p50_us: f64,
    p95_us: f64,
    max_us: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchReport {
    schema_version: u32,
    kind: &'static str,
    benchmarks: Vec<BenchResult>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let idx = ((sorted.len() as f64) * p).ceil() as usize;
    sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
}

fn run_bench<F, R>(
    name: &str,
    warmup: usize,
    iterations: usize,
    filter: Option<&str>,
    mut f: F,
) -> Option<BenchResult>
where
    F: FnMut() -> R,
{
    if let Some(needle) = filter
        && !name.contains(needle)
    {
        return None;
    }
    for _ in 0..warmup {
        black_box(f());
    }
    let mut samples_us = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        black_box(f());
        samples_us.push(start.elapsed().as_secs_f64() * 1_000_000.0);
    }
    samples_us.sort_by(f64::total_cmp);
    Some(BenchResult {
        name: name.to_string(),
        iterations,
        min_us: samples_us[0],
        p50_us: percentile(&samples_us, 0.50),
        p95_us: percentile(&samples_us, 0.95),
        max_us: *samples_us
            .last()
            .expect("benchmark iterations must be non-zero"),
    })
}

fn build_synthetic_jobs(count: usize) -> Vec<JenkinsJob> {
    const TEAMS: [&str; 8] = [
        "payments",
        "checkout",
        "identity",
        "ledger",
        "search",
        "notifications",
        "shipping",
        "analytics",
    ];
    const SERVICES: [&str; 10] = [
        "api", "worker", "gateway", "indexer", "sync", "migrator", "cron", "proxy", "ingest",
        "webhook",
    ];
    const ENVS: [&str; 5] = ["dev", "qa", "staging", "prod", "canary"];
    const ACTIONS: [&str; 5] = ["build", "test", "deploy", "verify", "release"];

    (0..count)
        .map(|i| {
            let team = TEAMS[i % TEAMS.len()];
            let service = SERVICES[(i / TEAMS.len()) % SERVICES.len()];
            let env = ENVS[(i / (TEAMS.len() * SERVICES.len())) % ENVS.len()];
            let action = ACTIONS[i % ACTIONS.len()];
            let name = format!("{team}-{service}-{action}-{env}-{i}");
            let full_name = format!("{team}/{name}");
            let is_target_repo = i % 50 == 0;
            JenkinsJob {
                name: name.clone(),
                full_name: Some(full_name.clone()),
                url: format!("https://ci.example.test/job/{team}/job/{name}/"),
                disabled: Some(i % 29 == 0),
                last_build: None,
                remotes: is_target_repo.then(|| vec!["github.com/acme/payments-api".to_string()]),
                last_built_branch: is_target_repo.then(|| {
                    if i % 100 == 0 {
                        "feature/checkout-v2".to_string()
                    } else {
                        "main".to_string()
                    }
                }),
                multibranch: Some(i % 100 == 50),
            }
        })
        .collect()
}

fn build_large_log(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 110);
    for i in 0..lines {
        if i % 20 == 0 {
            out.push_str("[2026-08-01T12:00:00.000Z] [Pipeline] sh\n");
        } else if i % 17 == 0 {
            out.push_str(&format!(
                "[12:00:01] \x1b[8mha:////AAAABBBBCCCCDDDD{i}\x1b[0m\x1b[32mINFO\x1b[0m build step {i} completed in 42ms\n"
            ));
        } else {
            out.push_str(&format!(
                "2026-08-01T12:00:01.123Z  INFO [worker-04] com.acme.service.Handler - processed batch {i} status=OK latency_ms=14\n"
            ));
        }
    }
    out
}

fn build_timestamped_log(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 96);
    for i in 0..lines {
        let sec = i % 60;
        let min = (i / 60) % 60;
        let hour = (i / 3600) % 24;
        out.push_str(&format!(
            "2026-08-01T{hour:02}:{min:02}:{sec:02}.123Z  INFO step {i}: processed request payload ok\n"
        ));
    }
    out
}

const GIT_ENV_OVERRIDES: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

fn setup_temp_git_repo(root: &Path) {
    for var in GIT_ENV_OVERRIDES {
        assert!(
            std::env::var_os(var).is_none(),
            "Unset {var} before running the hot_paths benchmark so git detection measures the temp fixture."
        );
    }
    let run = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        for var in GIT_ENV_OVERRIDES {
            cmd.env_remove(var);
        }
        let status = cmd
            .status()
            .expect("git must be installed to run benchmarks");
        assert!(status.success(), "git {:?} failed", args);
    };
    run(&["init", "--initial-branch=main"]);
    run(&["config", "user.name", "Bench"]);
    run(&["config", "user.email", "bench@example.invalid"]);
    run(&[
        "remote",
        "add",
        "origin",
        "git@github.com:acme/payments-api.git",
    ]);
    run(&["config", "branch.main.remote", "origin"]);
    std::fs::create_dir_all(root.join("services/payments"))
        .expect("create benchmark repo subdirectory");
    std::fs::write(root.join("services/payments/README.md"), "bench\n")
        .expect("write benchmark repo README");
    run(&["add", "."]);
    run(&["commit", "-m", "bench init"]);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let json_output = args.iter().any(|a| a == "--json");
    let filter = args
        .windows(2)
        .find(|w| w[0] == "--filter")
        .map(|w| w[1].as_str());

    let jobs_2000 = build_synthetic_jobs(2_000);
    let job_names_2000: Vec<String> = jobs_2000
        .iter()
        .map(|j| j.full_name.clone().unwrap_or_else(|| j.name.clone()))
        .collect();
    let large_log = build_large_log(40_000);
    let plain_no_ansi_log = (0..40_000)
        .map(|i| {
            format!(
                "INFO [worker-04] com.acme.service.Handler - processed batch {i} status=OK latency_ms=14\n"
            )
        })
        .collect::<String>();
    let timestamped_log = build_timestamped_log(40_000);
    let since_cutoff =
        jenkins_cli::commands::logs::filters::parse_since_cutoff("2026-08-01T06:00:00Z", 0)
            .expect("valid benchmark RFC3339 cutoff");

    let help_ctx = HelpContext {
        script_name: "jenkins-cli".to_string(),
        version: "2.0.0".to_string(),
        config_dir: "/tmp/config".to_string(),
        cache_dir: "/tmp/cache".to_string(),
        width: 80,
    };

    let tmp_cache = tempfile::tempdir().expect("create temporary cache dir");
    let cache = JobCache {
        jenkins_url: "https://ci.example.test".to_string(),
        user: "bench".to_string(),
        fetched_at: "2026-08-01T12:00:00.000Z".to_string(),
        jobs: jobs_2000.clone(),
        folder_depth: Some(2.0),
    };
    let cache_path = job_cache_path(tmp_cache.path(), &cache.jenkins_url);
    std::fs::write(
        &cache_path,
        serde_json::to_vec(&cache).expect("serialize benchmark job cache"),
    )
    .expect("write benchmark job cache");

    let tmp_git = tempfile::tempdir().expect("create temporary git repo dir");
    setup_temp_git_repo(tmp_git.path());
    let git_subdir = tmp_git.path().join("services/payments");
    let tmp_non_git = tempfile::tempdir().expect("create temporary non-git dir");

    let git_ctx = GitContext {
        branch: Some("feature/checkout-v2".to_string()),
        remotes: vec![GitRemote {
            name: "origin".to_string(),
            normalized: "github.com/acme/payments-api".to_string(),
        }],
        prefix: "services/payments/".to_string(),
    };
    let parse_args: Vec<String> = [
        "status",
        "--job",
        "payments-api-deploy-prod",
        "--json",
        "--non-interactive",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let mut results = Vec::new();
    let mut record = |res: Option<BenchResult>| {
        if let Some(r) = res {
            results.push(r);
        }
    };

    record(run_bench("cli_parse_status", 20, 200, filter, || {
        let _startup = StartupFlags::scan(&parse_args);
        let root = Cli::command();
        let scan = ArgScan::scan(&root, &parse_args);
        let argv = std::iter::once("jenkins-cli".to_string()).chain(scan.normalized);
        let matches = root
            .try_get_matches_from(argv)
            .expect("parse benchmark status args");
        Cli::from_arg_matches(&matches).expect("hydrate benchmark Cli args")
    }));

    record(run_bench("help_render_root", 10, 100, filter, || {
        render_help(&[], &help_ctx)
    }));

    record(run_bench("help_catalog_json", 5, 50, filter, || {
        json_success_line("help", &help_catalog(&help_ctx))
    }));

    record(run_bench(
        "log_transform_strip_notes_40k",
        3,
        25,
        filter,
        || {
            let mut out = String::with_capacity(plain_no_ansi_log.len());
            for line in iter_log_lines(&plain_no_ansi_log) {
                let body = strip_line_ending(line);
                let ending = line.get(body.len()..).unwrap_or("");
                if let Some(t) = transform_log_body(body, false, true, false) {
                    out.push_str(&t);
                    out.push_str(ending);
                }
            }
            out.len()
        },
    ));

    record(run_bench("log_transform_plain_40k", 3, 25, filter, || {
        let mut out = String::with_capacity(large_log.len());
        for line in iter_log_lines(&large_log) {
            let body = strip_line_ending(line);
            let ending = line.get(body.len()..).unwrap_or("");
            if let Some(t) = transform_log_body(body, true, false, true) {
                out.push_str(&t);
                out.push_str(ending);
            }
        }
        out.len()
    }));

    record(run_bench("log_filter_since_40k", 3, 25, filter, || {
        filter_timestamped_log(&timestamped_log, since_cutoff)
            .expect("filter synthetic timestamped log")
            .text
            .len()
    }));

    record(run_bench("log_tail_200_40k", 10, 100, filter, || {
        tail_log_lines(&large_log, 200).text.len()
    }));

    record(run_bench("fuzzy_rank_2000_single", 5, 40, filter, || {
        rank_jobs("payments", &jobs_2000).len()
    }));

    record(run_bench("fuzzy_rank_2000_multi", 5, 40, filter, || {
        rank_jobs("dpeloy payments prod", &jobs_2000).len()
    }));

    record(run_bench("jobs_sort_2000", 5, 40, filter, || {
        sort_jobs_by_display_name(&jobs_2000).len()
    }));

    record(run_bench("job_cache_read_2000", 5, 40, filter, || {
        read_job_cache(tmp_cache.path(), "https://ci.example.test")
            .expect("read benchmark job cache")
            .jobs
            .len()
    }));

    record(run_bench("git_infer_rank_2000", 5, 40, filter, || {
        rank_for_git(&git_ctx, &jobs_2000, &[], &[], true)
            .expect("rank benchmark jobs for git context")
            .ordered_jobs
            .len()
    }));

    record(run_bench("locale_compare_2000", 5, 40, filter, || {
        let mut names = job_names_2000.clone();
        names.sort_by(|a, b| locale_compare(a, b));
        names.len()
    }));

    record(run_bench("git_detect_in_repo", 5, 40, filter, || {
        git::detect_in(&git_subdir)
            .expect("detect benchmark git repo")
            .remotes
            .len()
    }));

    record(run_bench("git_detect_outside_repo", 5, 40, filter, || {
        git::detect_in(tmp_non_git.path()).is_none()
    }));

    if json_output {
        let report = BenchReport {
            schema_version: 1,
            kind: "rust-microbench",
            benchmarks: results,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&report).expect("serialize benchmark report")
        );
    } else {
        println!(
            "{:<32} {:>10} {:>10} {:>10} {:>10} {:>6}",
            "Benchmark", "min (µs)", "p50 (µs)", "p95 (µs)", "max (µs)", "iters"
        );
        println!("{}", "-".repeat(84));
        for r in &results {
            println!(
                "{:<32} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>6}",
                r.name, r.min_us, r.p50_us, r.p95_us, r.max_us, r.iterations
            );
        }
    }
}
