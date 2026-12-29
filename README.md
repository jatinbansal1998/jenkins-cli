# Jenkins CLI: the agent-ready Jenkins command line

[![CI](https://github.com/jatinbansal1998/jenkins-cli/actions/workflows/post-merge.yml/badge.svg?branch=main)](https://github.com/jatinbansal1998/jenkins-cli/actions/workflows/post-merge.yml?query=branch%3Amain)
[![Ask DeepWiki](https://deepwiki.com/badge.svg)](https://deepwiki.com/jatinbansal1998/jenkins-cli)
[![CodeQL](https://github.com/jatinbansal1998/jenkins-cli/actions/workflows/codeql.yml/badge.svg)](https://github.com/jatinbansal1998/jenkins-cli/actions/workflows/codeql.yml)
[![stable](https://img.shields.io/github/v/release/jatinbansal1998/jenkins-cli?color=blue&label=stable)](https://github.com/jatinbansal1998/jenkins-cli/releases/latest)
[![prerelease](https://img.shields.io/github/v/release/jatinbansal1998/jenkins-cli?include_prereleases&color=orange&label=prerelease)](https://github.com/jatinbansal1998/jenkins-cli/releases)
[![built with Rust](https://img.shields.io/badge/built%20with-Rust-000000?logo=rust)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/github/license/jatinbansal1998/jenkins-cli?color=green)](LICENSE)

A Jenkins CLI built for AI coding agents (Claude Code, Codex, Cursor,
Antigravity) and the people who use them. Trigger builds, stream logs, find the
failing stage, and manage multiple Jenkins profiles from your terminal.
Interactive job search and menus for daily use; JSON output for scripts and
agents. Ships as a single native executable. No Java or other runtime required.

[![39-second silent demo of Claude Code using jenkins-cli: catching a Jenkinsfile error on line 23, fixing a failed shop/checkout-api build, checking running and queued builds, and approving a production deploy until it passes.](docs/media/jenkins-cli-demo.webp)](https://jatinbansal1998.github.io/jenkins-cli/#demo)

Four real Claude Code sessions against a throwaway Jenkins, trimmed and sped up.
[Watch it as a video](https://jatinbansal1998.github.io/jenkins-cli/#demo).

## Built for agents

- **Stable JSON contract.** Every command takes `--json` and returns one
  document: `ok`, `command` and `data`, or `ok: false` and `error`. Logs stream
  as `--jsonl`.
- **Errors an agent can act on.** Each error has a typed `code`, `hints` with
  the next step, and the candidate jobs when a name is ambiguous. Exit codes
  are grouped by kind: `3` auth, `4` not found, `6` Jenkins unreachable.
- **Never hangs on a prompt.** With no terminal attached, every command runs
  non-interactive.
- **Self-describing.** `jenkins-cli help --json` lists every command and flag.
- **Fewer calls, fewer tokens.** One `history --json` call returns each build's
  result, stages, failed stage and commits. `logs --failed` prints only the
  failing stage, and Jenkins' hidden console markup is stripped.
- **Safe to hand over.** A build trigger is never retried, so a lost response
  can't start a second build. Protected profiles refuse writes. Tokens stay in
  the OS keychain.
- **Fast.** 0.84 ms startup and under 10 MiB of memory even with 2,045 cached
  jobs, so an agent can call it hundreds of times per session. See
  [Performance](#performance) or the
  [project site](https://jatinbansal1998.github.io/jenkins-cli/).

Teach your agent to use it with the bundled [skill](skills/jenkins-cli/SKILL.md):

```bash
npx skills add jatinbansal1998/jenkins-cli
```

Details are in [Scripts and agents](#scripts-and-agents).

## Install

On macOS or Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/jatinbansal1998/jenkins-cli/main/install | bash
```

The installer puts `jenkins-cli` in `~/.local/bin`. Add that directory to your
`PATH` if needed.

With Homebrew:

```bash
brew tap jatinbansal1998/tap
brew install jatinbansal1998/tap/jenkins-cli
```

Native binaries for macOS and Linux (x64/arm64, including Linux musl) and Windows
(x64) are also available from [GitHub Releases](https://github.com/jatinbansal1998/jenkins-cli/releases).

Upgrade standalone installs with `jenkins-cli update`, or Homebrew installs with
`brew upgrade jenkins-cli`. On Windows, download the new executable from Releases.

### Verify release integrity

Standalone installs (`install` and `jenkins-cli update`) verify the binary's
SHA-256 against the release's `checksums.txt` automatically and do not require
the GitHub CLI (`gh`).

If you also want cryptographic verification of a downloaded binary, install
[`gh`](https://cli.github.com/) (authenticated via `gh auth login` or
`GH_TOKEN`) and verify its SLSA build provenance:

```bash
# Verify the binary was built by this repository's release workflow
gh attestation verify jenkins-cli-linux-x64 \
  --repo jatinbansal1998/jenkins-cli \
  --signer-workflow jatinbansal1998/jenkins-cli/.github/workflows/release.yml
```

For releases published with GitHub Immutable Releases enabled, you can also
verify the GitHub-signed release asset attestation:

```bash
# Applies only to releases published with Immutable Releases enabled
gh release verify-asset v3.1.0 jenkins-cli-linux-x64 \
  --repo jatinbansal1998/jenkins-cli
```

## Quick start

```bash
jenkins-cli auth login --profile work
jenkins-cli auth status
jenkins-cli
```

Login prompts for the Jenkins URL, username, and API token. The first profile
becomes the default. Running `jenkins-cli` opens the job picker, where you can
search jobs, start builds, inspect results, and view logs.

For a direct build:

```bash
jenkins-cli build api --branch main --watch
```

## Common commands

```bash
jenkins-cli list --refresh
jenkins-cli job params --job api
jenkins-cli build api --param DEPLOY_ENV=staging --watch
jenkins-cli status --job api
jenkins-cli status --job api --changes --build 42
jenkins-cli history --job api
jenkins-cli logs --job api --build 42
jenkins-cli logs --job api --build lastSuccessful
jenkins-cli tests --job api --build 42
jenkins-cli artifacts --job api --build 42 --download --dest ./artifacts
jenkins-cli wait https://jenkins.example.com/job/api/42/
jenkins-cli logs https://jenkins.example.com/job/api/42/ --failed
```

Pass any Jenkins build, job, or queue item URL directly as the positional
argument—its kind is detected from the URL path. Commands such as `status` and
`logs` use the latest build unless you select one explicitly. `--build` also
accepts `lastSuccessful`, `lastStable`, `lastFailed`, or `lastCompleted`.

| Task            | Commands                                                                                                                           |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| Monitor work    | `queue` (`--running`), `nodes`, `wait` (`--stop-on-input`)                                                                         |
| Inspect a build | `status` (`--changes`), `history`, `logs` (`--max-bytes`, `--max-lines`), `tests` (`--diff`, `--slowest`), `artifacts`, `open`     |
| Change work     | `build` (`--rerun`, `--from-stage`, `--logs`), `cancel` (`--force`, `--all`), `annotate`, `replay`, `input approve`, `input abort` |
| Manage items    | `job params`, `job config`, `job create`                                                                                           |
| Check a change  | `lint`                                                                                                                             |

`replay` runs a Pipeline build again with an edited Jenkinsfile, without
committing it, like the Replay button in Jenkins. The new build reuses the
source build's parameters:

```bash
jenkins-cli replay --job api --build 25 --print-script > Jenkinsfile
# edit Jenkinsfile
jenkins-cli replay --job api --build 25 --script Jenkinsfile --follow
```

`lint` asks Jenkins to validate a Declarative Jenkinsfile before you push it.
It reads `./Jenkinsfile` unless you pass a path, or `-` for stdin, and prints
each error to stderr as `ERROR: file:line:column: message`. An invalid file exits `1`; with
`--json` it is `ok: true` with `valid: false` and `errors` (`message`, plus
`line` and `column` when Jenkins gives them). Jenkins checks the Declarative
structure, not step names: a misspelled step passes until the build runs.
Validation commits nothing, so a read-only profile can lint.

```bash
jenkins-cli lint
jenkins-cli lint ci/Jenkinsfile --json
```

Jenkins validates only Declarative Pipelines. A Scripted Pipeline (`node { }`)
fails with `JENKINSFILE_NOT_DECLARATIVE` (exit `2`); try it with `replay
--script` instead. A controller without the Pipeline: Declarative plugin fails
with `LINT_UNAVAILABLE` (exit `4`).

`job config` prints a job's or folder's `config.xml`; `job config --apply`
replaces it, for example to change a Pipeline job's script for good. Jenkins
validates the XML and keeps the old config if it rejects it:

```bash
jenkins-cli job config api > config.xml
# edit config.xml
jenkins-cli job config api --apply config.xml
```

Find options and examples in the CLI:

```bash
jenkins-cli --help
jenkins-cli build --help
jenkins-cli help --full
```

## Profiles and credentials

```bash
jenkins-cli auth login --profile prod
jenkins-cli auth list
jenkins-cli auth use work
jenkins-cli auth current
jenkins-cli status --job api --profile prod
```

`auth current` shows which credentials would be used without contacting Jenkins.
`auth status` checks authentication with Jenkins. `auth logout --profile work`
removes local credentials; it does not revoke the token in Jenkins.

For scripted logins, pipe the token with `--token-stdin` so it never appears in
command-line arguments:

```bash
printf '%s\n' "$JENKINS_API_TOKEN" | jenkins-cli auth login \
  --profile work --url https://jenkins.example.com --user ci --token-stdin
```

Tokens use macOS Keychain, Linux Secret Service, or Windows Credential Manager
when available. If the secure store is unavailable, login warns and stores the
token in plaintext in `jenkins-cli-config.json` in the config directory.
`auth login --no-keychain` explicitly selects plaintext storage.

Credentials come from a complete `--url --user --token` set, `--url` alone
(anonymous read-only access), or an explicit `--profile`. Otherwise, when saved
profiles exist and a command passes a Jenkins build, job, or queue URL directly,
the CLI matches the URL against your saved profiles by controller host and path
(selecting a matching profile automatically, failing if multiple non-default
profiles match the same controller, or running read-only anonymously if none
match — never sending another controller's credentials). Without saved profiles,
`JENKINS_URL`, `JENKINS_USER`, and `JENKINS_API_TOKEN` take precedence if set
(`JENKINS_URL` alone runs read-only anonymously; pass `--url <base>` to read a
different controller anonymously), and otherwise the controller is inferred
anonymously from the positional URL. Without a direct URL target, the CLI uses
the default profile or environment variables. Writes (`build`, `cancel`,
`annotate`, `job create`, `job config --apply`, `replay` with a script, `input
approve/abort`) always require authentication.

To block writes through a profile unless `--confirm-protected` is supplied:

```bash
jenkins-cli auth login --profile prod --protected
```

CSRF crumbs are enabled by default. Controllers that do not need them can opt out
with `JENKINS_USE_CRUMB=false` or `"useCrumb": false` in the profile.

The config directory holds the config file, logs, and update state. It is
`JENKINS_CLI_CONFIG_DIR` when set (an absolute path, used as-is), else
`$XDG_CONFIG_HOME/jenkins-cli` when `XDG_CONFIG_HOME` is set, else
`%APPDATA%\jenkins-cli` on Windows, else `~/.config/jenkins-cli`. `auth status`
and `--help` print the resolved path. The job cache lives in the platform cache
directory instead.

Each Jenkins request times out after 10 seconds and a failed connection is
retried once. For a slow controller, for example one behind a VPN, raise them per
run, per shell, or per profile. The flag beats the env var, which beats the
profile field:

| Setting           | Flag              | Env var              | Profile field        | Default |
| ----------------- | ----------------- | -------------------- | -------------------- | ------- |
| Request timeout   | `--timeout <dur>` | `JENKINS_TIMEOUT_MS` | `"timeoutMs": 30000` | `10s`   |
| Transport retries | `--retries <n>`   | `JENKINS_RETRIES`    | `"retries": 3`       | `1`     |

Durations use the same syntax as `wait --timeout`: `500ms`, `30s`, `2m`, `1h`,
or a bare number of milliseconds. Under `wait`, `--timeout` stays the overall
wait deadline, so set the request timeout there with `JENKINS_TIMEOUT_MS` or the
profile. Retries apply only to requests that are safe to repeat: triggering a
build, creating an item, and approving or aborting an input never retry, because
a lost response may hide a request that Jenkins already carried out.

`build --watch`, `wait`, and `logs --follow` ride out a Jenkins restart. While
Jenkins answers with HTTP 502, 503, or 504 or refuses the connection, they print
one notice and keep polling with backoff. The notice goes to stderr unless a
live terminal spinner shows it, so `--json` and `--jsonl` output stays valid.
After 10 minutes without an answer they stop watching with exit code `6`. They
do not cancel the build, which may finish while Jenkins is unavailable, so
check it with `status` once Jenkins is back.

## Scripts and agents

Use `--json` for structured output and `help --json` to discover supported
commands and options:

```bash
jenkins-cli help --json
jenkins-cli status --job api --json
jenkins-cli history --job api --limit 20 --json
jenkins-cli list --search api --limit 10 --json
jenkins-cli build api --branch main --watch --json
jenkins-cli logs --job api --build 42 --jsonl
```

`--json` disables prompts and writes one JSON document to stdout, with `ok`,
`command`, and `data` on success or `ok: false` and `error` on failure. Log
streaming uses `--jsonl` instead. Diagnostics go to stderr. When stdout is
not a terminal, log text, including `--jsonl` chunk text, leaves out
Jenkins' hidden console notes (`ESC[8mha:…ESC[0m`); chunk offsets still
count bytes of the raw Jenkins log.

A failure is `{ ok: false, error: { code, message, hints, details? } }`.
`hints` holds the same next steps the text output prints, and is `[]` when
there are none. `details` is present only for codes that carry structured
context. `JENKINS_HTTP_ERROR` carries the response status as `httpStatus`.
`JOB_AMBIGUOUS` and `JOB_NOT_FOUND` list the jobs the name could mean:

```json
{
  "ok": false,
  "error": {
    "code": "JOB_AMBIGUOUS",
    "message": "Job name is ambiguous for \"deploy\".",
    "hints": [
      "Options: team/deploy-api, team/deploy-web",
      "Pass `--job <exact name>` or a Jenkins job URL."
    ],
    "details": {
      "candidates": [
        {
          "name": "team/deploy-api",
          "url": "https://jenkins.example.com/job/team/job/deploy-api"
        },
        {
          "name": "team/deploy-web",
          "url": "https://jenkins.example.com/job/team/job/deploy-web"
        }
      ]
    }
  }
}
```

A `--jsonl` stream ends with `{ "type": "error", "error": { ... } }` carrying
the same `error` body.

`history --limit <n>` sets how many builds each page holds (default 5) and works
with `--offset`; with `--json` it returns up to `n` builds in one document.
Each build carries its result, duration, stages, failed stage, git checkouts
and commits, so one `history --json` call answers "what ran, did it pass, how
long, what shipped". Each checkout in `revisions[]` names the previous
build's commit of the same repo (`previousSha`) and says how Jenkins' commit
list relates to that range (`changesSincePrevious`): `listed` when Jenkins
listed exactly the new commits, `unlisted` when it missed some, as after a
branch switch (compare `previousSha..sha` on the git host), and `unchanged`.
The verdict is about Jenkins' list: the commit filters and the 20-commit cap
can still trim `changeSets`. `--no-changes` and `--no-stages` trim the output
and the requests; `--exclude-author`, `--repo` and the other commit filters
work on `history` and `status --changes` alike:

```bash
jenkins-cli history --job api --json --repo api-service --exclude-author release-bot
```

With an author or message filter the CLI asks Jenkins for up to 200 commits
per repo (or `--limit`, if higher), so matches past the first 20 are found;
without one the request is the same as before. When `changesTruncated` (or
`pagination.truncated`) is true, run `status --changes --build <n> --limit <more>`.
Jenkins lists a repo's commits oldest first and names no repo, so the CLI ties
a list to its checkout by the checkout's head commit. A list cut short at the
limit lacks it; then one more request fetches just the commit IDs of the
builds on the page, so the cut list keeps its repo and `--repo` keeps it.

`oldestRetainedBuild`, beside `data`, is the oldest build Jenkins still keeps;
history before it was discarded by the job's retention settings.
`list --limit <n>` prints or returns at most `n` jobs after `--search` and
`--active-only`.

`list` reads a job cache per controller, refreshed in the background once it is
older than 3h, so each job's `lastBuild` can be that old. `list --json` adds a
top-level `cachedAt`, the UTC time the jobs were fetched from Jenkins.
`list --refresh` fetches them first.

For text output without prompts, pass `--non-interactive`. Without a
terminal on stdin or stdout, as when a script or agent pipes the output,
every command except `auth` already runs that way. `auth` still needs
`--non-interactive` or `--quiet`, because there they also stand for consent:
`auth logout` deletes stored credentials without asking. Pipeline input
approval and abort also require `--yes` in non-interactive runs.

`--quiet` prints nothing except errors, which still go to stderr, so a script
can read the result from the exit code alone. It implies `--non-interactive`,
skips the background update check, and cannot be combined with `--json` or
`--jsonl`. Help and `--version` still print.

Color is used only on a terminal. `--no-color` or `NO_COLOR=1` turns it off;
`FORCE_COLOR=1` keeps it on when output is piped.

## Exit codes

For an error, the exit code is derived from the error `code` in `--json`
output, so both stay in step. When a watch ends, the exit code follows the
build result instead, which `--json` reports as `data.result` with `ok: true`.

| Exit  | Meaning                                                                                      | Example error codes                                            |
| ----- | -------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| `0`   | Success                                                                                      |                                                                |
| `1`   | The build finished `FAILURE` under a watch, `lint` found errors, or another error            | `CANCEL_INCOMPLETE`, `UPDATE_FAILED`, `UNEXPECTED_ERROR`       |
| `2`   | Usage: invalid flags, arguments, or config file, or a request Jenkins rejected with HTTP 400 | `INVALID_USAGE`, `INVALID_BUILD_SELECTOR`, `CONFIG_INVALID`    |
| `3`   | Authentication: missing, unreadable, or rejected credentials                                 | `CREDENTIALS_MISSING`, `JENKINS_AUTH_ERROR`                    |
| `4`   | Not found: job, build, stage, queue item, input, artifact, or profile                        | `JOB_NOT_FOUND`, `BUILD_NOT_FOUND`, `JENKINS_NOT_FOUND`        |
| `5`   | A write was refused because the profile is read-only                                         | `PROFILE_PROTECTED`                                            |
| `6`   | Jenkins was unreachable, timed out, or returned an error or unexpected response              | `JENKINS_UNREACHABLE`, `JENKINS_TIMEOUT`, `JENKINS_HTTP_ERROR` |
| `7`   | The build finished `UNSTABLE` under a watch                                                  |                                                                |
| `8`   | The build, or its queue item, was aborted on Jenkins under a watch                           |                                                                |
| `9`   | The build finished `NOT_BUILT` under a watch                                                 |                                                                |
| `10`  | The watched build paused for a pending Pipeline input (`--stop-on-input`)                    |                                                                |
| `124` | `wait --timeout` elapsed before the build finished                                           |                                                                |
| `130` | Interrupted with Ctrl+C, or a prompt was cancelled                                           | `OPERATION_CANCELLED`                                          |

A watch is `build --watch`, `build --logs`, `wait`, or `replay --follow`.

The full list of error codes and their exit codes is in
[`src/error.rs`](src/error.rs) (`ErrorCode::exit_code`).

## Performance

Jenkins ships its own command line, `jenkins-cli.jar`, which starts a Java
virtual machine for every command. Medians of 30 runs of the jar (2.568.1,
Temurin 21) and `jenkins-cli` `v2.0.1` on a 4 vCPU Linux VM against a local
Jenkins with 2,045 jobs. `(N×)` is how many times longer the jar takes:

| Task                           | `jenkins-cli.jar` | `jenkins-cli.jar -http` | `jenkins-cli` | Peak memory, jar → ours |
| ------------------------------ | ----------------- | ----------------------- | ------------- | ----------------------- |
| Print the version (startup)    | 94.6 ms (45×)     | —                       | 2.08 ms       | 45 → 12 MiB             |
| Check the login                | 597 ms (41×)      | 179 ms (12×)            | 14.7 ms       | 56 → 12 MiB             |
| Read a job's configuration     | 564 ms (32×)      | 169 ms (9.4×)           | 17.9 ms       | 56 → 12 MiB             |
| Last 200 lines of a 4.9 MB log | 618 ms (10×)      | 222 ms (3.7×)           | 59.9 ms       | 57 → 12 MiB             |
| The whole 4.9 MB log           | 656 ms (7.7×)     | 206 ms (2.4×)           | 84.7 ms       | 76 → 22 MiB             |
| List jobs                      | 631 ms (6.4×)     | 209 ms (2.1×)           | 98.5 ms       | 58 → 20 MiB             |

Listing is not like for like: the jar prints the 63 top-level names, while
`jenkins-cli` fetches all 2,045 jobs in every folder. The Linux x64 binary is
12.0 MB and needs no Java; the jar is 12.2 MB plus a Java runtime.

The method, spread, a tuned-JVM run, cached and cold job lists, and
release-to-release history are in
[Performance benchmarks](docs/performance.md); charts are on the
[project site](https://jatinbansal1998.github.io/jenkins-cli/#benchmarks).

### Compressed responses

The CLI asks Jenkins for gzip-compressed responses. The job list that
`list --refresh` and the background cache refresh download shrinks 22–26×, which
matters most on a VPN or a remote controller. Medians of 12 runs of
`list --refresh --json` on a 4 vCPU Linux VM against a local Jenkins 2.568.1,
with synthetic jobs each built once; slower links simulated with Toxiproxy
(bandwidth limit and latency on responses).

| Measure                  | 344 jobs, plain → gzip | 5,044 jobs, plain → gzip |
| ------------------------ | ---------------------- | ------------------------ |
| Job list on the wire     | 143 → 6.4 KB (22×)     | 2,270 → 87 KB (26×)      |
| Local (loopback)         | 20 → 20 ms             | 96 → 103 ms              |
| 10 Mbit/s, 20 ms latency | 134 → 42 ms (3.2×)     | 1,867 → 136 ms (13.7×)   |
| 2 Mbit/s, 50 ms latency  | 594 → 71 ms (8.4×)     | 9,183 → 433 ms (21×)     |

On loopback, compressing costs Jenkins about what the smaller transfer saves.

## Diagnostics and privacy

Use `auth status` to diagnose credentials and `--debug` for API diagnostics.
Local logs are stored in the config directory as `error-YYYY-MM-DD.log` and
`api-YYYY-MM-DD.log` and retained for seven days. Active API tokens are masked,
but other error details can contain sensitive data. Review logs before sharing.

No usage analytics or automatic error reports are sent. Update and minimum-version
checks contact GitHub.

## Development

The CLI is written in Rust; rustup installs the toolchain pinned in
`rust-toolchain.toml`. The real-Jenkins test harness runs on
[Bun](https://bun.sh). Or open the repository in its dev container:

```bash
bun install
cargo run -- --help
bun run lint:rust
bun run test
bun run test:integration:jenkins
```

`lint:rust` checks formatting and clippy lints, and `test` runs `cargo test`.
The integration suite builds the release binary and exercises it against a
disposable Jenkins. See [Testing](docs/testing.md) for prerequisites and
focused suites.

See [Contributing](CONTRIBUTING.md) before opening a pull request, and
[Security](SECURITY.md) to report a vulnerability privately.

- [Homebrew publishing](docs/homebrew.md)
