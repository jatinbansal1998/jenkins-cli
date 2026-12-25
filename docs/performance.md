# Performance benchmarks

## Compared with the official Jenkins CLI

`jenkins-cli.jar` is the command line Jenkins ships at
`/jnlpJars/jenkins-cli.jar`. Measured on 2026-12-25: jar `2.568.1` (12.2 MB) on
Temurin `21.0.13.1+2` against the published `v2.0.1` Linux x64 binary, on a
4 vCPU Intel Xeon Platinum 8488C Linux VM (15 GiB RAM, Lightning Studio) with a
local Jenkins `2.568.1` in Docker, 2,045 jobs, and a 4.9 MB console log.

- **Runs:** 30 per command after 5 warmup rounds. The variants of a command
  alternate, so drift affects them equally. Every run exited `0`.
- **Measures:** wall time around `posix_spawn` and `wait4()`, with CPU time and
  peak resident set size (RSS) from the same `wait4()` call. Output goes to
  `/dev/null`.
- **Credentials:** the same user and token, by environment variable, for both.
- **Jar, default:** `java -jar jenkins-cli.jar`, which connects over WebSocket.
- **Jar, `-http`:** the jar's plain HTTP mode, which connects faster.
- **Jar, tuned JVM:** `-http` with `-XX:TieredStopAtLevel=1 -XX:+UseSerialGC
  -XX:+AutoCreateSharedArchive`, to show how far JVM flags close the gap.

Wall time in ms: median (IQR; min–max).

| Task (jar command → ours)                                                          | Jar, default              | Jar, `-http`           | Jar, `-http`, tuned JVM     | `jenkins-cli`               |
| ---------------------------------------------------------------------------------- | ------------------------- | ---------------------- | --------------------------- | --------------------------- |
| Print the version (startup): `-version` → `--version`                              | 94.6 (91.0–102; 86.4–139) | —                      | 68.6 (64.5–75.1; 55.2–95.3) | 2.08 (1.80–2.23; 1.69–4.37) |
| Check the login: `who-am-i` → `auth status`                                        | 597 (561–636; 548–708)    | 179 (163–215; 148–316) | 149 (136–178; 126–260)      | 14.7 (13.6–17.3; 12.7–23.5) |
| Read a job's configuration: `get-job JOB` → `config JOB`                           | 564 (553–622; 538–667)    | 169 (151–205; 145–252) | 136 (130–158; 126–203)      | 17.9 (16.8–20.8; 15.6–31.4) |
| Last 200 lines of a 4.9 MB log: `console JOB -n 200` → `logs --job JOB --tail 200` | 618 (583–664; 567–696)    | 222 (203–241; 184–365) | 174 (162–206; 151–244)      | 59.9 (57.0–68.2; 55.9–88.6) |
| The whole 4.9 MB log: `console JOB` → `logs --job JOB`                             | 656 (643–691; 627–806)    | 206 (194–242; 184–309) | 175 (167–194; 160–265)      | 84.7 (81.3–89.2; 78.3–118)  |
| List jobs: `list-jobs` → `list --refresh`                                          | 631 (618–654; 602–704)    | 209 (200–229; 184–267) | 183 (168–193; 152–290)      | 98.5 (90.6–106; 72.7–116)   |

| Task                           | CPU, jar default → ours | Peak RSS, jar default → ours |
| ------------------------------ | ----------------------- | ---------------------------- |
| Print the version (startup)    | 138 → 1.94 ms (71×)     | 44.9 → 12.0 MiB (3.7×)       |
| Check the login                | 377 → 5.70 ms (66×)     | 56.5 → 12.0 MiB (4.7×)       |
| Read a job's configuration     | 356 → 9.10 ms (39×)     | 56.4 → 12.0 MiB (4.7×)       |
| Last 200 lines of a 4.9 MB log | 373 → 9.40 ms (40×)     | 56.6 → 12.1 MiB (4.7×)       |
| The whole 4.9 MB log           | 516 → 24.7 ms (21×)     | 75.7 → 22.3 MiB (3.4×)       |
| List jobs                      | 395 → 41.5 ms (9.5×)    | 57.5 → 19.5 MiB (2.9×)       |

`list-jobs` prints the 63 top-level names; `list --refresh` fetches all 2,045
jobs in every folder with their last build, and skips the local job cache.
Memory reads higher on this VM than in the release comparison below: 12.0 MiB
against 5.5 MiB for `--version`.

## Test setup for release comparisons

All measurements below ran on a 4 virtual CPU (vCPU) AMD EPYC Linux virtual
machine (Debian 13, 8 GiB RAM, InstaBox `dev`). The target is a local Jenkins
`2.568.1` Docker controller (`jenkins/jenkins:lts-jdk21`) seeded with 2,045 jobs
(20 team folders × 100 services, 2,002 built; 746 KB warm cache) and a 4.9 MB
console log.

### Method

Release comparisons run the published Linux x64 binaries for `v1.1.1`
(TypeScript on Bun) and `v2.0.1` (Rust). Each binary is verified against
`checksums.txt`.

Before timed runs, each binary runs every command once to populate its job cache
and `update-state.json`. Ten interleaved warmup rounds then warm Jenkins and
disk caches, followed by a 15-second settle.

- **Wall time:** median of 30 runs from `hyperfine -N --warmup 3 --output=null`.
- **CPU time:** median of 30 runs of user plus system time from `wait4()` via
  `os.posix_spawn`, after 3 warmup runs.
- **Peak memory:** median peak resident set size (RSS) across 30 runs from
  `/usr/bin/time -v`.

Interquartile range (IQR) is the 25th to 75th percentile; p50 is the 50th
percentile (median) and p95 is the 95th percentile.

### Warm job cache: `v1.1.1` vs `v2.0.1`

Cache files (746 KB, 2,045 jobs) stay warm across runs. `list --json` makes no
network call and emits 766 KB of JSON.

#### Wall time (ms)

| Command                            | `v1.1.1` median (IQR; min–max) | `v2.0.1` median (IQR; min–max) | Speedup |
| ---------------------------------- | ------------------------------ | ------------------------------ | ------: |
| `--version` (startup)              | 19.0 (18.4–21.2; 14.6–27.2)    | 0.84 (0.76–1.06; 0.64–2.19)    |     23× |
| `--help`                           | 66.5 (63.9–68.8; 59.7–73.3)    | 1.69 (1.56–1.83; 1.45–2.53)    |     39× |
| `list --json` (2,045 jobs, cached) | 35.9 (34.7–36.6; 30.5–46.6)    | 4.85 (4.62–5.24; 4.32–6.57)    |    7.4× |
| `status --job … --json`            | 56.6 (53.6–61.7; 44.1–68.2)    | 10.8 (10.3–12.2; 9.04–14.8)    |    5.3× |
| `history --job … --json`           | 55.5 (52.5–59.6; 45.9–64.9)    | 11.9 (11.5–12.9; 8.74–22.6)    |    4.7× |
| `logs --tail 200` (4.9 MB console) | 82.1 (78.0–86.7; 69.4–98.6)    | 26.4 (25.6–27.0; 24.5–31.1)    |    3.1× |
| `auth status --json`               | 29.6 (27.1–33.2; 24.6–39.9)    | 4.22 (3.64–5.16; 3.17–7.47)    |    7.0× |

#### CPU time (ms) and peak memory (MiB)

| Command                            | CPU `v1.1.1` (min–max) | CPU `v2.0.1` (min–max) | CPU speedup | RSS `v1.1.1` (max) | RSS `v2.0.1` (max) |
| ---------------------------------- | ---------------------- | ---------------------- | ----------: | ------------------ | ------------------ |
| `--version` (startup)              | 23.3 (19.7–31.4)       | 0.64 (0.59–1.12)       |         37× | 44.7 (44.9)        | 5.5 (5.7)          |
| `--help`                           | 123.5 (112.7–135.7)    | 1.98 (1.52–2.17)       |         63× | 85.4 (90.2)        | 6.1 (6.2)          |
| `list --json` (2,045 jobs, cached) | 59.7 (54.5–71.8)       | 4.70 (4.17–6.05)       |         13× | 74.0 (76.4)        | 9.8 (10.0)         |
| `status --job … --json`            | 108.5 (96.1–118.6)     | 4.78 (4.36–6.71)       |         23× | 87.1 (88.4)        | 8.0 (8.2)          |
| `history --job … --json`           | 105.0 (93.6–119.3)     | 6.33 (5.51–7.19)       |         17× | 86.0 (87.8)        | 8.1 (8.3)          |
| `logs --tail 200` (4.9 MB console) | 118.7 (104.1–143.6)    | 6.14 (5.18–7.54)       |         19× | 89.3 (93.1)        | 8.1 (8.5)          |
| `auth status --json`               | 53.6 (40.7–68.6)       | 2.29 (2.05–4.08)       |         24× | 65.6 (66.3)        | 7.7 (8.1)          |

The `v2.0.1` Linux x64 binary is 12.0 MB (12,011,864 bytes), down from 120.3 MB (120,256,688 bytes) in `v1.1.1`. Its gzip tarball is 5.0 MB (5,043,822 bytes), down from 56.5 MB (56,519,905 bytes).

### Cold job cache: `v1.1.1` vs `v2.0.1`

The job cache file (`~/.cache/jenkins-cli/jobs-*.json`) is deleted before every invocation. Each command fetches all 2,045 jobs from Jenkins and rewrites the 746 KB cache. Both binaries ran interleaved in one session.

On the wire, the 2,045-job response is 920 KB plain (`v1.1.1`) and 35.7 KB gzipped (`v2.0.1`, 26× smaller). Even on loopback, `v2.0.1` cuts CPU 3.9–6.8× and peak memory 4–4.5×; over remote or VPN links, gzip saves 700+ ms (see the gzip table below).

#### Wall time (ms, median and min–max)

| Command                            | `v1.1.1`          | `v2.0.1`         | `v1.1.1` → `v2.0.1` |
| ---------------------------------- | ----------------- | ---------------- | ------------------: |
| `list --json`                      | 60.0 (54.5–69.3)  | 50.0 (46.8–59.9) |                1.2× |
| `status --job … --json`            | 72.6 (67.9–80.4)  | 51.6 (47.8–57.1) |                1.4× |
| `history --job … --json`           | 72.7 (65.8–84.7)  | 52.9 (48.2–58.2) |                1.4× |
| `logs --tail 200` (4.9 MB console) | 93.0 (82.9–122.5) | 62.5 (59.5–69.0) |                1.5× |

#### CPU time (ms) and peak memory (MiB)

| Command                            | CPU `v1.1.1` | CPU `v2.0.1` | CPU `v1.1.1` → `v2.0.1` | RSS `v1.1.1` → `v2.0.1` |
| ---------------------------------- | -----------: | -----------: | ----------------------: | ----------------------- |
| `list --json`                      |         74.1 |         18.8 |                    3.9× | 74.5 → 18.4 MiB         |
| `status --job … --json`            |        110.2 |         17.5 |                    6.3× | 80.9 → 18.3 MiB         |
| `history --job … --json`           |         98.3 |         18.3 |                    5.4× | 80.1 → 18.4 MiB         |
| `logs --tail 200` (4.9 MB console) |        116.4 |         17.1 |                    6.8× | 83.5 → 18.4 MiB         |

## Compressed responses (gzip)

Medians of 12 runs of `list --refresh --json` against local Jenkins `2.568.1` with synthetic jobs each built once. Slower links use Toxiproxy for bandwidth and latency limits.

| Measure                  | 344 jobs, plain → gzip | 5,044 jobs, plain → gzip |
| ------------------------ | ---------------------- | ------------------------ |
| Job list on the wire     | 143 → 6.4 KB (22×)     | 2,270 → 87 KB (26×)      |
| Local (loopback)         | 20 → 20 ms             | 96 → 103 ms              |
| 10 Mbit/s, 20 ms latency | 134 → 42 ms (3.2×)     | 1,867 → 136 ms (13.7×)   |
| 2 Mbit/s, 50 ms latency  | 594 → 71 ms (8.4×)     | 9,183 → 433 ms (21×)     |

## Parallel build triggers: `v2.0.0` → `v2.0.1`

Interleaved benchmark of parallel `jenkins-cli build --job-url … --branch … --json` processes inside a git checkout against a local mock Jenkins (PR #272, commit `6c3427d`).

| Workload                                   | `v2.0.0` | `v2.0.1` | Speedup |
| ------------------------------------------ | -------: | -------: | ------: |
| 50 parallel builds, total wall (6-run p50) | 1,067 ms |   521 ms |   ~2.0× |
| 50 parallel builds, per-process p95        |   841 ms |   470 ms |   ~1.8× |
| 100 parallel builds, total wall (1 run)    | 1,967 ms | 1,398 ms |   ~1.4× |

Batched file-lock (`flock`) updates cut lock overhead across 50 parallel builds
to about 10 ms total (`827–841 ms` shared cache vs `817–844 ms` isolated
caches).

## Serial and concurrent Jenkins suites: `v2.0.0` → `v2.0.1`

Measured on InstaBox `dev` comparing `6c3427d` (before PR #273) against `f73e396` (shipped in `v2.0.1`) with `scripts/compare-bench.ts`.

### Serial suite (`bun run bench:jenkins`, 15 runs + 3 warmup)

| Benchmark           | Before p50 (ms) | After p50 (ms) | Speedup | CPU p50 (ms)  |
| ------------------- | --------------: | -------------: | ------: | ------------- |
| `list-cached`       |            2.82 |           1.18 |   2.40× | 2.55 → 1.04   |
| `tests-failed`      |           18.18 |           8.09 |   2.25× | 6.05 → 2.83   |
| `list-search`       |            3.18 |           1.58 |   2.01× | 2.99 → 1.40   |
| `auth-status`       |            8.65 |           5.25 |   1.65× | 3.66 → 2.68   |
| `nodes`             |            8.59 |           5.24 |   1.64× | 3.86 → 2.00   |
| `history-in-git`    |           11.57 |           7.51 |   1.54× | 6.30 → 3.37   |
| `status-in-git`     |           14.81 |          11.19 |   1.32× | 7.11 → 3.66   |
| `history-stages`    |           16.26 |          13.24 |   1.23× | 5.97 → 3.73   |
| `logs-plain` (5 MB) |           60.41 |          49.12 |   1.23× | 25.57 → 13.95 |
| `logs-full` (5 MB)  |           56.39 |          46.86 |   1.20× | 21.42 → 11.80 |
| `logs-grep` (5 MB)  |           51.24 |          42.95 |   1.19× | 17.82 → 11.63 |
| `list-refresh`      |           10.63 |           9.03 |   1.18× | 4.04 → 3.29   |
| `logs-tail-in-git`  |           31.98 |          27.51 |   1.16× | 7.54 → 4.11   |
| `logs-tail200`      |           34.37 |          29.88 |   1.15× | 6.55 → 4.01   |
| `logs-since` (5 MB) |          202.52 |         180.26 |   1.12× | 35.90 → 13.55 |

### Concurrent read load (`bun run test:load:jenkins`, 4 workers × 30 s, 0 errors)

Throughput increased from `560.4` to `665.9 cmd/s` (+18.8%, 1.19×).

| Scenario      | Before p50 (ms) | After p50 (ms) | Speedup | CPU p50 (ms) |
| ------------- | --------------: | -------------: | ------: | ------------ |
| `list-cached` |            3.49 |           1.73 |   2.02× | 2.58 → 1.05  |
| `list-search` |            3.59 |           1.85 |   1.94× | 2.61 → 1.05  |
| `history`     |            7.59 |           6.24 |   1.22× | 3.65 → 2.25  |
| `status`      |            9.13 |           7.87 |   1.16× | 3.96 → 2.48  |

## Rust CPU micro-benchmarks (`bun run bench:rust`)

Pure-CPU hot paths in `benches/hot_paths.rs` comparing `6c3427d` against `f73e396` (PR #273, shipped in `v2.0.1`).

| Benchmark                       | Before p50 (µs) | After p50 (µs) | Speedup |
| ------------------------------- | --------------: | -------------: | ------: |
| `git_detect_outside_repo`       |          435.27 |           1.39 | 312.70× |
| `git_detect_in_repo`            |        1,540.57 |           8.71 | 176.79× |
| `locale_compare_2000`           |        5,953.79 |         542.54 |  10.97× |
| `jobs_sort_2000`                |        6,548.29 |         747.82 |   8.76× |
| `log_filter_since_40k`          |        8,813.64 |       1,214.24 |   7.26× |
| `fuzzy_rank_2000_single`        |        1,278.42 |         399.57 |   3.20× |
| `git_infer_rank_2000`           |           90.02 |          41.49 |   2.17× |
| `log_transform_plain_40k`       |        6,353.52 |       3,187.54 |   1.99× |
| `log_transform_strip_notes_40k` |        3,388.43 |       2,133.37 |   1.59× |
| `fuzzy_rank_2000_multi`         |          829.88 |         571.49 |   1.45× |
| `job_cache_read_2000`           |          454.33 |         461.96 |   0.98× |
| `cli_parse_status`              |          111.74 |         114.16 |   0.98× |
| `help_render_root`              |          517.80 |         527.29 |   0.98× |
| `help_catalog_json`             |        2,775.97 |       2,787.45 |   1.00× |
| `log_tail_200_40k`              |            6.69 |           7.02 |   0.95× |

## Reproducing benchmarks

Run the repository suites locally against a disposable Jenkins controller:

```bash
bun run bench:rust
bun run bench:jenkins
bun run test:load:jenkins
bun scripts/compare-bench.ts before.json after.json
```

See [Testing](testing.md#benchmarks-and-load-tests) for suite flags and environment variables.
