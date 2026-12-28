import cluster, {
  SCHED_NONE,
  SCHED_RR,
  Worker,
  disconnect,
  fork,
  isMaster,
  isPrimary,
  isWorker,
  schedulingPolicy,
  settings,
  setupMaster,
  setupPrimary,
  workers,
} from "node:cluster";
import fs from "node:fs";
import Module from "node:module";
import net from "node:net";
import os from "node:os";
import path from "node:path";

describe("node:cluster parity", () => {
  it("exports all Node.js cluster top-level members in both ESM and CJS", () => {
    const cjs = require("node:cluster");
    const legacy = require("cluster");
    expect(cjs).toBe(legacy);
    expect(cluster).toBe(cjs);
    expect(isPrimary).toBe(true);
    expect(Object.hasOwn(cjs, "worker")).toBe(false);
    expect(isMaster).toBe(true);
    expect(isWorker).toBe(false);
    expect(SCHED_NONE).toBe(1);
    expect(SCHED_RR).toBe(2);
    expect([SCHED_NONE, SCHED_RR]).toContain(schedulingPolicy);
    expect(Worker).toBe(cjs.Worker);
    expect(workers).toBe(cjs.workers);
    expect(settings).toBe(cjs.settings);
    expect(setupPrimary).toBe(setupMaster);
    expect(setupPrimary).toBe(cjs.setupPrimary);
    expect(fork).toBe(cjs.fork);
    expect(disconnect).toBe(cjs.disconnect);
    expect(Module.builtinModules).toContain("cluster");
  });

  it("updates cluster.settings and emits setup on the next tick after setupPrimary()", async () => {
    const tmpExec = path.join(os.tmpdir(), "lexe-cluster-dummy.mjs");
    let seenSetup: Record<string, unknown> | null = null;
    cluster.once("setup", (s: Record<string, unknown>) => {
      seenSetup = s;
    });
    setupPrimary({ exec: tmpExec, silent: true, args: ["--flag"] });
    expect(seenSetup).toBeNull();
    await new Promise<void>(resolve => process.nextTick(resolve));
    expect(seenSetup).toEqual(settings);
    expect(settings.exec).toBe(path.resolve(tmpExec));
    expect(settings.silent).toBe(true);
    expect(settings.args).toEqual(["--flag"]);
  });

  if (process.platform !== "win32") {
    it("allocates worker inspector ports without mutating shared execArgv", async () => {
      const { spawnCapture } = await import("./test-utils");
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-cluster-debug-"));
      try {
        const script = path.join(dir, "worker.cjs");
        fs.writeFileSync(script, `
          const assert = require("node:assert/strict");
          const cluster = require("node:cluster");
          if (cluster.isWorker) {
            assert.equal(require("node:inspector").url(), undefined);
            process.send(process.debugPort, () => process.exit(0));
          } else {
            const execArgv = ["--inspect-port=0"];
            cluster.setupPrimary({ execArgv });
            function check(port) {
              const worker = cluster.fork();
              worker.once("message", p => assert.equal(p, port));
              worker.once("exit", code => assert.equal(code, 0));
              assert.ok(worker.process.spawnargs.includes("--inspect-port=" + port));
            }
            check(65535);
            check(1024);
            cluster.setupPrimary({ inspectPort: () => 9876 });
            check(9876);
            cluster.setupPrimary({ inspectPort: null });
            assert.throws(() => cluster.fork(), { code: "ERR_SOCKET_BAD_PORT" });
            assert.deepEqual(execArgv, ["--inspect-port=0"]);
          }
        `);
        const child = await spawnCapture(process.execPath, ["--inspect-port=65534", script]);
        expect(child).toEqual({ code: 0, stdout: "", stderr: "" });
      } finally {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    it("forks worker processes with IPC messaging, worker lifecycle events, and shared TCP port", async () => {
      const workerFile = path.join(
        os.tmpdir(),
        `lexe-cluster-worker-${Date.now()}-${Math.random()}.mjs`
      );
      fs.writeFileSync(
        workerFile,
        `
import cluster, { worker } from "node:cluster";
import net from "node:net";

if (!cluster.isWorker || !worker || worker !== cluster.worker || "fork" in cluster || "NODE_UNIQUE_ID" in process.env) {
  throw new Error("expected worker context");
}

const server = net.createServer((sock) => {
  sock.end("worker:" + cluster.worker.id);
});

server.listen(0, "127.0.0.1", () => {
  process.send({ type: "ready", id: cluster.worker.id, pid: process.pid });
});

process.on("message", (msg) => {
  if (msg === "shutdown") {
    server.close(() => {
      cluster.worker.disconnect();
    });
  }
});
`,
        "utf8"
      );

      try {
        setupPrimary({ exec: workerFile, silent: false });

        const ports: number[] = [];
        const onlineIds: number[] = [];
        const readyPromises: Promise<number>[] = [];
        const exits: Promise<number | null>[] = [];

        const spawnWorker = () => {
          const w = fork();
          w.once("listening", address => ports.push(address.port));
          readyPromises.push(
            new Promise((resolve, reject) => {
              w.once("online", () => onlineIds.push(w.id));
              w.on("message", (msg: any) => {
                if (msg?.type === "ready") {
                  resolve(msg.id);
                }
              });
              w.once("error", reject);
            })
          );
          exits.push(new Promise(resolve => w.once("exit", resolve)));
          return w;
        };

        const w1 = spawnWorker();
        const w2 = spawnWorker();
        const readyIds = await Promise.all(readyPromises);

        const freePort = ports[0];
        expect(freePort).toBeGreaterThan(0);
        expect(ports).toEqual([freePort, freePort]);
        expect(readyIds.sort()).toEqual([w1.id, w2.id].sort());
        expect(onlineIds.sort()).toEqual([w1.id, w2.id].sort());
        expect(Object.keys(workers).length).toBe(2);
        expect(w1.isConnected()).toBe(true);
        expect(w1.isDead()).toBe(false);

        const connect = () => new Promise<string>((resolve, reject) => {
          const client = net.connect(freePort, "127.0.0.1");
          const chunks: Buffer[] = [];
          client.on("data", (c) => chunks.push(c));
          client.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
          client.on("error", reject);
        });
        const responses = [await connect(), await connect()];
        expect(responses.sort()).toEqual([`worker:${w1.id}`, `worker:${w2.id}`].sort());

        w1.send("shutdown");
        w2.send("shutdown");

        expect(await Promise.all(exits)).toEqual([0, 0]);

        expect(Object.keys(workers).length).toBe(0);
        expect(w1.isDead()).toBe(true);
      } finally {
        try {
          fs.unlinkSync(workerFile);
        } catch {}
      }
    });
  }
});
