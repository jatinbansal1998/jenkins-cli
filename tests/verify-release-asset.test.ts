import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

type Asset = { name: string; target: string };

const ASSETS: Record<string, Asset> = {
  "linux-x64": { name: "jenkins-cli-linux-x64", target: "linux-x64" },
  "darwin-x64": { name: "jenkins-cli-darwin-x64", target: "darwin-x64" },
  "darwin-arm64": { name: "jenkins-cli-darwin-arm64", target: "darwin-arm64" },
  "win32-x64": { name: "jenkins-cli-windows-x64.exe", target: "windows-x64" },
};

const currentAsset = ASSETS[`${process.platform}-${process.arch}`];
const describeSupported = describe.skipIf(!currentAsset);
const describeUnix = describe.skipIf(
  !currentAsset || process.platform === "win32",
);

const cargo = Bun.TOML.parse(await Bun.file(resolve("Cargo.toml")).text()) as {
  package: { version: string };
};

function sha256(content: string): string {
  return createHash("sha256").update(content).digest("hex");
}

async function runVerify(
  env: Record<string, string | undefined>,
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn({
    cmd: [process.execPath, resolve("scripts/verify-release-asset.ts")],
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      ...env,
    },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

describeSupported("verify-release-asset local directory mode", () => {
  let assetsDir: string;

  beforeEach(async () => {
    assetsDir = await mkdtemp(join(tmpdir(), "jenkins-verify-asset-"));
  });

  afterEach(async () => {
    await rm(assetsDir, { recursive: true, force: true });
  });

  test("fails when neither RELEASE_ASSETS_DIR nor TAG_NAME is set", async () => {
    const result = await runVerify({});
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain(
      "RELEASE_ASSETS_DIR or TAG_NAME is required",
    );
  });

  test("fails when checksums.txt is missing in RELEASE_ASSETS_DIR", async () => {
    await writeFile(join(assetsDir, currentAsset!.name), "binary");
    const result = await runVerify({ RELEASE_ASSETS_DIR: assetsDir });
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain("Missing checksums.txt");
  });

  test("fails when the platform asset is missing in RELEASE_ASSETS_DIR", async () => {
    await writeFile(
      join(assetsDir, "checksums.txt"),
      `${sha256("x")}  ${currentAsset!.name}\n`,
    );
    const result = await runVerify({ RELEASE_ASSETS_DIR: assetsDir });
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain(`Missing ${currentAsset!.name}`);
  });

  test.each([
    [
      "mismatch",
      (name: string) => `${sha256("tampered")}  ${name}\n`,
      "SHA-256 mismatch",
    ],
    ["missing entry", () => `${sha256("ok")}  other-asset\n`, "found 0"],
    [
      "duplicate entry",
      (name: string) => `${sha256("ok")}  ${name}\n${sha256("ok")}  ${name}\n`,
      "found 2",
    ],
  ])(
    "rejects checksum %s in RELEASE_ASSETS_DIR",
    async (_label, makeChecksums, expectedMessage) => {
      await writeFile(join(assetsDir, currentAsset!.name), "ok");
      await writeFile(
        join(assetsDir, "checksums.txt"),
        makeChecksums(currentAsset!.name),
      );
      const result = await runVerify({ RELEASE_ASSETS_DIR: assetsDir });
      expect(result.exitCode).toBe(1);
      expect(result.stderr).toContain(expectedMessage);
    },
  );
});

describeUnix("verify-release-asset execution checks", () => {
  let assetsDir: string;

  beforeEach(async () => {
    assetsDir = await mkdtemp(join(tmpdir(), "jenkins-verify-asset-unix-"));
  });

  afterEach(async () => {
    await rm(assetsDir, { recursive: true, force: true });
  });

  test("verifies a local asset, chmods it, checks --version and --help, and writes GITHUB_ENV", async () => {
    const script = [
      "#!/bin/sh",
      `if [ "$1" = "--version" ]; then echo "${cargo.package.version} (${currentAsset!.target})"; exit 0; fi`,
      'if [ "$1" = "--help" ]; then echo "Usage: jenkins-cli"; exit 0; fi',
      "exit 2",
      "",
    ].join("\n");
    const assetPath = join(assetsDir, currentAsset!.name);
    const githubEnv = join(assetsDir, "github.env");
    await writeFile(assetPath, script, { mode: 0o644 });
    await writeFile(
      join(assetsDir, "checksums.txt"),
      `${sha256(script)}  ${currentAsset!.name}\n`,
    );
    await writeFile(githubEnv, "");

    const result = await runVerify({
      RELEASE_ASSETS_DIR: assetsDir,
      TAG_NAME: `v${cargo.package.version}`,
      GITHUB_ENV: githubEnv,
    });

    expect(result.exitCode).toBe(0);
    expect(result.stdout).toContain(
      `${cargo.package.version} (${currentAsset!.target})`,
    );
    expect(result.stdout).toContain(`Verified ${currentAsset!.name}`);
    expect(await readFile(githubEnv, "utf8")).toBe(
      `JENKINS_INTEGRATION_CLI_PATH=${assetPath}\n`,
    );
  });

  test("rejects an asset whose --version output does not match Cargo.toml", async () => {
    const script = [
      "#!/bin/sh",
      `if [ "$1" = "--version" ]; then echo "0.0.0 (${currentAsset!.target})"; exit 0; fi`,
      "exit 0",
      "",
    ].join("\n");
    await writeFile(join(assetsDir, currentAsset!.name), script, {
      mode: 0o644,
    });
    await writeFile(
      join(assetsDir, "checksums.txt"),
      `${sha256(script)}  ${currentAsset!.name}\n`,
    );

    const result = await runVerify({ RELEASE_ASSETS_DIR: assetsDir });
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain("Version output");
  });

  test("rejects an asset whose --help exits non-zero", async () => {
    const script = [
      "#!/bin/sh",
      `if [ "$1" = "--version" ]; then echo "${cargo.package.version} (${currentAsset!.target})"; exit 0; fi`,
      'if [ "$1" = "--help" ]; then echo "broken" >&2; exit 1; fi',
      "exit 0",
      "",
    ].join("\n");
    await writeFile(join(assetsDir, currentAsset!.name), script, {
      mode: 0o644,
    });
    await writeFile(
      join(assetsDir, "checksums.txt"),
      `${sha256(script)}  ${currentAsset!.name}\n`,
    );

    const result = await runVerify({ RELEASE_ASSETS_DIR: assetsDir });
    expect(result.exitCode).toBe(1);
    expect(result.stderr).toContain("--help exited with 1");
  });
});
