import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import http2 from "node:http2";
import net from "node:net";
import tls from "node:tls";

it("http2.connect accepts URL authority, createConnection handoff, and streaming body", async () => {
  const server = http2.createServer((req, res) => {
    res.writeHead(200);
    res.end(`echo:${req.method}:${req.url}`);
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const addr = server.address() as { port: number };
  const url = new URL(`http://127.0.0.1:${addr.port}`);

  try {
    const body = await new Promise<string>((resolve, reject) => {
      const sock = net.connect({ host: "127.0.0.1", port: String(addr.port) });
      const session = http2.connect(url, {
        createConnection: () => sock,
      });
      session.on("error", reject);
      const req = session.request(
        {
          ":method": "POST",
          ":path": "/submit",
          ":scheme": "http",
          ":authority": url.host,
        },
        { endStream: false }
      );
      expect((req as any)._writableState.decodeStrings).toBe(false);
      req.write("68656c6c6f2d", "hex");
      req.end("h2");
      const out: Buffer[] = [];
      let status: unknown;
      req.on("response", (h: Record<string, unknown>) => {
        status = h[":status"];
      });
      req.on("data", (chunk: Buffer) => out.push(chunk));
      req.on("end", () => {
        expect(status).toBe(200);
        session.close(() => {
          sock.destroy();
          resolve(Buffer.concat(out).toString("utf8"));
        });
      });
      req.on("error", reject);
    });
    expect(body).toBe("echo:POST:/submit");
  } finally {
    server.close();
  }
});

it("uses the connected authority for request() and honors stream and session idle timers", async () => {
  const server = http2.createServer();
  let release: () => void;
  let headers: http2.IncomingHttpHeaders = {};
  server.on("stream", (stream, h) => {
    headers = h;
    release = () => stream.end("last");
    stream.write("first");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const authority = `127.0.0.1:${(server.address() as { port: number }).port}`;
  const client = http2.connect(`http://${authority}`);
  try {
    const seen = await new Promise<string[]>((resolve, reject) => {
      const events: string[] = [];
      client.on("error", reject);
      const cancelled = () => events.push("cancelled");
      client.setTimeout(1, cancelled);
      client.setTimeout(0, cancelled);
      const stream = client.request();
      stream.on("error", reject);
      stream.on("data", (chunk) => {
        events.push(chunk.toString());
        if (events.length === 1) {
          stream.setTimeout(20, () => {
            events.push("stream timeout");
            release();
          });
        }
      });
      stream.on("end", () => {
        events.push("end");
        client.setTimeout(20, () => {
          events.push("session timeout");
          resolve(events);
        });
      });
    });
    expect(headers[":authority"]).toBe(authority);
    expect(headers[":method"]).toBe("GET");
    expect(headers[":path"]).toBe("/");
    expect(seen).toEqual(["first", "stream timeout", "last", "end", "session timeout"]);
  } finally {
    client.destroy();
    server.close();
  }
});

it("removes one-shot server timeouts so subsequent idle sessions close automatically", async () => {
  const server = http2.createServer();
  server.setTimeout(30);
  let timeouts = 0;
  server.once("timeout", (session: http2.ServerHttp2Session) => {
    timeouts++;
    session.close();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  const idle = () =>
    new Promise<void>((resolve, reject) => {
      const client = http2.connect(`http://127.0.0.1:${port}`);
      client.once("error", reject);
      client.once("close", resolve);
    });
  try {
    await idle();
    expect(server.listenerCount("timeout")).toBe(0);
    await idle();
    expect(timeouts).toBe(1);
  } finally {
    server.close();
  }
});

it("applies backpressure in both directions during a streaming HTTP/2 echo", async () => {
  const { pipeline } = await import("node:stream");
  const server = http2.createServer((req, res) => {
    pipeline(req, res, (error) => {
      if (error) res.destroy(error);
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  const client = http2.connect(`http://127.0.0.1:${port}`);
  try {
    const stream = client.request({ ":method": "POST" });
    stream.setEncoding("utf8");
    const body = new Promise<string>((resolve, reject) => {
      let received = "";
      stream.on("error", reject);
      stream.on("data", (chunk) => { received += chunk; });
      stream.on("end", () => resolve(received));
    });
    const block = "x".repeat(stream.writableHighWaterMark);
    expect(stream.write(block)).toBe(false);
    expect(stream.writableNeedDrain).toBe(true);
    await new Promise<void>((resolve) => stream.once("drain", resolve));
    expect(stream.writableLength).toBe(0);
    expect(stream.writableNeedDrain).toBe(false);
    stream.end("完");
    expect(await body).toBe(block + "完");
  } finally {
    client.destroy();
    server.close();
  }
});

it("closes a rejected POST even when the writer is idle or blocked on the receive window", async () => {
  for (const compat of [false, true]) {
    const server = http2.createServer();
    if (compat) {
      server.on("request", (_req, res) => {
        res.writeHead(400);
        res.end();
      });
    } else {
      server.on("stream", (stream) => {
        stream.respond({ ":status": 400 });
        stream.end();
      });
    }
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
    try {
      for (const size of [5, 139837]) {
        const req = client.request({ ":method": "POST" });
        let status: unknown;
        const events: string[] = [];
        const closed = new Promise<void>((resolve, reject) => {
          req.once("response", (headers) => {
            status = headers[":status"];
            events.push("response");
          });
          req.once("end", () => events.push("end"));
          req.once("aborted", () => events.push("aborted"));
          req.once("error", reject);
          req.once("close", () => {
            events.push("close");
            resolve();
          });
        });
        req.resume();
        // No end(). The response and subsequent NO_ERROR must release the writer.
        req.write(Buffer.alloc(size));
        await closed;
        expect(status).toBe(400);
        expect(events).toEqual(["response", "end", "aborted", "close"]);
        expect(req.rstCode).toBe(0);
        expect(req.aborted).toBe(true);
      }
    } finally {
      client.destroy();
      server.close();
    }
  }
});

it("pipelines SETTINGS before the request and unbinds its socket before the peer closes", async () => {
  const server = net.createServer({ allowHalfOpen: true });
  const accepted = once(server, "connection");
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as net.AddressInfo).port}`);
  const socket = client.socket;
  assert.ok(socket);
  const callbacks: number[] = [];
  let peer: net.Socket | undefined;
  try {
    for (const initialWindowSize of [1234, 5678, 9999]) {
      client.settings({ initialWindowSize }, (err, settings) => {
        assert.ifError(err);
        callbacks.push(settings.initialWindowSize!);
      });
    }
    const req = client.request();
    req.resume();
    req.end();
    const [[remote]] = await Promise.all([accepted, once(req, "ready")]);
    peer = remote;

    // Withhold all ACKs until HEADERS arrives. Do not assume TCP read boundaries.
    const updates: number[] = [];
    async function read(size: number): Promise<Buffer> {
      if (!size) return Buffer.alloc(0);
      let data;
      while ((data = remote.read(size)) === null) await once(remote, "readable");
      return data;
    }
    await read(24); // client connection preface
    while (true) {
      const header = await read(9);
      const payload = await read(header.readUIntBE(0, 3));
      if (header[3] === 1) break;
      if (header[3] === 4) updates.push(http2.getUnpackedSettings(payload).initialWindowSize ?? 65535);
    }
    const eof = once(remote, "end");
    remote.resume();
    expect(updates).toEqual([65535, 1234, 5678, 9999]);
    expect(callbacks).toEqual([]);
    const ack = Buffer.from([0, 0, 0, 4, 1, 0, 0, 0, 0]);
    const closed = once(req, "close");
    remote.write(Buffer.concat([
      Buffer.from([0, 0, 0, 4, 0, 0, 0, 0, 0]), ack, ack, ack,
      Buffer.from([0, 0, 1, 1, 5, 0, 0, 0, 1, 0x88]), // 200, END_STREAM
    ]));
    await closed;
    // The final update remains unacknowledged. It cannot keep the
    // session open indefinitely or produce a successful callback.
    expect(callbacks).toEqual([1234, 5678]);
    expect(client.pendingSettingsAck).toBe(true);

    const done = once(client, "close");
    client.close();
    expect(client.socket).toBe(socket);
    await new Promise<void>(resolve => setImmediate(resolve));
    expect(client.socket).toBeUndefined();
    const unbound = { code: "ERR_HTTP2_SOCKET_UNBOUND" };
    assert.throws(() => socket.bytesRead, unbound);
    assert.throws(() => Reflect.set(socket, "test", true), unbound);
    assert.throws(() => socket instanceof net.Socket, unbound);
    await eof;
    remote.end();
    await done;
    expect(callbacks).toEqual([1234, 5678]);
  } finally {
    peer?.destroy();
    client.destroy();
    server.close();
  }
});

it("cancels a reserved push before its HEADERS can open and keeps the session usable", async () => {
  const server = http2.createServer();
  const events: string[] = [];
  server.on("stream", (stream, headers) => {
    if (headers[":path"] === "/next") {
      stream.end("still open");
      return;
    }
    stream.pushStream({ ":path": "/pushed" }, (err, push) => {
      assert.ifError(err);
      push.once("aborted", () => events.push("aborted"));
      push.once("error", (error: NodeJS.ErrnoException) => events.push(error.code!));
      push.once("close", () => {
        events.push("reset:" + push.rstCode);
        stream.end("original");
      });
      push.respond();
    });
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  // A zero active limit holds the response in the queue even on a fast
  // connection. The reservation limit independently rejects the promise.
  const client = http2.connect("http://127.0.0.1:" + (server.address() as { port: number }).port, {
    settings: { maxConcurrentStreams: 0 },
    maxReservedRemoteStreams: 0,
  });
  client.on("stream", () => events.push("unexpected push"));
  try {
    for (const [path, expected] of [["/", "original"], ["/next", "still open"]]) {
      const req = client.request({ ":path": path });
      req.end();
      let body = "";
      for await (const chunk of req) body += chunk;
      expect(body).toBe(expected);
    }
    expect(events).toEqual(["aborted", "reset:" + http2.constants.NGHTTP2_CANCEL]);
  } finally {
    client.destroy();
    server.close();
  }
});

it("delivers a peer reset before a session error received in the same read", async () => {
  for (const code of [http2.constants.NGHTTP2_NO_ERROR, http2.constants.NGHTTP2_CANCEL]) {
    const server = net.createServer();
    const accepted = once(server, "connection");
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
    try {
      const req = client.request({ ":method": "POST" });
      const events: string[] = [];
      const closed = new Promise<void>((resolve, reject) => {
        client.once("error", (err: NodeJS.ErrnoException) => events.push(String(err.code)));
        client.once("close", () => { events.push("session"); resolve(); });
        req.once("error", reject);
        req.once("response", (h) => events.push(String(h[":status"])));
        req.once("end", () => events.push("end"));
        req.once("close", () => events.push(`reset:${req.rstCode}`));
      });
      req.resume();
      req.write(Buffer.alloc(139837));
      const [[peer]] = await Promise.all([accepted, once(req, "ready")]);
      peer.resume();
      // Return SETTINGS, ACK, a complete 400 response, RST_STREAM and a
      // non-graceful GOAWAY together while stream 1 is still uploading.
      peer.end(Buffer.from([
        0, 0, 0, 4, 0, 0, 0, 0, 0,
        0, 0, 0, 4, 1, 0, 0, 0, 0,
        0, 0, 1, 1, 5, 0, 0, 0, 1, 0x8c,
        0, 0, 4, 3, 0, 0, 0, 0, 1, 0, 0, 0, code,
        0, 0, 8, 7, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2,
      ]));
      await closed;
      expect(events).toEqual(["400", "end", `reset:${code}`, "ERR_HTTP2_SESSION_ERROR", "session"]);
    } finally {
      client.destroy();
      server.close();
    }
  }
});

it("keeps a buffered rejection readable after either an open or ending upload stops", async () => {
  const server = http2.createServer();
  server.on("stream", (stream) => {
    stream.respond({ ":status": 400, "content-length": 6 });
    stream.end("denied");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
  try {
    for (const ending of [false, true]) {
      const req = client.request({ ":method": "POST" });
      const events: string[] = [];
      req.once("end", () => events.push("end"));
      req.once("close", () => events.push("close"));
      const closed = once(req, "close");
      if (ending) {
        const response = once(req, "response");
        req.end(Buffer.alloc(139837));
        await response;
        // Attach the iterator after flow control has stopped the writer.
        const deadline = Date.now() + 2000;
        while (!req.destroyed && (req.writableLength || !req.readableLength) && Date.now() < deadline) {
          await new Promise<void>((resolve) => setTimeout(resolve, 1));
        }
        expect(req.writableLength).toBe(0);
        expect(req.readableLength).toBe(6);
        expect(req.destroyed).toBe(false);
        expect(req.writableFinished).toBe(false);
      } else {
        const aborted = once(req, "aborted");
        req.write("part");
        await aborted;
      }
      expect(req.writable).toBe(false);
      const chunks: Buffer[] = [];
      for await (const chunk of req) chunks.push(chunk);
      await closed;
      expect(Buffer.concat(chunks).toString()).toBe("denied");
      expect(events).toEqual(["end", "close"]);
      expect(req.aborted).toBe(!ending);
      expect(req.rstCode).toBe(0);
    }
  } finally {
    client.destroy();
    server.close();
  }
});

it("does not report a complete response when NO_ERROR interrupts the declared body", async () => {
  const server = http2.createServer();
  let stop!: () => void;
  server.on("stream", (stream) => {
    stop = () => stream.close(http2.constants.NGHTTP2_NO_ERROR);
    stream.respond({ ":status": 200, "content-length": 9 });
    stream.write("short");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
  try {
    const req = client.request({ ":method": "POST" });
    const seen: string[] = [];
    const closed = new Promise<void>((resolve) => req.once("close", resolve));
    // Close from the peer's next turn, outside the client's data callback.
    req.once("data", () => setImmediate(stop));
    req.once("end", () => seen.push("end"));
    req.once("error", (err: NodeJS.ErrnoException) => seen.push(err.code!));
    req.write("part");
    await closed;
    expect(seen).toEqual(["ERR_HTTP2_STREAM_ERROR"]);
    expect(req.rstCode).toBe(http2.constants.NGHTTP2_PROTOCOL_ERROR);
  } finally {
    client.destroy();
    server.close();
  }
});

it("keeps an explicitly paused request readable after the response finishes", async () => {
  const payload = Buffer.alloc(139837, 0x61);
  let resume!: () => void;
  let received!: Promise<Buffer>;
  const server = http2.createServer((req, res) => {
    req.pause();
    const chunks: Buffer[] = [];
    received = new Promise<Buffer>((resolve, reject) => {
      req.on("data", (chunk) => chunks.push(chunk));
      req.once("error", reject);
      req.once("end", () => resolve(Buffer.concat(chunks)));
    });
    resume = () => req.resume();
    res.end();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
  try {
    const req = client.request({ ":method": "POST" });
    await new Promise<void>((resolve, reject) => {
      req.once("end", resolve);
      req.once("error", reject);
      req.resume();
      req.end(payload);
    });
    resume();
    expect((await received).equals(payload)).toBe(true);
  } finally {
    client.destroy();
    server.close();
  }
});

it("closes both compatibility wrappers after a peer disconnects mid-response", async () => {
  const server = http2.createServer();
  const closed = new Promise<void>((resolve, reject) => {
    server.once("request", (req, res) => {
      Promise.all([once(req, "close"), once(res, "close")]).then(() => resolve(), reject);
      res.writeHead(200);
      res.write("partial");
    });
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
  try {
    const request = client.request();
    const [chunk] = await once(request, "data");
    client.destroy();
    expect(chunk.toString()).toBe("partial");
    await closed;
  } finally {
    client.destroy();
    server.close();
  }
});

it("closes the upload stream before the session when the response ends first", async () => {
  const upload = Buffer.alloc(139837, 0x61);
  const reply = Buffer.alloc(8191, 0xa5);
  const server = http2.createServer();
  const received = new Promise<Buffer>((resolve, reject) => {
    server.once("stream", (stream) => {
      const chunks: Buffer[] = [];
      stream.on("data", (chunk) => chunks.push(chunk));
      stream.once("end", () => resolve(Buffer.concat(chunks)));
      stream.once("error", reject);
      stream.respond({ ":status": 400, "content-length": reply.length });
      stream.end(reply);
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as { port: number }).port}`);
  try {
    const req = client.request({ ":method": "POST" });
    const events: string[] = [];
    const chunks: Buffer[] = [];
    const closed = new Promise<void>((resolve, reject) => {
      client.once("error", reject);
      client.once("close", () => {
        events.push("session");
        resolve();
      });
      req.once("error", reject);
      req.on("data", (chunk) => chunks.push(chunk));
      req.once("close", () => events.push(`stream:${req.rstCode}`));
      req.once("end", () => {
        events.push("end");
        req.end(upload);
        // Drain the connection from both peers while the POST is in flight.
        client.close();
        server.close();
      });
    });
    const [body] = await Promise.all([received, closed]);
    expect(events).toEqual(["end", "stream:0", "session"]);
    expect(Buffer.concat(chunks).equals(reply)).toBe(true);
    expect(body.equals(upload)).toBe(true);
  } finally {
    client.destroy();
    if (server.listening) server.close();
  }
});

it("sends the initial SETTINGS and an error GOAWAY when the session listener rejects a peer", async () => {
  const settings = { maxConcurrentStreams: 123 };
  const server = http2.createServer({ settings });
  const events: string[] = [];
  server.on("session", session => {
    session.once("error", error => events.push(error.message));
    session.once("close", () => events.push("closed"));
    session.destroy(new Error("rejected"));
    events.push("returned");
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const client = net.connect((server.address() as net.AddressInfo).port, "127.0.0.1");
  try {
    const chunks: Buffer[] = [];
    client.on("data", chunk => chunks.push(chunk));
    await once(client, "close");
    const reply = Buffer.concat(chunks);
    expect(events).toEqual(["returned", "rejected", "closed"]);
    expect(reply.subarray(0, 9).toString("hex")).toBe("000006040000000000");
    expect(reply.subarray(9, 15).equals(http2.getPackedSettings(settings))).toBe(true);
    // GOAWAY with last stream 0 and INTERNAL_ERROR (2).
    expect(reply.subarray(15).toString("hex")).toBe("0000080700000000000000000000000002");
  } finally {
    client.destroy();
    server.close();
  }
});

it("lets a connection listener end the socket before the HTTP/2 transport takes over", async () => {
  const server = http2.createServer({ allowHalfOpen: true });
  const events: string[] = [];
  const sessionClosed = new Promise<void>(resolve => {
    server.on("session", session => {
      events.push("session");
      session.once("close", () => {
        events.push("session.close");
        resolve();
      });
    });
  });
  server.on("connection", socket => {
    events.push("connection");
    socket.once("close", () => events.push("socket.close"));
    process.nextTick(() => socket.end("denied"));
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const client = net.connect((server.address() as net.AddressInfo).port, "127.0.0.1");
  try {
    const data: Buffer[] = [];
    client.on("data", chunk => data.push(chunk));
    await Promise.all([once(client, "close"), sessionClosed]);
    expect(Buffer.concat(data).toString()).toBe("denied");
    expect(events).toEqual(["session", "connection", "socket.close", "session.close"]);
  } finally {
    client.destroy();
    server.close();
  }
});

it("sends the response to a complete HTTP/2 request received with TLS EOF", async () => {
  const fixture = (file: string) => readFileSync(`libs/lexe_test_tls/data/${file}`);
  const server = http2.createSecureServer({ key: fixture("server.key"), cert: fixture("server.pem") });
  const events: string[] = [];
  const sessionClosed = new Promise<void>(resolve => {
    server.on("session", session => {
      events.push("session");
      session.once("close", () => {
        events.push("session.close");
        resolve();
      });
    });
  });
  server.on("secureConnection", socket => {
    events.push("secureConnection");
    socket.on("end", () => events.push("end"));
    socket.on("close", () => events.push("socket.close"));
  });
  server.on("stream", stream => {
    events.push("stream");
    stream.end("ok");
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const client = tls.connect({
    host: "127.0.0.1", port: (server.address() as { port: number }).port,
    servername: "localhost", ca: fixture("root.pem"), ALPNProtocols: ["h2"],
  });
  try {
    const data: Buffer[] = [];
    client.on("data", chunk => data.push(chunk));
    const closed = once(client, "close");
    await once(client, "secureConnect");
    // Preface, empty SETTINGS, HEADERS (GET https://localhost/) with END_STREAM.
    client.end(Buffer.concat([
      Buffer.from("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"),
      Buffer.from([0, 0, 0, 4, 0, 0, 0, 0, 0]),
      Buffer.from([0, 0, 14, 1, 5, 0, 0, 0, 1, 0x82, 0x87, 0x84, 1, 9]),
      Buffer.from("localhost"),
    ]));
    await Promise.all([closed, sessionClosed]);
    expect(events).toEqual(["session", "secureConnection", "stream", "end", "socket.close", "session.close"]);
    const reply = Buffer.concat(data);
    // DATA on stream 1 with END_STREAM, length 2, payload "ok".
    expect(reply.includes(Buffer.from("0000020001000000016f6b", "hex"))).toBe(true);
  } finally {
    client.destroy();
    server.close();
  }
});

it("closes an active HTTP/2 upload once when the TLS peer starts writing", async () => {
  const fixture = (file: string) => readFileSync(`libs/lexe_test_tls/data/${file}`);
  const server = http2.createSecureServer({
    key: fixture("server.key"),
    cert: fixture("server.pem"),
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  const client = http2.connect(`https://127.0.0.1:${port}`, {
    ca: fixture("root.pem"),
    servername: "localhost",
  });
  try {
    const events: string[] = [];
    await new Promise<void>((resolve, reject) => {
      client.on("error", reject);
      client.once("close", resolve);
      server.on("session", () => events.push("session"));
      server.on("stream", (stream) => {
        stream.on("error", reject);
        stream.once("data", () => {
          stream.write("reply");
          events.push("write");
          process.nextTick(() => request.destroy());
        });
      });
      const request = client.request({ ":method": "POST" });
      request.on("error", reject);
      request.on("close", () => {
        events.push("close");
        client.close();
      });
      request.resume();
      request.write(Buffer.alloc(64 * 1024));
    });
    expect(events).toEqual(["session", "write", "close"]);
  } finally {
    client.destroy();
    server.close();
  }
});

it("finishes concurrent Duplex exchanges before exit without a timer keeping the VM alive", () => {
  const { spawnSync } = require("node:child_process");
  const result = spawnSync(process.execPath, ["-e", `
    const { duplexPair } = require("node:stream");
    const http2 = require("node:http2");
    const received = [];
    for (let i = 0; i < 8; i++) {
      const [client, peer] = duplexPair();
      const server = http2.createServer();
      server.on("stream", stream => {
        process.nextTick(() => Promise.resolve().then(() => stream.end(String(i))));
      });
      server.emit("connection", peer);
      const session = http2.connect("http://localhost", { createConnection: () => client });
      const req = session.request();
      req.end();
      let data = "";
      req.on("data", chunk => { data += chunk; });
      req.on("end", () => {
        received.push(data);
        session.destroy();
        client.destroy();
        peer.destroy();
      });
    }
    process.on("exit", () => console.log(received.sort().join("")));
  `], { encoding: "utf8", timeout: 5000 });
  expect(result.status).toBe(0);
  expect(result.stdout.trim()).toBe("01234567");
});

it("exits cleanly when the session is destroyed with a drain pending", () => {
  const { spawnSync } = require("node:child_process");
  const result = spawnSync(process.execPath, ["-e", `
    const http2 = require("node:http2");
    const server = http2.createServer();
    server.on("stream", stream => {
      stream.once("drain", () => console.log("unexpected drain"));
      stream.once("close", () => console.log("closed"));
      stream.respond();
      console.log(stream.write(Buffer.alloc(512 * 1024)));
      stream.session.destroy();
    });
    server.listen(0, "127.0.0.1", () => {
      const client = http2.connect("http://127.0.0.1:" + server.address().port);
      client.once("close", () => server.close());
      const req = client.request();
      req.resume();
      req.end();
    });
  `], { encoding: "utf8", timeout: 5000 });
  assert.equal(result.status, 0, result.stderr);
  expect(result.stdout.trim().split(/\r?\n/)).toEqual(["false", "closed"]);
});

it("sends the first HTTP/2 write before buffering the write that triggers backpressure", async () => {
  const { duplexPair } = await import("node:stream");
  const [a, b] = duplexPair();
  const server = http2.createServer();
  const writes: boolean[] = [];
  server.on("stream", (stream) => {
    stream.respond();
    Reflect.get(stream, "_writableState").highWaterMark = 20;
    stream.once("drain", () => stream.end());
    writes.push(stream.write("first"), stream.write("b".repeat(40)));
  });
  server.emit("connection", b);
  const client = http2.connect("http://localhost", { createConnection: () => a });
  try {
    const req = client.request();
    Reflect.get(req, "_readableState").highWaterMark = 20;
    const chunks: string[] = [];
    req.on("data", chunk => chunks.push(chunk.toString()));
    req.end();
    await once(req, "end");
    expect(writes).toEqual([true, false]);
    expect(chunks).toEqual(["first", "b".repeat(40)]);
  } finally {
    client.destroy();
    a.destroy();
    b.destroy();
  }
});

it("delivers peer settings and acknowledges the exact ping payload over a Duplex pair", async () => {
  const { duplexPair } = await import("node:stream");
  const [a, b] = duplexPair();
  const server = http2.createServer({ remoteCustomSettings: [55] });
  const received: number[] = [];
  let inbound = "";
  server.on("session", (session) => {
    session.on("remoteSettings", (settings) => {
      received.push(settings.customSettings?.[55] ?? -1);
    });
    session.on("ping", (payload) => { inbound = payload.toString(); });
  });
  server.emit("connection", b);
  const client = http2.connect("http://localhost", {
    createConnection: () => a,
    settings: { customSettings: { 55: 11 } },
  });
  try {
    const ack = new Promise<void>((resolve, reject) => {
      client.on("error", reject);
      client.settings({ customSettings: { 55: 12 } }, (err) => err ? reject(err) : resolve());
    });
    const payload = await new Promise<Buffer>((resolve, reject) => {
      client.once("connect", () => {
        const view = Buffer.from(".12345678.").subarray(1, 9);
        client.ping(view, (err, _elapsed, bytes) => err ? reject(err) : resolve(bytes));
      });
    });
    await ack;
    expect(received).toEqual([11, 12]);
    expect(client.pendingSettingsAck).toBe(false);
    expect(inbound).toBe("12345678");
    expect(payload.toString()).toBe(inbound);
  } finally {
    client.destroy();
    a.destroy();
    b.destroy();
  }
});

it("reports an invalid preface through sessionError and keeps the server available", async () => {
  const server = http2.createServer();
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  try {
    const port = (server.address() as net.AddressInfo).port;
    const error = new Promise<any>((resolve) => server.once("sessionError", resolve));
    const socket = net.connect(port, "127.0.0.1");
    socket.on("error", () => {});
    socket.end("not an HTTP/2 connection preface\r\n");
    socket.resume();
    expect((await error).code).toBe("ERR_HTTP2_ERROR");
    expect(server.listening).toBe(true);
  } finally {
    server.close();
  }
});

it("delivers the last flow-controlled byte and closes the stream before the session", async () => {
  // One byte beyond the initial HTTP/2 stream window.
  const body = Buffer.alloc(65_536, 97);
  const server = http2.createServer((_req, res) => {
    res.end(body);
    server.close();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as net.AddressInfo).port}`);
  const events: string[] = [];
  const chunks: Buffer[] = [];
  try {
    await new Promise<void>((resolve, reject) => {
      client.once("error", reject);
      client.once("close", () => {
        events.push("session");
        resolve();
      });
      const req = client.request();
      req.once("error", reject);
      req.on("data", (chunk) => chunks.push(chunk));
      req.once("end", () => events.push("end"));
      req.once("close", () => events.push("stream"));
      req.end();
    });
    expect(events).toEqual(["end", "stream", "session"]);
    expect(Buffer.concat(chunks).equals(body)).toBe(true);
  } finally {
    client.destroy();
    if (server.listening) server.close();
  }
});

it("does not turn closing an idle server into an extra peer ping", async () => {
  const server = http2.createServer((_req, res) => res.end("ok"));
  server.on("session", (session) => session.ping(Buffer.from("ordinary"), () => {}));
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as net.AddressInfo).port}`);
  const pings: string[] = [];
  try {
    await new Promise<void>((resolve, reject) => {
      client.on("ping", (payload) => pings.push(payload.toString()));
      client.once("error", reject);
      client.once("close", resolve);
      const req = client.request();
      req.once("error", reject);
      req.once("close", () => {
        client.close();
        server.close();
      });
      req.resume();
      req.end();
    });
    expect(pings).toEqual(["ordinary"]);
  } finally {
    client.destroy();
    if (server.listening) server.close();
  }
});

it("delivers GOAWAY on simultaneous close and publishes normal close before destruction", async () => {
  const dc = await import("node:diagnostics_channel");
  const events: string[] = [];
  const topic = dc.channel("http2.server.stream.close");
  const onClose = ({ stream }: any) => events.push(`diagnostic ${stream.closed} ${stream.destroyed}`);
  topic.subscribe(onClose);
  const server = http2.createServer((req, res) => {
    const { stream } = req;
    const session = stream.session!;
    stream.once("finish", () => events.push("finish"));
    stream.once("close", () => events.push(`close ${stream.destroyed}`));
    res.once("finish", () => session.close());
    res.end();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as net.AddressInfo).port}`);
  let notified = false;
  try {
    await new Promise<void>((resolve, reject) => {
      client.on("goaway", () => { notified = true; });
      client.once("error", reject);
      client.once("close", resolve);
      const req = client.request();
      req.once("error", reject);
      req.once("end", () => client.close());
      req.resume();
      req.end();
    });
    expect(notified).toBe(true);
    expect(events).toEqual(["finish", "diagnostic true false", "close true"]);
  } finally {
    topic.unsubscribe(onClose);
    client.destroy();
    server.close();
  }
});

it("resets only the over-limit stream and preserves the next request's ID and sensitive fields", async () => {
  const server = http2.createServer({ maxHeaderListPairs: 7 });
  const accepted: unknown[] = [];
  server.on("stream", (stream, headers, _flags, raw) => {
    accepted.push([stream.id, raw.slice(0, 2), Reflect.get(headers, http2.sensitiveHeaders)]);
    stream.end("ok");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as net.AddressInfo).port;
  const client = http2.connect(`http://127.0.0.1:${port}`);
  try {
    await once(client, "connect");
    Reflect.get(client, "setNextStreamID").call(client, 7);
    const rejected = client.request({ one: "1", two: "2", three: "3", four: "4" });
    const error = once(rejected, "error");
    const valid = client.request({
      ":path": "/ok",
      "x-private": "value",
      [http2.sensitiveHeaders]: ["x-private"],
    });
    expect([rejected.id, valid.id]).toEqual([7, 9]);
    const done = once(valid, "end");
    valid.resume();
    expect((await error)[0].code).toBe("ERR_HTTP2_STREAM_ERROR");
    expect(rejected.rstCode).toBe(http2.constants.NGHTTP2_ENHANCE_YOUR_CALM);
    await done;
    expect(accepted).toEqual([[9, [":path", "/ok"], ["x-private"]]]);
  } finally {
    client.destroy();
    server.close();
  }
});

it("aligns padded HEADERS and DATA without exposing padding to a Duplex reader", async () => {
  const { duplexPair } = await import("node:stream");
  const [a, b] = duplexPair();
  const { PADDING_STRATEGY_ALIGNED: paddingStrategy } = http2.constants as typeof http2.constants & {
    PADDING_STRATEGY_ALIGNED: number;
  };
  const server = http2.createServer({ paddingStrategy });
  const parts: Buffer[] = [];
  a.on("data", chunk => parts.push(chunk));
  server.on("stream", stream => stream.end("binary body"));
  server.emit("connection", b);
  const client = http2.connect("http://localhost", { paddingStrategy, createConnection: () => a });
  try {
    const request = client.request();
    const body: Buffer[] = [];
    request.on("data", (chunk: Buffer) => body.push(chunk));
    await once(request, "end");
    expect(Buffer.concat(body).toString()).toBe("binary body");
    const wire = Buffer.concat(parts);
    const types: number[] = [];
    for (let offset = 0; offset < wire.length;) {
      const size = wire.readUIntBE(offset, 3) + 9;
      const type = wire[offset + 3];
      if (type === 0 || type === 1) {
        expect(size % 8).toBe(0);
        expect(offset + size).toBeLessThanOrEqual(wire.length);
        types.push(type);
      }
      offset += size;
    }
    expect(types).toEqual([1, 0]);
  } finally {
    client.destroy();
    a.destroy();
    b.destroy();
  }
});

it("cancels a ping without invoking unacknowledged settings on session destruction", async () => {
  const server = http2.createServer();
  const events: string[] = [];
  server.on("session", session => {
    session.settings({}, () => events.push("settings"));
    session.ping(err => events.push((err as any)?.code));
    session.once("close", () => events.push("closed"));
    session.destroy();
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const client = http2.connect(`http://127.0.0.1:${(server.address() as net.AddressInfo).port}`);
  try {
    await new Promise<void>((resolve, reject) => {
      client.once("error", (err: any) => {
        if (err.code !== "ECONNRESET") reject(err);
      });
      client.once("close", resolve);
    });
    expect(events).toEqual(["ERR_HTTP2_PING_CANCEL", "closed"]);
  } finally {
    client.destroy();
    server.close();
  }
});

it("resets a response written after end and calls the write callback before the stream error", async () => {
  const events: string[] = [];
  const server = http2.createServer((_req, res) => {
    res.stream.on("error", (error: NodeJS.ErrnoException) => events.push("stream " + error.code));
    res.end("ok");
    events.push(String(res.write("too late", (error) => events.push("callback " + (error as NodeJS.ErrnoException)?.code))));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as { port: number };
  const session = http2.connect(`http://127.0.0.1:${port}`);
  try {
    const errorCode = await new Promise<string | undefined>((resolve, reject) => {
      session.on("error", reject);
      const req = session.request({ ":path": "/" });
      req.on("error", (error: NodeJS.ErrnoException) => resolve(error.code));
      req.on("end", () => reject(new Error("late write reported success to peer")));
      req.resume();
    });
    expect(errorCode).toBe("ERR_HTTP2_STREAM_ERROR");
    expect(events).toEqual(["false", "callback ERR_STREAM_WRITE_AFTER_END", "stream ERR_STREAM_WRITE_AFTER_END"]);
  } finally {
    session.destroy();
    server.close();
  }
});

it("flushes headers and queued bytes before destroying a stream without an error", async () => {
  const server = http2.createServer();
  server.on("stream", (stream, headers) => {
    (stream as http2.ServerHttp2Stream).respond({ ":status": 200 });
    if (headers[":path"] === "/body") stream.write("reply");
    stream.destroy();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as { port: number };
  const client = http2.connect(`http://127.0.0.1:${port}`);
  try {
    for (const path of ["/body", "/empty"]) {
      const req = client.request({ ":path": path });
      const closed = once(req, "close");
      let status: unknown;
      let data = "";
      req.on("response", (headers) => (status = headers[":status"]));
      req.on("data", (chunk) => (data += chunk));
      await closed;
      expect(status).toBe(200);
      expect(data).toBe(path === "/body" ? "reply" : "");
      expect(req.rstCode).toBe(0);
    }
  } finally {
    client.destroy();
    server.close();
  }
});

it("cancels a queued stream when close runs in the first check phase", async () => {
  const server = http2.createServer();
  let received = false;
  server.on("stream", stream => {
    received = true;
    (stream as http2.ServerHttp2Stream).respond();
    stream.end();
  });
  server.listen(0);
  await once(server, "listening");
  const client = http2.connect(`http://localhost:${(server.address() as net.AddressInfo).port}`);
  try {
    const closed = once(client, "close");
    const request = client.request();
    const events: string[] = [];
    request.on("error", error => events.push((error as NodeJS.ErrnoException).code!));
    request.on("close", () => events.push("close"));
    request.resume();
    setImmediate(() => client.close());
    await closed;
    expect(events).toEqual(["ERR_HTTP2_GOAWAY_SESSION", "close"]);
    expect(received).toBe(false);
  } finally {
    client.destroy();
    server.close();
  }
});
