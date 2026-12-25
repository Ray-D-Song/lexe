import { execute } from "./process.mjs";
import { program, decode, comparison } from "./compare.mjs";

const scenarios = [
  "http-upload",
  "http-unix",
  "http-custom-unix",
  "fetch-redirect",
  "fetch-abort",
  "websocket",
  "tcp-half-close",
  "tcp-pause",
  "tcp-client-blocklist",
  "tcp-server-blocklist",
  "udp-allowed",
  "udp-client-blocklist",
  "udp-server-blocklist",
  "h2-paused",
  "h2-async",
  "h2-slow-fast",
  "h2-cancel",
  "h2-read",
  "h2-late",
  "h2-push",
  "h2-before-connect",
  "h2-late-write",
  "h2-trailers",
  "h2-multiplex",
];
const reference = new Map();

export function cases() {
  return scenarios.flatMap((scenario) =>
    ["client", "server", "both"].map((role) => ({ id: scenario + "/" + role, scenario, role }))
  );
}

export async function run(test, opts) {
  const { scenario, role, id } = test;
  const probe = async (server, client) =>
    decode(
      await execute(process.execPath, [program("peers.mjs"), scenario, server, client], {
        timeout: opts.timeout,
      })
    );
  if (!reference.has(scenario)) reference.set(scenario, probe(process.execPath, process.execPath));
  const node = await reference.get(scenario);
  const actual =
    node.status === "pass"
      ? await probe(
          role === "client" ? process.execPath : opts.lexe,
          role === "server" ? process.execPath : opts.lexe
        )
      : undefined;
  const data = comparison("interop", id, node, actual);
  return { ...data, control: node.value, observed: actual?.value };
}
