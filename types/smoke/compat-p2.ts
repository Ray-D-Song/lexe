/// <reference path="../index.d.ts" />

import assert from "node:assert/strict";
import dns from "node:dns";
import { once } from "node:events";
import http from "node:http";
import { Blob, File } from "node:buffer";
import { X509Certificate, createPrivateKey } from "node:crypto";
import http2, { type ServerHttp2Stream } from "node:http2";
import { enableCompileCache, stripTypeScriptTypes } from "node:module";
import hooks, { PerformanceObserver, createHistogram } from "node:perf_hooks";
import { GCProfiler, queryObjects, startupSnapshot, serialize, deserialize } from "node:v8";
import { config, features } from "node:process";
import { createReadStream, createWriteStream, readdir, readdirSync, statSync } from "node:fs";
import fsp, { stat } from "node:fs/promises";
import { WriteStream } from "node:tty";
import { Socket } from "node:net";
import { createInterface } from "node:readline/promises";
import { Readable, duplexPair, pipeline } from "node:stream";
import { createServer, getCACertificates, SecureContext, TLSSocket } from "node:tls";
import { URL } from "node:url";
import threads, { MessageChannel, Worker } from "node:worker_threads";

const channel = new MessageChannel();
const evt = new MessageEvent("message", { data: 1, ports: [channel.port1] });
const copy: MessageEvent<string> = evt.initMessageEvent("copy", false, true, "value");
copy.initEvent("reset");
const dispatched: boolean = new EventTarget().dispatchEvent(new CustomEvent("input", { detail: copy.data }));
const worker = new Worker(new URL("file:///worker.mjs"), { env: threads.SHARE_ENV });
worker.postMessage(dispatched, [channel.port2]);
const input: Readable = new Socket();
const answer: Promise<string> = createInterface(input).question("name?");
const file: File = new File([new Blob([Buffer.from("test")])], "name.txt");
declare const socket: TLSSocket;
socket.setSession(Buffer.from("test"));
socket.enableTrace();
const secure: SecureContext = SecureContext();
secure.context.setOptions(0);
socket.setKeyCert(new SecureContext(undefined, 0, "TLSv1.2"));
createServer({ SNICallback(_name, done) { done(null, secure); } });
const certs: readonly string[] = getCACertificates("bundled");
const output: Socket = new WriteStream(1);
output.cork();
output.write("c3a9", "hex");
output.uncork();
const sent: number = output.bytesWritten;
const size: bigint = statSync(".", { bigint: true }).size;
const ns: Promise<bigint> = stat(".", { bigint: true }).then(entry => entry.mtimeNs);
void [certs, sent, size, ns];
declare const handle: fsp.FileHandle;
createReadStream(undefined, { fd: handle, start: 0, autoClose: false }).bytesRead satisfies number;
createWriteStream("./log", { flush: true }).bytesWritten satisfies number;
handle.createWriteStream({ autoClose: false }).close();
handle.createReadStream({ encoding: "utf8" }).resume();
// @ts-expect-error A FileHandle already has a file system provider.
createWriteStream("./log", { fd: handle, fs: {} });
// @ts-expect-error Buffer is only an encoding option for reads.
createWriteStream("./log", { encoding: "buffer" });
const parentBytes = Buffer.from("./");
readdirSync(parentBytes, { withFileTypes: true })[0].parentPath satisfies Buffer;
readdirSync(".", "buffer")[0] satisfies Buffer;
readdirSync(parentBytes)[0] satisfies string;
readdir(new URL("file:///tmp"), { encoding: "buffer", withFileTypes: true }, (err, entries) => {
  assert.ifError(err);
  entries[0].parentPath satisfies string;
  entries[0].name satisfies Buffer;
});
fsp.readdir(new Uint8Array(), { withFileTypes: true }).then(entries => {
  entries[0].parentPath satisfies Uint8Array;
  entries[0].name satisfies string;
});
fsp.opendir(parentBytes, { encoding: "buffer" }).then(async dir => {
  dir.path satisfies Buffer;
  for await (const entry of dir) entry.name satisfies Buffer;
});
// @ts-expect-error With the default encoding a directory name is a string.
readdirSync(parentBytes)[0] satisfies Buffer;
const cert: X509Certificate | undefined = socket.getPeerX509Certificate();
cert?.checkHost("example.org", { wildcards: false });
cert?.checkPrivateKey(createPrivateKey("key"));
void [answer, file];

config.variables.node_use_amaro satisfies boolean;
process.config.variables.node_module_version satisfies number;
features.typescript satisfies false | "strip" | "transform";
process.features.require_module satisfies boolean;
process.versions.quickjs satisfies string;

enableCompileCache().directory satisfies string | undefined;
stripTypeScriptTypes("enum E { A }", { mode: "transform", sourceMap: true }) satisfies string;
// @ts-expect-error Only transform mode produces source maps.
stripTypeScriptTypes("const n = 1", { mode: "strip", sourceMap: true });
const histogram = createHistogram({ figures: 3 });
histogram.record(42n);
histogram.percentileBigInt(50) satisfies bigint;
const observed = new PerformanceObserver((entries, observer) => {
  entries.getEntriesByType("measure")[0].duration satisfies number;
  observer.disconnect();
});
observed.observe({ type: "measure", buffered: true });
performance.mark("start", { detail: { id: 1 } }).detail.id satisfies number;
performance.markResourceTiming({ name: "/app.js", initiatorType: "script" }).entryType satisfies "resource";
// @ts-expect-error An observer needs type or entryTypes.
observed.observe({});
hooks.performance.measure("duration", { start: "start" }).entryType satisfies "measure";
hooks.performance.timerify((x: number) => x, { histogram })(2) satisfies number;
performance.toJSON().nodeTiming.bootstrapComplete satisfies number;
const profiler = new GCProfiler();
profiler.start();
profiler.stop()?.statistics[0].beforeGC.heapStatistics.usedHeapSize satisfies number | undefined;
startupSnapshot.addDeserializeCallback(data => data.value.toFixed(), { value: 1 });
queryObjects(Worker) satisfies number;
queryObjects(Worker, { format: "summary" }) satisfies string[];
deserialize(serialize({ value: 1 }));

const pair = duplexPair();
once(pair[0], "end") satisfies Promise<unknown[]>;
const length = Buffer.alloc(3);
length.writeUIntBE(17, 0, 3);
length.readUIntBE(0, 3) satisfies number;
process.nextTick(() => pair[0].end(length));
http.get("http://localhost", res => res.resume());
dns.promises.lookup("localhost").then(address => address.family);
structuredClone(histogram).record(7);
const session = http2.connect("https://example.com");
session.settings({ maxConcurrentStreams: 2 }, (err, settings, elapsed) => {
  assert.ifError(err);
  settings.maxConcurrentStreams?.toFixed();
  elapsed.toFixed();
});
const pending: http2.ClientHttp2Stream = session.request({
  ":path": "/",
  [http2.sensitiveHeaders]: ["authorization"],
});
pending.on("response", headers => headers[":status"]?.toFixed());
pending.resume();
pending.end();
session.close();
const server = http2.createServer({ settings: { enableConnectProtocol: true } });
server.on("session", s => s.settings({ initialWindowSize: 2048 }));
server.on("request", (req, res) => {
  res.appendHeader("x-test", "echo");
  pipeline(req, res, error => { if (error) res.destroy(error); });
});
server.emit("connection", pair[1]);
server.listenerCount("stream") satisfies number;
server.on("stream", (stream, headers) => {
  const s: ServerHttp2Stream = stream;
  s.respond({ ":status": http2.constants.HTTP_STATUS_OK });
  s.end(headers[":path"]);
});
http2.performServerHandshake(socket).on("stream", stream => stream.respond());
http2.createSecureServer({ key: "key", cert: "certificate" }, (req, res) => {
  res.writeHead(200).end(req.url);
});
// @ts-expect-error An HTTP/2 setting requires a numeric window size.
session.settings({ initialWindowSize: "2048" });
