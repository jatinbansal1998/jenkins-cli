import { describe, expect, test } from "bun:test";
import { runAuditedCommand } from "./integration/jenkins/harness";

const executionError = new Error("synthetic spawn failure");
const auditError = new Error("synthetic incomplete audit");
const failAudit = async () => {
  throw auditError;
};
const runFailing = async () => ({
  exitCode: 137,
  stdout: "",
  stderr: "synthetic diagnostic",
});

describe("CLI and audit failure reporting", () => {
  test("preserves the original execution error alongside the audit failure", async () => {
    try {
      await runAuditedCommand(async () => {
        throw executionError;
      }, failAudit);
      throw new Error("Expected invocation to fail");
    } catch (error) {
      expect(error).toBeInstanceOf(AggregateError);
      expect((error as AggregateError).errors).toEqual([
        executionError,
        auditError,
      ]);
      expect((error as Error).cause).toBe(executionError);
    }
  });
  test("preserves nonzero exit diagnostics alongside the audit failure", async () => {
    try {
      await runAuditedCommand(runFailing, failAudit);
      throw new Error("Expected invocation to fail");
    } catch (error) {
      expect(error).toBeInstanceOf(AggregateError);
      const aggregate = error as AggregateError;
      expect(aggregate.errors).toHaveLength(2);
      expect((aggregate.errors[0] as Error).message).toContain(
        "CLI exited with code 137",
      );
      expect((aggregate.errors[0] as Error).message).toContain(
        "synthetic diagnostic",
      );
      expect(aggregate.errors[1]).toBe(auditError);
      expect(aggregate.message).toContain("CLI exited with code 137");
      expect(aggregate.message).toContain("synthetic diagnostic");
    }
  });
  test("returns the invocation result when both command and audit succeed", async () => {
    const result = { exitCode: 0, stdout: "ok\n", stderr: "", output: "ok\n" };
    expect(
      await runAuditedCommand(
        async () => result,
        async () => {},
      ),
    ).toEqual(result);
  });
  test("rethrows the original execution error directly when audit succeeds", async () => {
    await expect(
      runAuditedCommand(
        async () => {
          throw executionError;
        },
        async () => {},
      ),
    ).rejects.toBe(executionError);
  });
  test("fails an otherwise successful invocation when auditing fails", async () => {
    await expect(
      runAuditedCommand(
        async () => ({
          exitCode: 0,
          stdout: "",
          stderr: "synthetic diagnostic",
        }),
        failAudit,
      ),
    ).rejects.toBe(auditError);
  });
});
