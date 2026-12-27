import { spawnSync } from "node:child_process";
import { appendFileSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

function workspace(test: (run: (...args: string[]) => string, cwd: string) => void) {
  const cwd = mkdtempSync(join(tmpdir(), "lexe-diagnostics-"));
  try {
    test((...args) => {
      const child = spawnSync(process.execPath, args, { cwd, encoding: "utf8" });
      if (child.status !== 0) throw new Error(child.stderr);
      return child.stdout;
    }, cwd);
  } finally {
    rmSync(cwd, { force: true, recursive: true });
  }
}

it("samples executing functions in a separate log for each isolate", () => {
  workspace((run, cwd) => {
    run(
      "--prof",
      "-e",
      `
      const { Worker } = require("worker_threads");
      function spin() {
        const start = Date.now();
        while (Date.now() - start < 80) {}
      }
      new Worker("(" + spin + ")()", { eval: true });
      spin();
    `
    );
    const logs = readdirSync(cwd).filter((name) => name.endsWith(".log"));
    expect(logs.length).toBe(2);
    const profiles = logs.map((name) => JSON.parse(run("--prof-process", "--preprocess", name)));
    expect(new Set(profiles.map((p) => p.thread)).size).toBe(2);
    for (const profile of profiles) {
      expect(profile.ticks.some((t: { name: string }) => t.name === "spin")).toBe(true);
    }
  });
});

it("restores the matching Lexe bootstrap and rejects modified bytecode before executing JS", () => {
  workspace((run, cwd) => {
    run("--build-snapshot", "node:generate_default_snapshot");
    const args = ["--random_seed=42", "-p", "Math.random()"];
    expect(run("--snapshot-blob=snapshot.blob", ...args)).toBe(run("--no-node-snapshot", ...args));
    appendFileSync(join(cwd, "snapshot.blob"), "x");
    const bad = spawnSync(process.execPath, ["--snapshot-blob=snapshot.blob", "-p", "42"], { cwd, encoding: "utf8" });
    expect(bad.status).not.toBe(0);
    expect(bad.stderr).toContain("does not match");
    expect(bad.stdout).toBe("");
  });
});
