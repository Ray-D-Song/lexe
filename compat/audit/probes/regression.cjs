"use strict";
// Make callback results explicit. Older builds can exit with code zero after
// a failed callback, so the enclosing protocol also requires a JSON result.
const { once } = require("node:events");
const { Worker, MessageChannel } = require("node:worker_threads");

async function cloneList() {
  const { port1, port2 } = new MessageChannel();
  const list = new (require("node:net").BlockList)();
  list.addAddress("127.0.0.1");
  try {
    const next = once(port1, "message");
    port2.postMessage(list);
    const [value] = await next;
    const result = [value !== list, typeof value.check];
    if (typeof value.check === "function") {
      result.push(value.check("127.0.0.1"));
      value.addAddress("127.0.0.2");
      result.push(list.check("127.0.0.2"));
    }
    return result;
  } finally {
    port1.close();
    port2.close();
  }
}

async function flush() {
  const s = require("node:zlib").createDeflate({ level: 0, highWaterMark: 16 });
  let drains = 0;
  s.on("drain", () => drains++);
  s.resume();
  const saturated = !s.write(Buffer.alloc(10240, 120));
  const before = s.writableNeedDrain;
  let after;
  await new Promise((resolve, reject) =>
    s.flush((e) => {
      after = s.writableNeedDrain;
      if (e) reject(e);
      else resolve();
    })
  );
  const end = once(s, "end");
  s.end();
  await end;
  return { saturated, before, after, drains };
}

async function child(mode, args = []) {
  const scripts = {
    "context-console": `
      const vm=require("node:vm");
      const ctx=vm.createContext({});
      parentPort.postMessage(vm.runInContext("typeof console.log",ctx,{breakOnSigint:true}));
    `,
    "execve-guard": `
      try { process.execve(workerData+"/absent-file",["absent-file"],{}); }
      catch(e) { parentPort.postMessage([e.name,e.code]); }
    `,
    "addon-condition": `
      const load=require("node:module").createRequire(workerData+"/index.cjs");
      parentPort.postMessage([process.execArgv.includes("--no-addons"),load("addon-probe")]);
    `,
    "transfer-cancel": `
      const {port1,port2}=new MessageChannel();
      parentPort.postMessage("ready");
      const transfer=(function*(){const start=Date.now();while(Date.now()-start<300){}})();
      port1.postMessage({},{transfer});
      parentPort.postMessage("late");
      port1.close();port2.close();
    `,
  };
  const code = 'const {parentPort,workerData,MessageChannel}=require("node:worker_threads");' + scripts[mode];
  const w = new Worker(code, { eval: true, workerData: process.cwd(), execArgv: args });
  const messages = [];
  w.on("error", (e) => messages.push(["error", e.name, e.code]));
  w.on("message", (v) => {
    messages.push(v);
    if (v === "ready") setTimeout(() => w.terminate(), 15);
  });
  const exit = await new Promise((resolve) => w.once("exit", resolve));
  return { exit, messages };
}

module.exports = async function ({ mode }, check) {
  if (mode === "blocklist") return check(mode, cloneList);
  if (mode === "flush-drain") return check(mode, flush);
  if (mode === "addon-condition") {
    const fs = require("node:fs");
    const dir = "node_modules/addon-probe";
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      dir + "/package.json",
      JSON.stringify({
        name: "addon-probe",
        exports: { "node-addons": "./enabled.cjs", default: "./disabled.cjs" },
      })
    );
    for (const k of ["enabled", "disabled"])
      fs.writeFileSync(dir + "/" + k + ".cjs", "module.exports=" + JSON.stringify(k));
    await check("allowed", () => child(mode));
    return check("disabled", () => child(mode, ["--no-addons"]));
  }
  await check(mode, () => child(mode));
};
