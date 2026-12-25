import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkDocsPaths } from "../scripts/check-docs-paths";

const tempDirs: string[] = [];

function makeTempRepo(): string {
  const dir = mkdtempSync(join(tmpdir(), "jenkins-cli-docs-check-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("checkDocsPaths", () => {
  test("passes on the repository's own README.md, AGENTS.md, and CLAUDE.md", () => {
    expect(checkDocsPaths(process.cwd())).toEqual([]);
  });

  test("reports broken links, missing anchors, and missing repo paths/globs", () => {
    const repo = makeTempRepo();
    mkdirSync(join(repo, "src"), { recursive: true });
    mkdirSync(join(repo, "docs"), { recursive: true });
    writeFileSync(join(repo, "src/existing.rs"), "// ok\n");
    writeFileSync(join(repo, "docs/guide.md"), "# Real Heading\n");
    writeFileSync(
      join(repo, "README.md"),
      [
        "# Overview",
        "See [ok](docs/guide.md#real-heading) and [missing](docs/nope.md).",
        "Bad anchor: [bad](docs/guide.md#ghost).",
        "Real path `src/existing.rs` and missing `src/deleted.rs`.",
        "Missing glob `tests/missing-*.test.ts`.",
        "Ignored external [web](https://example.com) and placeholder `src/<name>.rs`.",
        "```bash",
        "cat src/not-checked-in-fence.rs",
        "```",
      ].join("\n"),
    );

    const errors = checkDocsPaths(repo, ["README.md"]);
    expect(errors).toEqual([
      'README.md:2: broken local link "docs/nope.md"',
      'README.md:3: missing anchor "docs/guide.md#ghost"',
      'README.md:4: missing repo path "src/deleted.rs"',
      'README.md:5: missing repo path "tests/missing-*.test.ts"',
    ]);
  });

  test("preserves separate spaces in GitHub heading slugs and resolves repo-root links", () => {
    const repo = makeTempRepo();
    mkdirSync(join(repo, "docs"), { recursive: true });
    writeFileSync(join(repo, "docs/guide.md"), "## Foo — bar\n");
    writeFileSync(
      join(repo, "docs/nested.md"),
      "See [Guide](/docs/guide.md#foo--bar) and [Section](#alpha--beta).\n\n## Alpha — beta\n",
    );

    expect(checkDocsPaths(repo, ["docs/nested.md"])).toEqual([]);
  });
});
