import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

const DEFAULT_DOCS = [
  "README.md",
  "AGENTS.md",
  "CONTRIBUTING.md",
  "SECURITY.md",
  "docs/testing.md",
  "docs/performance.md",
  "docs/homebrew.md",
  "skills/jenkins-cli/SKILL.md",
];

const REPO_DIR_PREFIXES = [
  "src/",
  "tests/",
  "scripts/",
  "docs/",
  "skills/",
  "site/",
  "assets/",
  "benches/",
  ".github/",
];

const REPO_ROOT_FILES = new Set([
  "AGENTS.md",
  "Cargo.lock",
  "Cargo.toml",
  "CHANGELOG.md",
  "CLAUDE.md",
  "CONTRIBUTING.md",
  "GEMINI.md",
  "LICENSE",
  "README.md",
  "SECURITY.md",
  ".oxfmtrc.json",
  ".oxlintrc.json",
  "bun.lock",
  "bunfig.toml",
  "clippy.toml",
  "install",
  "knip.json",
  "package.json",
  "rust-toolchain.toml",
  "tsconfig.json",
  "version-policy.json",
]);

function headingSlugs(markdown: string): Set<string> {
  const slugs = new Set<string>();
  const counts = new Map<string, number>();
  let inFence = false;
  for (const line of markdown.split(/\r?\n/)) {
    if (/^\s*```/.test(line)) {
      inFence = !inFence;
      continue;
    }
    if (inFence) continue;
    const match = /^#{1,6}\s+(.+?)\s*#*\s*$/.exec(line);
    if (!match?.[1]) continue;
    const base = match[1]
      .toLowerCase()
      .replaceAll(/[`*_~]/g, "")
      .replaceAll(/[^\p{L}\p{N}\s-]/gu, "")
      .trim()
      .replaceAll(/\s/g, "-");
    if (!base) continue;
    const seen = counts.get(base) ?? 0;
    counts.set(base, seen + 1);
    slugs.add(seen === 0 ? base : `${base}-${seen}`);
  }
  return slugs;
}

function globHasMatch(repoRoot: string, pattern: string): boolean {
  const glob = new Bun.Glob(pattern);
  for (const _ of glob.scanSync({ cwd: repoRoot, onlyFiles: false })) {
    return true;
  }
  return false;
}

function isRepoPathToken(token: string): boolean {
  if (
    !token ||
    token.includes("<") ||
    token.includes(">") ||
    token.includes("…")
  ) {
    return false;
  }
  if (REPO_ROOT_FILES.has(token)) return true;
  return REPO_DIR_PREFIXES.some((prefix) => token.startsWith(prefix));
}

function checkRepoPath(
  repoRoot: string,
  docFile: string,
  lineNumber: number,
  rawToken: string,
  errors: string[],
): void {
  const cleaned = rawToken.replace(/^[('"[]+/, "").replace(/[)'"\],.;:]+$/, "");
  if (!isRepoPathToken(cleaned)) return;
  const candidate = cleaned.replace(/\/+$/, "");
  const hasGlob = /[*?[\]]/.test(candidate);
  const exists = hasGlob
    ? globHasMatch(repoRoot, candidate)
    : existsSync(resolve(repoRoot, candidate));
  if (!exists) {
    errors.push(`${docFile}:${lineNumber}: missing repo path "${cleaned}"`);
  }
}

export function checkDocsPaths(
  repoRoot: string,
  docFiles: string[] = DEFAULT_DOCS,
): string[] {
  const errors: string[] = [];
  const slugCache = new Map<string, Set<string>>();

  const getSlugs = (absPath: string): Set<string> => {
    let slugs = slugCache.get(absPath);
    if (!slugs) {
      slugs = headingSlugs(readFileSync(absPath, "utf8"));
      slugCache.set(absPath, slugs);
    }
    return slugs;
  };

  for (const docFile of docFiles) {
    const absDoc = resolve(repoRoot, docFile);
    if (!existsSync(absDoc)) {
      errors.push(`${docFile}: file does not exist`);
      continue;
    }
    const content = readFileSync(absDoc, "utf8");
    const lines = content.split(/\r?\n/);
    let inFence = false;

    for (const [index, line] of lines.entries()) {
      const lineNumber = index + 1;
      if (/^\s*```/.test(line)) {
        inFence = !inFence;
        continue;
      }
      if (inFence) continue;

      // Check local markdown links and images: [label](target) / ![alt](target)
      for (const match of line.matchAll(
        /!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g,
      )) {
        const target = match[1];
        if (!target || /^(?:https?:|mailto:|tel:|data:)/i.test(target)) {
          continue;
        }
        const [rawPath = "", fragment] = target.split("#", 2);
        const decodedPath = rawPath ? decodeURIComponent(rawPath) : "";
        const targetPath = !decodedPath
          ? absDoc
          : decodedPath.startsWith("/")
            ? resolve(repoRoot, decodedPath.slice(1))
            : resolve(dirname(absDoc), decodedPath);
        if (!existsSync(targetPath)) {
          errors.push(
            `${docFile}:${lineNumber}: broken local link "${target}"`,
          );
          continue;
        }
        if (
          fragment !== undefined &&
          fragment.length > 0 &&
          targetPath.endsWith(".md")
        ) {
          if (!getSlugs(targetPath).has(fragment.toLowerCase())) {
            errors.push(`${docFile}:${lineNumber}: missing anchor "${target}"`);
          }
        }
      }

      // Check inline code spans for repo-relative paths and globs.
      for (const match of line.matchAll(/`([^`]+)`/g)) {
        const span = match[1];
        if (!span) continue;
        for (const token of span.split(/\s+/)) {
          checkRepoPath(repoRoot, docFile, lineNumber, token, errors);
        }
      }
    }
  }

  return errors;
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const files = args.length > 0 ? args : DEFAULT_DOCS;
  const errors = checkDocsPaths(process.cwd(), files);
  if (errors.length > 0) {
    for (const error of errors) {
      console.error(error);
    }
    process.exit(1);
  }
  console.log(`Docs path check passed (${files.join(", ")}).`);
}
