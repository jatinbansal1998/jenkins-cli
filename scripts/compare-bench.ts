import {
  compareReports,
  formatComparisonMarkdown,
} from "../tests/integration/jenkins/load";

const [beforePath, afterPath] = process.argv.slice(2);
if (!beforePath || !afterPath) {
  console.error(
    "Usage: bun scripts/compare-bench.ts <before.json> <after.json>",
  );
  process.exit(1);
}

const before = await Bun.file(beforePath).json();
const after = await Bun.file(afterPath).json();

const rows = compareReports(before, after);
console.log(formatComparisonMarkdown(rows));

if (
  typeof before.commandsPerSecond === "number" &&
  typeof after.commandsPerSecond === "number" &&
  before.commandsPerSecond > 0
) {
  const delta =
    ((after.commandsPerSecond - before.commandsPerSecond) /
      before.commandsPerSecond) *
    100;
  const sign = delta >= 0 ? "+" : "";
  console.log(
    `\nThroughput: ${before.commandsPerSecond.toFixed(1)} → ${after.commandsPerSecond.toFixed(1)} cmd/s (${sign}${delta.toFixed(1)}%, ${(after.commandsPerSecond / before.commandsPerSecond).toFixed(2)}x)`,
  );
}
