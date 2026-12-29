#!/usr/bin/env bun

/**
 * Verifies this runner's release asset from a local directory
 * (RELEASE_ASSETS_DIR) or downloaded from release TAG_NAME: checks it against
 * checksums.txt, verifies it runs and reports the Cargo.toml version for its
 * target, and checks --help. On CI it writes JENKINS_INTEGRATION_CLI_PATH to
 * GITHUB_ENV, so the integration step tests exactly the verified file.
 *
 * Usage:
 *   RELEASE_ASSETS_DIR=./dist bun scripts/verify-release-asset.ts
 *   TAG_NAME=v2.0.0 bun scripts/verify-release-asset.ts
 */

import { appendFile, chmod, mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

type Asset = { name: string; target: string };

// Each runner validates the asset its users on the same OS and CPU download.
const ASSETS: Record<string, Asset> = {
  "linux-x64": { name: "jenkins-cli-linux-x64", target: "linux-x64" },
  "darwin-x64": { name: "jenkins-cli-darwin-x64", target: "darwin-x64" },
  "darwin-arm64": { name: "jenkins-cli-darwin-arm64", target: "darwin-arm64" },
  "win32-x64": { name: "jenkins-cli-windows-x64.exe", target: "windows-x64" },
};

function run(command: string[]): string {
  const result = Bun.spawnSync({
    cmd: command,
    stdout: "pipe",
    stderr: "pipe",
    timeout: 120_000,
  });
  const stdout = result.stdout.toString();
  if (result.exitCode !== 0) {
    throw new Error(
      `${command.join(" ")} exited with ${result.exitCode}.\n${stdout}${result.stderr.toString()}`,
    );
  }
  return stdout;
}

async function main(): Promise<void> {
  const assetsDir = process.env.RELEASE_ASSETS_DIR?.trim();
  const tag = process.env.TAG_NAME?.trim();
  if (!assetsDir && !tag) {
    throw new Error(
      "RELEASE_ASSETS_DIR or TAG_NAME is required, e.g. RELEASE_ASSETS_DIR=./dist or TAG_NAME=v2.0.0.",
    );
  }
  const asset = ASSETS[`${process.platform}-${process.arch}`];
  if (!asset) {
    throw new Error(
      `No release asset is validated on ${process.platform}-${process.arch}.`,
    );
  }

  let directory: string;
  if (assetsDir) {
    directory = resolve(assetsDir);
  } else {
    directory = await mkdtemp(
      join(process.env.RUNNER_TEMP ?? tmpdir(), "release-assets-"),
    );
    const repository = process.env.GITHUB_REPOSITORY;
    run([
      "gh",
      "release",
      "download",
      tag!,
      ...(repository ? ["--repo", repository] : []),
      "--pattern",
      asset.name,
      "--pattern",
      "checksums.txt",
      "--dir",
      directory,
    ]);
  }

  const cliPath = join(directory, asset.name);
  const checksumsPath = join(directory, "checksums.txt");
  if (!(await Bun.file(checksumsPath).exists())) {
    throw new Error(`Missing checksums.txt in ${directory}.`);
  }
  if (!(await Bun.file(cliPath).exists())) {
    throw new Error(`Missing ${asset.name} in ${directory}.`);
  }

  const checksums = await Bun.file(checksumsPath).text();
  const expected = checksums
    .split("\n")
    .map((line) => line.trim().match(/^([0-9a-f]{64}) {2}(.+)$/i))
    .filter((match) => match?.[2] === asset.name)
    .map((match) => match![1]!.toLowerCase());
  if (expected.length !== 1) {
    throw new Error(
      `Expected one checksum entry for ${asset.name}, found ${expected.length}.`,
    );
  }
  const actual = new Bun.CryptoHasher("sha256")
    .update(await Bun.file(cliPath).arrayBuffer())
    .digest("hex");
  if (actual !== expected[0]) {
    throw new Error(
      `SHA-256 mismatch for ${asset.name}: expected ${expected[0]}, got ${actual}.`,
    );
  }

  if (process.platform !== "win32") await chmod(cliPath, 0o755);
  const version = run([cliPath, "--version"]).trim();
  console.log(version);
  const cargo = Bun.TOML.parse(
    await Bun.file(resolve(import.meta.dir, "..", "Cargo.toml")).text(),
  ) as { package: { version: string } };
  const expectedVersion = `${cargo.package.version} (${asset.target})`;
  if (version !== expectedVersion) {
    throw new Error(`Version output "${version}" is not "${expectedVersion}".`);
  }
  run([cliPath, "--help"]);

  if (process.env.GITHUB_ENV) {
    await appendFile(
      process.env.GITHUB_ENV,
      `JENKINS_INTEGRATION_CLI_PATH=${cliPath}\n`,
    );
  }
  const source = tag ? `${tag} (${directory})` : directory;
  console.log(`Verified ${asset.name} from ${source}: ${cliPath}`);
}

try {
  await main();
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
}
