# Performance benchmarks

All measurements below ran on a 4 virtual CPU (vCPU) AMD EPYC Linux virtual
machine (Debian 13, 8 GiB RAM, InstaBox `dev`). The target is a local Jenkins
`2.568.1` Docker controller (`jenkins/jenkins:lts-jdk21`) with 45 synthetic jobs
and a 4.9 MB console log.

## Test method for release comparisons

Release comparisons run the published Linux x64 binaries for `v1.1.1`
(TypeScript on Bun), `v2.0.0-rc.4` (Rust), and `v2.0.1` (Rust). Each binary is
verified against `checksums.txt`.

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

## Warm job cache: `v1.1.1` vs `v2.0.1`

Cache files stay warm across runs. `list --json` makes no network call.

### Wall time (ms)

| Command                            | `v1.1.1` median (IQR; min–max) | `v2.0.1` median (IQR; min–max) | Speedup |
| ---------------------------------- | ------------------------------ | ------------------------------ | ------: |
| `--version` (startup)              | 15.9 (15.3–16.8; 14.0–24.7)    | 0.69 (0.67–0.75; 0.58–0.86)    |     23× |
| `--help`                           | 53.0 (52.2–55.6; 50.4–58.7)    | 1.42 (1.36–1.64; 1.32–2.23)    |     37× |
| `list --json` (cached, no network) | 24.6 (23.3–26.2; 22.1–31.0)    | 0.94 (0.90–1.05; 0.87–1.21)    |     26× |
| `status --job … --json`            | 35.6 (34.6–40.1; 31.4–48.1)    | 5.26 (4.73–6.80; 3.79–11.0)    |    6.8× |
| `history --job … --json`           | 36.5 (35.0–39.2; 30.3–52.6)    | 6.20 (6.04–7.04; 5.03–11.2)    |    5.9× |
| `logs --tail 200` (4.9 MB console) | 60.7 (57.2–63.9; 52.1–75.6)    | 18.7 (18.0–19.7; 16.6–21.9)    |    3.2× |
| `auth status --json`               | 26.3 (25.1–28.3; 22.4–33.8)    | 2.72 (2.55–3.06; 2.36–3.59)    |    9.7× |

### CPU time (ms) and peak memory (MiB)

| Command                            | CPU `v1.1.1` (min–max) | CPU `v2.0.1` (min–max) | CPU speedup | RSS `v1.1.1` (max) | RSS `v2.0.1` (max) |
| ---------------------------------- | ---------------------- | ---------------------- | ----------: | ------------------ | ------------------ |
| `--version` (startup)              | 15.4 (14.6–17.7)       | 0.62 (0.57–0.76)       |         25× | 44.3 (44.5)        | 5.6 (5.7)          |
| `--help`                           | 110.7 (101.0–121.7)    | 1.59 (1.29–2.10)       |         70× | 85.7 (87.9)        | 6.2 (6.4)          |
| `list --json` (cached, no network) | 40.2 (32.8–47.0)       | 0.94 (0.80–1.88)       |         43× | 61.2 (66.2)        | 7.0 (7.2)          |
| `status --job … --json`            | 55.6 (48.4–63.1)       | 2.54 (2.15–2.97)       |         22× | 77.9 (79.1)        | 8.3 (8.5)          |
| `history --job … --json`           | 48.2 (43.5–55.1)       | 2.79 (2.39–3.40)       |         17× | 76.5 (78.6)        | 8.3 (8.7)          |
| `logs --tail 200` (4.9 MB console) | 71.7 (65.9–76.9)       | 2.81 (2.51–4.03)       |         26× | 83.1 (86.9)        | 8.1 (8.5)          |
| `auth status --json`               | 39.1 (33.7–48.5)       | 1.87 (1.73–2.94)       |         21× | 66.1 (68.6)        | 8.0 (8.2)          |

The `v2.0.1` Linux x64 binary is 12.0 MB (12,011,864 bytes), down from 120.3 MB (120,256,688 bytes) in `v1.1.1`. Its gzip tarball is 5.0 MB (5,043,822 bytes), down from 56.5 MB (56,519,905 bytes).

## Cold job cache: `v1.1.1` vs `v2.0.0-rc.4` vs `v2.0.1`

The job cache file (`~/.cache/jenkins-cli/jobs-*.json`) is deleted before every invocation. Each command fetches all 45 jobs from Jenkins and rewrites the cache. All three binaries ran interleaved in one session.

### Wall time (ms, median and min–max)

| Command                            | `v1.1.1`         | `v2.0.0-rc.4`    | `v2.0.1`         | `v1.1.1` → `v2.0.1` | `rc.4` → `v2.0.1` |
| ---------------------------------- | ---------------- | ---------------- | ---------------- | ------------------: | ----------------: |
| `list --json`                      | 31.0 (25.8–36.8) | 5.12 (3.85–7.12) | 3.83 (3.00–6.96) |                8.1× |             1.34× |
| `status --job … --json`            | 39.1 (32.3–46.7) | 8.12 (6.05–14.1) | 5.56 (4.90–8.29) |                7.0× |             1.46× |
| `history --job … --json`           | 36.6 (32.0–47.8) | 7.65 (6.12–12.0) | 6.91 (5.59–27.5) |                5.3× |             1.11× |
| `logs --tail 200` (4.9 MB console) | 75.6 (64.3–87.1) | 34.8 (32.0–45.2) | 27.5 (25.7–31.4) |                2.8× |             1.27× |

### CPU time (ms) and peak memory (MiB)

| Command                            | CPU `v1.1.1` | CPU `v2.0.0-rc.4` | CPU `v2.0.1` | CPU `v1.1.1` → `v2.0.1` | RSS `v1.1.1` → `v2.0.1` |
| ---------------------------------- | -----------: | ----------------: | -----------: | ----------------------: | ----------------------- |
| `list --json`                      |         46.9 |              3.52 |         2.39 |                     20× | 70.1 → 7.9 MiB          |
| `status --job … --json`            |         64.5 |              3.72 |         3.03 |                     21× | 77.7 → 8.0 MiB          |
| `history --job … --json`           |         54.5 |              3.93 |         3.32 |                     16× | 76.3 → 8.1 MiB          |
| `logs --tail 200` (4.9 MB console) |         79.1 |              4.53 |         3.98 |                     20× | 82.1 → 8.0 MiB          |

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
