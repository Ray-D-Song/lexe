/// <reference lib="es2024.promise" />
import { AsyncLocalStorage } from "node:async_hooks";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { PassThrough, Readable, finished } from "node:stream";

const TLS_DATA_DIR = path.resolve("libs/lexe_test_tls/data");

const listenServer = (
  server: any
): Promise<{ port: number; close: () => Promise<void> }> =>
  new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({
        port: addr.port,
        close: () =>
          new Promise<void>((res) => {
            try {
              server.close(() => res());
            } catch {
              res();
            }
          }),
      });
    });
  });

const readBody = (stream: any): Promise<string> =>
  new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    stream.on("data", (c: any) =>
      chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c))
    );
    stream.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    stream.on("error", reject);
  });

const rawHttpExchange = (
  port: number,
  payload: string
): Promise<string> =>
  new Promise((resolve, reject) => {
    const sock = net.connect(port, "127.0.0.1", () => {
      sock.write(payload);
    });
    let raw = "";
    sock.on("data", (d: any) => {
      raw += d.toString("latin1");
    });
    sock.on("end", () => resolve(raw));
    sock.on("error", reject);
  });

describe("node:http top-level & OutgoingMessage parity", () => {
  it("moves outstanding corks between sockets and preserves independent corks", () => {
    const message = new http.OutgoingMessage();
    expect("writableAborted" in message).toBe(false);
    const socket = () => ({
      count: 0,
      cork() { this.count++; },
      uncork() { this.count--; },
    });
    const a = socket(), b = socket();
    a.cork();
    message.cork();
    Object.assign(message, { connection: a });
    message.cork();
    expect([a.count, message.writableCorked]).toEqual([3, 2]);
    Object.assign(message, { socket: b });
    expect([a.count, b.count]).toEqual([1, 2]);
    message.uncork();
    Object.assign(message, { socket: null });
    expect([b.count, message.writableCorked]).toEqual([0, 1]);
  });

  it("supports the stackless header validation path", () => {
    const validate = (http.validateHeaderName as any).withoutStackTrace;
    validate("valid");
    let failure: any;
    try { validate("not valid"); } catch (error) { failure = error; }
    expect(failure.code).toBe("ERR_INVALID_HTTP_TOKEN");
    expect(failure.stack.split("\n").length).toBe(1);
  });

  it("rejects writes to destroyed messages asynchronously without sending headers", async () => {
    const request = http.request({ host: "127.0.0.1", port: 1 });
    const errors: string[] = [];
    for (const message of [
      new http.OutgoingMessage(),
      new http.ServerResponse({ method: "GET" } as http.IncomingMessage),
      request,
    ]) {
      message.on("error", (err: NodeJS.ErrnoException) => {
        if (message !== request || err.code !== "ECONNRESET") errors.push(String(err.code));
      });
      message.destroy();
      const events: string[] = [];
      const done = new Promise<void>((resolve) => {
        const accepted = message.write("discarded", (err?: NodeJS.ErrnoException | null) => {
          events.push(String(err?.code));
          resolve();
        });
        events.push(String(accepted));
      });
      await done;
      expect(events).toEqual(["false", "ERR_STREAM_DESTROYED"]);
      expect(message.writableEnded).toBe(false);
      expect(message.headersSent).toBe(false);
    }
    expect(errors).toEqual([]);
  });

  it("reports a write after end to the callback before the error listener", async () => {
    const check = (msg: http.OutgoingMessage, body: string) => {
      const events: string[] = [];
      msg.on("error", (err: NodeJS.ErrnoException) => events.push(`error:${err.code}`));
      msg.end(body);
      const accepted = msg.write("lost", (err?: NodeJS.ErrnoException | null) => {
        events.push(`callback:${err?.code}`);
      });
      events.push(String(accepted));
      return events;
    };
    let sent: string[] = [];
    const server = http.createServer((_req, res) => {
      sent = check(res, "only");
    });
    const { port, close } = await listenServer(server);
    try {
      let posted: string[] = [];
      const reply = await new Promise<string>((resolve, reject) => {
        const req = http.request({ host: "127.0.0.1", port, method: "POST" }, (res) => {
          readBody(res).then(resolve, reject);
        });
        posted = check(req, "");
      });
      const expected = ["false", "callback:ERR_STREAM_WRITE_AFTER_END", "error:ERR_STREAM_WRITE_AFTER_END"];
      expect(reply).toBe("only");
      expect(posted).toEqual(expected);
      expect(sent).toEqual(expected);
    } finally {
      await close();
    }
  });

  it("exports full 35 METHODS, maxHeaderSize, OutgoingMessage, setMaxIdleHTTPParsers, and globalAgent", () => {
    expect(http.METHODS).toHaveLength(35);
    expect(http.METHODS).toContain("MKCALENDAR");
    expect(http.METHODS).toContain("QUERY");
    expect(http.METHODS).toContain("PROPFIND");
    expect(http.maxHeaderSize).toBe(16384);
    expect(typeof http.setMaxIdleHTTPParsers).toBe("function");
    expect(http.setMaxIdleHTTPParsers(8)).toBeUndefined();

    expect(http.globalAgent).toBeInstanceOf(http.Agent);
    expect(http.globalAgent.keepAlive).toBe(true);
    expect((http.globalAgent as any).protocol).toBe("http:");
    expect((http.globalAgent as any).defaultPort).toBe(80);
    expect(http.globalAgent.maxSockets).toBe(Infinity);
    expect(http.globalAgent.maxFreeSockets).toBe(256);

    const om = new http.OutgoingMessage();
    expect(om.headersSent).toBe(false);
    expect(om.setHeader("X-Custom", "abc")).toBe(om);
    expect(om.appendHeader("X-Custom", "def")).toBe(om);
    expect(om.getHeader("x-custom")).toEqual(["abc", "def"]);
    expect(om.getHeaderNames()).toEqual(["x-custom"]);
    expect(om.getRawHeaderNames()).toEqual(["X-Custom"]);
    expect(Object.getPrototypeOf(om.getHeaders())).toBeNull();
    om.setHeaders(
      new Map([
        ["X-Map", "1"],
        ["X-Arr", ["2", "3"] as any],
      ])
    );
    expect(om.hasHeader("x-map")).toBe(true);
    expect(om.getHeader("x-arr")).toEqual(["2", "3"]);
    om.removeHeader("X-Custom");
    expect(om.hasHeader("x-custom")).toBe(false);
  });

  it("validates header names and values with Node error codes", () => {
    http.validateHeaderName("X-Valid-Token");
    http.validateHeaderValue("X-Valid-Token", "hello\tworld");

    let badNameErr: any;
    try {
      http.validateHeaderName("Bad Header");
    } catch (e) {
      badNameErr = e;
    }
    expect(badNameErr?.code).toBe("ERR_INVALID_HTTP_TOKEN");

    let badCharErr: any;
    try {
      http.validateHeaderValue("x-test", "a\r\nb");
    } catch (e) {
      badCharErr = e;
    }
    expect(badCharErr?.code).toBe("ERR_INVALID_CHAR");

    let undefErr: any;
    try {
      http.validateHeaderValue("x-test", undefined as any);
    } catch (e) {
      undefErr = e;
    }
    expect(undefErr?.code).toBe("ERR_HTTP_INVALID_HEADER_VALUE");
  });
});

describe("ClientRequest parity", () => {
  it("decodes split input once for all listeners and drains sized reads through EOF", async () => {
    const body = Buffer.from("🧭界a");
    const first: string[] = [];
    const second: string[] = [];
    const server = http.createServer((req, res) => {
      req.setEncoding("utf8");
      req.on("data", (s) => first.push(s));
      req.on("data", (s) => second.push(s));
      req.on("end", () => {
        res.write(body.subarray(0, 2));
        setImmediate(() => res.end(body.subarray(2)));
      });
    });
    const { port, close } = await listenServer(server);
    try {
      const chars: string[] = [];
      await new Promise<void>((resolve, reject) => {
        const req = http.request({ host: "127.0.0.1", port, method: "POST", agent: false }, (res) => {
          res.setEncoding("base64");
          res.on("error", reject);
          res.on("readable", () => {
            let char;
            while ((char = res.read(1)) !== null) chars.push(char);
          });
          res.on("end", resolve);
        });
        req.on("error", reject);
        req.write(body.subarray(0, 1));
        setImmediate(() => req.end(body.subarray(1)));
      });
      expect(first).toEqual(second);
      expect(first.includes("")).toBe(false);
      expect(first.join("")).toBe(body.toString());
      expect(chars).toEqual(body.toString("base64").split(""));
    } finally {
      await close();
    }
  });

  it("flushes Expect headers and dispatches informational responses before the final reply", async () => {
    const server = http.createServer();
    const events: string[] = [];
    server.on("checkContinue", async (req, res) => {
      res.writeContinue();
      res.end(await readBody(req));
    });
    const { port, close } = await listenServer(server);
    try {
      const response = await new Promise<string>((resolve, reject) => {
        const req = http.request({
          host: "127.0.0.1", port, method: "PUT", headers: { Expect: "100-continue" },
        }, res => {
          events.push("response");
          readBody(res).then(resolve, reject);
        });
        req.on("error", reject);
        req.on("continue", () => {
          events.push("continue");
          req.end("payload");
        });
        req.on("information", info => events.push(String(info.statusCode)));
      });
      expect(response).toBe("payload");
      expect(events).toEqual(["continue", "100", "response"]);
    } finally {
      await close();
    }
  });

  it("preserves raw request headers and the first binary byte after a 101 response", async () => {
    const received: string[] = [];
    const server = net.createServer(socket => {
      let text = "";
      socket.on("data", data => {
        text += data.toString("latin1");
        if (!text.includes("\r\n\r\n")) return;
        received.push(text.toLowerCase());
        socket.end("HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\n" +
          "Transfer-Encoding: chunked\r\nUpgrade: websocket\r\n\r\n\u0080", "latin1");
      });
    });
    const { port, close } = await listenServer(server);
    const pairs = [["Connection", "upgrade"], ["Upgrade", "websocket"], ["X-Extra", "ok"]];
    try {
      for (const headers of [pairs, pairs.flat()]) {
        const body = await new Promise<Buffer>((resolve, reject) => {
          const req = http.get({ host: "127.0.0.1", port, headers: headers as any });
          req.on("error", reject);
          req.on("upgrade", (_res, socket, head) => {
            const chunks = [head];
            socket.on("error", reject);
            socket.on("data", chunk => chunks.push(chunk));
            socket.on("end", () => resolve(Buffer.concat(chunks)));
          });
        });
        expect(body.toString("hex")).toBe("80");
      }
      expect(received.length).toBe(2);
      for (const text of received) expect(text).toContain("\r\nx-extra: ok\r\n");
    } finally {
      await close();
    }
  });

  it("keeps CONNECT authority, buffered head and data sent before and after switching protocols", async () => {
    let target = "";
    const server = http.createServer();
    server.on("connect", (req, socket, head) => {
      target = req.url || "";
      socket.write("HTTP/1.1 200 Connection established\r\n\r\nhead-");
      const chunks = [head];
      socket.on("data", chunk => chunks.push(chunk));
      socket.on("end", () => socket.end(Buffer.concat(chunks)));
    });
    const { port, close } = await listenServer(server);
    try {
      const data = await new Promise<string>((resolve, reject) => {
        const request = http.request({ host: "127.0.0.1", port, method: "CONNECT", path: "example.test:443" });
        request.on("error", reject);
        request.on("connect", (_res, socket, head) => {
          socket.pause();
          expect(socket.isPaused()).toBe(true);
          readBody(socket).then(rest => resolve(head.toString() + rest), reject);
          socket.end("end");
          socket.resume();
        });
        request.end("start-");
      });
      expect(target).toBe("example.test:443");
      expect(data).toBe("head-start-end");
    } finally {
      await close();
    }
  });

  it("supports header setters/getters, properties, instanceof OutgoingMessage, and URL + options", async () => {
    let seenHeaders: any;
    let seenMethod = "";
    let seenUrl = "";
    const server = http.createServer((req, res) => {
      seenMethod = req.method || "";
      seenUrl = req.url || "";
      seenHeaders = req.headers;
      res.end("ok");
    });
    const { port, close } = await listenServer(server);
    try {
      const req = http.request(
        new URL(`http://127.0.0.1:${port}/initial?q=1`),
        {
          method: "post",
          auth: "user:secret",
          headers: { "X-Init": "one" },
        }
      );
      expect(req).toBeInstanceOf(http.OutgoingMessage);
      expect(req.method).toBe("POST");
      expect(req.path).toBe("/initial?q=1");
      expect(req.host).toBe("127.0.0.1");
      expect(req.protocol).toBe("http:");
      expect(req.reusedSocket).toBe(false);
      expect(req.maxHeadersCount).toBeNull();
      expect(req.headersSent).toBe(false);
      expect(req.writableEnded).toBe(false);

      req.path = "/updated?k=2";
      expect(req.path).toBe("/updated?k=2");

      expect(req.setHeader("X-One", "a")).toBe(req);
      expect(req.appendHeader("X-One", "b")).toBe(req);
      expect(req.getHeader("x-one")).toEqual(["a", "b"]);
      expect(req.hasHeader("X-INIT")).toBe(true);
      expect(req.getHeaderNames()).toContain("x-one");
      expect(req.getRawHeaderNames()).toContain("X-One");
      expect(Object.getPrototypeOf(req.getHeaders())).toBeNull();

      req.setHeaders(new Map([["X-Map", "mapped"]]));
      expect(req.getHeader("x-map")).toBe("mapped");
      req.removeHeader("X-Init");
      expect(req.hasHeader("x-init")).toBe(false);

      expect(req.setNoDelay(true)).toBeUndefined();
      expect(req.setSocketKeepAlive(true, 1000)).toBeUndefined();

      let socketEventArg: any = null;
      let finishFired = false;
      req.on("socket", (s: any) => {
        socketEventArg = s;
      });
      req.on("finish", () => {
        finishFired = true;
      });

      const body = await new Promise<string>((resolve, reject) => {
        req.on("response", async (res: any) => resolve(await readBody(res)));
        req.on("error", reject);
        expect(req.end("payload")).toBe(req);
      });

      expect(body).toBe("ok");
      expect(finishFired).toBe(true);
      expect(socketEventArg).toBe(req.socket);
      expect(req.connection).toBe(req.socket);
      expect(req.headersSent).toBe(true);
      expect(req.writableEnded).toBe(true);
      expect(req.writableFinished).toBe(true);

      expect(seenMethod).toBe("POST");
      expect(seenUrl).toBe("/updated?k=2");
      expect(seenHeaders["x-init"]).toBeUndefined();
      expect(seenHeaders["x-map"]).toBe("mapped");
      expect(seenHeaders.authorization).toBe(
        "Basic " + Buffer.from("user:secret").toString("base64")
      );
      expect(seenHeaders["x-one"]).toContain("a");
      expect(seenHeaders["x-one"]).toContain("b");
    } finally {
      await close();
    }
  });

  for (const insecureHTTPParser of [false, true]) {
    it(`finishes writes in order when ending under pressure (insecureHTTPParser=${insecureHTTPParser})`, async () => {
      const requestEvents: string[] = [];
      const responseEvents: string[] = [];
      const store = new AsyncLocalStorage<string>();
      const chunk = "x".repeat(8192);
      const writeAndEnd = (out: any, events: string[]) => {
        out.on("drain", () => events.push("drain"));
        out.on("finish", () => events.push("finish"));
        events.push(String(out.write(chunk, () => events.push("write"))));
        events.push(String(out.write("tail", () => events.push("tail"))));
        out.end("last", () => events.push("end"));
        events.push("returned");
      };
      const server = http.createServer(
        { highWaterMark: chunk.length, insecureHTTPParser },
        (req, res) => {
          req.resume();
          req.on("end", () => {
            store.run("response", () => {
              res.on("close", () => responseEvents.push("close", String(store.getStore())));
              writeAndEnd(res, responseEvents);
            });
          });
        }
      );
      const { port, close } = await listenServer(server);
      try {
        const body = await new Promise<string>((resolve, reject) => {
          const req = http.request(
            { host: "127.0.0.1", port, method: "POST", agent: false, highWaterMark: chunk.length },
            (res) => readBody(res).then(resolve, reject)
          );
          req.on("error", reject);
          writeAndEnd(req, requestEvents);
        });
        expect(body).toBe(chunk + "taillast");
        const expected = ["false", "false", "returned", "write", "tail", "finish", "end"];
        expect(requestEvents).toEqual(expected);
        expect(responseEvents).toEqual([...expected, "close", "response"]);
      } finally {
        await close();
      }
    });
  }

  it("streams before EOF and restores the right context across queued requests", async () => {
    const store = new AsyncLocalStorage<string>();
    const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
    const waiting = new Map<string, () => void>();
    let peak = 0;
    const server = http.createServer((req, res) => {
      const path = req.url!;
      waiting.set(path, () => {
        waiting.delete(path);
        res.end("last");
      });
      peak = Math.max(peak, waiting.size);
      res.write("first");
    });
    const { port, close } = await listenServer(server);
    const request = (path: string) =>
      store.run(path, () =>
        new Promise<string[]>((resolve, reject) => {
          const seen: string[] = [];
          const record = (event: string) => seen.push(`${store.getStore()}:${event}`);
          const req = http.get({ host: "127.0.0.1", port, path, agent }, (res) => {
            record("headers");
            res.on("data", (chunk) => {
              record(chunk.toString());
              if (waiting.has(path)) {
                res.pause();
                waiting.get(path)!();
                setImmediate(() => res.resume());
              }
            });
            res.on("end", () => {
              record("end");
              resolve(seen);
            });
            res.on("error", reject);
          });
          req.on("error", reject);
        })
      );
    try {
      const paths = ["/one", "/two"];
      const results = await Promise.all(paths.map(request));
      expect(peak).toBe(1);
      expect(results).toEqual(paths.map((path) =>
        ["headers", "first", "last", "end"].map((event) => `${path}:${event}`)
      ));
      expect(store.getStore()).toBeUndefined();
      expect(Object.keys(agent.requests)).toHaveLength(0);
    } finally {
      agent.destroy();
      await close();
    }
  });

  it("uses the Agent's TCP factory and releases a failed slot to the next request", async () => {
    const server = http.createServer((_req, res) => res.end("connected"));
    const { port, close } = await listenServer(server);
    const agent = new http.Agent({ maxSockets: 1 });
    const refused = new Error("custom factory failed");
    let calls = 0;
    agent.createConnection = (options: any, cb: any) => {
      if (++calls === 1) {
        process.nextTick(cb, refused);
        return undefined;
      }
      return net.createConnection({ host: "127.0.0.1", port: options.port });
    };
    const request = () =>
      new Promise<string>((resolve, reject) => {
        http.get({ host: "test.invalid", port, agent }, (res) => {
          readBody(res).then(resolve, reject);
        }).on("error", reject);
      });
    try {
      const failed = request().catch((err) => err);
      const next = request();
      expect(await failed).toBe(refused);
      expect(await next).toBe("connected");
      expect(calls).toBe(2);
    } finally {
      agent.destroy();
      await close();
    }
  });

  it("keeps live connections private to each Agent and retires them on destroy", async () => {
    const server = http.createServer((req, res) => res.end(String(req.socket.remotePort)));
    const { port, close } = await listenServer(server);
    const a = new http.Agent({ keepAlive: true, maxSockets: 1 });
    const b = new http.Agent({ keepAlive: true });
    const get = (agent: http.Agent) =>
      new Promise<{ port: string; reused: boolean }>((resolve, reject) => {
        const req = http.get({ agent, port, host: "127.0.0.1" }, (res) => {
          readBody(res).then(
            (port) => resolve({ port, reused: req.reusedSocket }),
            reject
          );
        });
        req.on("error", reject);
      });
    try {
      const first = await get(a);
      expect(first.reused).toBe(false);
      expect(Number(first.port)).toBeGreaterThan(0);
      expect(await get(a)).toEqual({ port: first.port, reused: true });
      expect((await get(b)).port).not.toBe(first.port);
      a.destroy();
      const after = await get(a);
      expect(after.reused).toBe(false);
      expect(after.port).not.toBe(first.port);
    } finally {
      a.destroy();
      b.destroy();
      await close();
    }
  });

  it("reads concurrent request bodies after starting responses in their own contexts", async () => {
    const context = new AsyncLocalStorage<string>();
    const pending: Array<() => void> = [];
    const server = http.createServer((req, res) => {
      context.enterWith(req.url!);
      req.once("data", () => {
        pending.push(() => res.write("ready"));
        if (pending.length === 2) pending.forEach((start) => start());
      });
      req.on("end", () => res.end(":" + context.getStore()));
    });
    const { port, close } = await listenServer(server);
    const post = (path: string) =>
      new Promise<string>((resolve, reject) => {
        const req = http.request({ host: "127.0.0.1", port, path, method: "POST" }, (res) => {
          res.once("data", () => req.end("last"));
          readBody(res).then(resolve, reject);
        });
        req.on("error", reject);
        req.write("first");
      });
    try {
      expect(await Promise.all([post("/a"), post("/b")])).toEqual(["ready:/a", "ready:/b"]);
      expect(context.getStore()).toBeUndefined();
    } finally {
      await close();
    }
  });

  it("opens the socket before the first write and removes abort listeners on completion", async () => {
    const controller = new AbortController();
    const { signal } = controller;
    const { getEventListeners } = await import("node:events");
    const server = http.createServer((req, res) => {
      readBody(req).then((data) => res.end(data));
    });
    const { port, close } = await listenServer(server);
    const options = { host: "127.0.0.1", port, method: "POST", signal };
    try {
      const body = await new Promise<string>((resolve, reject) => {
        const req = http.request(options, (res) => readBody(res).then(resolve, reject));
        req.once("socket", (socket) => socket.once("connect", () => req.end("connected")));
        req.on("error", reject);
      });
      expect(body).toBe("connected");
      expect(getEventListeners(signal, "abort")).toHaveLength(0);
      controller.abort("cancelled");
      const failure = await new Promise<NodeJS.ErrnoException>((resolve, reject) => {
        const req = http.request(options, () => reject(new Error("unexpected request")));
        req.on("error", resolve);
        req.end();
      });
      expect(failure.code).toBe("ABORT_ERR");
      expect(failure.cause).toBe("cancelled");
    } finally {
      await close();
    }
  });

  it("applies upload backpressure and releases a queued request on cancellation", async () => {
    const agent = new http.Agent({ maxTotalSockets: 1 });
    const received: string[] = [];
    const server = http.createServer((req, res) => {
      received.push(req.url!);
      let size = 0;
      req.on("data", (b) => (size += b.length));
      req.on("end", () => res.end(String(size)));
    });
    const { port, close } = await listenServer(server);
    const options = { host: "127.0.0.1", port, agent };
    try {
      const req = http.request({ ...options, method: "POST" });
      const body = new Promise<string>((resolve, reject) => {
        req.on("error", reject);
        req.on("response", (res) => readBody(res).then(resolve, reject));
      });
      const cancelled = http.get({ ...options, path: "/cancelled" });
      cancelled.on("error", () => {});
      cancelled.destroy();
      const block = Buffer.alloc(req.writableHighWaterMark, 1);
      expect(req.write(block)).toBe(false);
      expect(req.writableNeedDrain).toBe(true);
      await new Promise<void>((resolve) => req.once("drain", resolve));
      expect(req.writableLength).toBe(0);
      expect(req.writableNeedDrain).toBe(false);
      req.end("!");
      expect(await body).toBe(String(block.length + 1));
      expect(received).toEqual(["/"]);
      expect(Object.keys(agent.requests)).toHaveLength(0);
    } finally {
      agent.destroy();
      await close();
    }
  });

  it("supports flushHeaders streaming before end() and throws ERR_HTTP_HEADERS_SENT after flush", async () => {
    let sawFirstChunkBeforeEnd = false;
    let bodyReceived = "";
    let allowContinue: () => void = () => {};
    const gotChunk = new Promise<void>((r) => {
      allowContinue = r;
    });

    const server = http.createServer((req, res) => {
      req.on("data", (chunk: any) => {
        bodyReceived += chunk.toString();
        if (bodyReceived.includes("hello ")) {
          sawFirstChunkBeforeEnd = true;
          allowContinue();
        }
      });
      req.on("end", () => res.end(bodyReceived));
    });
    const { port, close } = await listenServer(server);
    try {
      const req = http.request({
        host: "127.0.0.1",
        port,
        method: "POST",
        path: "/stream",
      });
      req.setHeader("X-Stream", "yes");
      req.flushHeaders();
      expect(req.headersSent).toBe(true);

      let sentErr: any;
      try {
        req.setHeader("X-Late", "no");
      } catch (e) {
        sentErr = e;
      }
      expect(sentErr?.code).toBe("ERR_HTTP_HEADERS_SENT");

      req.write("hello ");
      await gotChunk;
      expect(sawFirstChunkBeforeEnd).toBe(true);

      const responseBody = await new Promise<string>((resolve, reject) => {
        req.on("response", async (res: any) => resolve(await readBody(res)));
        req.on("error", reject);
        req.end("world");
      });
      expect(responseBody).toBe("hello world");
    } finally {
      await close();
    }
  });

  it("accepts an immediate response terminated by EOF on a fresh socket", async () => {
    const server = net.createServer((socket) =>
      socket.end("HTTP/1.1 200 OK\r\n\r\nHello")
    );
    const { port, close } = await listenServer(server);
    try {
      const response = await new Promise<http.IncomingMessage>((resolve, reject) =>
        http.get({ host: "127.0.0.1", port }, resolve).on("error", reject)
      );
      expect(await readBody(response)).toBe("Hello");
    } finally {
      await close();
    }
  });

  it("reports ECONNRESET when the peer closes before the response", async () => {
    const server = net.createServer((socket) => socket.destroy());
    const { port, close } = await listenServer(server);
    try {
      const events: string[] = [];
      await new Promise<void>((resolve, reject) => {
        const req = http.get({ host: "127.0.0.1", port }, () =>
          reject(new Error("unexpected response"))
        );
        req.on("error", (err: NodeJS.ErrnoException) => events.push(err.code!));
        req.on("close", resolve);
      });
      expect(events).toEqual(["ECONNRESET"]);
    } finally {
      await close();
    }
  });

  it("supports ClientRequest.setTimeout, clearTimeout, and AbortSignal", async () => {
    const server = http.createServer((_req, res) => {
      setTimeout(() => {
        if (!res.destroyed) res.end("slow");
      }, 250);
    });
    const { port, close } = await listenServer(server);
    try {
      // setTimeout fires without auto-destroying until caller destroys
      const timedOut = await new Promise<boolean>((resolve) => {
        const req = http.request({ host: "127.0.0.1", port, path: "/" });
        expect(
          req.setTimeout(30, () => {
            req.destroy();
            resolve(true);
          })
        ).toBe(req);
        req.on("error", () => {});
        req.end();
      });
      expect(timedOut).toBe(true);

      // clearTimeout cancels pending timeout
      const clearedOk = await new Promise<boolean>((resolve, reject) => {
        let fired = false;
        const req = http.request({ host: "127.0.0.1", port, path: "/" });
        req.setTimeout(30, () => {
          fired = true;
        });
        req.clearTimeout();
        req.on("response", async (res: any) => {
          const text = await readBody(res);
          resolve(!fired && text === "slow");
        });
        req.on("error", reject);
        req.end();
      });
      expect(clearedOk).toBe(true);

      // AbortController aborts in-flight request
      const ac = new AbortController();
      const aborted = await new Promise<boolean>((resolve) => {
        const req = http.request({
          host: "127.0.0.1",
          port,
          path: "/",
          signal: ac.signal,
        });
        req.on("error", () => resolve(true));
        req.end();
        setTimeout(() => ac.abort(), 20);
      });
      expect(aborted).toBe(true);
    } finally {
      await close();
    }
  });

  if (process.platform !== "win32") {
    it("adopts a custom Unix connection and preserves chunked body and late trailers", async () => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-uds-"));
      const socketPath = path.join(dir, "sock");
      const server = http.createServer((_req, res) => {
        res.write("before0\r\n\r\n");
        setImmediate(() => {
          res.addTrailers({ "X-After": "tail" });
          res.end("after");
        });
      });
      await new Promise<void>((resolve) => server.listen(socketPath, resolve));
      try {
        let calls = 0;
        const response = await new Promise<http.IncomingMessage>((resolve, reject) => {
          http
            .get(
              {
                socketPath,
                createConnection() {
                  calls++;
                  return net.connect(socketPath);
                },
              },
              resolve
            )
            .on("error", reject);
        });
        expect(await readBody(response)).toBe("before0\r\n\r\nafter");
        expect(response.trailers["x-after"]).toBe("tail");
        expect(calls).toBe(1);
      } finally {
        await new Promise<void>((resolve) => server.close(() => resolve()));
        fs.rmSync(dir, { recursive: true, force: true });
      }
    });

    it("supports http.request({ socketPath }) over Unix domain sockets", async () => {
      const sockPath = path.join(
        os.tmpdir(),
        `lexe-http-parity-${process.pid}-${Date.now()}.sock`
      );
      const server = http.createServer((req, res) => {
        res.end("uds:" + req.url);
      });
      await new Promise<void>((r) => server.listen(sockPath, r));
      try {
        const body = await new Promise<string>((resolve, reject) => {
          const req = http.request(
            { socketPath: sockPath, path: "/ipc-test" },
            async (res: any) => resolve(await readBody(res))
          );
          req.on("error", reject);
          req.end();
        });
        expect(body).toBe("uds:/ipc-test");
      } finally {
        await new Promise<void>((r) => server.close(() => r()));
        try {
          fs.unlinkSync(sockPath);
        } catch {}
      }
    });
  }
});

describe("ServerResponse & http.Server parity", () => {
  it("finishes the response before returning a socket that received a FIN with the last bytes", async () => {
    const server = net.createServer((socket) => {
      socket.once("data", () => {
        socket.end("HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nok");
      });
    });
    const { port, close } = await listenServer(server);
    const agent = new http.Agent({ keepAlive: true });
    const events: string[] = [];
    agent.on("free", () => events.push("free"));
    try {
      await new Promise<void>((resolve, reject) => {
        const request = http.get({ agent, port, host: "127.0.0.1" }, (response) => {
          response.on("end", () => events.push("response end"));
          response.resume();
        });
        request.once("socket", (socket) => {
          socket.once("end", () => events.push("socket end"));
          socket.once("close", () => resolve());
        });
        request.once("error", reject);
      });
      expect(events).toEqual(["response end", "free", "socket end"]);
      expect(Object.keys(agent.freeSockets)).toEqual([]);
    } finally {
      agent.destroy();
      await close();
    }
  });

  it("preserves paused input already read by the handler and closes the response after finish", async () => {
    const events: string[] = [];
    const server = http.createServer((req, res) => {
      req.once("data", () => {
        req.pause();
        res.removeHeader("connection");
        res.removeHeader("transfer-encoding");
        res.removeHeader("content-length");
        res.on("finish", () => {
          events.push(`finish:${res.destroyed}:${req.socket.writableEnded}:${(req as any)._dumped}`);
        });
        res.on("close", () => events.push(`close:${res.destroyed}`));
        res.end("ok");
      });
    });
    const { port, close } = await listenServer(server);
    try {
      const result = await rawHttpExchange(port, "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\nok");
      expect(result.endsWith("\r\n\r\nok")).toBe(true);
      expect(events).toEqual(["finish:false:true:false", "close:true"]);
    } finally {
      await close();
    }
  });

  it("hands a successful CONNECT tunnel to a caller-owned Duplex with the exact unread head", async () => {
    const { duplexPair } = require("node:stream");
    const [client, peer] = duplexPair();
    peer.once("data", () => {
      peer.write("HTTP/1.1 200 Connection Established\r\nX-Hint: yes\r\n\r\nhead");
    });
    try {
      const result = await new Promise<string>((resolve, reject) => {
        const req = http.request({
          host: "tunnel.local", path: "target.local:443", method: "CONNECT",
          createConnection: () => client,
        });
        req.once("error", reject);
        req.once("connect", (res, socket, head) => {
          resolve(`${res.statusCode}:${socket === client}:${head.toString()}`);
        });
        req.end();
      });
      expect(result).toBe("200:true:head");
    } finally {
      client.destroy();
      peer.destroy();
    }
  });

  it("feeds bytes already queued on a custom socket to the HTTP parser exactly once", async () => {
    const server = net.createServer((peer) => {
      peer.once("data", () =>
        peer.end("TP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
      );
    });
    const { port, close } = await listenServer(server);
    try {
      const response = await new Promise<http.IncomingMessage>((resolve, reject) => {
        http
          .get(
            {
              host: "127.0.0.1",
              port,
              createConnection() {
                const socket = net.connect(port, "127.0.0.1");
                socket.unshift(Buffer.from("HT"));
                return socket;
              },
            },
            resolve
          )
          .on("error", reject);
      });
      expect(await readBody(response)).toBe("ok");
    } finally {
      await close();
    }
  });

  it("allows getConnections callbacks to close the same server once on a later tick", async () => {
    const server = http.createServer();
    await listenServer(server);
    const events: string[] = [];
    server.on("close", () => events.push("close"));
    await new Promise<void>((resolve, reject) => {
      const returned = server.getConnections((err, count) => {
        if (err !== null) return reject(err);
        events.push(`count/${count}`);
        server.close(() => {
          events.push("closed");
          resolve();
        });
      });
      events.push(returned === server ? "returned" : "wrong receiver");
    });
    expect(server.listening).toBe(false);
    expect(events).toEqual(["returned", "count/0", "close", "closed"]);
  });

  it("supports ServerResponse header APIs, instanceof OutgoingMessage, strictContentLength, and ERR_HTTP_HEADERS_SENT", async () => {
    const server = http.createServer((req, res) => {
      expect(res).toBeInstanceOf(http.OutgoingMessage);
      expect(res.req).toBe(req);
      expect(res.socket).toBe(req.socket);
      expect((res as any).connection).toBe(req.socket);

      if (req.url === "/strict-err") {
        res.strictContentLength = true;
        res.setHeader("Content-Length", 10);
        let errCode = "";
        try {
          res.end("short");
        } catch (e: any) {
          errCode = e?.code || "";
        }
        res.removeHeader("Content-Length");
        res.strictContentLength = false;
        res.end(errCode);
        return;
      }

      expect(res.setHeader("X-First", "1")).toBe(res);
      expect(res.appendHeader("X-First", "2")).toBe(res);
      res.setHeaders(new Headers([["X-Second", "v2"]]));
      res.setHeaders(new Map([["X-MapCase", "m"]]));
      expect(res.getHeaderNames()).toEqual(["x-first", "x-second", "x-mapcase"]);
      expect(res.getRawHeaderNames()).toEqual(["X-First", "x-second", "X-MapCase"]);
      expect(Object.getPrototypeOf(res.getHeaders())).toBeNull();
      res.writeHead(200, { "x-head": "ok" });

      let sentCode = "";
      try {
        res.setHeader("X-Late", "bad");
      } catch (e: any) {
        sentCode = e?.code || "";
      }
      expect(sentCode).toBe("ERR_HTTP_HEADERS_SENT");
      expect(res.end("done")).toBe(res);
    });
    const { port, close } = await listenServer(server);
    try {
      const r1 = await new Promise<string>((resolve, reject) => {
        http
          .get(`http://127.0.0.1:${port}/strict-err`, async (res: any) =>
            resolve(await readBody(res))
          )
          .on("error", reject);
      });
      expect(r1).toBe("ERR_HTTP_CONTENT_LENGTH_MISMATCH");

      const r2 = await new Promise<string>((resolve, reject) => {
        http
          .get(`http://127.0.0.1:${port}/ok`, async (res: any) =>
            resolve(
              `${res.headers["x-head"]}|${res.headers["x-second"]}|${await readBody(res)}`
            )
          )
          .on("error", reject);
      });
      expect(r2).toBe("ok|v2|done");
    } finally {
      await close();
    }
  });

  it("validates all links before sending early hints and processing", async () => {
    const server = http.createServer((_req, res) => {
      for (const link of ["invalid", "</>; ", ["</one>", "rel=preload; </two>"]]) {
        expect(() => res.writeEarlyHints({ link })).toThrow(
          expect.objectContaining({ code: "ERR_INVALID_ARG_VALUE" })
        );
      }
      res.writeEarlyHints(
        { link: "</style.css>; rel=preload; as=style", "x-hint": "1" },
        () => {
          res.writeProcessing(() => {
            res.writeHead(200, { "content-type": "text/plain" });
            res.end("early-ok");
          });
        }
      );
    });
    const { port, close } = await listenServer(server);
    try {
      const raw = await rawHttpExchange(
        port,
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
      );
      expect(raw.startsWith("HTTP/1.1 103 Early Hints\r\n")).toBe(true);
      expect(raw.match(/103 Early Hints/g)?.length).toBe(1);
      expect(raw).toContain("Link: </style.css>; rel=preload; as=style");
      expect(raw).toContain("HTTP/1.1 102 Processing\r\n\r\n");
      expect(raw).toContain("HTTP/1.1 200 OK");
      expect(raw).toContain("early-ok");
    } finally {
      await close();
    }
  });

  it("supports checkExpectation event and maxConnections drop event", async () => {
    let sawExpect = "";
    const expectServer = new http.Server((_req, res) => res.end("normal"));
    expectServer.on("checkExpectation", (req: any, res: any) => {
      sawExpect = req.headers.expect;
      res.writeHead(200);
      res.end("custom-expect-handled");
    });
    const eSrv = await listenServer(expectServer);

    const dropped: any[] = [];
    const maxConnServer = http.createServer((_req, _res) => {
      // hold connection open
    });
    maxConnServer.maxConnections = 1;
    maxConnServer.on("drop", (info: any) => dropped.push(info));
    const mSrv = await listenServer(maxConnServer);

    let holdSock: any;
    let extraSock: any;
    try {
      const raw = await rawHttpExchange(
        eSrv.port,
        "POST / HTTP/1.1\r\nHost: localhost\r\nExpect: custom-val\r\nConnection: close\r\n\r\n"
      );
      expect(sawExpect).toBe("custom-val");
      expect(raw).toContain("custom-expect-handled");

      holdSock = net.connect(mSrv.port, "127.0.0.1");
      await new Promise<void>((r) => holdSock.once("connect", r));
      // Wait briefly so server increments connection counter before second connect
      await new Promise((r) => setTimeout(r, 20));
      extraSock = net.connect(mSrv.port, "127.0.0.1");
      extraSock.on("error", () => {});
      await new Promise<void>((r) => setTimeout(r, 50));
      expect(dropped.length).toBeGreaterThanOrEqual(1);
      expect(typeof dropped[0].remotePort).toBe("number");
    } finally {
      try {
        holdSock?.destroy();
        extraSock?.destroy();
        maxConnServer.closeAllConnections();
      } catch {}
      await eSrv.close();
      await mSrv.close();
    }
  });

  it("keeps unjoined header and trailer values on incoming requests and responses", async () => {
    const server = http.createServer((req, res) => {
      res.writeHead(200, { "X-List": ["one", "two"], Trailer: "X-End" });
      res.write(JSON.stringify(req.headersDistinct["x-item"]));
      res.addTrailers({ "X-End": "done" });
      res.end();
    });
    const { port, close } = await listenServer(server);
    try {
      const response = await new Promise<http.IncomingMessage>((resolve, reject) => {
        http.get({ host: "127.0.0.1", port, headers: { "X-Item": ["a", "b"], TE: "trailers" } }, resolve)
          .on("error", reject);
      });
      expect(await readBody(response)).toBe('["a","b"]');
      expect(response.headers["x-list"]).toBe("one, two");
      expect(response.headersDistinct["x-list"]).toEqual(["one", "two"]);
      expect(response.trailersDistinct["x-end"]).toEqual(["done"]);
    } finally {
      await close();
    }
  });

  it("supports insecureHTTPParser: true (bare LF, multi-space, CTL header, obs-fold, chunked, keep-alive)", async () => {
    const server = http.createServer(
      { insecureHTTPParser: true, maxRequestsPerSocket: 2 },
      (req, res) => {
        const chunks: Buffer[] = [];
        req.on("data", (d: any) => chunks.push(d));
        req.on("end", () => {
          res.end(
            JSON.stringify({
              url: req.url,
              ctl: req.headers["x-ctl"],
              fold: req.headers["x-fold"],
              body: Buffer.concat(chunks).toString(),
              trailer: req.trailers["x-tr"],
            })
          );
        });
      }
    );
    const { port, close } = await listenServer(server);
    try {
      const raw = await rawHttpExchange(
        port,
        "POST  /one  HTTP/1.1\nHost: localhost\nX-Ctl: x\x01y\nX-Fold: a\n b\nTransfer-Encoding: chunked\n\n2\nhi\n0\nX-Tr: ok\n\n" +
          "GET /two HTTP/1.1\nHost: localhost\nConnection: close\n\n"
      );
      expect(raw).toContain('"url":"/one"');
      expect(raw).toContain('"ctl":"x\\u0001y"');
      expect(raw).toContain('"fold":"a b"');
      expect(raw).toContain('"body":"hi"');
      expect(raw).toContain('"trailer":"ok"');
      expect(raw).toContain('"url":"/two"');
    } finally {
      await close();
    }
  });
});

describe("node:https Server, Agent, and globalAgent parity", () => {
  it("uses the requested TLS identity before sending HTTPS request bytes", async () => {
    const cert = fs.readFileSync(path.join(TLS_DATA_DIR, "alt_server.pem"));
    const key = fs.readFileSync(path.join(TLS_DATA_DIR, "alt_server.key"));
    const ca = fs.readFileSync(path.join(TLS_DATA_DIR, "root.pem"));
    const seen: string[] = [];
    const server = https.createServer({ cert, key }, (req, res) => {
      seen.push(req.url || "");
      res.end("ok");
    });
    const { port, close } = await listenServer(server);
    const agent = new https.Agent({ ca, keepAlive: true });
    const get = (path: string, servername: string, checkServerIdentity?: () => Error) =>
      new Promise<string>((resolve, reject) => {
        https.get({ host: "127.0.0.1", agent, port, path, servername, checkServerIdentity }, res => {
          readBody(res).then(resolve, reject);
        }).on("error", reject);
      });
    try {
      expect(await get("/ok", "alt.localhost")).toBe("ok");
      await expect(get("/wrong", "localhost")).rejects.toThrow();
      await expect(get("/empty", "")).rejects.toThrow();
      await expect(get("/custom", "alt.localhost", () => new Error("denied"))).rejects.toThrow("denied");
      expect(seen).toEqual(["/ok"]);
    } finally {
      agent.destroy();
      await close();
    }
  });

  it("exports Server and globalAgent on node:https and runs HTTPS server lifecycle", async () => {
    expect(typeof https.Server).toBe("function");
    expect(https.globalAgent).toBeInstanceOf(https.Agent);
    expect((https.globalAgent as any).protocol).toBe("https:");
    expect((https.globalAgent as any).defaultPort).toBe(443);
    expect((https.globalAgent as any).keepAlive).toBe(true);
    expect(
      (https.globalAgent as any).getName({ host: "example.com", port: 8443 })
    ).toBe("example.com:8443" + ":".repeat(21));

    const cert = fs.readFileSync(path.join(TLS_DATA_DIR, "server.pem"));
    const key = fs.readFileSync(path.join(TLS_DATA_DIR, "server.key"));
    const ca = fs.readFileSync(path.join(TLS_DATA_DIR, "root.pem"));

    const server = new https.Server({ cert, key });
    expect(server).toBeInstanceOf(https.Server);
    server.on("request", (req: any, res: any) => {
      expect(req.socket._secureEstablished).toBe(true);
      expect(req.socket.servername).toBe(false);
      res.writeHead(200, { "x-https": "yes" });
      res.end("https-server:" + req.url);
    });
    const { port, close } = await listenServer(server);
    try {
      expect(server.listening).toBe(true);
      const customAgent = new https.Agent({ ca, keepAlive: true });
      const result = await new Promise<string>((resolve, reject) => {
        https
          .get(
            {
              host: "127.0.0.1",
              port,
              path: "/tls-path",
              servername: "",
              agent: customAgent,
            },
            async (res: any) => {
              resolve(`${res.statusCode}|${res.headers["x-https"]}|${await readBody(res)}`);
            }
          )
          .on("error", reject);
      });
      expect(result).toBe("200|yes|https-server:/tls-path");
      customAgent.destroy();
    } finally {
      await close();
      expect(server.listening).toBe(false);
    }
  });

  it("preserves headers passed as 3rd argument when writeHead statusMessage is undefined and supports flat header arrays", async () => {
    const server = http.createServer((req: any, res: any) => {
      if (req.url === "/undef-msg") {
        res.writeHead(401, undefined as any, {
          "content-type": "application/json",
          "x-custom": "ok",
        });
        res.end('{"ok":false}');
        return;
      }
      res.writeHead(200, [
        "content-type",
        "text/plain",
        "x-dup",
        "one",
        "x-dup",
        "two",
      ] as any);
      res.end("array-ok");
    });
    const { port, close } = await listenServer(server);
    try {
      const r1 = await new Promise<{ status: number; headers: any; body: string }>((resolve, reject) => {
        http
          .get({ host: "127.0.0.1", port, path: "/undef-msg" }, async (res: any) => {
            resolve({
              status: res.statusCode,
              headers: res.headers,
              body: await readBody(res),
            });
          })
          .on("error", reject);
      });
      expect(r1.status).toBe(401);
      expect(r1.headers["content-type"]).toBe("application/json");
      expect(r1.headers["x-custom"]).toBe("ok");
      expect(r1.body).toBe('{"ok":false}');

      const r2 = await new Promise<{ status: number; headers: any; body: string }>((resolve, reject) => {
        http
          .get({ host: "127.0.0.1", port, path: "/flat-array" }, async (res: any) => {
            resolve({
              status: res.statusCode,
              headers: res.headers,
              body: await readBody(res),
            });
          })
          .on("error", reject);
      });
      expect(r2.status).toBe(200);
      expect(r2.headers["content-type"]).toBe("text/plain");
      expect(String(r2.headers["x-dup"])).toContain("one");
      expect(String(r2.headers["x-dup"])).toContain("two");
      expect(r2.body).toBe("array-ok");
    } finally {
      await close();
    }
  });

  it("exposes IncomingMessage as a Readable stream supporting finished, pipe, async iteration, and delayed readers", async () => {
    const server = http.createServer(async (req: any, res: any) => {
      expect(req instanceof Readable).toBe(true);
      expect(typeof req.pipe).toBe("function");
      expect(typeof req.closed).toBe("boolean");

      if (req.url === "/delayed-eos") {
        // Yield across timer ticks before attaching finished() and 'data'
        await new Promise((r) => setTimeout(r, 15));
        const chunks: Buffer[] = [];
        await new Promise<void>((resolve, reject) => {
          const cleanup = finished(req, { readable: true, writable: false }, (err?: any) => {
            cleanup();
            if (err) reject(err);
            else resolve();
          });
          req.on("data", (chunk: any) => {
            chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
          });
        });
        res.writeHead(200, { "content-type": "application/json" });
        res.end(Buffer.concat(chunks));
        return;
      }

      if (req.url === "/pipe") {
        const pt = new PassThrough();
        const out: Buffer[] = [];
        pt.on("data", (c: any) => out.push(Buffer.isBuffer(c) ? c : Buffer.from(c)));
        pt.on("end", () => res.end(Buffer.concat(out)));
        req.pipe(pt);
        return;
      }

      if (req.url === "/async-iter") {
        const parts: Buffer[] = [];
        for await (const chunk of req) {
          parts.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
        }
        res.end(Buffer.concat(parts));
        return;
      }

      if (req.url === "/read-empty") {
        expect(req.read()).toBe(null);
        res.end("empty-ok");
        return;
      }

      res.end("fallback");
    });

    const { port, close } = await listenServer(server);
    try {
      const sendPost = (reqPath: string, payload: string) =>
        new Promise<{ status: number; body: string; resIsReadable: boolean; finishedOk: boolean }>((resolve, reject) => {
          const clientReq = http.request(
            { host: "127.0.0.1", port, path: reqPath, method: "POST" },
            (res: any) => {
              const resIsReadable = res instanceof Readable;
              const chunks: Buffer[] = [];
              const cleanup = finished(res, { readable: true, writable: false }, (err?: any) => {
                cleanup();
                if (err) reject(err);
                else resolve({
                  status: res.statusCode,
                  body: Buffer.concat(chunks).toString("utf8"),
                  resIsReadable,
                  finishedOk: true,
                });
              });
              res.on("data", (c: any) => chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c)));
            },
          );
          clientReq.on("error", reject);
          clientReq.end(payload);
        });

      const d = await sendPost("/delayed-eos", '{"id":"ses_123"}');
      expect(d.status).toBe(200);
      expect(d.body).toBe('{"id":"ses_123"}');
      expect(d.resIsReadable).toBe(true);
      expect(d.finishedOk).toBe(true);

      const p = await sendPost("/pipe", "pipe-payload");
      expect(p.body).toBe("pipe-payload");

      const a = await sendPost("/async-iter", "iter-payload");
      expect(a.body).toBe("iter-payload");

      const e = await sendPost("/read-empty", "");
      expect(e.body).toBe("empty-ok");
    } finally {
      await close();
    }
  });

  it("keeps streaming SSE responses open past keepAliveTimeout", async () => {
    const server = http.createServer((_req: any, res: any) => {
      res.writeHead(200, { "content-type": "text/event-stream" });
      res.write("data: first\n\n");
      setTimeout(() => {
        if (!res.destroyed) {
          res.end("data: second\n\n");
        }
      }, 220);
    });
    server.keepAliveTimeout = 60;
    const { port, close } = await listenServer(server);
    try {
      const response = await fetch(`http://127.0.0.1:${port}/events`);
      expect(response.status).toBe(200);
      const body = await response.text();
      expect(body).toBe("data: first\n\ndata: second\n\n");
    } finally {
      await close();
    }
  });
});

it("closes an abandoned proxy response without reporting a successful finish", async () => {
  const events: string[] = [];
  let client: http.ClientRequest;
  const upstream = await listenServer(http.createServer((_req, res) => {
    setImmediate(() => {
      client.abort();
      res.end("late");
    });
  }));
  let proxy: Awaited<ReturnType<typeof listenServer>> | undefined;
  try {
    const closed = Promise.withResolvers<void>();
    proxy = await listenServer(http.createServer((_req, res) => {
      res.on("finish", () => events.push("finish"));
      res.on("close", () => {
        events.push("close");
        closed.resolve();
      });
      http.get({ host: "127.0.0.1", port: upstream.port }, inner => inner.pipe(res))
        .on("error", closed.reject);
    }));
    client = http.get({ host: "127.0.0.1", port: proxy.port });
    client.on("error", (error: NodeJS.ErrnoException) => {
      if (error.code !== "ECONNRESET") closed.reject(error);
    });
    await closed.promise;
    expect(events).toEqual(["close"]);
  } finally {
    await Promise.all([upstream.close(), proxy?.close()]);
  }
});
