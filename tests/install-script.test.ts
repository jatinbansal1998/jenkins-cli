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
let requestedPaths: string[] = [];
let server: ReturnType<typeof Bun.serve>;
let home: string;

async function runInstall(
  extraPath?: string,
): Promise<{ exitCode: number; output: string }> {
  const basePath = process.env.PATH ?? "/usr/bin:/bin";
  const proc = Bun.spawn({
    cmd: ["bash", resolve("install")],
    env: {
      PATH: extraPath ? `${extraPath}:${basePath}` : basePath,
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

async function writeStub(
  dir: string,
  name: string,
  body: string,
): Promise<void> {
  await writeFile(join(dir, name), body, { mode: 0o755 });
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
        const pathname = new URL(request.url).pathname;
        requestedPaths.push(pathname);
        const name = pathname.split("/").pop();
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
    requestedPaths = [];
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

  test("exits with an error when Linux libc detection is indeterminate instead of falling back to glibc", async () => {
    checksums = lines(NEW_HASH);
    const stubDir = await mkdtemp(join(tmpdir(), "jenkins-install-stubs-"));
    try {
      await writeStub(
        stubDir,
        "uname",
        '#!/bin/sh\ncase "$1" in\n  -s) echo Linux ;;\n  -m) echo x86_64 ;;\n  *) exit 1 ;;\nesac\n',
      );
      await writeStub(
        stubDir,
        "ldd",
        '#!/bin/sh\necho "ldd: probe failed" >&2\nexit 1\n',
      );

      const { exitCode, output } = await runInstall(stubDir);
      expect(exitCode).toBe(1);
      expect(output).toContain("Unable to reliably detect libc");
      expect(requestedPaths).toEqual([]);
      expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(
        OLD_BINARY,
      );
    } finally {
      await rm(stubDir, { recursive: true, force: true });
    }
  });

  test.each([
    [
      "glibc from ldd --version",
      '#!/bin/sh\necho "ldd (GNU libc) 2.39"\n',
      "/jenkins-cli-linux-x64",
    ],
    [
      "musl from ldd --version",
      '#!/bin/sh\necho "musl libc (x86_64)"\n',
      "/jenkins-cli-linux-x64-musl",
    ],
    [
      "musl from ldd /bin/sh fallback",
      '#!/bin/sh\nif [ "$1" = "--version" ]; then echo "unknown"; exit 1; fi\necho "/lib/ld-musl-x86_64.so.1"\n',
      "/jenkins-cli-linux-x64-musl",
    ],
    [
      "glibc from ldd /bin/sh fallback",
      '#!/bin/sh\nif [ "$1" = "--version" ]; then echo "ldd (Gentoo 2.41-r6 (patchset 5)) 2.41"; exit 0; fi\nprintf "\\tlinux-vdso.so.1 (0x1)\\n\\tlibc.so.6 => /lib64/libc.so.6 (0x2)\\n\\t/lib64/ld-linux-x86-64.so.2 (0x3)\\n"\n',
      "/jenkins-cli-linux-x64",
    ],
  ])(
    "selects the matching Linux asset for %s",
    async (_label, lddScript, expectedAssetPath) => {
      checksums = lines(NEW_HASH);
      const stubDir = await mkdtemp(join(tmpdir(), "jenkins-install-stubs-"));
      try {
        await writeStub(
          stubDir,
          "uname",
          '#!/bin/sh\ncase "$1" in\n  -s) echo Linux ;;\n  -m) echo x86_64 ;;\n  *) exit 1 ;;\nesac\n',
        );
        await writeStub(stubDir, "ldd", lddScript);

        const { exitCode, output } = await runInstall(stubDir);
        expect(exitCode).toBe(0);
        expect(output).toContain("Verified SHA-256 checksum");
        expect(requestedPaths).toContain(expectedAssetPath);
        expect(await readFile(join(home, "jenkins-cli"), "utf8")).toBe(
          NEW_BINARY,
        );
      } finally {
        await rm(stubDir, { recursive: true, force: true });
      }
    },
  );
});
