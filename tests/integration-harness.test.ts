import { describe, expect, test } from "bun:test";
import { readdir } from "node:fs/promises";
import { join } from "node:path";
import {
  INTEGRATION_SHARDS,
  selectShardTests,
} from "../scripts/test-jenkins-integration";
import {
  CONTRACT_MUTATIONS,
  NETWORK_MUTATIONS,
} from "../scripts/test-mutation";
import { runNativeExecutable } from "./helpers.native-executable";
import {
  completedLineEnd,
  macOsExpectScript,
  stripTerminalCodes,
} from "./integration/jenkins/harness";

test("preserves hyperlink text while removing terminal formatting", () => {
  const hyperlink =
    "\u001b]8;;https://example.com\u001b\\Jenkins\u001b]8;;\u001b\\";
  expect(stripTerminalCodes(`\u001b[32m${hyperlink}\u001b[0m\r\n`)).toBe(
    "Jenkins\n",
  );
});

test("bounds a stalled native CLI process", async () => {
  const started = Date.now();
  const result = await runNativeExecutable({
    executable: process.execPath,
    args: ["-e", "setInterval(() => {}, 1000)"],
    env: process.env,
    timeoutMs: 100,
  });
  const elapsed = Date.now() - started;
  expect(result.exitCode).not.toBe(0);
  expect(elapsed).toBeGreaterThanOrEqual(80);
  expect(elapsed).toBeLessThan(1_000);
});

describe("interactive integration line matching", () => {
  test("matches only newline-complete semantic lines", () => {
    const text = "Jenkins username";

    expect(
      completedLineEnd(
        "◆  Open Jenkins? (useful for finding your Jenkins username)\n",
        text,
      ),
    ).toBeNull();
    expect(completedLineEnd(`◆  ${text}`, text)).toBeNull();
    expect(completedLineEnd(`◆  ${text}\n`, text)).toBe(`◆  ${text}\n`.length);
  });

  test("does not depend on a prompt glyph", () => {
    const text = "Action for cli-no-params";

    for (const prefix of ["◆", "*", "?", "◇"]) {
      const line = `${prefix}  ${text}\n`;
      expect(completedLineEnd(line, text)).toBe(line.length);
    }
    expect(completedLineEnd(`${text}\n`, text)).toBe(text.length + 1);
  });

  test("resumes after the matched line for repeated text", () => {
    const text = "Action for cli-no-params";
    const first = `◆  ${text}\n`;
    const barrier = 'ERROR: Profile "release" is read-only.\n';
    const second = `?  ${text}\n`;
    const output = first + barrier + second;

    const firstEnd = completedLineEnd(output, text);
    expect(firstEnd).toBe(first.length);
    expect(completedLineEnd(output.slice(firstEnd ?? 0), text)).toBe(
      barrier.length + second.length,
    );
  });
});

describe("macOS interactive integration harness", () => {
  test("stops after observing the required output", () => {
    const env: Record<string, string | undefined> = {};
    const script = macOsExpectScript(
      "jenkins-cli list",
      [
        { text: "Action for cli-no-params", input: "\r" },
        { text: 'ERROR: Profile "release" is read-only.', input: "" },
        { text: "Action for cli-no-params", input: "" },
      ],
      env,
    );

    expect(script).toContain('-exact "$env($textKey)\\r\\n"');
    expect(script).toContain('-exact "$env($textKey)\\n"');
    expect(script).not.toContain("◆");
    expect(script).not.toContain("◇");
    expect(script).toContain("catch close");
    expect(script).not.toContain(
      "Timed out waiting for the interactive CLI to exit.",
    );
    expect(env.JENKINS_CLI_EXPECT_TEXT_0).toBe("Action for cli-no-params");
    expect(env.JENKINS_CLI_EXPECT_TEXT_1).toBe(
      'ERROR: Profile "release" is read-only.',
    );
    expect(env.JENKINS_CLI_EXPECT_TEXT_2).toBe("Action for cli-no-params");
    expect(env.JENKINS_CLI_EXPECT_INPUT_2).toBe("");
    expect(env.JENKINS_CLI_EXPECT_STEP_COUNT).toBe("3");
  });
});

describe("integration suite and mutation canary invariants", () => {
  test("every tests/integration/*.test.ts file is registered in a runner", async () => {
    const entries = (await readdir("tests/integration"))
      .filter((name) => name.endsWith(".test.ts"))
      .toSorted();
    expect(entries.length).toBeGreaterThan(0);

    const runnerSources = [
      await Bun.file("scripts/test-jenkins-integration.ts").text(),
      await Bun.file("scripts/test-mutation.ts").text(),
    ].join("\n");

    const unregistered = entries.filter(
      (name) => !runnerSources.includes(`"tests/integration/${name}"`),
    );
    expect(unregistered).toEqual([]);

    const sharded = INTEGRATION_SHARDS.flat();
    expect(new Set(sharded).size).toBe(sharded.length);
    for (const path of sharded) {
      expect(await Bun.file(path).exists(), `missing shard file ${path}`).toBe(
        true,
      );
    }
  });

  test("selectShardTests accepts single and comma-separated shards and rejects invalid input", () => {
    expect(selectShardTests("1")).toEqual([...INTEGRATION_SHARDS[0]!]);
    const halfA = selectShardTests("2,3");
    const halfB = selectShardTests("1,4");
    expect(halfA).toEqual([
      ...INTEGRATION_SHARDS[1]!,
      ...INTEGRATION_SHARDS[2]!,
    ]);
    expect(halfB).toEqual([
      ...INTEGRATION_SHARDS[0]!,
      ...INTEGRATION_SHARDS[3]!,
    ]);
    expect(halfA[0]).toBe("tests/integration/jenkins.test.ts");
    expect([...halfA, ...halfB].toSorted()).toEqual(
      INTEGRATION_SHARDS.flat().toSorted(),
    );

    for (const invalid of ["", "0", "5", "1,5", "1,", "foo", "2,2"]) {
      expect(() => selectShardTests(invalid)).toThrow(/--shard/);
    }
  });

  test("every contract and network mutation canary snippet matches its target file once", async () => {
    const mutations = [...CONTRACT_MUTATIONS, ...NETWORK_MUTATIONS];
    expect(mutations.length).toBeGreaterThan(0);
    expect(new Set(mutations.map((m) => m.name)).size).toBe(mutations.length);

    for (const mutation of mutations) {
      expect(
        mutation.replacement,
        `Mutation "${mutation.name}" must change its target snippet`,
      ).not.toBe(mutation.original);
      const source = (await Bun.file(join(mutation.file)).text()).replaceAll(
        "\r\n",
        "\n",
      );
      const matches = source.split(mutation.original).length - 1;
      expect(
        { name: mutation.name, file: mutation.file, matches },
        `Mutation "${mutation.name}" must match ${mutation.file} exactly once`,
      ).toEqual({ name: mutation.name, file: mutation.file, matches: 1 });
    }
  });
});
