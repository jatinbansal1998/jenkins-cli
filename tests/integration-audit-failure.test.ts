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
    await expect(runAuditedCommand(runFailing, failAudit)).rejects.toThrow(
      "CLI exited with code 137",
    );
    await expect(runAuditedCommand(runFailing, failAudit)).rejects.toThrow(
      "synthetic diagnostic",
    );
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
