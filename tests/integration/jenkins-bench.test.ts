import { describe, expect, test } from "bun:test";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  integrationCliExecutable,
  invokeCli,
  jenkinsUrl,
  parseJson,
  withCliHome,
} from "./jenkins/harness";
import {
  benchSettings,
  summarizeSamples,
  type Sample,
  type SampleSummary,
} from "./jenkins/load";

type BenchScenario = {
  name: string;
  args: string[];
  expectJson?: boolean;
  cwd?: string;
};

describe.skipIf(process.env.JENKINS_INTEGRATION_BENCH !== "1")(
  "compiled CLI serial benchmark against disposable Jenkins",
  () => {
    test(
      "measures end-to-end startup, cached, live API, large-log, and in-git commands",
      async () => {
        const settings = benchSettings(process.env);
        if (
          !jenkinsUrl ||
          !process.env.JENKINS_INTEGRATION_RUNTIME_DIR ||
          !process.env.JENKINS_INTEGRATION_ARTIFACT_DIR
        ) {
          throw new Error(
            "Run bun run bench:jenkins to provision a disposable controller.",
          );
        }
        const url = new URL(jenkinsUrl);
        if (url.hostname !== "127.0.0.1" || url.protocol !== "http:") {
          throw new Error(
            "Benchmarks only support the disposable loopback controller.",
          );
        }

        const gitDir = await mkdtemp(join(tmpdir(), "jenkins-cli-bench-git-"));
        const nonGitDir = await mkdtemp(
          join(tmpdir(), "jenkins-cli-bench-nogit-"),
        );
        try {
          await setupBenchGitCheckout(gitDir);

          await withCliHome(async (home) => {
            // Seed realistic builds across pipeline, large-log (~5MB), and test results.
            for (let i = 0; i < 3; i++) {
              const res = await invokeCli(home, [
                "build",
                "--job-url",
                `${jenkinsUrl}/job/cli-pipeline/`,
                "--without-params",
                "--watch",
                "--json",
              ]);
              expect(res.exitCode, res.output).toBe(0);
              expect(parseJson(res)).toMatchObject({ ok: true });
            }
            const largeLogRes = await invokeCli(home, [
              "build",
              "--job-url",
              `${jenkinsUrl}/job/cli-large-log/`,
              "--without-params",
              "--watch",
              "--json",
            ]);
            expect(largeLogRes.exitCode, largeLogRes.output).toBe(0);
            expect(parseJson(largeLogRes)).toMatchObject({ ok: true });

            // cli-test-results intentionally fails a test case (UNSTABLE -> exit code 7).
            const testResultsRes = await invokeCli(home, [
              "build",
              "--job-url",
              `${jenkinsUrl}/job/cli-test-results/`,
              "--without-params",
              "--watch",
              "--json",
            ]);
            expect(
              [0, 7].includes(testResultsRes.exitCode),
              testResultsRes.output,
            ).toBe(true);
            expect(parseJson(testResultsRes)).toMatchObject({ ok: true });

            // Wait for init.groovy's startup multibranch scan to finish so
            // list-refresh measures a stable job catalog.
            const scanDeadline = Date.now() + 30_000;
            let scanReady = false;
            while (Date.now() < scanDeadline) {
              const probe = await invokeCli(home, [
                "list",
                "--refresh",
                "--json",
              ]);
              if (
                probe.exitCode === 0 &&
                probe.stdout.includes('"demo-app-multibranch/main"') &&
                probe.stdout.includes('"demo-app-multibranch/feature-alpha"') &&
                probe.stdout.includes('"demo-app-multibranch/feature%2Finfer"')
              ) {
                scanReady = true;
                break;
              }
              await Bun.sleep(250);
            }
            if (!scanReady) {
              throw new Error(
                "Timed out waiting for demo-app-multibranch startup scan.",
              );
            }

            const scenarios: BenchScenario[] = [
              { name: "version", args: ["--version"], cwd: nonGitDir },
              { name: "help", args: ["--help"], cwd: nonGitDir },
              {
                name: "help-json",
                args: ["help", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "auth-current",
                args: ["auth", "current", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "auth-status",
                args: ["auth", "status", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "list-cached",
                args: ["list", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "list-search",
                args: ["list", "--search", "cli", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "list-refresh",
                args: ["list", "--refresh", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "status-job",
                args: ["status", "--job", "cli-pipeline", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "status-url",
                args: [
                  "status",
                  "--job-url",
                  `${jenkinsUrl}/job/cli-pipeline/`,
                  "--json",
                ],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "history-stages",
                args: [
                  "history",
                  "--job",
                  "cli-pipeline",
                  "--limit",
                  "3",
                  "--json",
                ],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "history-nostages",
                args: [
                  "history",
                  "--job",
                  "cli-pipeline",
                  "--limit",
                  "3",
                  "--no-stages",
                  "--json",
                ],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "queue",
                args: ["queue", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "nodes",
                args: ["nodes", "--json"],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "tests-failed",
                args: [
                  "tests",
                  "--job",
                  "cli-test-results",
                  "--failed",
                  "--json",
                ],
                expectJson: true,
                cwd: nonGitDir,
              },
              {
                name: "status-in-git",
                args: ["status", "--job", "cli-pipeline", "--json"],
                expectJson: true,
                cwd: gitDir,
              },
              {
                name: "history-in-git",
                args: [
                  "history",
                  "--job",
                  "cli-pipeline",
                  "--limit",
                  "3",
                  "--no-stages",
                  "--json",
                ],
                expectJson: true,
                cwd: gitDir,
              },
              {
                name: "logs-tail200",
                args: ["logs", "--job", "cli-large-log", "--tail", "200"],
                cwd: nonGitDir,
              },
              {
                name: "logs-tail-in-git",
                args: ["logs", "--job", "cli-large-log", "--tail", "200"],
                cwd: gitDir,
              },
              {
                name: "logs-full",
                args: ["logs", "--job", "cli-large-log"],
                cwd: nonGitDir,
              },
              {
                name: "logs-plain",
                args: ["logs", "--job", "cli-large-log", "--plain"],
                cwd: nonGitDir,
              },
              {
                name: "logs-grep",
                args: [
                  "logs",
                  "--job",
                  "cli-large-log",
                  "--grep",
                  "large-log-3999",
                ],
                cwd: nonGitDir,
              },
              {
                name: "logs-since",
                args: ["logs", "--job", "cli-large-log", "--since", "1h"],
                cwd: nonGitDir,
              },
            ];

            const env = {
              ...process.env,
              HOME: home,
              XDG_CONFIG_HOME: join(home, ".config"),
              XDG_CACHE_HOME: join(home, ".cache"),
              ...(process.platform === "win32"
                ? {
                    USERPROFILE: home,
                    LOCALAPPDATA: join(home, "AppData", "Local"),
                    APPDATA: join(home, "AppData", "Roaming"),
                  }
                : {}),
              JENKINS_URL: jenkinsUrl,
              JENKINS_USER: process.env.JENKINS_INTEGRATION_USER,
              JENKINS_API_TOKEN: process.env.JENKINS_INTEGRATION_TOKEN,
              NO_COLOR: "1",
            };

            const byCommand: Record<string, SampleSummary> = {};
            const allSamples: Sample[] = [];
            const failures: string[] = [];

            for (const scenario of scenarios) {
              for (let w = 0; w < settings.warmup; w++) {
                const warm = await runScenarioOnce(
                  scenario,
                  env,
                  settings.timeoutMs,
                );
                if (!warm.ok) {
                  failures.push(
                    `${scenario.name} (warmup ${w + 1}): ${warm.error ?? "failed"}`,
                  );
                  break;
                }
              }

              const samples: Sample[] = [];
              for (let i = 0; i < settings.runs; i++) {
                const sample = await runScenarioOnce(
                  scenario,
                  env,
                  settings.timeoutMs,
                );
                samples.push(sample);
                allSamples.push(sample);
                if (!sample.ok) {
                  failures.push(
                    `${scenario.name} (run ${i + 1}): ${sample.error ?? "failed"}`,
                  );
                }
              }
              byCommand[scenario.name] = summarizeSamples(samples);
            }

            const report = {
              schemaVersion: 1,
              kind: "jenkins-serial-bench",
              settings,
              binarySha256: new Bun.CryptoHasher("sha256")
                .update(await Bun.file(integrationCliExecutable).arrayBuffer())
                .digest("hex"),
              platform: `${process.platform}-${process.arch}`,
              bunVersion: Bun.version,
              byCommand,
              failures,
              samples: allSamples,
            };

            const reportPath = join(
              process.env.JENKINS_INTEGRATION_ARTIFACT_DIR!,
              "bench.json",
            );
            await Bun.write(reportPath, JSON.stringify(report, null, 2) + "\n");
            console.log(formatBenchSummary(reportPath, byCommand));
            expect(failures, failures.join("\n")).toEqual([]);
          });
        } finally {
          await rm(gitDir, { recursive: true, force: true });
          await rm(nonGitDir, { recursive: true, force: true });
        }
      },
      15 * 60_000,
    );
  },
);

async function runScenarioOnce(
  scenario: BenchScenario,
  env: Record<string, string | undefined>,
  timeoutMs: number,
): Promise<Sample> {
  const start = performance.now();
  const child = Bun.spawn({
    cmd: [
      integrationCliExecutable,
      ...scenario.args,
      "--non-interactive",
      "--no-banner",
    ],
    cwd: scenario.cwd,
    env,
    stdout: "pipe",
    stderr: "pipe",
    timeout: timeoutMs,
    killSignal: "SIGKILL",
  });
  const [exitCode, stdoutInfo, stderr] = await Promise.all([
    child.exited,
    scenario.expectJson
      ? new Response(child.stdout).text().then((text) => ({
          bytes: text.length,
          text,
        }))
      : drainStreamByteCount(child.stdout).then((bytes) => ({
          bytes,
          text: "",
        })),
    new Response(child.stderr).text(),
  ]);
  const durationMs = performance.now() - start;
  let error: string | undefined;
  if (exitCode !== 0) {
    error = `exit ${exitCode}${child.signalCode ? `, signal ${child.signalCode}` : ""}: ${stderr.trim().slice(0, 200)}`;
  } else if (scenario.expectJson && stderr.trim()) {
    error = `unexpected stderr: ${stderr.trim().slice(0, 200)}`;
  } else if (stdoutInfo.bytes === 0) {
    error = "empty stdout";
  } else if (scenario.expectJson) {
    try {
      const parsed = JSON.parse(stdoutInfo.text) as { ok?: unknown };
      if (parsed.ok !== true) error = "JSON response ok !== true";
    } catch {
      error = "invalid JSON";
    }
  }
  const usage = child.resourceUsage();
  return {
    command: scenario.name,
    durationMs,
    ok: error === undefined,
    ...(error ? { error } : {}),
    cpuTimeMs: usage ? Number(usage.cpuTime.total) / 1_000 : undefined,
    maxRssBytes: usage?.maxRSS,
  };
}

async function drainStreamByteCount(
  stream: ReadableStream<Uint8Array>,
): Promise<number> {
  const reader = stream.getReader();
  let bytes = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return bytes;
    bytes += value.byteLength;
  }
}

async function setupBenchGitCheckout(dir: string): Promise<void> {
  await mkdir(dir, { recursive: true });
  await Bun.write(join(dir, "README.md"), "bench\n");
  const cleanEnv = { ...process.env };
  for (const key of [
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
  ]) {
    delete cleanEnv[key];
  }
  for (const args of [
    ["init", "--initial-branch=main"],
    ["config", "user.name", "Bench"],
    ["config", "user.email", "bench@example.invalid"],
    ["remote", "add", "origin", "git@github.com:acme/demo-app.git"],
    ["config", "branch.main.remote", "origin"],
    ["add", "README.md"],
    ["commit", "-m", "bench init"],
  ]) {
    const child = Bun.spawn({
      cmd: ["git", ...args],
      cwd: dir,
      env: cleanEnv,
      stdout: "pipe",
      stderr: "pipe",
    });
    const code = await child.exited;
    if (code !== 0) {
      throw new Error(`git ${args.join(" ")} failed with exit code ${code}`);
    }
  }
}

function formatBenchSummary(
  reportPath: string,
  byCommand: Record<string, SampleSummary>,
): string {
  const lines = [
    `Bench report: ${reportPath}`,
    "| Command | p50 (ms) | p95 (ms) | CPU p50 (ms) | CPU p95 (ms) |",
    "| --- | ---: | ---: | ---: | ---: |",
  ];
  for (const [name, summary] of Object.entries(byCommand)) {
    const p50 = summary.p50Ms?.toFixed(2) ?? "—";
    const p95 = summary.p95Ms?.toFixed(2) ?? "—";
    const cpuP50 = summary.cpuP50Ms?.toFixed(2) ?? "—";
    const cpuP95 = summary.cpuP95Ms?.toFixed(2) ?? "—";
    lines.push(`| ${name} | ${p50} | ${p95} | ${cpuP50} | ${cpuP95} |`);
  }
  return lines.join("\n");
}
