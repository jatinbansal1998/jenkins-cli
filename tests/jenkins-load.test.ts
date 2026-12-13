import { describe, expect, test } from "bun:test";
import {
  benchSettings,
  compareReports,
  formatComparisonMarkdown,
  loadFailures,
  loadSettings,
  normalizeBaselinePayload,
  summarizeSamples,
} from "./integration/jenkins/load";

describe("Jenkins load measurement", () => {
  test("uses nearest-rank percentiles and includes failed requests", () => {
    const samples = Array.from({ length: 100 }, (_, index) => ({
      command: "nodes",
      durationMs: index + 1,
      ok: index !== 99,
    }));
    expect(summarizeSamples(samples)).toEqual({
      count: 100,
      errors: 1,
      errorRate: 0.01,
      p50Ms: 50,
      p95Ms: 95,
      p99Ms: 99,
      maxMs: 100,
    });
    expect(loadFailures(samples, ["nodes", "queue"], 94)).toEqual([
      "nodes: 1 failed samples",
      "nodes: p95 95.0ms exceeds 94ms",
      "queue: no measured samples",
    ]);
    expect(
      loadFailures(
        samples.map((sample) => ({ ...sample, ok: true })),
        ["nodes"],
        95,
      ),
    ).toEqual([]);
    expect(summarizeSamples([])).toMatchObject({
      count: 0,
      errorRate: null,
      p95Ms: null,
    });
  });

  test("summarizes CPU time and RSS percentiles when present", () => {
    const summary = summarizeSamples([
      {
        command: "status",
        durationMs: 10,
        ok: true,
        cpuTimeMs: 2,
        maxRssBytes: 10_000_000,
      },
      {
        command: "status",
        durationMs: 20,
        ok: true,
        cpuTimeMs: 4,
        maxRssBytes: 12_000_000,
      },
      {
        command: "status",
        durationMs: 30,
        ok: true,
        cpuTimeMs: 6,
        maxRssBytes: 14_000_000,
      },
    ]);
    expect(summary).toMatchObject({
      p50Ms: 20,
      cpuP50Ms: 4,
      cpuP95Ms: 6,
      maxRssBytesP50: 12_000_000,
      maxRssBytesMax: 14_000_000,
    });
  });

  test("normalizes list cachedAt timestamps while rejecting invalid ones", () => {
    const normalized = normalizeBaselinePayload("list-refresh", {
      ok: true,
      command: "list",
      cachedAt: "2026-08-01T12:00:00.123Z",
      data: [{ name: "cli-network" }],
    });
    expect(normalized).toEqual({
      ok: true,
      command: "list",
      cachedAt: "<iso-timestamp>",
      data: [{ name: "cli-network" }],
    });
    for (const invalid of [
      "not-a-timestamp",
      "2026-02-30T12:00:00.000Z",
      "August 1, 2026",
    ]) {
      expect(() =>
        normalizeBaselinePayload("list-cached", {
          ok: true,
          command: "list",
          cachedAt: invalid,
          data: [],
        }),
      ).toThrow(/cachedAt/);
    }
    const nonList = { ok: true, cachedAt: "keep-me" };
    expect(normalizeBaselinePayload("status", nonList)).toBe(nonList);
  });

  test("compares before/after benchmark and micro-benchmark reports", () => {
    const rows = compareReports(
      {
        byCommand: {
          "list-cached": {
            count: 10,
            errors: 0,
            errorRate: 0,
            p50Ms: 4.0,
            p95Ms: 5.0,
            p99Ms: 5.0,
            maxMs: 5.0,
            cpuP50Ms: 3.0,
          },
        },
      },
      {
        byCommand: {
          "list-cached": {
            count: 10,
            errors: 0,
            errorRate: 0,
            p50Ms: 1.0,
            p95Ms: 1.5,
            p99Ms: 1.5,
            maxMs: 1.5,
            cpuP50Ms: 0.75,
          },
        },
      },
    );
    expect(rows).toEqual([
      {
        name: "list-cached",
        unit: "ms",
        beforeP50: 4.0,
        afterP50: 1.0,
        deltaPct: -75,
        speedup: 4,
        beforeP95: 5.0,
        afterP95: 1.5,
        beforeCpuP50Ms: 3.0,
        afterCpuP50Ms: 0.75,
        beforeRssBytesP50: undefined,
        afterRssBytesP50: undefined,
      },
    ]);
    expect(formatComparisonMarkdown(rows)).toContain("4.00x");

    const microRows = compareReports(
      {
        kind: "rust-microbench",
        benchmarks: [{ name: "log_filter_since_40k", p50Us: 20_000 }],
      },
      {
        kind: "rust-microbench",
        benchmarks: [{ name: "log_filter_since_40k", p50Us: 2_000 }],
      },
    );
    expect(microRows[0]?.speedup).toBe(10);
    expect(formatComparisonMarkdown(microRows)).toContain("µs");
  });

  test("rejects invalid or unbounded workload and bench settings", () => {
    expect(loadSettings({})).toEqual({
      concurrency: 4,
      durationSeconds: 30,
      timeoutMs: 15_000,
      p95LimitMs: 5_000,
    });
    expect(benchSettings({})).toEqual({
      runs: 15,
      warmup: 3,
      timeoutMs: 30_000,
    });
    for (const value of ["", "0", "-1", "33", "1.5", "NaN", "Infinity"]) {
      expect(() => loadSettings({ JENKINS_LOAD_CONCURRENCY: value })).toThrow();
    }
    expect(() => loadSettings({ JENKINS_LOAD_SECONDS: "601" })).toThrow();
    expect(() => loadSettings({ JENKINS_LOAD_TIMEOUT_MS: "99" })).toThrow();
    expect(() => loadSettings({ JENKINS_LOAD_P95_MS: "0" })).toThrow();
    expect(() => benchSettings({ JENKINS_BENCH_RUNS: "0" })).toThrow();
    expect(() => benchSettings({ JENKINS_BENCH_WARMUP: "-1" })).toThrow();
  });
});
