import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  apiRequestUrls,
  git,
  writeProtectedProfile,
} from "./jenkins-pipeline-helpers";
import { post, until } from "./jenkins-rest";
import {
  integrationCliExecutable,
  integrationEnabled,
  integrationRuntimeDir,
  invokeCli,
  jenkinsUrl,
  parseJson,
  pollCli,
  runCli,
  runCliExpectFailure,
  splitLogLines,
  startCli,
  withCliHome,
} from "./jenkins/harness";

describe.skipIf(!integrationEnabled)(
  "compiled CLI Pipeline controls, git inference, and reporting",
  () => {
    test("infers the branch job from a local git checkout, ignores decoys, and respects --job, worker/ and detached HEAD", async () => {
      const checkout = mkdtempSync(join(tmpdir(), "jenkins-cli-infer-repo-"));
      try {
        await withCliHome(async (home) => {
          // Trigger decoy-app branch indexing on demand (not during init.groovy)
          // so startup runs only one multibranch scan and shard 1 stays idle.
          const scan = await post(
            "/job/decoy-app-multibranch/build?delay=0sec",
          );
          expect([200, 201, 302]).toContain(scan.status);

          // Wait for multibranch indexing of both demo-app and decoy-app.
          await pollCli(
            home,
            ["list", "--refresh", "--json"],
            (result) =>
              result.stdout.includes(
                '"demo-app-multibranch/feature%2Finfer"',
              ) &&
              result.stdout.includes('"demo-app-multibranch/main"') &&
              result.stdout.includes(
                '"decoy-app-multibranch/feature%2Finfer"',
              ) &&
              result.stdout.includes('"decoy-app-multibranch/main"') &&
              result.stdout.includes('"demo-app-worker-deploy"'),
            60_000,
          );

          // Build demo-app branches, plain worker deploy job, and decoy
          // multibranch branches so every job has checkout remoteUrls on
          // Jenkins. Notice the job cache in `home` still predates these
          // builds, exercising the one-shot cache refresh on miss too.
          const featureBuilt = parseJson<{
            data: { buildNumber: number; result: string };
          }>(
            await runCli(home, [
              "build",
              "--job",
              "demo-app-multibranch/feature%2Finfer",
              "--without-params",
              "--watch",
              "--json",
            ]),
          );
          expect(featureBuilt.data.result).toBe("SUCCESS");
          const featureBuildNumber = featureBuilt.data.buildNumber;

          for (const job of [
            "demo-app-multibranch/main",
            "demo-app-worker-deploy",
            "decoy-app-multibranch/main",
            "decoy-app-multibranch/feature%2Finfer",
          ]) {
            const built = parseJson<{ data: { result: string } }>(
              await runCli(home, [
                "build",
                "--job",
                job,
                "--without-params",
                "--watch",
                "--json",
              ]),
            );
            expect(built.data.result).toBe("SUCCESS");
          }

          // Refresh the job cache so it holds remotes and last-built branches
          // for every job we just built (including `demo-app-worker-deploy`
          // and the `decoy-app-multibranch` decoys).
          await runCli(home, ["list", "--refresh", "--json"]);

          const featureStatus = parseJson<{
            data: { build: { revisions: Array<{ remoteUrl?: string }> } };
          }>(
            await runCli(home, [
              "status",
              "--job",
              "demo-app-multibranch/feature%2Finfer",
              "--json",
            ]),
          );
          const recordedRemote =
            featureStatus.data.build.revisions[0]?.remoteUrl;
          expect(recordedRemote).toBeString();

          // Create a temp checkout on `feature/infer` whose origin matches
          // what Jenkins recorded.
          await git(
            "clone",
            join(integrationRuntimeDir!, "demo-app.git"),
            checkout,
          );
          await git("-C", checkout, "switch", "feature/infer");
          await git(
            "-C",
            checkout,
            "remote",
            "set-url",
            "origin",
            recordedRemote!,
          );

          const expectedHint =
            "HINT: Job demo-app-multibranch » feature/infer (from git: origin, branch feature/infer)";

          // Inferred `status` (also refreshes the stale cache once on miss).
          const inferredStatus = await runCli(
            home,
            ["status", "--json"],
            {},
            checkout,
          );
          expect(inferredStatus.stderr).toContain(expectedHint);
          expect(JSON.parse(inferredStatus.stdout)).toMatchObject({
            ok: true,
            command: "status",
            data: {
              job: "demo-app-multibranch/feature%2Finfer",
              build: { number: featureBuildNumber },
            },
          });

          // Inferred `logs --build <num>` (allowed without --job when inferred).
          const inferredLogs = await runCli(
            home,
            ["logs", "--build", String(featureBuildNumber), "--no-follow"],
            {},
            checkout,
          );
          expect(inferredLogs.stderr).toContain(expectedHint);
          expect(inferredLogs.stdout).toContain("synthetic-branch:");

          // Inferred `build --non-interactive` triggers the multibranch sub-job.
          const inferredBuild = await runCli(
            home,
            ["build", "--without-params", "--watch", "--json"],
            {},
            checkout,
          );
          expect(inferredBuild.stderr).toContain(expectedHint);
          const buildDoc = JSON.parse(inferredBuild.stdout) as {
            ok: boolean;
            data: { job: string; buildNumber: number; result: string };
          };
          expect(buildDoc.ok).toBe(true);
          expect(buildDoc.data.job).toBe(
            "demo-app-multibranch/feature%2Finfer",
          );
          expect(buildDoc.data.buildNumber).toBeGreaterThan(featureBuildNumber);
          expect(buildDoc.data.result).toBe("SUCCESS");

          // Explicit `--job` always wins over inference and prints no hint.
          const explicit = parseJson<{ data: { job: string } }>(
            await runCli(
              home,
              ["status", "--job", "cli-no-params", "--json"],
              {},
              checkout,
            ),
          );
          expect(explicit.data.job).toBe("cli-no-params");

          // From `worker/` on `main`, `demo-app-worker-deploy` ranks first
          // ahead of `demo-app-multibranch/main` and non-interactive refuses
          // to guess (JOB_AMBIGUOUS with worker job listed first).
          await git("-C", checkout, "switch", "main");
          const workerAmbiguous = await runCliExpectFailure(
            home,
            ["status", "--json"],
            {},
            join(checkout, "worker"),
          );
          const workerErr = JSON.parse(workerAmbiguous.stdout) as {
            ok: boolean;
            error: {
              code: string;
              details: { candidates: Array<{ name: string }> };
            };
          };
          expect(workerErr.ok).toBe(false);
          expect(workerErr.error.code).toBe("JOB_AMBIGUOUS");
          expect(workerErr.error.details.candidates[0]?.name).toBe(
            "demo-app-worker-deploy",
          );
          expect(
            workerErr.error.details.candidates.map((c) => c.name),
          ).not.toContain("decoy-app-multibranch/main");

          // Detached HEAD fails with "Missing required --job." naming the repo.
          await git("-C", checkout, "checkout", "--detach", "HEAD");
          const detached = await runCliExpectFailure(
            home,
            ["status", "--json"],
            {},
            checkout,
          );
          const detachedErr = JSON.parse(detached.stdout) as {
            ok: boolean;
            error: { code: string; message: string; hints: string[] };
          };
          expect(detachedErr.error.code).toBe("INVALID_USAGE");
          expect(detachedErr.error.message).toBe("Missing required --job.");
          expect(detachedErr.error.hints.join("\n")).toContain("demo-app");
        });
      } finally {
        rmSync(checkout, { recursive: true, force: true });
      }
    }, 180_000);

    test("restarts a Declarative Pipeline from a named stage and rejects invalid stages or Freestyle builds", async () => {
      await withCliHome(async (home) => {
        await runCli(home, ["list", "--refresh", "--json"]);

        const initial = parseJson<{
          data: { buildNumber: number; buildUrl: string; result: string };
        }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-declarative-restart",
            "--without-params",
            "--watch",
            "--json",
          ]),
        );
        expect(initial.data.result).toBe("SUCCESS");
        const sourceNum = initial.data.buildNumber;

        // Case-insensitive match against restartableStages (`deliver` -> `Deliver`).
        const restarted = parseJson<{
          data: {
            source: { buildNumber: number };
            stage: string;
            target: { buildNumber: number; buildUrl: string };
            result: string;
          };
        }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-declarative-restart",
            "--build",
            String(sourceNum),
            "--from-stage",
            "deliver",
            "--watch",
            "--json",
          ]),
        );
        expect(restarted.data.source.buildNumber).toBe(sourceNum);
        expect(restarted.data.stage).toBe("Deliver");
        expect(restarted.data.target.buildNumber).toBeGreaterThan(sourceNum);
        expect(restarted.data.result).toBe("SUCCESS");

        const logs = await runCli(home, [
          "logs",
          "--build-url",
          restarted.data.target.buildUrl,
          "--no-follow",
          "--plain",
        ]);
        expect(logs.stdout).toContain("declarative-stage:deliver");
        expect(logs.stdout).not.toContain("declarative-stage:prepare");

        // Omitting --build defaults to lastCompletedBuild and --logs streams directly.
        const defaultWithLogs = await runCli(home, [
          "build",
          "--job",
          "cli-declarative-restart",
          "--from-stage",
          "Deliver",
          "--logs",
        ]);
        expect(defaultWithLogs.exitCode).toBe(0);
        expect(defaultWithLogs.stdout).toContain("declarative-stage:deliver");
        expect(defaultWithLogs.stdout).not.toContain(
          "declarative-stage:prepare",
        );
        expect(defaultWithLogs.output).toContain("finished: SUCCESS.");

        // Unknown stage fails fast with exit 4 and lists restartable stages.
        const missingStage = await runCliExpectFailure(home, [
          "build",
          "--job",
          "cli-declarative-restart",
          "--build",
          String(sourceNum),
          "--from-stage",
          "NoSuchStage",
          "--json",
        ]);
        expect(missingStage.exitCode).toBe(4);
        const missingErr = JSON.parse(missingStage.stdout) as {
          error: { code: string; hints: string[] };
        };
        expect(missingErr.error.code).toBe("RESTART_STAGE_NOT_FOUND");
        expect(missingErr.error.hints.join("\n")).toContain("Prepare, Deliver");

        // Non-declarative Freestyle build fails with RESTART_UNAVAILABLE (exit 4).
        const freestyle = parseJson<{ data: { buildNumber: number } }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-no-params",
            "--without-params",
            "--watch",
            "--json",
          ]),
        );
        const unavailable = await runCliExpectFailure(home, [
          "build",
          "--job",
          "cli-no-params",
          "--build",
          String(freestyle.data.buildNumber),
          "--from-stage",
          "Prepare",
          "--json",
        ]);
        expect(unavailable.exitCode).toBe(4);
        expect(
          (JSON.parse(unavailable.stdout) as { error: { code: string } }).error
            .code,
        ).toBe("RESTART_UNAVAILABLE");
      });
    }, 180_000);

    test("streams live logs and exits with build result on build --logs", async () => {
      await withCliHome(async (home) => {
        await runCli(home, ["list", "--refresh", "--json"]);

        const passed = await runCli(home, [
          "build",
          "--job",
          "cli-no-params",
          "--without-params",
          "--logs",
        ]);
        expect(passed.exitCode).toBe(0);
        expect(passed.stdout).toContain("no-params-success");
        expect(passed.output).toContain("finished: SUCCESS.");

        const failed = await runCliExpectFailure(home, [
          "build",
          "--job",
          "cli-failure",
          "--param",
          "REASON=build-logs-check",
          "--logs",
        ]);
        expect(failed.exitCode).toBe(1);
        expect(failed.stdout).toContain("deliberate-failure:build-logs-check");
        expect(failed.output).toContain("finished: FAILURE.");

        // `build --rerun --logs` reuses the failed build's parameters and exits 1.
        const rerunLogs = await runCliExpectFailure(home, [
          "build",
          "--job",
          "cli-failure",
          "--rerun",
          "--logs",
        ]);
        expect(rerunLogs.exitCode).toBe(1);
        expect(rerunLogs.stdout).toContain(
          "deliberate-failure:build-logs-check",
        );
        expect(rerunLogs.output).toContain("finished: FAILURE.");
      });
    }, 120_000);

    test("stops with exit 10 when build --watch or wait hits a pending Pipeline input with --stop-on-input", async () => {
      await withCliHome(async (home) => {
        await runCli(home, ["list", "--refresh", "--json"]);
        let buildUrl: string | undefined;
        try {
          const pausedBuild = await invokeCli(home, [
            "build",
            "--job",
            "cli-pipeline-input",
            "--without-params",
            "--watch",
            "--stop-on-input",
            "--json",
          ]);
          expect(pausedBuild.exitCode, pausedBuild.output).toBe(10);
          const buildDoc = JSON.parse(pausedBuild.stdout) as {
            ok: boolean;
            data: {
              buildUrl: string;
              result: string;
              pendingInputs: Array<{ id: string }>;
            };
          };
          expect(buildDoc.ok).toBe(true);
          expect(buildDoc.data.result).toBe("PAUSED_PENDING_INPUT");
          expect(buildDoc.data.pendingInputs[0]?.id).toBe("ReleaseProd");
          buildUrl = buildDoc.data.buildUrl;

          const waitJson = await invokeCli(home, [
            "wait",
            "--build-url",
            buildUrl,
            "--stop-on-input",
            "--json",
          ]);
          expect(waitJson.exitCode, waitJson.output).toBe(10);
          const waitDoc = JSON.parse(waitJson.stdout) as {
            ok: boolean;
            data: {
              result: string;
              build: { building: boolean; pausedForInput?: boolean };
              pendingInputs: Array<{ id: string }>;
            };
          };
          expect(waitDoc.ok).toBe(true);
          expect(waitDoc.data.result).toBe("PAUSED_PENDING_INPUT");
          expect(waitDoc.data.build.building).toBe(true);
          expect(waitDoc.data.build.pausedForInput).toBe(true);
          expect(waitDoc.data.pendingInputs[0]?.id).toBe("ReleaseProd");

          const waitText = await invokeCli(home, [
            "wait",
            "--build-url",
            buildUrl,
            "--stop-on-input",
          ]);
          expect(waitText.exitCode, waitText.output).toBe(10);
          expect(waitText.output).toContain("PAUSED_PENDING_INPUT");
          expect(waitText.output).toContain("jenkins-cli input approve");

          // Without --stop-on-input, `wait` prints one deduplicated hint across
          // multiple paused polls and finishes SUCCESS once approved.
          const beforePolls = (await apiRequestUrls(home)).filter((url) =>
            url.includes("/wfapi/pendingInputActions"),
          ).length;
          const waiting = startCli(home, [
            "wait",
            "--build-url",
            buildUrl,
            "--interval",
            "300ms",
            "--debug",
          ]);
          await waiting.waitForOutput("jenkins-cli input approve");
          await until(async () => {
            const polls = (await apiRequestUrls(home)).filter((url) =>
              url.includes("/wfapi/pendingInputActions"),
            ).length;
            return polls - beforePolls >= 3 ? true : undefined;
          });
          await runCli(home, [
            "input",
            "approve",
            "--build-url",
            buildUrl,
            "--id",
            "ReleaseProd",
            "--yes",
            "--json",
          ]);
          const completed = await waiting.finished;
          expect(completed.exitCode, completed.output).toBe(0);
          expect(completed.output).toContain("SUCCESS");
          const hintOccurrences =
            completed.stderr.split("jenkins-cli input approve").length - 1;
          expect(hintOccurrences).toBe(1);
          buildUrl = undefined;
        } finally {
          if (buildUrl) {
            await invokeCli(home, [
              "input",
              "abort",
              "--build-url",
              buildUrl,
              "--id",
              "ReleaseProd",
              "--yes",
              "--json",
            ]);
            await invokeCli(home, ["wait", "--build-url", buildUrl, "--json"]);
          }
        }
      });
    }, 120_000);

    test("annotates builds idempotently and cancels active work with --all and --force", async () => {
      await withCliHome(async (home) => {
        await runCli(home, ["list", "--refresh", "--json"]);

        const built = parseJson<{ data: { buildNumber: number } }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-no-params",
            "--without-params",
            "--watch",
            "--json",
          ]),
        );
        const num = String(built.data.buildNumber);

        const annotated = parseJson<{
          data: {
            displayName: string;
            description: string;
            keepLog: boolean;
          };
        }>(
          await runCli(home, [
            "annotate",
            "--job",
            "cli-no-params",
            "--build",
            num,
            "--keep",
            "--name",
            "v2.1.0-rc1",
            "--description",
            "Release candidate notes",
            "--json",
          ]),
        );
        expect(annotated.data).toMatchObject({
          displayName: "v2.1.0-rc1",
          description: "Release candidate notes",
          keepLog: true,
        });

        // Second --keep must remain pinned instead of toggling keepLog off.
        const keptAgain = parseJson<{ data: { keepLog: boolean } }>(
          await runCli(home, [
            "annotate",
            "--job",
            "cli-no-params",
            "--build",
            num,
            "--keep",
            "--json",
          ]),
        );
        expect(keptAgain.data.keepLog).toBe(true);

        // Setting --name alone preserves the existing description.
        const renamed = parseJson<{
          data: { displayName: string; description: string; keepLog: boolean };
        }>(
          await runCli(home, [
            "annotate",
            "--job",
            "cli-no-params",
            "--build",
            num,
            "--name",
            "v2.1.0",
            "--json",
          ]),
        );
        expect(renamed.data).toMatchObject({
          displayName: "v2.1.0",
          description: "Release candidate notes",
          keepLog: true,
        });

        // --no-keep unpins the build.
        const unpinned = parseJson<{ data: { keepLog: boolean } }>(
          await runCli(home, [
            "annotate",
            "--job",
            "cli-no-params",
            "--build",
            num,
            "--no-keep",
            "--json",
          ]),
        );
        expect(unpinned.data.keepLog).toBe(false);

        // --description - reads multiline notes from stdin; empty strings clear fields.
        const stdinChild = Bun.spawn({
          cmd: [
            integrationCliExecutable,
            "annotate",
            "--job",
            "cli-no-params",
            "--build",
            num,
            "--description",
            "-",
            "--json",
          ],
          env: {
            ...process.env,
            HOME: home,
            NO_COLOR: "1",
            JENKINS_CLI_KEYRING_BACKEND: "null",
            JENKINS_CLI_CONFIG_DIR: join(home, ".config", "jenkins-cli"),
            JENKINS_URL: jenkinsUrl!,
            JENKINS_USER: process.env.JENKINS_INTEGRATION_USER!,
            JENKINS_API_TOKEN: process.env.JENKINS_INTEGRATION_TOKEN!,
          },
          stdin: new Blob(["Line 1\nLine 2"]),
          stdout: "pipe",
          stderr: "pipe",
        });
        const [stdinExit, stdinStdout, stdinStderr] = await Promise.all([
          stdinChild.exited,
          new Response(stdinChild.stdout).text(),
          new Response(stdinChild.stderr).text(),
        ]);
        expect(stdinExit, stdinStdout + stdinStderr).toBe(0);
        expect(
          (JSON.parse(stdinStdout) as { data: { description?: string } }).data
            .description,
        ).toBe("Line 1\nLine 2");

        const cleared = parseJson<{
          data: { displayName?: string; description?: string };
        }>(
          await runCli(home, [
            "annotate",
            "--job",
            "cli-no-params",
            "--build",
            num,
            "--name",
            "",
            "--description",
            "",
            "--json",
          ]),
        );
        expect(cleared.data.displayName).toBe(`#${num}`);
        expect(cleared.data.description).toBeUndefined();

        // Missing build fails with BUILD_NOT_FOUND (exit 4).
        const missingBuild = await runCliExpectFailure(home, [
          "annotate",
          "--job",
          "cli-no-params",
          "--build",
          "999999",
          "--keep",
          "--json",
        ]);
        expect(missingBuild.exitCode).toBe(4);
        expect(
          (JSON.parse(missingBuild.stdout) as { error: { code: string } }).error
            .code,
        ).toBe("BUILD_NOT_FOUND");

        // Read-only profile blocks annotate with exit 5 (use a separate home so
        // the protected profile does not block subsequent writes in this test).
        await withCliHome(async (protectedHome) => {
          await writeProtectedProfile(protectedHome);
          const blocked = await runCliExpectFailure(
            protectedHome,
            [
              "annotate",
              "--profile",
              "release",
              "--job",
              "cli-no-params",
              "--build",
              num,
              "--keep",
              "--json",
            ],
            {
              JENKINS_URL: undefined,
              JENKINS_USER: undefined,
              JENKINS_API_TOKEN: undefined,
            },
          );
          expect(blocked.exitCode).toBe(5);
          expect(
            (JSON.parse(blocked.stdout) as { error: { code: string } }).error
              .code,
          ).toBe("PROFILE_PROTECTED");
        });

        // `cancel --all` cancels both a queued build and a running build of a job.
        let startedQueueWait = false;
        try {
          const first = parseJson<{ data: { queueUrl?: string } }>(
            await runCli(home, [
              "build",
              "--job",
              "cli-queue-wait",
              "--param",
              "SLEEP=30",
              "--param",
              "EXIT_CODE=0",
              "--json",
            ]),
          );
          startedQueueWait = true;
          expect(first.data.queueUrl).toBeString();
          // Wait until build #1 is actively running before queuing #2.
          await pollCli(
            home,
            ["status", "--job", "cli-queue-wait", "--json"],
            (r) =>
              r.exitCode === 0 &&
              (
                JSON.parse(r.stdout) as {
                  data: { build?: { building: boolean } };
                }
              ).data.build?.building === true,
            30_000,
          );
          await runCli(home, [
            "build",
            "--job",
            "cli-queue-wait",
            "--param",
            "SLEEP=31",
            "--param",
            "EXIT_CODE=0",
            "--json",
          ]);
          await pollCli(
            home,
            ["queue", "--job", "cli-queue-wait", "--json"],
            (r) =>
              r.exitCode === 0 &&
              (JSON.parse(r.stdout) as { data: unknown[] }).data.length > 0,
            15_000,
          );

          const cancelledAll = parseJson<{
            data: {
              cancelled: Array<{ targetType: string }>;
            };
          }>(
            await runCli(home, [
              "cancel",
              "--job",
              "cli-queue-wait",
              "--all",
              "--json",
            ]),
          );
          const types = cancelledAll.data.cancelled.map((c) => c.targetType);
          expect(types).toContain("queue");
          expect(types).toContain("build");

          // Wait for the stopped build to finish, then confirm --all on idle job succeeds with [].
          await invokeCli(home, [
            "wait",
            "--job",
            "cli-queue-wait",
            "--timeout",
            "30s",
            "--json",
          ]);
          const idleAll = parseJson<{ data: { cancelled: unknown[] } }>(
            await runCli(home, [
              "cancel",
              "--job",
              "cli-queue-wait",
              "--all",
              "--json",
            ]),
          );
          expect(idleAll.data.cancelled).toEqual([]);
        } finally {
          if (startedQueueWait) {
            await invokeCli(home, [
              "cancel",
              "--job",
              "cli-queue-wait",
              "--all",
              "--json",
            ]);
            await invokeCli(home, [
              "wait",
              "--job",
              "cli-queue-wait",
              "--timeout",
              "30s",
              "--json",
            ]);
          }
        }

        // `cancel --force` cleanly stops a running Pipeline build and handles /term availability.
        await runCli(home, [
          "build",
          "--job",
          "cli-restart-watch",
          "--without-params",
          "--json",
        ]);
        await pollCli(
          home,
          ["status", "--job", "cli-restart-watch", "--json"],
          (r) =>
            r.exitCode === 0 &&
            (
              JSON.parse(r.stdout) as {
                data: { build?: { building: boolean } };
              }
            ).data.build?.building === true,
          30_000,
        );
        const forced = parseJson<{
          data: { targetType: string; method?: string };
        }>(
          await runCli(home, [
            "cancel",
            "--job",
            "cli-restart-watch",
            "--force",
            "--json",
          ]),
        );
        expect(forced.data.targetType).toBe("build");
        expect(["stop", "term", "kill"]).toContain(forced.data.method ?? "");
        const aborted = await invokeCli(home, [
          "wait",
          "--job",
          "cli-restart-watch",
          "--timeout",
          "30s",
          "--json",
        ]);
        expect(aborted.exitCode, aborted.output).toBe(8);
        expect(parseJson(aborted)).toMatchObject({
          ok: true,
          data: { result: "ABORTED" },
        });
      });
    }, 180_000);

    test("diffs tests against the previous build, ranks slowest cases, downloads artifacts as JSON, bounds logs, and resolves open URLs", async () => {
      await withCliHome(async (home) => {
        await runCli(home, ["list", "--refresh", "--json"]);

        // 1. `tests --diff` and `tests --slowest <N>` across two builds.
        const firstRun = await invokeCli(home, [
          "build",
          "--job",
          "cli-test-diff",
          "--param",
          "PHASE=first",
          "--watch",
          "--json",
        ]);
        expect(firstRun.exitCode, firstRun.output).toBe(7); // UNSTABLE
        const firstBuild = (
          JSON.parse(firstRun.stdout) as { data: { buildNumber: number } }
        ).data.buildNumber;

        const secondRun = await invokeCli(home, [
          "build",
          "--job",
          "cli-test-diff",
          "--param",
          "PHASE=second",
          "--watch",
          "--json",
        ]);
        expect(secondRun.exitCode, secondRun.output).toBe(7);
        const secondBuild = (
          JSON.parse(secondRun.stdout) as { data: { buildNumber: number } }
        ).data.buildNumber;

        const diffReport = parseJson<{
          data: {
            slowest: Array<{ name: string; durationMs: number }>;
            diff: {
              previousBuild: { number: number } | null;
              newlyFailed: Array<{ name: string }>;
              stillFailing: Array<{ name: string }>;
              newlyFixed: Array<{ name: string }>;
            };
          };
        }>(
          await runCli(home, [
            "tests",
            "--job",
            "cli-test-diff",
            "--build",
            String(secondBuild),
            "--diff",
            "--slowest",
            "2",
            "--json",
          ]),
        );
        expect(diffReport.data.diff.previousBuild?.number).toBe(firstBuild);
        expect(diffReport.data.diff.newlyFailed.map((c) => c.name)).toEqual([
          "alpha",
        ]);
        expect(diffReport.data.diff.stillFailing.map((c) => c.name)).toEqual([
          "beta",
        ]);
        expect(diffReport.data.diff.newlyFixed.map((c) => c.name)).toEqual([
          "gamma",
        ]);
        expect(
          diffReport.data.slowest.map((c) => [c.name, c.durationMs]),
        ).toEqual([
          ["delta", 1200],
          ["beta", 500],
        ]);

        // Text mode renders both diff and slowest sections cleanly.
        const diffText = await runCli(home, [
          "tests",
          "--job",
          "cli-test-diff",
          "--build",
          String(secondBuild),
          "--diff",
          "--slowest",
          "2",
        ]);
        expect(diffText.stdout).toContain(
          `Diff vs #${firstBuild}: 1 newly failed | 1 still failing | 1 newly fixed`,
        );
        expect(diffText.stdout).toContain("Slowest tests (top 2):");
        expect(diffText.stdout).toContain("checkout > DiffTest > delta");

        // Build #1 has no previous build, so diff reports unavailable cleanly.
        const noPrev = parseJson<{
          data: {
            diff: {
              previousBuild: null;
              unavailableReason?: string;
            };
          };
        }>(
          await runCli(home, [
            "tests",
            "--job",
            "cli-test-diff",
            "--build",
            "1",
            "--diff",
            "--json",
          ]),
        );
        expect(noPrev.data.diff.previousBuild).toBeNull();
        expect(noPrev.data.diff.unavailableReason).toContain("No previous");

        // Previous completed build with NO test report degrades gracefully instead of failing.
        const noReportRun = await invokeCli(home, [
          "build",
          "--job",
          "cli-test-diff",
          "--param",
          "PHASE=none",
          "--watch",
          "--json",
        ]);
        expect(noReportRun.exitCode, noReportRun.output).toBe(1);
        const noReportBuild = (
          JSON.parse(noReportRun.stdout) as { data: { buildNumber: number } }
        ).data.buildNumber;

        const afterNoReportRun = await invokeCli(home, [
          "build",
          "--job",
          "cli-test-diff",
          "--param",
          "PHASE=second",
          "--watch",
          "--json",
        ]);
        expect(afterNoReportRun.exitCode, afterNoReportRun.output).toBe(7);
        const afterNoReportBuild = (
          JSON.parse(afterNoReportRun.stdout) as {
            data: { buildNumber: number };
          }
        ).data.buildNumber;

        const missingPrevReport = parseJson<{
          data: {
            diff: {
              previousBuild: { number: number } | null;
              unavailableReason?: string;
            };
          };
        }>(
          await runCli(home, [
            "tests",
            "--job",
            "cli-test-diff",
            "--build",
            String(afterNoReportBuild),
            "--diff",
            "--json",
          ]),
        );
        expect(missingPrevReport.data.diff.previousBuild?.number).toBe(
          noReportBuild,
        );
        expect(missingPrevReport.data.diff.unavailableReason).toContain(
          "published no test report",
        );

        // Matrix childReports support for --slowest.
        const matrixRun = await invokeCli(home, [
          "build",
          "--job",
          "cli-matrix-test-results",
          "--without-params",
          "--watch",
          "--json",
        ]);
        expect(matrixRun.exitCode, matrixRun.output).toBe(7);
        const matrixSlowest = parseJson<{
          data: { slowest: Array<{ name: string; durationMs: number }> };
        }>(
          await runCli(home, [
            "tests",
            "--job",
            "cli-matrix-test-results",
            "--slowest",
            "2",
            "--json",
          ]),
        );
        expect(
          matrixSlowest.data.slowest.map((c) => [c.name, c.durationMs]),
        ).toEqual([
          ["fails on linux", 200],
          ["passes on linux", 100],
        ]);

        // 2. `artifacts --download --json` (fresh download, skip on collision, overwrite with --force).
        const smokeBuilt = parseJson<{ data: { buildNumber: number } }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-smoke",
            "--param",
            "MESSAGE=artifact-json-check",
            "--watch",
            "--json",
          ]),
        );
        const smokeNum = String(smokeBuilt.data.buildNumber);
        const downloadDir = join(home, "json-artifacts");

        const downloaded = parseJson<{
          data: {
            dest: string;
            downloaded: Array<{
              relativePath: string;
              path: string;
              bytes: number;
            }>;
            skipped: Array<{ relativePath: string; reason: string }>;
          };
        }>(
          await runCli(home, [
            "artifacts",
            "--job",
            "cli-smoke",
            "--build",
            smokeNum,
            "--download",
            "--dest",
            downloadDir,
            "--json",
          ]),
        );
        expect(downloaded.data.dest).toBe(downloadDir);
        expect(
          downloaded.data.downloaded.map((a) => a.relativePath).toSorted(),
        ).toEqual(["artifact.txt", "reports/values.txt"]);
        expect(downloaded.data.skipped).toEqual([]);
        expect(
          await Bun.file(join(downloadDir, "artifact.txt")).text(),
        ).toContain("root-artifact");

        const skipped = parseJson<{
          data: {
            downloaded: unknown[];
            skipped: Array<{ relativePath: string; reason: string }>;
          };
        }>(
          await runCli(home, [
            "artifacts",
            "--job",
            "cli-smoke",
            "--build",
            smokeNum,
            "--download",
            "--dest",
            downloadDir,
            "--json",
          ]),
        );
        expect(skipped.data.downloaded).toEqual([]);
        expect(skipped.data.skipped.map((a) => a.reason)).toEqual([
          "exists",
          "exists",
        ]);

        const forcedDownload = parseJson<{
          data: { downloaded: unknown[]; skipped: unknown[] };
        }>(
          await runCli(home, [
            "artifacts",
            "--job",
            "cli-smoke",
            "--build",
            smokeNum,
            "--download",
            "--dest",
            downloadDir,
            "--force",
            "--json",
          ]),
        );
        expect(forcedDownload.data.downloaded.length).toBe(2);
        expect(forcedDownload.data.skipped).toEqual([]);

        // --artifact implies --download with --json; unknown artifact fails with exit 4.
        const singleDir = join(home, "single-artifact");
        const singleDownload = parseJson<{
          data: { downloaded: Array<{ relativePath: string }> };
        }>(
          await runCli(home, [
            "artifacts",
            "--job",
            "cli-smoke",
            "--build",
            smokeNum,
            "--artifact",
            "artifact.txt",
            "--dest",
            singleDir,
            "--json",
          ]),
        );
        expect(
          singleDownload.data.downloaded.map((a) => a.relativePath),
        ).toEqual(["artifact.txt"]);

        const missingArtifact = await runCliExpectFailure(home, [
          "artifacts",
          "--job",
          "cli-smoke",
          "--build",
          smokeNum,
          "--artifact",
          "does-not-exist.bin",
          "--json",
        ]);
        expect(missingArtifact.exitCode).toBe(4);
        expect(
          (JSON.parse(missingArtifact.stdout) as { error: { code: string } })
            .error.code,
        ).toBe("ARTIFACT_NOT_FOUND");

        // 3. `logs --max-lines` and `logs --max-bytes` (text + JSONL).
        const logBuild = parseJson<{ data: { buildNumber: number } }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-pipeline-logs",
            "--without-params",
            "--watch",
            "--json",
          ]),
        );
        const logNum = String(logBuild.data.buildNumber);
        const boundedLines = await runCli(home, [
          "logs",
          "--job",
          "cli-pipeline-logs",
          "--build",
          logNum,
          "--no-follow",
          "--plain",
          "--max-lines",
          "3",
        ]);
        expect(splitLogLines(boundedLines.stdout).length).toBe(3);
        expect(boundedLines.stderr).toContain("HINT: Output truncated at ");

        const fullJsonl = await runCli(home, [
          "logs",
          "--job",
          "cli-pipeline-logs",
          "--build",
          logNum,
          "--no-follow",
          "--jsonl",
        ]);
        const fullComplete = fullJsonl.stdout
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line) as { type: string; offset?: number })
          .find((e) => e.type === "complete");

        const boundedJsonl = await runCli(home, [
          "logs",
          "--job",
          "cli-pipeline-logs",
          "--build",
          logNum,
          "--no-follow",
          "--max-bytes",
          "120",
          "--jsonl",
        ]);
        const events = boundedJsonl.stdout
          .trim()
          .split("\n")
          .map(
            (line) =>
              JSON.parse(line) as {
                type: string;
                text?: string;
                offset?: number;
                nextOffset?: number;
                truncated?: boolean;
              },
          );
        const chunks = events.filter((e) => e.type === "chunk");
        const chunkBytes = chunks.reduce(
          (sum, e) => sum + Buffer.byteLength(e.text ?? "", "utf8"),
          0,
        );
        expect(chunkBytes).toBeGreaterThan(0);
        expect(chunkBytes).toBeLessThanOrEqual(120);
        const complete = events.find((e) => e.type === "complete");
        expect(complete?.truncated).toBe(true);
        expect(complete?.offset).toBe(chunks.at(-1)?.nextOffset);
        // Raw Jenkins byte offset includes stripped concealed console notes, so
        // it is at least the emitted text length and strictly less than the full log.
        expect(complete?.offset).toBeGreaterThanOrEqual(chunkBytes);
        expect(complete?.offset).toBeLessThan(fullComplete?.offset ?? 0);

        // Pipeline stage log budget (`--stage Prepare --max-bytes 60 --jsonl`).
        const stageBounded = await runCli(home, [
          "logs",
          "--job",
          "cli-pipeline-logs",
          "--build",
          logNum,
          "--stage",
          "Prepare",
          "--no-follow",
          "--max-bytes",
          "60",
          "--jsonl",
        ]);
        const stageEvents = stageBounded.stdout
          .trim()
          .split("\n")
          .map(
            (line) =>
              JSON.parse(line) as {
                type: string;
                text?: string;
                offset?: number;
                nextOffset?: number;
                truncated?: boolean;
              },
          );
        const stageChunks = stageEvents.filter((e) => e.type === "chunk");
        const stageBytes = stageChunks.reduce(
          (sum, e) => sum + Buffer.byteLength(e.text ?? "", "utf8"),
          0,
        );
        expect(stageBytes).toBeGreaterThan(0);
        expect(stageBytes).toBeLessThanOrEqual(60);
        const stageComplete = stageEvents.find((e) => e.type === "complete");
        expect(stageComplete?.truncated).toBe(true);
        expect(stageComplete?.offset).toBe(stageChunks.at(-1)?.nextOffset);
        expect(stageComplete?.offset).toBeGreaterThanOrEqual(stageBytes);

        // Human size suffix (`1KB`) stops early on a 5 MB log instead of downloading it all.
        const largeBuild = parseJson<{ data: { buildNumber: number } }>(
          await runCli(home, [
            "build",
            "--job",
            "cli-large-log",
            "--without-params",
            "--watch",
            "--json",
          ]),
        );
        await withCliHome(async (budgetHome) => {
          const boundedLarge = await runCli(budgetHome, [
            "logs",
            "--job-url",
            `${jenkinsUrl}/job/cli-large-log/`,
            "--build",
            String(largeBuild.data.buildNumber),
            "--no-follow",
            "--max-bytes",
            "1KB",
            "--debug",
          ]);
          expect(
            Buffer.byteLength(boundedLarge.stdout, "utf8"),
          ).toBeLessThanOrEqual(1024);
          expect(boundedLarge.stderr).toContain("HINT: Output truncated at ");
          const urls = await apiRequestUrls(budgetHome);
          const chunkGets = urls.filter((u) => u.includes("progressiveText"));
          expect(chunkGets.length).toBeLessThanOrEqual(2);
        });

        // `--follow --max-lines 2` exits as soon as 2 lines arrive on a 15s running build.
        let startedFollowJob = false;
        try {
          const startedFollow = parseJson<{ data: { queueUrl?: string } }>(
            await runCli(home, [
              "build",
              "--job",
              "cli-log-follow",
              "--without-params",
              "--json",
            ]),
          );
          startedFollowJob = true;
          expect(startedFollow.data.queueUrl).toBeString();
          await pollCli(
            home,
            ["status", "--job", "cli-log-follow", "--json"],
            (r) =>
              r.exitCode === 0 &&
              (
                JSON.parse(r.stdout) as {
                  data: { build?: { building: boolean } };
                }
              ).data.build?.building === true,
            30_000,
          );
          const startMs = Date.now();
          const followedCap = await runCli(home, [
            "logs",
            "--job",
            "cli-log-follow",
            "--follow",
            "--poll",
            "250ms",
            "--max-lines",
            "2",
          ]);
          expect(Date.now() - startMs).toBeLessThan(10_000);
          expect(splitLogLines(followedCap.stdout).length).toBe(2);
          expect(followedCap.stderr).toContain("HINT: Output truncated at ");
        } finally {
          if (startedFollowJob) {
            await invokeCli(home, [
              "cancel",
              "--job",
              "cli-log-follow",
              "--all",
              "--json",
            ]);
            await invokeCli(home, [
              "wait",
              "--job",
              "cli-log-follow",
              "--timeout",
              "30s",
              "--json",
            ]);
          }
        }

        // 4. `open --json` resolves job, build console, and test report URLs.
        const openJob = parseJson<{ data: { url: string; opened: boolean } }>(
          await runCli(home, ["open", "--job", "cli-smoke", "--json"]),
        );
        expect(openJob.data).toEqual({
          url: `${jenkinsUrl}/job/cli-smoke/`,
          opened: false,
        });

        const openLogs = parseJson<{ data: { url: string; opened: boolean } }>(
          await runCli(home, [
            "open",
            "--job",
            "cli-smoke",
            "--build",
            smokeNum,
            "--logs",
            "--json",
          ]),
        );
        expect(openLogs.data).toEqual({
          url: `${jenkinsUrl}/job/cli-smoke/${smokeNum}/console`,
          opened: false,
        });

        const openTests = parseJson<{ data: { url: string; opened: boolean } }>(
          await runCli(home, [
            "open",
            "--job",
            "cli-smoke",
            "--build",
            smokeNum,
            "--tests",
            "--json",
          ]),
        );
        expect(openTests.data).toEqual({
          url: `${jenkinsUrl}/job/cli-smoke/${smokeNum}/testReport/`,
          opened: false,
        });

        // Never-built job opens its job page, while --logs fails cleanly with NO_BUILDS.
        const openNeverBuilt = parseJson<{
          data: { url: string; opened: boolean };
        }>(await runCli(home, ["open", "--job", "cli-never-built", "--json"]));
        expect(openNeverBuilt.data).toEqual({
          url: `${jenkinsUrl}/job/cli-never-built/`,
          opened: false,
        });

        const openNeverBuiltLogs = await runCliExpectFailure(home, [
          "open",
          "--job",
          "cli-never-built",
          "--logs",
          "--json",
        ]);
        expect(openNeverBuiltLogs.exitCode).toBe(4);
        expect(
          (JSON.parse(openNeverBuiltLogs.stdout) as { error: { code: string } })
            .error.code,
        ).toBe("NO_BUILDS");
      });
    }, 180_000);

    test("nodes reports only regular executor occupancy (excluding flyweight Pipeline oneOffExecutors)", async () => {
      await withCliHome(async (home) => {
        let startedInput = false;
        let startedHeavy = false;
        try {
          // 1. Paused Pipeline holds a flyweight oneOffExecutor but 0 heavy executors.
          await runCli(home, [
            "build",
            "--job",
            "cli-pipeline-input",
            "--json",
          ]);
          startedInput = true;
          const paused = await invokeCli(home, [
            "wait",
            "--job",
            "cli-pipeline-input",
            "--stop-on-input",
            "--timeout",
            "30s",
            "--json",
          ]);
          expect(paused.exitCode, paused.output).toBe(10);

          type NodesJson = {
            data: {
              nodes: Array<{
                name: string;
                executors: { busy: number; total: number };
              }>;
              summary: { busyExecutors: number; totalExecutors: number };
            };
          };
          const duringFlyweight = parseJson<NodesJson>(
            await runCli(home, ["nodes", "--json"]),
          );
          const builtInFlyweight = duringFlyweight.data.nodes.find((n) =>
            n.name.toLowerCase().includes("built-in"),
          );
          expect(builtInFlyweight?.executors).toEqual({ busy: 0, total: 1 });
          expect(duringFlyweight.data.summary.busyExecutors).toBe(0);
          expect(duringFlyweight.data.summary.totalExecutors).toBe(1);

          await runCli(home, [
            "cancel",
            "--job",
            "cli-pipeline-input",
            "--all",
            "--json",
          ]);
          await invokeCli(home, [
            "wait",
            "--job",
            "cli-pipeline-input",
            "--timeout",
            "30s",
            "--json",
          ]);
          startedInput = false;

          // 2. Freestyle build holds the 1 heavy executor; row and summary agree (1/1).
          await runCli(home, [
            "build",
            "--job",
            "cli-queue-wait",
            "--param",
            "SLEEP=20",
            "--json",
          ]);
          startedHeavy = true;
          let busyNode = 0;
          for (let i = 0; i < 40; i++) {
            const snap = parseJson<NodesJson>(
              await runCli(home, ["nodes", "--json"]),
            );
            const builtIn = snap.data.nodes.find((n) =>
              n.name.toLowerCase().includes("built-in"),
            );
            if (builtIn?.executors.busy === 1) {
              busyNode = 1;
              expect(builtIn.executors).toEqual({ busy: 1, total: 1 });
              expect(snap.data.summary.busyExecutors).toBe(1);
              expect(snap.data.summary.totalExecutors).toBe(1);
              break;
            }
            await Bun.sleep(250);
          }
          expect(busyNode).toBe(1);
        } finally {
          if (startedInput) {
            await invokeCli(home, [
              "cancel",
              "--job",
              "cli-pipeline-input",
              "--all",
              "--json",
            ]);
            await invokeCli(home, [
              "wait",
              "--job",
              "cli-pipeline-input",
              "--timeout",
              "30s",
              "--json",
            ]);
          }
          if (startedHeavy) {
            await invokeCli(home, [
              "cancel",
              "--job",
              "cli-queue-wait",
              "--all",
              "--json",
            ]);
            await invokeCli(home, [
              "wait",
              "--job",
              "cli-queue-wait",
              "--timeout",
              "30s",
              "--json",
            ]);
          }
        }
      });
    }, 120_000);
  },
);
