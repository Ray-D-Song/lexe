import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { spawnCapture } from "./test-utils";

it("traces balanced environment phases for real timers, immediates and shutdown", async () => {
  const dir = mkdtempSync(join(tmpdir(), "lexe-trace-env-"));
  try {
    const file = join(dir, "events.json");
    const result = await spawnCapture(process.execPath, [
      "--trace-event-categories=node.environment", "--trace-event-file-pattern", file,
      "-e", "setTimeout(() => {}, 2); setImmediate(() => {});",
    ]);
    assert.equal(result.code, 0, result.stderr);
    const events = JSON.parse(readFileSync(file, "utf8")).traceEvents
      .filter(e => e.cat.split(",").includes("node.environment"));
    const names = new Set<string>();
    const pending = new Map();
    for (const event of events) {
      names.add(event.name);
      if (event.ph === "b") pending.set(event.id, event.name);
      else {
        assert.equal(event.ph, "e");
        assert.equal(pending.get(event.id), event.name);
        pending.delete(event.id);
      }
    }
    assert.equal(pending.size, 0);
    assert.deepEqual(names, new Set(["Environment", "RunAndClearNativeImmediates", "CheckImmediate",
      "RunTimers", "BeforeExit", "RunCleanup", "AtExit"]));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("shares trace categories across owners and closes the stream at explicit exit", async () => {
  const dir = mkdtempSync(join(tmpdir(), "lexe-trace-"));
  try {
    const file = join(dir, "events.1.json");
    const result = await spawnCapture(process.execPath, [
      "--trace-event-file-pattern", join(dir, "events.${rotation}.json"), "-e", `
        const assert = require("node:assert/strict");
        const api = require("node:trace_events");
        const a = api.createTracing({ categories: ["node.console", "node.module_timer"] });
        const b = api.createTracing({ categories: ["node.console"] });
        assert.throws(() => api.createTracing({ categories: [] }), { code: "ERR_TRACE_EVENTS_CATEGORY_REQUIRED" });
        assert.equal(api.getEnabledCategories(), undefined);
        // The trace metadata comes from startup state, even after mutation.
        Object.defineProperty(process.versions, "toJSON", { value() { throw new Error("private"); } });
        a.enable(); a.enable(); b.enable();
        require("node:url");
        a.disable(); a.disable();
        assert.equal(api.getEnabledCategories(), "node.console");
        console.count('counter"1');
        console.countReset('counter"1');
        b.disable();
        console.count('disabled');
        assert.equal(api.getEnabledCategories(), undefined);
        process.exit(0);
      `,
    ]);
    assert.equal(result.code, 0, result.stderr);
    const events = JSON.parse(readFileSync(file, "utf8")).traceEvents;
    const metadata = events.find((e) => e.cat === "__metadata" && e.name === "node").args.process;
    assert.equal(metadata.versions.quickjs, process.versions.quickjs);
    assert.equal(metadata.release.name, process.release.name);
    const loaded = events.filter((e) => e.name === "require('node:url')");
    assert.deepEqual(loaded.map((e) => e.ph), ["b", "e"]);
    assert.equal(loaded[0].id, loaded[1].id);
    const counters = events.filter((e) => e.cat === "node,node.console");
    assert.deepEqual(counters.map((e) => [e.name, e.args.data]), [['count::counter"1', 1], ['count::counter"1', 0]]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("records worker file operations without including file contents", async () => {
  const dir = mkdtempSync(join(tmpdir(), "lexe-worker-trace-"));
  try {
    const path = join(dir, "data.txt");
    const trace = join(dir, "events.json");
    const result = await spawnCapture(process.execPath, [
      "--trace-event-categories=node.fs.sync",
      "--trace-event-file-pattern", trace, "-e", `
        const { Worker } = require("node:worker_threads");
        new Worker('require("node:fs").writeFileSync(require("node:worker_threads").workerData, "private text")',
          { eval: true, workerData: ${JSON.stringify(path)} });
      `,
    ]);
    assert.equal(result.code, 0, result.stderr);
    assert.equal(readFileSync(path, "utf8"), "private text");
    const text = readFileSync(trace, "utf8");
    assert.ok(!text.includes("private text"));
    const events = JSON.parse(text).traceEvents;
    const main = events.find((e) => e.name === "thread_name" && e.args.name === "JavaScriptMainThread");
    const writes = events.filter((e) => e.name === "fs.sync.write");
    assert.deepEqual(writes.map((e) => e.ph), ["b", "e"]);
    assert.notEqual(writes[0].tid, main.tid);
    assert.equal(writes[0].id, writes[1].id);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
