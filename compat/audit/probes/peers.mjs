// The outer runner puts both peers in a single private process group.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
const [scenario, serverExe, clientExe, suite] = process.argv.slice(2);
const safety = suite === "safety";
const file = fileURLToPath(new URL(safety ? "../safety/peer.cjs" : "peer.cjs", import.meta.url));
const observations = {};
function launch(role, exe, address = "") {
  const p = spawn(exe, [file, scenario, role, address], { stdio: ["ignore", "pipe", "pipe"] });
  let err = "";
  p.stderr.on("data", (d) => {
    if (err.length < 2000) err += d;
  });
  const rl = createInterface({ input: p.stdout });
  const result = new Promise((resolve, reject) => {
    p.on("error", reject);
    p.on("close", (code, signal) => {
      observations[role + ".exit"] = signal || code;
      if (err && (signal || code)) observations[role + ".stderr"] = err.slice(0, 2000);
      resolve();
    });
  });
  const ready = new Promise((resolve) => {
    rl.on("line", (s) => {
      if (s.startsWith("@port ")) resolve(s.slice(6));
      if (s.startsWith("@obs ")) {
        const [k, v] = JSON.parse(s.slice(5));
        const key = role + "." + k;
        if (Object.hasOwn(observations, key)) observations[key + ".duplicate"] = true;
        else observations[key] = v;
      }
    });
    p.on("close", () => resolve(null));
  });
  return { p, result, ready };
}
const server = launch("server", serverExe);
const port = await server.ready;
if (port) {
  const client = launch("client", clientExe, port);
  await client.result;
  if (server.p.exitCode === null && (!safety || observations["client.exit"] !== 0)) server.p.kill("SIGTERM");
}
await server.result;
if (
  serverExe === process.execPath &&
  clientExe === process.execPath &&
  (observations["client.exit"] !== 0 ||
    observations["server.exit"] !== 0 ||
    !observations["client.done"] ||
    (scenario === "udp-allowed" && (observations["server.requests"] !== 1 || !observations["client.ack"])) ||
    (scenario.endsWith("-blocklist") &&
      (observations["server.requests"] !== 0 || !observations[scenario.split("-")[1] + ".match"])))
) {
  throw Error("Invalid Node control " + JSON.stringify(observations));
}
console.log("@@audit " + JSON.stringify(observations));
