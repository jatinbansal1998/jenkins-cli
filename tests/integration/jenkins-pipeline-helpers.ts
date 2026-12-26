import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { cliLogFiles, jenkinsUrl } from "./jenkins/harness";

/** GET URLs the CLI recorded in its `--debug` API log, in request order. */
export async function apiRequestUrls(home: string): Promise<string[]> {
  const logs = await Promise.all(
    cliLogFiles(home, "api").map((file) => Bun.file(file).text()),
  );
  return logs
    .join("\n")
    .split("\n")
    .flatMap((line) => line.match(/ REQUEST GET (\S+)$/)?.[1] ?? []);
}

/** Run git with a fixed synthetic identity; fails loudly on a non-zero exit. */
export async function git(...args: string[]): Promise<string> {
  const child = Bun.spawn({
    cmd: [
      "git",
      "-c",
      "user.name=Jenkins CLI Integration",
      "-c",
      "user.email=integration@example.invalid",
      ...args,
    ],
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  if ((await child.exited) !== 0) {
    throw new Error(`git ${args.join(" ")} failed: ${stderr}`);
  }
  return stdout.trim();
}

export async function writeProtectedProfile(home: string): Promise<void> {
  const configDir = join(home, ".config", "jenkins-cli");
  mkdirSync(configDir, { recursive: true });
  await Bun.write(
    join(configDir, "jenkins-cli-config.json"),
    `${JSON.stringify(
      {
        version: 2,
        defaultProfile: "release",
        profiles: {
          release: {
            jenkinsUrl: jenkinsUrl,
            jenkinsUser: process.env.JENKINS_INTEGRATION_USER,
            jenkinsApiToken: process.env.JENKINS_INTEGRATION_TOKEN,
            protected: true,
          },
        },
      },
      null,
      2,
    )}\n`,
  );
}
