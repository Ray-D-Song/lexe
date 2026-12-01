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

  it("updates cluster.settings and emits setup in setupPrimary()", () => {
    const tmpExec = path.join(os.tmpdir(), "lexe-cluster-dummy.mjs");
    let seenSetup: Record<string, unknown> | null = null;
    cluster.once("setup", (s: Record<string, unknown>) => {
      seenSetup = s;
    });
    setupPrimary({ exec: tmpExec, silent: true, args: ["--flag"] });
    expect(seenSetup).not.toBeNull();
    expect(settings.exec).toBe(path.resolve(tmpExec));
    expect(settings.silent).toBe(true);
    expect(settings.args).toEqual(["--flag"]);
  });

  if (process.platform !== "win32") {
    it("forks worker processes with IPC messaging, worker lifecycle events, and shared TCP port", async () => {
      const workerFile = path.join(
        os.tmpdir(),
        `lexe-cluster-worker-${Date.now()}-${Math.random()}.mjs`
      );
      const freePort = await new Promise<number>((resolve, reject) => {
        const probe = net.createServer();
        probe.listen(0, "127.0.0.1", () => {
          const addr = probe.address() as { port: number };
          probe.close((err) => (err ? reject(err) : resolve(addr.port)));
        });
      });

      fs.writeFileSync(
        workerFile,
        `
import cluster from "node:cluster";
import net from "node:net";

if (!cluster.isWorker || !cluster.worker) {
  throw new Error("expected worker context");
}

const port = Number(process.env.TEST_CLUSTER_PORT);
const server = net.createServer((sock) => {
  sock.end("worker:" + cluster.worker.id);
});

server.listen(port, "127.0.0.1", () => {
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

        const onlineIds: number[] = [];
        const readyPromises: Promise<number>[] = [];
        const exitIds: Array<{ id: number; code: number | null }> = [];

        const spawnWorker = () => {
          const w = fork({ TEST_CLUSTER_PORT: String(freePort) });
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
          w.once("exit", (code) => {
            exitIds.push({ id: w.id, code });
          });
          return w;
        };

        const w1 = spawnWorker();
        const w2 = spawnWorker();
        const readyIds = await Promise.all(readyPromises);

        expect(readyIds.sort()).toEqual([w1.id, w2.id].sort());
        expect(onlineIds.sort()).toEqual([w1.id, w2.id].sort());
        expect(Object.keys(workers).length).toBe(2);
        expect(w1.isConnected()).toBe(true);
        expect(w1.isDead()).toBe(false);

        const response = await new Promise<string>((resolve, reject) => {
          const client = net.connect(freePort, "127.0.0.1");
          const chunks: Buffer[] = [];
          client.on("data", (c) => chunks.push(c));
          client.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
          client.on("error", reject);
        });
        expect(response === `worker:${w1.id}` || response === `worker:${w2.id}`).toBe(true);

        w1.send("shutdown");
        w2.send("shutdown");

        await new Promise<void>((resolve) => {
          const check = () => {
            if (exitIds.length === 2) return resolve();
            setTimeout(check, 20);
          };
          check();
        });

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
