import { describe, expect, test } from "bun:test";
import { parseKeyringEnvironment } from "../scripts/run-with-linux-keyring";

describe("Linux keyring runner", () => {
  test("parses only supported environment assignments from the daemon", () => {
    expect(
      parseKeyringEnvironment(`
GNOME_KEYRING_CONTROL=/run/user/1000/keyring
SSH_AUTH_SOCK='/run/user/1000/keyring/ssh'; export SSH_AUTH_SOCK;
UNRELATED=value
malformed output
`),
    ).toEqual({
      GNOME_KEYRING_CONTROL: "/run/user/1000/keyring",
      SSH_AUTH_SOCK: "/run/user/1000/keyring/ssh",
    });

    expect(
      parseKeyringEnvironment(
        'GNOME_KEYRING_CONTROL="/run/user/1000/keyring"; export GNOME_KEYRING_CONTROL;\n',
      ),
    ).toEqual({
      GNOME_KEYRING_CONTROL: "/run/user/1000/keyring",
    });
  });

  test("exits non-zero with usage when invoked without a command", async () => {
    const proc = Bun.spawn({
      cmd: [process.execPath, "scripts/run-with-linux-keyring.ts"],
      stdout: "pipe",
      stderr: "pipe",
    });
    const [exitCode, stderr] = await Promise.all([
      proc.exited,
      new Response(proc.stderr).text(),
    ]);
    expect(exitCode).not.toBe(0);
    expect(stderr).toContain("Usage: bun scripts/run-with-linux-keyring.ts");
  });
});
