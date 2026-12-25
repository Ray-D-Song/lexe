"use strict";
const [scenario, role, address] = process.argv.slice(2);
const http = require("node:http");
const h2 = require("node:http2");
const net = require("node:net");
const isH2 = scenario.startsWith("h2-");
const isTCP = scenario.startsWith("tcp-");
const blocked = scenario === "tcp-client-blocklist" || scenario === "tcp-server-blocklist";
const flow = ["h2-paused", "h2-async", "h2-slow-fast", "h2-cancel"].includes(scenario);
const size = 192 * 1024;
const block = () => Buffer.alloc(size, 97);
const unix = scenario === "http-unix" || scenario === "http-custom-unix";
const socketPath = process.cwd() + "/sock";
const observe = (k, v) => console.log("@obs " + JSON.stringify([k, v]));
const err = (key) => (e) => observe(key, e.code || e.name);
const deadline = setTimeout(
  () => {
    observe("deadline", true);
    process.exit(2);
  },
  role === "server" ? 5500 : 3000
);
function done() {
  clearTimeout(deadline);
  observe("done", true);
}

// Compare a local rule match to the server's actual delivery event.
// Both fixtures use only loopback addresses and ephemeral ports.
function localRule() {
  const blockList = new net.BlockList();
  blockList.addAddress("127.0.0.1");
  observe("match", blockList.check("127.0.0.1"));
  return { blockList };
}

function datagram() {
  const options = { type: "udp4" };
  if (scenario === "udp-" + role + "-blocklist")
    options[role === "client" ? "sendBlockList" : "receiveBlockList"] = localRule().blockList;
  const s = require("node:dgram").createSocket(options);
  s.on("error", err("error"));
  s.once("close", done);
  if (role === "server") {
    let count = 0;
    s.on("message", (data, from) => {
      count++;
      if (data.length === 1 && data[0] === 1 && from.address === "127.0.0.1")
        s.send(Buffer.from([2]), from.port, "127.0.0.1");
    });
    process.on("SIGTERM", () => {
      observe("requests", count);
      s.close();
    });
    s.bind(0, "127.0.0.1", () => console.log("@port " + s.address().port));
    return;
  }
  // ACK confirms delivery. Absence of a reply is never evidence of an
  // unexpected delivery. Count the receiving application's own events.
  let timer;
  let closed = false;
  function finish() {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    s.close();
  }
  s.once("message", (data) => {
    observe("ack", data.length === 1 && data[0] === 2);
    finish();
  });
  s.send(Buffer.from([1]), Number(address), "127.0.0.1", (e) => {
    if (e) {
      err("send.error")(e);
      finish();
    } else if (!closed) timer = setTimeout(finish, 300);
  });
}

function serve() {
  let count = 0;
  const server = isTCP
    ? net.createServer(scenario === "tcp-server-blocklist" ? localRule() : { allowHalfOpen: true })
    : isH2
      ? h2.createServer()
      : http.createServer();
  server.on("error", err("error"));
  process.on("SIGTERM", () => {
    observe("requests", count);
    server.close(done);
  });
  if (isTCP) {
    server.on("connection", (s) => {
      count++;
      s.on("error", err("error"));
      if (blocked) {
        s.end();
        return;
      }
      const data = [];
      s.on("data", (b) => data.push(b));
      s.on("end", () => {
        const body = Buffer.concat(data);
        observe("input", [body.length, body.equals(block())]);
        s.end(body);
      });
    });
  } else if (isH2 && scenario !== "h2-late-write") {
    server.on("stream", (s, h) => {
      count++;
      s.on("error", err("error"));
      if (scenario === "h2-push")
        s.pushStream({ ":path": "/asset" }, (e, p) => {
          if (e) {
            err("push.error")(e);
            return;
          }
          p.respond();
          p.end("asset");
        });
      if (scenario === "h2-trailers") {
        s.respond({ ":status": 200 }, { waitForTrailers: true });
        s.on("wantTrailers", () => s.sendTrailers({ "x-ending": "done" }));
      } else s.respond({ ":status": 200 });
      if (scenario === "h2-cancel") {
        s.once("close", () => observe("reset", s.rstCode));
        s.write("start");
      } else s.end(flow && h[":path"] === "/0" ? block() : "ok" + h[":path"]);
    });
  } else if (isH2) {
    server.on("request", (req, res) => {
      count++;
      let synchronous = true;
      req.on("error", err("requestError"));
      req.stream.on("error", err("streamError"));
      res.on("finish", () => observe("synchronousFinish", synchronous));
      res.on("close", () => observe("synchronousClose", synchronous));
      res.on("error", err("error"));
      res.end("ok");
      synchronous = false;
      try {
        observe(
          "write",
          res.write("late", (e) => observe("writeCallback", e?.code || "ok"))
        );
      } catch (e) {
        err("throw")(e);
      }
    });
  } else if (scenario === "websocket") {
    server.on("upgrade", (req, socket) => {
      count++;
      const accept = require("node:crypto")
        .createHash("sha1")
        .update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
        .digest("base64");
      socket.on("error", err("socket"));
      socket.once("data", () => {
        socket.write(Buffer.from([0x81, 0x02, 0x6f, 0x6b]));
        socket.once("data", () => socket.end(Buffer.from([0x88, 0x02, 0x03, 0xe8])));
      });
      socket.write(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " +
          accept +
          "\r\nSec-WebSocket-Protocol: demo\r\n\r\n"
      );
    });
  } else {
    server.on("request", (req, res) => {
      count++;
      if (scenario === "fetch-redirect" && req.url === "/") {
        res.writeHead(302, { Location: "/final" });
        res.end();
        return;
      }
      if (scenario === "fetch-abort") {
        res.write("first");
        const t = setTimeout(() => res.end("last"), 500);
        res.once("close", () => clearTimeout(t));
        return;
      }
      let bytes = 0;
      req.on("data", (b) => {
        bytes += b.length;
      });
      req.on("end", () => {
        res.setHeader("x-pair", ["one", "two"]);
        res.setHeader("set-cookie", ["a=1", "b=2"]);
        res.write("ok:" + bytes);
        res.addTrailers({ "x-tail": "last" });
        res.end();
      });
    });
  }
  function ready() {
    console.log("@port " + (unix ? "uds" : server.address().port));
  }
  if (unix) server.listen(socketPath, ready);
  else server.listen(0, "127.0.0.1", ready);
}

function h2Client(url) {
  const session = h2.connect(url);
  session.on("error", err("session"));
  session.once("close", done);
  function read(s, key, after) {
    let body = "";
    s.on("data", (chunk) => {
      body += chunk;
    });
    s.on("end", () => {
      observe(key, body);
      after();
    });
  }
  const total = scenario === "h2-multiplex" ? 3 : scenario === "h2-slow-fast" ? 2 : 1;
  let left = total;
  let slow;
  const finish = () => {
    if (--left === 0) session.close();
  };
  for (let i = 0; i < total; i++) {
    const req = session.request({ ":path": "/" + i });
    if (scenario === "h2-late-write") req.on("aborted", () => observe("aborted", true));
    req.on("error", (e) => {
      err("req-error." + i)(e);
      session.close();
    });
    req.on("response", (headers) => observe("status." + i, headers[":status"]));
    req.on("trailers", (headers) => observe("trailers", headers["x-ending"]));
    if (scenario === "h2-before-connect") {
      session.close();
      return;
    }
    const consume = () => read(req, "body." + i, finish);
    if (scenario === "h2-cancel") {
      req.on("close", () => {
        observe("reset", req.rstCode);
        finish();
      });
      req.once("data", () => req.close(h2.constants.NGHTTP2_CANCEL));
    } else if (flow && i === 0) {
      const parts = [];
      const complete = () => {
        const body = Buffer.concat(parts);
        observe("body.0", [body.length, body.equals(block())]);
        finish();
      };
      if (scenario === "h2-async") {
        (async () => {
          for await (const b of req) parts.push(b);
          complete();
        })().catch((e) => {
          err("iterator")(e);
          session.destroy();
        });
      } else {
        req.on("data", (b) => parts.push(b));
        req.on("end", complete);
        if (scenario === "h2-slow-fast") {
          req.pause();
          slow = req;
        } else
          req.once("data", () => {
            req.pause();
            setTimeout(() => req.resume(), 30);
          });
      }
    } else if (scenario === "h2-slow-fast") {
      read(req, "body.1", () => {
        finish();
        slow.resume();
      });
    } else if (scenario === "h2-late") {
      req.once("close", () => observe("closedAfterEnd", req.readableEnded && req.destroyed));
      req.once("response", () =>
        setTimeout(() => {
          req.setEncoding("utf8");
          consume();
        }, 40)
      );
    } else if (scenario === "h2-push")
      session.once("stream", (s) => read(s, "asset", () => setImmediate(consume)));
    else consume();
    req.end();
  }
}

async function client() {
  if (blocked) {
    const rules = scenario === "tcp-client-blocklist" ? localRule() : {};
    const s = net.connect({ port: Number(address), host: "127.0.0.1", ...rules });
    s.on("error", err("error"));
    s.once("close", done);
    s.resume();
    return;
  }
  if (isTCP) {
    const parts = [];
    const s = net.connect(Number(address), "127.0.0.1");
    s.on("error", err("error"));
    s.on("data", (b) => parts.push(b));
    if (scenario === "tcp-pause")
      s.once("data", () => {
        s.pause();
        setTimeout(() => s.resume(), 30);
      });
    s.on("end", () => {
      const body = Buffer.concat(parts);
      observe("echo", [body.length, body.equals(block())]);
    });
    s.on("close", done);
    s.on("connect", () => s.end(block()));
    return;
  }
  const url = "http://127.0.0.1:" + address;
  if (isH2) return h2Client(url);
  if (scenario === "websocket") {
    const ws = new WebSocket(url.replace("http:", "ws:"), ["demo"]);
    ws.onopen = () => {
      observe("protocol", ws.protocol);
      observe("extensions", ws.extensions ?? null);
      ws.send("hi");
      observe("buffered", typeof ws.bufferedAmount);
    };
    ws.onmessage = (e) => {
      observe("body", e.data);
      ws.close(1000);
    };
    ws.onclose = (e) => {
      observe("code", e.code);
      done();
    };
    ws.onerror = err("error");
  } else if (scenario === "fetch-redirect") {
    const r = await fetch(url);
    observe("response", [
      r.status,
      r.redirected,
      new URL(r.url).pathname,
      r.headers.get("x-pair"),
      r.headers.getSetCookie(),
      await r.text(),
    ]);
    done();
  } else if (scenario === "fetch-abort") {
    const c = new AbortController();
    const reader = (await fetch(url, { signal: c.signal })).body.getReader();
    observe("first", new TextDecoder().decode((await reader.read()).value));
    c.abort();
    try {
      observe("after", await reader.read());
    } catch (e) {
      observe("after", e.name);
    }
    done();
  } else {
    const options = unix ? { socketPath } : { port: Number(address), host: "127.0.0.1" };
    const transport =
      scenario === "http-custom-unix"
        ? { createConnection: (...a) => require("node:net").connect(...a) }
        : { agent: false };
    const req = http.request({ ...options, method: "POST", ...transport }, (res) => {
      let body = "";
      res.on("data", (b) => {
        body += b;
      });
      res.on("end", () => {
        observe("response", [
          res.statusCode,
          res.headersDistinct?.["x-pair"],
          res.headers["set-cookie"],
          res.trailers["x-tail"],
          body,
        ]);
        done();
      });
    });
    req.on("error", (e) => {
      err("req")(e);
      done();
    });
    req.end(Buffer.alloc(131072, 97));
  }
}
if (scenario.startsWith("udp-")) datagram();
else if (role === "server") serve();
else
  client().catch((e) => {
    err("error")(e);
    process.exitCode = 1;
    clearTimeout(deadline);
  });
