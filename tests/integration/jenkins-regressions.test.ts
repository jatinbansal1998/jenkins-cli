/**
 * Past TypeScript fixes that no golden scenario covers, pinned so the Rust
 * port cannot lose them. Builds are triggered over the REST API, so each
 * scenario reads only state it created itself.
 */
import { describe, expect, test } from "bun:test";
import { invokeCli, jenkinsUrl, withCliHome } from "./jenkins/harness";
import { finishedResult, startedBuild } from "./jenkins-rest";

const adminAuthorization = `Basic ${Buffer.from(
  `${process.env.JENKINS_INTEGRATION_USER}:${process.env.JENKINS_INTEGRATION_TOKEN}`,
).toString("base64")}`;

async function post(path: string): Promise<Response> {
  const response = await fetch(`${jenkinsUrl}${path}`, {
    method: "POST",
    headers: { Authorization: adminAuthorization },
    redirect: "manual",
  });
  await response.body?.cancel();
  return response;
}

async function runJenkinsScript(script: string): Promise<string> {
  const response = await fetch(`${jenkinsUrl}/scriptText`, {
    method: "POST",
    headers: {
      Authorization: adminAuthorization,
      "Content-Type": "application/x-www-form-urlencoded",
    },
    body: new URLSearchParams({ script }).toString(),
  });
  const text = await response.text();
  expect(response.status, text).toBe(200);
  return text;
}

const ANON_ENV = {
  JENKINS_URL: undefined,
  JENKINS_USER: undefined,
  JENKINS_API_TOKEN: undefined,
  JENKINS_BRANCH_PARAM: undefined,
};

function setAnonymousReadScript(allow: boolean): string {
  return `
      import hudson.model.Item
      import hudson.model.View
      import hudson.security.ProjectMatrixAuthorizationStrategy
      import jenkins.model.Jenkins
      def jenkins = Jenkins.get()
      def strategy = new ProjectMatrixAuthorizationStrategy()
      strategy.add(Jenkins.ADMINISTER, "integration-test")
      strategy.add(Jenkins.READ, "integration-reader")
      strategy.add(Item.DISCOVER, "integration-reader")
      strategy.add(Item.READ, "integration-reader")
      strategy.add(View.READ, "integration-reader")
      if (${allow}) {
        strategy.add(Jenkins.READ, "anonymous")
        strategy.add(Item.DISCOVER, "anonymous")
        strategy.add(Item.READ, "anonymous")
        strategy.add(View.READ, "anonymous")
      }
      jenkins.setAuthorizationStrategy(strategy)
      jenkins.save()
    `;
}

async function get(path: string): Promise<Response> {
  const response = await fetch(`${jenkinsUrl}${path}`, {
    headers: { Authorization: adminAuthorization },
  });
  await response.body?.cancel();
  return response;
}

describe.skipIf(!jenkinsUrl)("past fixes on real Jenkins", () => {
  // TS 1.1.0-rc.3: logs used to wait forever for the build of a queue item
  // that was cancelled and so will never start one.
  test("logs --queue-url on a cancelled queue item exits NO_ACTIVE_BUILD", async () => {
    // Its label matches no agent, so the build can never start.
    const trigger = await post("/job/cli-always-queued/build");
    expect(trigger.status).toBe(201);
    const id = trigger.headers.get("location")!.match(/item\/(\d+)/)![1]!;
    const queueUrl = `${jenkinsUrl}/queue/item/${id}/`;
    expect((await post(`/queue/cancelItem?id=${id}`)).status).toBe(204);
    await withCliHome(async (home) => {
      const logs = await invokeCli(home, [
        "logs",
        "--queue-url",
        queueUrl,
        "--non-interactive",
      ]);
      expect(logs.exitCode, logs.output).toBe(4);
      expect(logs.stderr).toContain(
        `ERROR: Queue item ${queueUrl} was cancelled before its build started.`,
      );
    });
  }, 60_000);

  // Both read a queue item without its job. Once Jenkins forgets the item,
  // 5 minutes after it leaves the queue, nothing names its build, and both
  // used to wait for it forever. An id no queue item ever had reads the same.
  test("logs and wait on a queue item Jenkins does not know exit QUEUE_ITEM_NOT_FOUND", async () => {
    const queueUrl = `${jenkinsUrl}/queue/item/2147483647/`;
    await withCliHome(async (home) => {
      for (const command of ["logs", "wait"]) {
        const result = await invokeCli(home, [
          command,
          "--queue-url",
          queueUrl,
          "--non-interactive",
        ]);
        expect(result.exitCode, result.output).toBe(4);
        expect(result.stderr).toContain(
          `ERROR: Queue item ${queueUrl} is not in the queue: its build already started, or it never existed.`,
        );
      }
    });
  }, 60_000);

  // decodeURIComponent throws on "%+A", so 1.x refused this source. The
  // port's hex parser took it as a newline and sent the createItem POST.
  test("job create --copy-from refuses a source URL with a malformed escape", async () => {
    const suffix = Date.now().toString(36);
    const refused = `cli-bad-escape-copy-${suffix}`;
    const copied = `cli-good-escape-copy-${suffix}`;
    await withCliHome(async (home) => {
      try {
        const bad = await invokeCli(home, [
          "job",
          "create",
          refused,
          "--copy-from",
          `${jenkinsUrl}/job/cli-exact%+A/`,
          "--json",
        ]);
        expect(JSON.parse(bad.stdout).error.code, bad.output).toBe(
          "JOB_NOT_FOUND",
        );
        expect((await get(`/job/${refused}/api/json`)).status).toBe(404);

        const good = await invokeCli(home, [
          "job",
          "create",
          copied,
          "--copy-from",
          `${jenkinsUrl}/job/cli-%65xact/`,
          "--json",
        ]);
        expect(good.exitCode, good.output).toBe(0);
        expect(JSON.parse(good.stdout).data.copiedFrom).toBe("cli-exact");
        expect((await get(`/job/${copied}/api/json`)).status).toBe(200);
      } finally {
        for (const name of [refused, copied]) {
          await post(`/job/${name}/doDelete`);
        }
      }
    });
  }, 60_000);

  test("anonymous reads work on public controllers and fail clearly when auth is required", async () => {
    const smokeJobUrl = `${jenkinsUrl}/job/cli-smoke/`;
    const smokeBuildUrl = await startedBuild(
      "cli-smoke",
      "buildWithParameters",
    );
    expect(await finishedResult(smokeBuildUrl)).toBe("SUCCESS");

    const testBuildUrl = await startedBuild("cli-test-results");
    expect(await finishedResult(testBuildUrl)).toBe("UNSTABLE");

    await withCliHome(async (home) => {
      // 1) Controller requires auth: anonymous read fails with exit 3 + login hints.
      for (const args of [
        ["wait", "--build-url", smokeBuildUrl, "--json"],
        ["status", "--url", jenkinsUrl!, "--job", "cli-smoke", "--json"],
        ["list", "--url", jenkinsUrl!, "--json"],
      ]) {
        const denied = await invokeCli(home, args, ANON_ENV);
        expect(denied.exitCode, denied.output).toBe(3);
        const doc = JSON.parse(denied.stdout) as {
          error: { code: string; hints: string[] };
        };
        expect(doc.error.code, denied.output).toBe("JENKINS_AUTH_ERROR");
        expect(doc.error.hints.join(" "), denied.output).toContain(
          "jenkins-cli auth login",
        );
      }

      // 2) Mutating commands refuse anonymous access before contacting Jenkins.
      for (const args of [
        ["build", "--job-url", smokeJobUrl, "--without-params", "--json"],
        ["cancel", "--build-url", smokeBuildUrl, "--json"],
        ["annotate", "--build-url", smokeBuildUrl, "--keep", "--json"],
      ]) {
        const refused = await invokeCli(home, args, ANON_ENV);
        expect(refused.exitCode, refused.output).toBe(3);
        const doc = JSON.parse(refused.stdout) as {
          error: { code: string; message: string };
        };
        expect(doc.error.code, refused.output).toBe("CREDENTIALS_MISSING");
        expect(doc.error.message, refused.output).toBe(
          "Authentication is required for this command.",
        );
      }

      // 3) Public controller (anonymous read enabled): every read command works without login.
      await runJenkinsScript(setAnonymousReadScript(true));
      try {
        const listed = await invokeCli(
          home,
          ["list", "--url", jenkinsUrl!, "--refresh", "--json"],
          ANON_ENV,
        );
        expect(listed.exitCode, listed.output).toBe(0);
        expect(
          (JSON.parse(listed.stdout) as { data: Array<{ name: string }> }).data
            .length,
        ).toBeGreaterThan(0);

        for (const args of [
          ["status", "--build-url", smokeBuildUrl, "--json"],
          ["status", "--job-url", smokeJobUrl, "--changes", "--json"],
          ["wait", "--build-url", smokeBuildUrl, "--json"],
          ["logs", "--build-url", smokeBuildUrl, "--no-follow"],
          ["history", "--job-url", smokeJobUrl, "--limit", "2", "--json"],
          ["tests", "--build-url", testBuildUrl, "--json"],
          ["artifacts", "--build-url", smokeBuildUrl, "--json"],
          ["job", "params", "--job-url", smokeJobUrl, "--json"],
          ["queue", "--url", jenkinsUrl!, "--json"],
          ["nodes", "--url", jenkinsUrl!, "--json"],
          ["open", "--build-url", smokeBuildUrl, "--json"],
        ]) {
          const ok = await invokeCli(home, args, ANON_ENV);
          expect(ok.exitCode, `${args.join(" ")}\n${ok.output}`).toBe(0);
        }

        const jenkinsfilePath = `${home}/Jenkinsfile`;
        await Bun.write(
          jenkinsfilePath,
          "pipeline { agent any; stages { stage('Build') { steps { echo 'ok' } } } }\n",
        );
        const lint = await invokeCli(
          home,
          ["lint", jenkinsfilePath, "--url", jenkinsUrl!, "--json"],
          ANON_ENV,
        );
        expect(lint.exitCode, lint.output).toBe(0);
        expect(
          (JSON.parse(lint.stdout) as { data: { valid: boolean } }).data.valid,
        ).toBe(true);
      } finally {
        await runJenkinsScript(setAnonymousReadScript(false));
      }

      // 4) Auth restored: anonymous reads fail again.
      const restored = await invokeCli(
        home,
        ["status", "--build-url", smokeBuildUrl, "--json"],
        ANON_ENV,
      );
      expect(restored.exitCode, restored.output).toBe(3);

      // 5) With a different default profile + matching non-default profile, bare --build-url auto-selects the matching profile.
      await Bun.write(
        `${home}/.config/jenkins-cli/jenkins-cli-config.json`,
        JSON.stringify({
          version: 2,
          defaultProfile: "other",
          profiles: {
            other: {
              jenkinsUrl: "https://other.invalid.example",
              jenkinsUser: "other",
              jenkinsApiToken: "other-token",
            },
            local: {
              jenkinsUrl: jenkinsUrl!,
              jenkinsUser: process.env.JENKINS_INTEGRATION_USER!,
              jenkinsApiToken: process.env.JENKINS_INTEGRATION_TOKEN!,
            },
          },
        }),
      );
      const autoMatched = await invokeCli(
        home,
        ["status", "--build-url", smokeBuildUrl, "--json"],
        ANON_ENV,
      );
      expect(autoMatched.exitCode, autoMatched.output).toBe(0);
    });
  }, 120_000);

  test("positional build, job, and queue URLs auto-detect kind, match profiles, and reject invalid combinations", async () => {
    const smokeJobUrl = `${jenkinsUrl}/job/cli-smoke/`;
    const smokeBuildUrl = await startedBuild(
      "cli-smoke",
      "buildWithParameters",
    );
    expect(await finishedResult(smokeBuildUrl)).toBe("SUCCESS");
    const smokeBuildNumber = smokeBuildUrl.match(/\/(\d+)\/?$/)![1]!;

    const testBuildUrl = await startedBuild("cli-test-results");
    expect(await finishedResult(testBuildUrl)).toBe("UNSTABLE");

    const trigger = await post("/job/cli-always-queued/build");
    expect(trigger.status).toBe(201);
    const queueId = trigger.headers.get("location")!.match(/item\/(\d+)/)![1]!;
    const cancelledQueueUrl = `${jenkinsUrl}/queue/item/${queueId}/`;
    expect((await post(`/queue/cancelItem?id=${queueId}`)).status).toBe(204);

    await withCliHome(async (home) => {
      // 1) Public controller (anonymous read enabled): positional build, job, and queue URLs work with zero extra flags.
      await runJenkinsScript(setAnonymousReadScript(true));
      try {
        for (const args of [
          ["status", smokeBuildUrl, "--json"],
          ["wait", smokeBuildUrl, "--json"],
          ["logs", smokeBuildUrl, "--no-follow"],
          ["tests", testBuildUrl, "--json"],
          ["artifacts", smokeBuildUrl, "--json"],
          ["open", smokeBuildUrl, "--json"],
          ["status", smokeJobUrl, "--json"],
          ["status", smokeJobUrl, "--build", smokeBuildNumber, "--json"],
          ["history", smokeJobUrl, "--limit", "2", "--json"],
          ["job", "params", smokeJobUrl, "--json"],
        ]) {
          const ok = await invokeCli(home, args, ANON_ENV);
          expect(ok.exitCode, `${args.join(" ")}\n${ok.output}`).toBe(0);
        }

        // Positional queue URL resolves as a queue item (cancelled item exits 4 NO_ACTIVE_BUILD).
        const queuedLogs = await invokeCli(
          home,
          ["logs", cancelledQueueUrl, "--non-interactive"],
          ANON_ENV,
        );
        expect(queuedLogs.exitCode, queuedLogs.output).toBe(4);
        expect(queuedLogs.stderr).toContain(
          `ERROR: Queue item ${cancelledQueueUrl} was cancelled before its build started.`,
        );
      } finally {
        await runJenkinsScript(setAnonymousReadScript(false));
      }

      // 2) Positional queue URL on non-queue command & positional build URL on job-only command fail cleanly (exit 2).
      const queueOnStatus = await invokeCli(
        home,
        ["status", cancelledQueueUrl, "--json"],
        ANON_ENV,
      );
      expect(queueOnStatus.exitCode, queueOnStatus.output).toBe(2);
      expect(JSON.parse(queueOnStatus.stdout).error.code).toBe(
        "INVALID_BUILD_SELECTOR",
      );

      const buildOnHistory = await invokeCli(
        home,
        ["history", smokeBuildUrl, "--json"],
        ANON_ENV,
      );
      expect(buildOnHistory.exitCode, buildOnHistory.output).toBe(2);
      expect(JSON.parse(buildOnHistory.stdout).error.code).toBe(
        "INVALID_BUILD_SELECTOR",
      );

      // 3) With a different default profile + matching non-default profile, positional URL auto-selects the matching profile.
      await Bun.write(
        `${home}/.config/jenkins-cli/jenkins-cli-config.json`,
        JSON.stringify({
          version: 2,
          defaultProfile: "other",
          profiles: {
            other: {
              jenkinsUrl: "https://other.invalid.example",
              jenkinsUser: "other",
              jenkinsApiToken: "other-token",
            },
            local: {
              jenkinsUrl: jenkinsUrl!,
              jenkinsUser: process.env.JENKINS_INTEGRATION_USER!,
              jenkinsApiToken: process.env.JENKINS_INTEGRATION_TOKEN!,
            },
          },
        }),
      );
      const autoMatched = await invokeCli(
        home,
        ["wait", smokeBuildUrl, "--json"],
        ANON_ENV,
      );
      expect(autoMatched.exitCode, autoMatched.output).toBe(0);

      // 4) View-prefixed URLs and mutating commands work via positional URLs;
      //    trailing sub-pages like `/console` are rejected with exit 2.
      const viewBuildUrl = `${jenkinsUrl}/view/all/job/cli-smoke/${smokeBuildNumber}/`;
      const resolvedView = await invokeCli(
        home,
        ["status", viewBuildUrl, "--json"],
        ANON_ENV,
      );
      expect(resolvedView.exitCode, resolvedView.output).toBe(0);

      const consoleBuildUrl = `${smokeBuildUrl}console`;
      const rejectedSubpage = await invokeCli(
        home,
        ["status", consoleBuildUrl, "--json"],
        ANON_ENV,
      );
      expect(rejectedSubpage.exitCode, rejectedSubpage.output).toBe(2);
      expect(JSON.parse(rejectedSubpage.stdout).error.code).toBe(
        "INVALID_BUILD_SELECTOR",
      );

      const annotated = await invokeCli(
        home,
        ["annotate", smokeBuildUrl, "--name", "positional-url-tag", "--json"],
        ANON_ENV,
      );
      expect(annotated.exitCode, annotated.output).toBe(0);
      expect(JSON.parse(annotated.stdout).data.displayName).toBe(
        "positional-url-tag",
      );

      const triggered = await invokeCli(
        home,
        ["build", `${jenkinsUrl}/job/cli-no-params/`, "--watch", "--json"],
        ANON_ENV,
      );
      expect(triggered.exitCode, triggered.output).toBe(0);
      expect(JSON.parse(triggered.stdout).data.result).toBe("SUCCESS");

      const queuedAgain = await post("/job/cli-always-queued/build");
      expect(queuedAgain.status).toBe(201);
      const cancelQueueId = queuedAgain.headers
        .get("location")!
        .match(/item\/(\d+)/)![1]!;
      const queuedUrl = `${jenkinsUrl}/queue/item/${cancelQueueId}/`;
      const cancelledPositional = await invokeCli(
        home,
        ["cancel", queuedUrl, "--json"],
        ANON_ENV,
      );
      expect(cancelledPositional.exitCode, cancelledPositional.output).toBe(0);
      expect(JSON.parse(cancelledPositional.stdout).data.targetType).toBe(
        "queue",
      );
    });
  }, 120_000);

  test("proxy WAF 403 is distinguished from real Jenkins 403 against the controller", async () => {
    const akamaiHtml =
      "<HTML><HEAD><TITLE>Access Denied</TITLE></HEAD><BODY><H1>Access Denied</H1>Reference&#32;&#35;18&#46;demo<BR>https&#58;&#47;&#47;errors&#46;edgesuite&#46;net&#47;18&#46;demo</BODY></HTML>";
    let blockWithWaf = true;
    const proxy = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(request) {
        if (blockWithWaf) {
          return new Response(akamaiHtml, {
            status: 403,
            headers: {
              "content-type": "text/html",
              server: "AkamaiGHost",
            },
          });
        }
        const incoming = new URL(request.url);
        const target = new URL(jenkinsUrl!);
        target.pathname = incoming.pathname;
        target.search = incoming.search;
        const headers = new Headers(request.headers);
        headers.delete("host");
        const response = await fetch(target, {
          method: request.method,
          headers,
          redirect: "manual",
        });
        const responseHeaders = new Headers(response.headers);
        responseHeaders.delete("content-length");
        responseHeaders.delete("content-encoding");
        return new Response(await response.arrayBuffer(), {
          status: response.status,
          headers: responseHeaders,
        });
      },
    });
    try {
      const proxiedRoot = `${proxy.url.origin}/jenkins`;
      await withCliHome(async (home) => {
        // 1) Proxy/WAF 403 (no X-Jenkins header): decoded entities + VPN/WAF guidance.
        const waf = await invokeCli(home, ["list", "--refresh", "--json"], {
          JENKINS_URL: proxiedRoot,
        });
        expect(waf.exitCode, waf.output).toBe(3);
        const wafDoc = JSON.parse(waf.stdout) as {
          error: { code: string; message: string; hints: string[] };
        };
        expect(wafDoc.error.code).toBe("JENKINS_AUTH_ERROR");
        expect(wafDoc.error.message).toContain(
          "A proxy or firewall in front of Jenkins returned HTTP 403",
        );
        expect(wafDoc.error.message).toContain("Reference #18.demo");
        expect(wafDoc.error.message).not.toContain("&#35;");
        expect(wafDoc.error.hints.join("\n")).toContain(
          "WAF, CDN, or IP allowlist",
        );

        // 2) Real Jenkins 403 (from read-only reader trying to create a job):
        //    carries X-Jenkins, so it must NOT be misclassified as a proxy block.
        blockWithWaf = false;
        const realDenied = await invokeCli(
          home,
          [
            "job",
            "create",
            "cli-waf-check-denied",
            "--copy-from",
            "cli-smoke",
            "--json",
          ],
          {
            JENKINS_URL: proxiedRoot,
            JENKINS_USER: process.env.JENKINS_INTEGRATION_READER_USER!,
            JENKINS_API_TOKEN: process.env.JENKINS_INTEGRATION_READER_TOKEN!,
          },
        );
        expect(realDenied.exitCode, realDenied.output).toBe(3);
        const realDoc = JSON.parse(realDenied.stdout) as {
          error: { code: string; message: string };
        };
        expect(realDoc.error.code).toBe("JENKINS_AUTH_ERROR");
        expect(realDoc.error.message).not.toContain(
          "A proxy or firewall in front of Jenkins",
        );
      });
    } finally {
      await proxy.stop(true);
    }
  }, 90_000);
});
