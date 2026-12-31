//! CLI help goldens in `tests/fixtures/cli-golden/cli-cases.json` and
//! `help-status-{8,9}-columns.txt`. Run with `UPDATE_GOLDENS=1` to rewrite
//! them after intentional help or command-tree changes.

use std::path::PathBuf;
use std::sync::Mutex;

use clap::CommandFactory;
use jenkins_cli::cli::commands::Cli;
use jenkins_cli::cli::help::{
    FULL_HELP_COMMANDS, HelpContext, help_catalog, render_full_help, render_help,
};
use jenkins_cli::output::json_success_line;
use serde::{Deserialize, Serialize};

static CASES_LOCK: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize)]
struct GoldenCase {
    name: String,
    args: Vec<String>,
    exit: i32,
    stdout: String,
    stderr: String,
}

fn cli_cases_path() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/cli-golden/cli-cases.json"
    ))
}

fn golden_cases() -> Vec<GoldenCase> {
    serde_json::from_str(&std::fs::read_to_string(cli_cases_path()).unwrap()).unwrap()
}

fn update_goldens() -> bool {
    std::env::var_os("UPDATE_GOLDENS").is_some_and(|v| !v.is_empty() && v != "0")
}

fn rewrite_golden_cases(edit: impl FnOnce(&mut Vec<GoldenCase>)) {
    let _guard = CASES_LOCK.lock().unwrap();
    let mut cases = golden_cases();
    edit(&mut cases);
    let formatted = format!("{}\n", serde_json::to_string_pretty(&cases).unwrap());
    std::fs::write(cli_cases_path(), formatted).unwrap();
}

fn golden(name: &str) -> String {
    golden_cases()
        .into_iter()
        .find(|case| case.name == name)
        .unwrap()
        .stdout
}

/// Fixed paths and version so help goldens do not churn on every release bump
/// or differ across OS cache layouts.
fn context() -> HelpContext {
    HelpContext {
        script_name: "jenkins-cli".to_string(),
        version: "1.1.1".to_string(),
        config_dir: "/tmp/jcli-golden/config".to_string(),
        cache_dir: "/tmp/jcli-golden/cache/jenkins-cli".to_string(),
        width: 80,
    }
}

fn help_path_for_case(case: &GoldenCase) -> Option<Vec<&str>> {
    if case.args.last().map(String::as_str) == Some("--help") {
        return Some(
            case.args[..case.args.len() - 1]
                .iter()
                .map(String::as_str)
                .collect(),
        );
    }
    match case.name.as_str() {
        "trailing-help" | "trailing-help-after-surplus" => Some(vec!["status"]),
        "trailing-help-before-flag" => Some(vec!["list"]),
        _ => None,
    }
}

#[test]
fn every_command_help_matches_golden() {
    let ctx = context();
    if update_goldens() {
        rewrite_golden_cases(|cases| {
            for case in cases.iter_mut() {
                if let Some(path) = help_path_for_case(case) {
                    case.stdout = format!("{}\n", render_help(&path, &ctx));
                }
            }
        });
        return;
    }

    let mut checked = 0usize;
    let mut mismatches = Vec::new();
    for case in golden_cases() {
        let Some(path) = help_path_for_case(&case) else {
            continue;
        };
        checked += 1;
        let rendered = format!("{}\n", render_help(&path, &ctx));
        if rendered != case.stdout {
            mismatches.push(format!(
                "--- {} (golden)\n{}\n--- {} (actual)\n{}",
                case.name, case.stdout, case.name, rendered
            ));
        }
    }
    assert!(
        checked >= FULL_HELP_COMMANDS.len(),
        "expected at least {} help golden cases, checked {checked}",
        FULL_HELP_COMMANDS.len()
    );
    assert!(
        mismatches.is_empty(),
        "{} of the help texts differ (run UPDATE_GOLDENS=1 cargo test --test help_golden if intentional):\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}

#[test]
fn help_json_matches_golden() {
    let rendered = json_success_line("help", &help_catalog(&context()));
    if update_goldens() {
        rewrite_golden_cases(|cases| {
            let entry = cases
                .iter_mut()
                .find(|case| case.name == "help-json")
                .unwrap();
            entry.stdout = rendered.clone();
        });
        return;
    }
    assert_eq!(rendered, golden("help-json"));
}

#[test]
fn help_full_matches_golden() {
    let rendered = format!("{}\n", render_full_help(&context()));
    if update_goldens() {
        rewrite_golden_cases(|cases| {
            let entry = cases
                .iter_mut()
                .find(|case| case.name == "help-full")
                .unwrap();
            entry.stdout = rendered.clone();
        });
        return;
    }
    assert_eq!(rendered, golden("help-full"));
}

fn collect_visible_command_paths(
    cmd: &clap::Command,
    prefix: &[String],
    out: &mut Vec<Vec<String>>,
) {
    out.push(prefix.to_vec());
    for sub in cmd.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        let mut next = prefix.to_vec();
        next.push(sub.get_name().to_string());
        collect_visible_command_paths(sub, &next, out);
    }
}

#[test]
fn catalog_covers_every_visible_command() {
    let mut visible = Vec::new();
    collect_visible_command_paths(&Cli::command(), &[], &mut visible);
    visible.sort();

    let mut catalog: Vec<Vec<String>> = help_catalog(&context())
        .commands
        .into_iter()
        .map(|cmd| cmd.path)
        .collect();
    catalog.sort();

    assert_eq!(
        catalog, visible,
        "FULL_HELP_COMMANDS / help_catalog must match every visible subcommand in Cli"
    );
}

#[test]
fn help_hides_deprecated_duplicates() {
    let ctx = context();
    let catalog = help_catalog(&ctx);
    let root = catalog
        .commands
        .iter()
        .find(|c| c.path.is_empty())
        .expect("root help entry");
    let help_cmd = catalog
        .commands
        .iter()
        .find(|c| c.path == ["help"])
        .expect("help subcommand entry");

    assert_ne!(
        root.help, help_cmd.help,
        "`help --help` must render its own options rather than duplicating root help"
    );
    assert!(
        help_cmd.help.contains("--full"),
        "`help --help` must document --full"
    );
    assert!(
        !root.help.contains("List Jenkins jobs (default)"),
        "root help must not duplicate `list` with a synthetic default row"
    );
    let root_header = root
        .help
        .split_once("\nExamples:")
        .map_or(root.help.as_str(), |(head, _)| head);
    assert!(
        !root_header.contains("--refresh") && !root_header.contains("--search"),
        "root help options must not repeat `list`-only flags"
    );
    assert!(
        !root.help.contains("Command-specific options:"),
        "root help must not hand-copy subcommand option tables"
    );

    for entry in &catalog.commands {
        assert!(
            !entry.help.contains("--api-token"),
            "{} must not advertise deprecated --api-token alias",
            entry.invocation
        );
        if entry.path != ["queue"] {
            assert!(
                !entry.help.contains("--job"),
                "{} must not advertise deprecated --job selector",
                entry.invocation
            );
        }
    }
}

/// Help layout must not divide by zero when columns collapse on narrow terminals.
#[test]
fn help_on_a_narrow_terminal_matches_golden() {
    for columns in [8, 9] {
        let path = format!(
            "{}/tests/fixtures/cli-golden/help-status-{columns}-columns.txt",
            env!("CARGO_MANIFEST_DIR")
        );
        let ctx = HelpContext {
            width: columns,
            ..context()
        };
        let rendered = format!("{}\n", render_help(&["status"], &ctx));
        if update_goldens() {
            std::fs::write(&path, &rendered).unwrap();
            continue;
        }
        assert_eq!(
            rendered,
            std::fs::read_to_string(path).unwrap(),
            "{columns} columns"
        );
    }
}
