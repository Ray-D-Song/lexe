// Launched in separate processes by probes/peers.mjs. One side always runs Node.
"use strict";
const fs = require("node:fs");
const net = require("node:net");
const http = require("node:http");
const h2 = require("node:http2");
const tls = require("node:tls");
const { Stream, Readable } = require("node:stream");
const [id, role, port] = process.argv.slice(2);
const [group, mode, option, size] = id.split("/");
const host = "127.0.0.1";
const address = { host, port: Number(port) };
const obs = (key, value) => console.log("@obs " + JSON.stringify([key, value]));
const announce = (server) => server.listen(0, host, () => console.log("@port " + server.address().port));
const read = (file) => fs.readFileSync(file, "utf8");
const identity = () => ({
  key: read("localhost.key"),
  cert: read("localhost.crt") + read("intermediate.crt"),
});

function collect(stream, key, cb) {
  const data = [];
  stream.on("data", (b) => data.push(b));
  stream.on("end", () => {
    const got = Buffer.concat(data);
    obs(key, { length: got.length, exact: got.equals(payload) });
    cb?.();
  });
}

const enc = group === "net.bytes" ? option : group === "h2.bytes" ? size : null;
const payload = enc
  ? enc === "utf8"
    ? Buffer.from("é中A")
    : Buffer.from([65, 0, 255, 128, 66])
  : group.startsWith("http.")
    ? Buffer.from("ABC")
    : Buffer.alloc(Number(size || option) || 0);
if (group === "h2.upload" || group === "h2.download")
  for (let i = 0; i < payload.length; i++) payload[i] = i % 251;

function send(stream, method) {
  const args = enc === "bytes" ? [payload] : [payload.toString(enc), enc];
  if (method === "write") {
    stream.write(...args);
    stream.end();
  } else stream.end(...args);
}

function pipe(dest) {
  if (group !== "http.pipe" || mode === "end") return dest.end(payload);
  if (mode === "readable") return Readable.from(["A", "BC"]).pipe(dest);
  const src = new Stream();
  src.readable = true;
  src.pipe(dest);
  if (mode === "empty") src.emit("data", "");
  src.emit("data", "A");
  src.emit("data", "BC");
  src.emit("end");
}

function httpRole() {
  if (role === "server") {
    const server = http.createServer((req, res) => {
      obs("request", [req.method, req.url, req.headers.authorization, req.headers["x-probe"]]);
      collect(req, "body", () => {
        pipe(res);
        server.close();
      });
    });
    return announce(server);
  }
  const opts = { agent: false, method: "POST", headers: { authorization: "sample", "x-probe": "ok" } };
  const url = "http://" + (mode === "auth" ? "user:pass%3A@" : "") + host + ":" + port + "/demo?q=1";
  let args = [{ ...opts, ...address, path: "/demo?q=1" }];
  if (mode === "url") args = [new URL(url), opts];
  if (["legacy", "spread", "auth"].includes(mode) && group === "http.options") {
    const parsed = require("node:url").parse(url);
    if (mode === "auth") delete opts.headers.authorization;
    args = [mode === "spread" ? { ...parsed, ...opts } : Object.assign(parsed, opts)];
  }
  const req = http.request(...args, (res) => {
    obs("status", res.statusCode);
    collect(res, "body", () => obs("done", true));
  });
  pipe(req);
}

function h2Role() {
  const secure = mode === "tls";
  const download = group === "h2.download" || mode === "download";
  if (role === "server") {
    const server = secure ? h2.createSecureServer(identity()) : h2.createServer();
    server.on("stream", (s) => {
      s.once("close", () => server.close());
      if (download) {
        s.respond({ ":status": 200, "content-length": payload.length });
        if (enc) return send(s, option);
        const half = Math.floor(payload.length / 2);
        s.write(payload.subarray(0, half));
        s.write(payload.subarray(half));
        s.end();
        if (option === "close") s.close();
      } else {
        const reply = () => {
          s.respond({ ":status": 200 });
          s.end();
        };
        collect(s, "body", mode === "early" ? undefined : reply);
        if (mode === "early") reply();
      }
    });
    return announce(server);
  }
  const session = h2.connect(
    (secure ? "https://" : "http://") + host + ":" + port,
    secure ? { servername: "localhost", ca: read("root.crt") } : {}
  );
  const req = session.request({ ":method": download ? "GET" : "POST" });
  req.on("response", (headers) => obs("status", headers[":status"]));
  req.on("finish", () => obs("finish", true));
  req.on("close", () => {
    obs("done", true);
    session.close();
  });
  if (download) {
    collect(req, "body");
    req.end();
  } else {
    req.resume();
    if (enc) send(req, option);
    else {
      fs.writeFileSync("upload", payload);
      fs.createReadStream("upload").pipe(req);
    }
  }
}

function trust() {
  if (role === "server") {
    const server = tls.createServer(identity(), (socket) => {
      socket.on("error", () => {});
      socket.end();
      server.close();
    });
    server.once("tlsClientError", () => server.close());
    return announce(server);
  }
  const opts = {
    ...address,
    servername: mode === "wrong-host" ? "different.test" : "localhost",
    rejectUnauthorized: true,
  };
  if (mode !== "none")
    opts.ca =
      mode === "both"
        ? [read("intermediate.crt"), read("root.crt")]
        : read((mode === "intermediate" ? mode : "root") + ".crt");
  if (option !== "default") opts.allowPartialTrustChain = option === "true";
  const socket = tls.connect(opts, () => {
    obs("authorized", socket.authorized);
    socket.end();
  });
  socket.once("error", () => obs("authorized", false));
  socket.once("close", () => obs("done", true));
  socket.resume();
}

if (group === "net.bytes") {
  if (role === "server") {
    const server = net.createServer((s) =>
      collect(s, "body", () => {
        s.end();
        server.close();
      })
    );
    announce(server);
  } else {
    const socket = net.connect(address, () => send(socket, mode));
    socket.on("close", () => obs("done", true));
    socket.resume();
  }
} else if (group === "tls.trust") trust();
else if (group.startsWith("h2.")) h2Role();
else httpRole();
