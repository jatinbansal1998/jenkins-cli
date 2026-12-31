# Testing

The CLI is Rust; the real-Jenkins harness that tests it is TypeScript on Bun.
Run the normal local checks:

```bash
bun install
bun run lint:rust
bun run test
```

`lint:rust` runs `cargo fmt --check` and `cargo clippy` with warnings as
errors. `test` runs `cargo test` under `scripts/run-bounded.ts`, which stops
it after a time limit and caps its memory. The tests in `tests/*.rs` run the
built binary or call the library. Tests that fake a server replay recorded
responses, never hand-written ones:

| Fixtures                           | Recorded by                                                                                                                                  | Rerecord                                                               |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------- |
| `tests/fixtures/jenkins-recorded/` | `tests/integration/jenkins-recordings.test.ts`, against the disposable controller; without the variable it checks the recordings still match | `JENKINS_RECORD_FIXTURES=1 bun run test:integration:jenkins --shard 3` |
| `tests/fixtures/github-recorded/`  | `scripts/record-github-fixtures.ts`, unauthenticated GETs to GitHub's public release API                                                     | `bun scripts/record-github-fixtures.ts`                                |

Each recorder's header comment says what it scrubs. A test that needs a case
the server will not produce may change a recording in code, as little as the
case needs, and says why.

For the harness itself:

```bash
bun run format:check && bun run lint && bun run typecheck
bun run test:harness
```

Use `bun run test:harness`, not bare `bun test`. The script runs under
`scripts/run-bounded.ts` with wall-clock and memory caps and passes `--isolate`
to isolate per-file state. To run individual checks, use the scripts in
[package.json](../package.json).

## Disposable Jenkins

```bash
bun run test:integration:jenkins
```

The runner provisions a secured Jenkins LTS controller and synthetic jobs on a
random local port, builds and exercises `target/release/jenkins-cli`, and
removes the controller. Set `JENKINS_INTEGRATION_CLI_PATH` to test another
binary, such as a downloaded release asset.
Use only this disposable controller for integration tests. Override the image
with `JENKINS_TEST_IMAGE` when testing a different Jenkins version.

The suites are split into shards listed in `INTEGRATION_SHARDS` in
`scripts/test-jenkins-integration.ts`. With no flag the runner runs every
shard in turn against one controller; `--shard <n>` (or a comma-separated list
such as `--shard 2,3`) runs the selected shards against one controller. Linux
CI runs all four shards in parallel, while macOS CI splits work across at most
two parallel jobs (Rust/harness tests + shards `2,3`, and shards `1,4`) and
combines both darwin release targets onto one runner after macOS CI on `main`
to stay under GitHub Free's 5-concurrent-macOS job limit.

Linux runs the controller in Docker and also needs `dbus-run-session`,
`gnome-keyring-daemon`, `secret-tool`, and `strace`; the wrapper creates a
temporary Secret Service session. macOS and Windows run the Jenkins WAR
natively and need Java 21. macOS uses Keychain.

When GitHub has no macOS machines, a pull request can run its macOS jobs
elsewhere. Install the provider's GitHub App on this repository first, or the
jobs stay queued. Then set the `MACOS_RUNNER` repository variable to its runner
label, such as Avrea's `avrea-macos-26-8-vcpu`, and re-run the jobs. Those
minutes are paid: delete the variable once the pull request is green. Runs on
`main` always use GitHub.

A release tag also honors `MACOS_RUNNER` when it is set, routing both the macOS
release build and macOS release-asset validation to that runner immediately
(delete the variable when done so future releases return to GitHub). When
`MACOS_RUNNER` is unset, a release tag tries GitHub first, and GitHub cancels a
macOS build job it has no machine for after 15 minutes. If the tests and every
other build passed, `release.yml` then builds the missing macOS binaries and
validates the packaged macOS asset on one Avrea machine before publishing.
GitHub still marks that run failed because of the cancelled jobs, so check the
published files instead.

Windows runs only `tests/integration/jenkins-windows.test.ts`: login into
Credential Manager, a watched build, its logs and artifacts, and logout. The
shared suites drive the CLI through POSIX tools.

## Network faults and connection inventory

```bash
bun run test:network:jenkins
bun run test:network:jenkins --mutation
```

Linux and macOS test latency, resets, truncated responses, and timeouts through
Toxiproxy. Build/create cases drop responses after Jenkins commits and check
that requests were not duplicated. These scenarios live in
`tests/integration/jenkins-network.test.ts` and also run in the normal
integration suite. The runner downloads and verifies Toxiproxy automatically.

Linux uses `strace` to record destination IPs and ports for non-interactive CLI
child processes. Sanitized reports are written under
`test-artifacts/jenkins-*/connections/`. Incomplete traces fail, as do unexpected
non-controller destinations in Jenkins-only scenarios. A separate observation
scenario records external calls, including the GitHub minimum-version check.

The inventory does not record request bodies, headers, credentials, or full
arguments. It is not a firewall and cannot identify encrypted URLs from IPs.
Unconnected UDP, inherited sockets, interactive sessions, the controller, and
tooling downloads are outside the audit. macOS and Windows do not run this audit.

## Benchmarks and load tests

```bash
bun run bench:rust
bun run bench:jenkins
bun run test:load:jenkins
JENKINS_LOAD_CONCURRENCY=8 JENKINS_LOAD_SECONDS=60 bun run test:load:jenkins
bun scripts/compare-bench.ts before.json after.json
```

`bench:rust` runs pure-CPU Rust micro-benchmarks (`benches/hot_paths.rs`) covering
CLI parsing, help rendering, 40k-line log filtering/transforming, 2,000-job fuzzy
ranking/sorting/caching, and local git detection. Export a JSON report with
`bun run bench:rust -- -- --json > before.json`.

`bench:jenkins` boots the disposable controller, seeds pipeline, large-log
(~5 MB), and test-result builds, and runs serial warmup + measured iterations
across startup, cached, live API, large-log, and in-git commands, writing
`bench.json` (wall-clock and per-child CPU percentiles).

| Setting                    | Default | Range      |
| -------------------------- | ------- | ---------- |
| `JENKINS_BENCH_RUNS`       | 15      | 1–200      |
| `JENKINS_BENCH_WARMUP`     | 3       | 0–20       |
| `JENKINS_BENCH_TIMEOUT_MS` | 30000ms | 100–120000 |

`test:load:jenkins` seeds a disposable controller, then compares concurrent
read commands against serial baselines using a shared isolated cache. Traffic
is read-only after setup. Results include latency percentiles, per-child CPU
percentiles, throughput, failures, and container resource samples in `load.json`.
Native macOS resource sampling is unavailable. Setup and tracing are excluded
from latency measurements. `scripts/compare-bench.ts` prints a markdown delta
table for any pair of `bench.json`, `load.json`, or `hot_paths --json` reports.

| Setting                    | Default    | Range      |
| -------------------------- | ---------- | ---------- |
| `JENKINS_LOAD_CONCURRENCY` | 4 workers  | 1–32       |
| `JENKINS_LOAD_SECONDS`     | 30 seconds | 1–600      |
| `JENKINS_LOAD_TIMEOUT_MS`  | 15000 ms   | 100–120000 |
| `JENKINS_LOAD_P95_MS`      | 5000 ms    | 1–120000   |

Any failed sample or exceeded p95 limit fails the run. These limits apply to a
small synthetic workload, not a production performance guarantee. Compare runs
using the same workload and machine. The manual **Jenkins CLI load test** GitHub
Actions workflow uploads reports; PR and post-merge integration jobs upload
network reports. Generated artifacts are gitignored.

## Mutation checks

```bash
bun run test:mutation:jenkins
bun run test:network:jenkins --mutation
```

After the integration suites pass, each command injects protocol bugs, one at
a time, into a temporary copy of the Rust client (`scripts/test-mutation.ts`),
builds it, and requires the contract suite (or, with `--network`, the network
suite) to catch each one. Debug builds go to `target/mutation/`, so later runs
reuse compiled dependencies.
