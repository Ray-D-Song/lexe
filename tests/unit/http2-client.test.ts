import { readFileSync } from "node:fs";
import http2 from "node:http2";
import net from "node:net";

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
      req.write("hello-");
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
