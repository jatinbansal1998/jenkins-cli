import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  test,
} from "bun:test";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

// The script runs under bash on Linux and macOS only; Windows users download
// the binary by hand.
const describeUnix = describe.skipIf(process.platform === "win32");

// Every name the script can pick, so the fake checksums.txt covers the host.
const ASSET_NAMES = [
  "jenkins-cli-linux-x64",
  "jenkins-cli-linux-x64-musl",
  "jenkins-cli-linux-arm64",
  "jenkins-cli-linux-arm64-musl",
  "jenkins-cli-darwin-x64",
  "jenkins-cli-darwin-arm64",
];
const NEW_BINARY = "#!/bin/sh\necho 9.9.9\n";
const OLD_BINARY = "old binary\n";
const NEW_HASH = createHash("sha256").update(NEW_BINARY).digest("hex");
const WRONG_HASH = createHash("sha256").update("tampered").digest("hex");

let checksums = "";
let binaryStatus = 200;
let checksumsStatus = 200;
let server: ReturnType<typeof Bun.serve>;
let home: string;

async function runInstall(): Promise<{ exitCode: number; output: string }> {
  const proc = Bun.spawn({
    cmd: ["bash", resolve("install")],
    env: {
      PATH: process.env.PATH ?? "/usr/bin:/bin",
      HOME: home,
      JENKINS_CLI_INSTALL_DIR: home,
      JENKINS_CLI_RELEASE_BASE_URL: `http://127.0.0.1:${server.port}`,
    },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, output: stdout + stderr };
}

function lines(hash: string, prefix = "  "): string {
  return ASSET_NAMES.map((name) => `${hash}${prefix}${name}\n`).join("");
}

describeUnix("install script checksum", () => {
  beforeAll(() => {
    server = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(request) {
        const name = new URL(request.url).pathname.split("/").pop();
        if (name === "checksums.txt") {
          return checksumsStatus === 200
            ? new Response(checksums)
            : new Response("not found", { status: checksumsStatus });
        }
        if (ASSET_NAMES.includes(name ?? "")) {
          return binaryStatus === 200
            ? new Response(NEW_BINARY)
            : new Response("not found", { status: binaryStatus });
        }
        return new Response("not found", { status: 404 });
      },
    });
  });

  afterAll(async () => {
    await server.stop(true);
  });

  beforeEach(async () => {
    binaryStatus = 200;
    checksumsStatus = 200;
    home = await mkdtemp(join(tmpdir(), "jenkins-install-script-"));
    await writeFile(join(home, "jenkins-cli"), OLD_BINARY, { mode: 0o755 });
  });

  afterEach(async () => {
    await rm(home, { recursive: true, force: true });
  });

  test("installs a download that matches checksums.txt", async () => {
    checksums = lines(NEW_HASH);
    const { exitCode, output } = await runInstall();
    expect(output).toContain("Verified SHA-256 checksum");
    expect(output).toContain("9.9.9");
    expect(exitCode).toBe(0);
    expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(NEW_BINARY);
  });

  test("accepts uppercase hex and binary-mode asterisk prefix in checksums.txt", async () => {
    checksums = lines(NEW_HASH.toUpperCase(), " *");
    const { exitCode, output } = await runInstall();
    expect(output).toContain("Verified SHA-256 checksum");
    expect(exitCode).toBe(0);
    expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(NEW_BINARY);
  });

  test.each([
    ["mismatch", lines(WRONG_HASH), "Checksum mismatch"],
    ["missing line", `${NEW_HASH}  something-else\n`, "has no checksum"],
    ["duplicate line", lines(NEW_HASH) + lines(NEW_HASH), "more than once"],
  ])(
    "refuses a %s and leaves the installed binary untouched",
    async (_name, servedChecksums, message) => {
      checksums = servedChecksums;
      const { exitCode, output } = await runInstall();
      expect(output).toContain(message);
      expect(exitCode).toBe(1);
      expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(
        OLD_BINARY,
      );
    },
  );

  test("fails cleanly when the binary or checksums download returns 404", async () => {
    checksums = lines(NEW_HASH);
    binaryStatus = 404;
    const missingBinary = await runInstall();
    expect(missingBinary.exitCode).toBe(1);
    expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(OLD_BINARY);

    binaryStatus = 200;
    checksumsStatus = 404;
    const missingChecksums = await runInstall();
    expect(missingChecksums.exitCode).toBe(1);
    expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(OLD_BINARY);
  });
});
