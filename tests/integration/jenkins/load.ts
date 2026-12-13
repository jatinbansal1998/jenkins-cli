export type Sample = {
  command: string;
  durationMs: number;
  ok: boolean;
  error?: string;
  cpuTimeMs?: number;
  maxRssBytes?: number;
};

export type SampleSummary = {
  count: number;
  errors: number;
  errorRate: number | null;
  p50Ms: number | null;
  p95Ms: number | null;
  p99Ms: number | null;
  maxMs: number | null;
  cpuP50Ms?: number;
  cpuP95Ms?: number;
  maxRssBytesP50?: number;
  maxRssBytesMax?: number;
};

export type ComparisonRow = {
  name: string;
  unit: "ms" | "us";
  beforeP50: number;
  afterP50: number;
  deltaPct: number;
  speedup: number;
  beforeP95?: number;
  afterP95?: number;
  beforeCpuP50Ms?: number;
  afterCpuP50Ms?: number;
  beforeRssBytesP50?: number;
  afterRssBytesP50?: number;
};

function readIntSetting(
  env: Record<string, string | undefined>,
  name: string,
  fallback: number,
  min: number,
  max: number,
): number {
  const raw = env[name];
  const value = raw === undefined ? fallback : Number(raw);
  if (!Number.isInteger(value) || value < min || value > max) {
    throw new Error(`${name} must be an integer from ${min} to ${max}.`);
  }
  return value;
}

export function loadSettings(env: Record<string, string | undefined>) {
  return {
    concurrency: readIntSetting(env, "JENKINS_LOAD_CONCURRENCY", 4, 1, 32),
    durationSeconds: readIntSetting(env, "JENKINS_LOAD_SECONDS", 30, 1, 600),
    timeoutMs: readIntSetting(
      env,
      "JENKINS_LOAD_TIMEOUT_MS",
      15_000,
      100,
      120_000,
    ),
    p95LimitMs: readIntSetting(env, "JENKINS_LOAD_P95_MS", 5_000, 1, 120_000),
  };
}

export function benchSettings(env: Record<string, string | undefined>) {
  return {
    runs: readIntSetting(env, "JENKINS_BENCH_RUNS", 15, 1, 200),
    warmup: readIntSetting(env, "JENKINS_BENCH_WARMUP", 3, 0, 20),
    timeoutMs: readIntSetting(
      env,
      "JENKINS_BENCH_TIMEOUT_MS",
      30_000,
      100,
      120_000,
    ),
  };
}

function nearestRank(sorted: number[], p: number): number | null {
  if (sorted.length === 0) return null;
  return sorted[Math.max(0, Math.ceil(sorted.length * p) - 1)] ?? null;
}

export function summarizeSamples(samples: Sample[]): SampleSummary {
  const sorted = samples
    .map((sample) => sample.durationMs)
    .toSorted((a, b) => a - b);
  const errors = samples.filter((sample) => !sample.ok).length;
  const cpuSorted = samples
    .map((sample) => sample.cpuTimeMs)
    .filter((value): value is number => value !== undefined)
    .toSorted((a, b) => a - b);
  const rssSorted = samples
    .map((sample) => sample.maxRssBytes)
    .filter((value): value is number => value !== undefined)
    .toSorted((a, b) => a - b);

  return {
    count: samples.length,
    errors,
    errorRate: samples.length ? errors / samples.length : null,
    p50Ms: nearestRank(sorted, 0.5),
    p95Ms: nearestRank(sorted, 0.95),
    p99Ms: nearestRank(sorted, 0.99),
    maxMs: sorted.at(-1) ?? null,
    ...(cpuSorted.length > 0
      ? {
          cpuP50Ms: nearestRank(cpuSorted, 0.5) ?? undefined,
          cpuP95Ms: nearestRank(cpuSorted, 0.95) ?? undefined,
        }
      : {}),
    ...(rssSorted.length > 0
      ? {
          maxRssBytesP50: nearestRank(rssSorted, 0.5) ?? undefined,
          maxRssBytesMax: rssSorted.at(-1),
        }
      : {}),
  };
}

const ISO_TIMESTAMP_RE =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:Z|[+-](\d{2}):(\d{2}))$/;

function isValidIsoTimestamp(value: unknown): value is string {
  if (typeof value !== "string") return false;
  const match = ISO_TIMESTAMP_RE.exec(value);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = Number(match[6]);
  const tzHour = match[7] !== undefined ? Number(match[7]) : 0;
  const tzMinute = match[8] !== undefined ? Number(match[8]) : 0;
  if (
    month < 1 ||
    month > 12 ||
    day < 1 ||
    day > 31 ||
    hour > 23 ||
    minute > 59 ||
    second > 59 ||
    tzHour > 23 ||
    tzMinute > 59
  ) {
    return false;
  }
  // Reject rolled-over impossible calendar dates such as 2026-02-30.
  // Use setUTCFullYear so years 0000-0099 are not shifted to 1900-1999.
  const date = new Date(0);
  date.setUTCFullYear(year, month - 1, day);
  return (
    date.getUTCFullYear() === year &&
    date.getUTCMonth() === month - 1 &&
    date.getUTCDate() === day
  );
}

/**
 * Strips wall-clock fields that legitimately advance between concurrent runs
 * (such as `list`'s `cachedAt` timestamp after a `--refresh`) while still
 * asserting that the field is present and a valid ISO-8601 calendar timestamp.
 */
export function normalizeBaselinePayload(
  command: string,
  payload: unknown,
): unknown {
  if (
    !command.startsWith("list") ||
    typeof payload !== "object" ||
    payload === null
  ) {
    return payload;
  }
  const envelope = payload as Record<string, unknown>;
  const cachedAt = envelope.cachedAt;
  if (!isValidIsoTimestamp(cachedAt)) {
    throw new Error(
      `${command}: expected ISO timestamp in cachedAt, got ${String(cachedAt)}`,
    );
  }
  return {
    ...envelope,
    cachedAt: "<iso-timestamp>",
  };
}

export function loadFailures(
  samples: Sample[],
  commands: string[],
  p95LimitMs: number,
): string[] {
  return commands.flatMap((command) => {
    const summary = summarizeSamples(
      samples.filter((sample) => sample.command === command),
    );
    if (summary.count === 0) return [`${command}: no measured samples`];
    const failures: string[] = [];
    if (summary.errors)
      failures.push(`${command}: ${summary.errors} failed samples`);
    if (summary.p95Ms !== null && summary.p95Ms > p95LimitMs)
      failures.push(
        `${command}: p95 ${summary.p95Ms.toFixed(1)}ms exceeds ${p95LimitMs}ms`,
      );
    return failures;
  });
}

type MicroBenchEntry = {
  name: string;
  p50Us: number;
  p95Us?: number;
};

type ReportInput =
  | {
      kind: "rust-microbench";
      benchmarks: MicroBenchEntry[];
    }
  | {
      byCommand: Record<string, SampleSummary>;
      commandsPerSecond?: number;
    };

export function compareReports(
  before: ReportInput,
  after: ReportInput,
): ComparisonRow[] {
  if ("benchmarks" in before && "benchmarks" in after) {
    const afterByName = new Map(after.benchmarks.map((b) => [b.name, b]));
    const rows: ComparisonRow[] = [];
    for (const prev of before.benchmarks) {
      const next = afterByName.get(prev.name);
      if (!next || prev.p50Us <= 0 || next.p50Us <= 0) continue;
      rows.push({
        name: prev.name,
        unit: "us",
        beforeP50: prev.p50Us,
        afterP50: next.p50Us,
        deltaPct: ((next.p50Us - prev.p50Us) / prev.p50Us) * 100,
        speedup: prev.p50Us / next.p50Us,
        beforeP95: prev.p95Us,
        afterP95: next.p95Us,
      });
    }
    return rows;
  }

  if ("byCommand" in before && "byCommand" in after) {
    const rows: ComparisonRow[] = [];
    for (const [name, prev] of Object.entries(before.byCommand)) {
      const next = after.byCommand[name];
      if (
        !next ||
        prev.p50Ms === null ||
        next.p50Ms === null ||
        prev.p50Ms <= 0 ||
        next.p50Ms <= 0
      ) {
        continue;
      }
      rows.push({
        name,
        unit: "ms",
        beforeP50: prev.p50Ms,
        afterP50: next.p50Ms,
        deltaPct: ((next.p50Ms - prev.p50Ms) / prev.p50Ms) * 100,
        speedup: prev.p50Ms / next.p50Ms,
        beforeP95: prev.p95Ms ?? undefined,
        afterP95: next.p95Ms ?? undefined,
        beforeCpuP50Ms: prev.cpuP50Ms,
        afterCpuP50Ms: next.cpuP50Ms,
        beforeRssBytesP50: prev.maxRssBytesP50,
        afterRssBytesP50: next.maxRssBytesP50,
      });
    }
    return rows;
  }

  throw new Error(
    "Reports must have matching schemas (both rust-microbench or both byCommand).",
  );
}

export function formatComparisonMarkdown(rows: ComparisonRow[]): string {
  if (rows.length === 0) return "(no matching benchmarks)";
  const hasCpu = rows.some(
    (r) => r.beforeCpuP50Ms !== undefined && r.afterCpuP50Ms !== undefined,
  );
  const unitLabel = rows[0]!.unit === "us" ? "µs" : "ms";
  const header = hasCpu
    ? `| Benchmark | Before p50 (${unitLabel}) | After p50 (${unitLabel}) | Delta | Speedup | CPU p50 (ms) |`
    : `| Benchmark | Before p50 (${unitLabel}) | After p50 (${unitLabel}) | Delta | Speedup |`;
  const sep = hasCpu
    ? "| --- | ---: | ---: | ---: | ---: | ---: |"
    : "| --- | ---: | ---: | ---: | ---: |";
  const lines = [header, sep];
  for (const row of rows) {
    const sign = row.deltaPct >= 0 ? "+" : "";
    const base = `| ${row.name} | ${row.beforeP50.toFixed(2)} | ${row.afterP50.toFixed(2)} | ${sign}${row.deltaPct.toFixed(1)}% | ${row.speedup.toFixed(2)}x |`;
    if (hasCpu) {
      const cpuCell =
        row.beforeCpuP50Ms !== undefined && row.afterCpuP50Ms !== undefined
          ? `${row.beforeCpuP50Ms.toFixed(2)} → ${row.afterCpuP50Ms.toFixed(2)}`
          : "—";
      lines.push(`${base} ${cpuCell} |`);
    } else {
      lines.push(base);
    }
  }
  return lines.join("\n");
}
