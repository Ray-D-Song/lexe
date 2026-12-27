import http2, {
  Http2ServerRequest,
  Http2ServerResponse,
  connect,
  constants,
  createSecureServer,
  createServer,
  getDefaultSettings,
  getPackedSettings,
  getUnpackedSettings,
  performServerHandshake,
  sensitiveHeaders,
} from "node:http2";
import net from "node:net";
import { AsyncLocalStorage } from "node:async_hooks";
import { Readable, Stream } from "node:stream";

function requestText(
  client: ReturnType<typeof connect>,
  path: string,
  method = "GET"
) {
  return new Promise<string>((resolve, reject) => {
    const req = client.request(
      { ":method": method, ":path": path },
      { endStream: true }
    );
    const out: Buffer[] = [];
    req.on("data", (chunk: Buffer) => out.push(chunk));
    req.on("end", () => resolve(Buffer.concat(out).toString("utf8")));
    req.on("error", reject);
  });
}

describe("node:http2 parity", () => {
  it("exports all Node.js http2 top-level members in both ESM and CJS", () => {
    const cjs = require("node:http2");
    const expected = {
      Http2ServerRequest,
      Http2ServerResponse,
      connect,
      constants,
      createSecureServer,
      createServer,
      getDefaultSettings,
      getPackedSettings,
      getUnpackedSettings,
      performServerHandshake,
      sensitiveHeaders,
    };

    for (const [name, val] of Object.entries(expected)) {
      expect(val).toBeDefined();
      expect((http2 as Record<string, unknown>)[name]).toBe(val);
      expect(cjs[name]).toBe(val);
    }

    expect(typeof Http2ServerRequest).toBe("function");
    expect(typeof Http2ServerResponse).toBe("function");
    expect(typeof performServerHandshake).toBe("function");
    expect(Object.getOwnPropertyNames(constants).length).toBe(253);
    expect(constants.HTTP2_HEADER_CONTENT_TYPE).toBe("content-type");
    expect(constants.NGHTTP2_NO_ERROR).toBe(0);
    expect(constants.HTTP_STATUS_OK).toBe(200);
    expect(constants.DEFAULT_SETTINGS_MAX_CONCURRENT_STREAMS).toBe(4294967295);
  });

  it("packs and unpacks HTTP/2 settings frames and rejects invalid lengths", () => {
    const defaults = getDefaultSettings();
    expect(defaults.headerTableSize).toBe(4096);
    expect(defaults.enablePush).toBe(true);
    expect(defaults.maxConcurrentStreams).toBe(4294967295);

    const packed = getPackedSettings({
      headerTableSize: 8192,
      enablePush: false,
      maxConcurrentStreams: 50,
    });
    expect(Buffer.isBuffer(packed)).toBe(true);
    expect(packed.length).toBe(18);

    const unpacked = getUnpackedSettings(packed);
    expect(unpacked.headerTableSize).toBe(8192);
    expect(unpacked.enablePush).toBe(false);
    expect(unpacked.maxConcurrentStreams).toBe(50);

    let badErr: any;
    try {
      getUnpackedSettings(Buffer.from([1, 2, 3]));
    } catch (err) {
      badErr = err;
    }
    expect(badErr?.code).toBe("ERR_HTTP2_INVALID_PACKED_SETTINGS_LENGTH");
  });

  it("passes Http2ServerRequest and Http2ServerResponse instances and sends response headers", async () => {
    let sawReqInstance = false;
    let sawResInstance = false;
    let sawReadable = false;
    let sawStream = false;

    const server = createServer((req, res) => {
      sawReqInstance = req instanceof Http2ServerRequest;
      sawResInstance = res instanceof Http2ServerResponse;
      sawReadable = req instanceof Readable;
      sawStream = res instanceof Stream;

      res.statusCode = 201;
      res.sendDate = false;
      res.setHeader("x-lexe-h2", "one");
      res.appendHeader("x-lexe-h2", "two");
      expect(res.getHeader("X-Lexe-H2")).toEqual(["one", "two"]);
      res.write("chunk1:");
      res.end("chunk2");
    });

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const addr = server.address() as { port: number };

    try {
      const result = await new Promise<{ status: unknown; header: unknown; body: string }>(
        (resolve, reject) => {
          const client = connect(`http://127.0.0.1:${addr.port}`);
          client.on("error", reject);
          const req = client.request({
            [constants.HTTP2_HEADER_METHOD]: constants.HTTP2_METHOD_GET,
            [constants.HTTP2_HEADER_PATH]: "/check",
          });
          let status: unknown;
          let header: unknown;
          const chunks: Buffer[] = [];
          req.on("response", (headers) => {
            expect(headers.date).toBeUndefined();
            status = headers[":status"];
            header = headers["x-lexe-h2"];
          });
          req.on("data", (chunk: Buffer) => chunks.push(chunk));
          req.on("end", () => {
            client.close(() => {
              resolve({
                status,
                header,
                body: Buffer.concat(chunks).toString("utf8"),
              });
            });
          });
          req.on("error", reject);
        }
      );

      expect(sawReqInstance).toBe(true);
      expect(sawResInstance).toBe(true);
      expect(sawReadable).toBe(true);
      expect(sawStream).toBe(true);
      expect(result.status).toBe(201);
      expect(result.header).toContain("one");
      expect(result.header).toContain("two");
      expect(result.body).toBe("chunk1:chunk2");
    } finally {
      server.close();
    }
  });

  it("validates performServerHandshake socket argument", () => {
    let err: any;
    try {
      (performServerHandshake as (socket: unknown) => unknown)(null);
    } catch (e) {
      err = e;
    }
    expect(err?.code).toBe("ERR_INVALID_ARG_TYPE");
  });

  it("streams server request bodies and responses full-duplex with trailers", async () => {
    const server = createServer((req, res) => {
      res.writeHead(200, { "content-type": "text/plain" });
      req.on("data", (chunk: Buffer) => {
        res.write(`ack:${chunk.toString("utf8")};`);
      });
      req.on("end", () => {
        res.addTrailers({ "x-checksum": "ok-123" });
        res.end("done");
      });
    });

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const addr = server.address() as { port: number };

    try {
      const result = await new Promise<{
        firstAckBeforeEnd: boolean;
        body: string;
        trailer: unknown;
      }>((resolve, reject) => {
        const client = connect(`http://127.0.0.1:${addr.port}`);
        client.on("error", reject);
        const req = client.request(
          {
            [constants.HTTP2_HEADER_METHOD]: constants.HTTP2_METHOD_POST,
            [constants.HTTP2_HEADER_PATH]: "/echo",
          },
          { endStream: false }
        );
        const chunks: Buffer[] = [];
        let firstAckBeforeEnd = false;
        let endedClientWrite = false;
        let trailer: unknown;

        req.on("data", (chunk: Buffer) => {
          chunks.push(chunk);
          const text = Buffer.concat(chunks).toString("utf8");
          if (!endedClientWrite && text.includes("ack:part1;")) {
            firstAckBeforeEnd = true;
            endedClientWrite = true;
            req.end("part2");
          }
        });
        req.on("trailers", (headers: Record<string, unknown>) => {
          trailer = headers["x-checksum"];
        });
        req.on("end", () => {
          client.close(() => {
            resolve({
              firstAckBeforeEnd,
              body: Buffer.concat(chunks).toString("utf8"),
              trailer,
            });
          });
        });
        req.on("error", reject);
        req.write("part1");
      });

      expect(result.firstAckBeforeEnd).toBe(true);
      expect(result.body).toBe("ack:part1;ack:part2;done");
      expect(result.trailer).toBe("ok-123");
    } finally {
      server.close();
    }
  });

  it("multiplexes concurrent streams with independent async contexts and no head-of-line blocking", async () => {
    const storage = new AsyncLocalStorage<string>();
    const order: string[] = [];
    let releaseSlow: (() => void) | null = null;

    const server = createServer((req, res) => {
      if (req.url === "/slow") {
        order.push("start-slow");
        releaseSlow = () => {
          order.push("end-slow");
          res.end("slow");
        };
        return;
      }
      order.push("fast");
      res.end("fast");
    });

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const addr = server.address() as { port: number };

    try {
      const client = connect(`http://127.0.0.1:${addr.port}`);
      const readStream = (path: string) =>
        storage.run(path, () => new Promise<string>((resolve, reject) => {
          const req = client.request({ ":path": path });
          const out: Buffer[] = [];
          const seen: string[] = [];
          req.on("response", () => seen.push("response-" + storage.getStore()));
          req.on("data", (c: Buffer) => {
            seen.push("data-" + storage.getStore());
            out.push(c);
          });
          req.on("end", () => {
            seen.push("end-" + storage.getStore());
            expect(seen).toEqual(["response-" + path, "data-" + path, "end-" + path]);
            resolve(Buffer.concat(out).toString("utf8"));
          });
          req.on("error", reject);
        }));

      const slowPromise = readStream("/slow");
      const fastBody = await readStream("/fast");
      expect(fastBody).toBe("fast");
      expect(releaseSlow).not.toBeNull();
      releaseSlow!();
      const slowBody = await slowPromise;
      expect(slowBody).toBe("slow");
      expect(storage.getStore()).toBeUndefined();
      storage.disable();
      expect(order).toEqual(["start-slow", "fast", "end-slow"]);
      await new Promise<void>((resolve) => client.close(resolve));
    } finally {
      server.close();
    }
  });

  it("opens streams in request order across the connect event", async () => {
    const received: string[] = [];
    const server = createServer((req, res) => {
      received.push(req.url);
      res.end(req.url);
    });
    await new Promise<void>((resolve) =>
      server.listen(0, "127.0.0.1", resolve)
    );
    const { port } = server.address() as { port: number };
    const client = connect(`http://127.0.0.1:${port}`);
    const read = (path: string) => requestText(client, path);

    try {
      const connected = new Promise<void>((resolve, reject) => {
        client.once("connect", () => resolve());
        client.once("error", reject);
      });
      const paths = Array.from({ length: 12 }, (_, i) => `/stream/${i}`);
      const pending = paths.slice(0, 8).map(read);
      await connected;
      pending.push(...paths.slice(8).map(read));
      expect(await Promise.all(pending)).toEqual(paths);
      expect(received).toEqual(paths);
    } finally {
      client.destroy();
      server.close();
    }
  });

  it("keeps opening queued streams after an invalid request", async () => {
    const server = createServer((req, res) => res.end(req.url));
    await new Promise<void>((resolve) =>
      server.listen(0, "127.0.0.1", resolve)
    );
    const { port } = server.address() as { port: number };
    const client = connect(`http://127.0.0.1:${port}`);
    try {
      const first = requestText(client, "/first");
      const invalid = requestText(client, "/invalid", "bad method");
      const last = requestText(client, "/last");
      await expect(invalid).rejects.toThrow();
      expect(await Promise.all([first, last])).toEqual(["/first", "/last"]);
    } finally {
      client.destroy();
      server.close();
    }
  });

  it("supports performServerHandshake over a raw net.Socket", async () => {
    let serverSession: any = null;
    const netServer = net.createServer((sock) => {
      const session = performServerHandshake(sock);
      serverSession = session;
      session.on("stream", (stream: any, headers: Record<string, unknown>) => {
        stream.respond({ ":status": 200, "content-type": "text/plain" });
        stream.end(`handshake:${headers[":path"]}`);
      });
    });

    await new Promise<void>((resolve) => netServer.listen(0, "127.0.0.1", resolve));
    const addr = netServer.address() as { port: number };

    try {
      const body = await new Promise<string>((resolve, reject) => {
        const client = connect(`http://127.0.0.1:${addr.port}`);
        client.on("error", reject);
        const req = client.request({ ":path": "/upgraded" });
        const out: Buffer[] = [];
        req.on("data", (c: Buffer) => out.push(c));
        req.on("end", () => {
          client.close(() => resolve(Buffer.concat(out).toString("utf8")));
        });
        req.on("error", reject);
      });
      expect(body).toBe("handshake:/upgraded");
      if (serverSession && !serverSession.destroyed) {
        serverSession.destroy();
      }
    } finally {
      netServer.close();
    }
  });

  it("keeps a promised response alive when the listener closes before push headers", async () => {
    const server = createServer();
    let sendAsset: () => void;
    server.on("stream", stream => {
      (stream as http2.ServerHttp2Stream).pushStream({ ":path": "/style.css" }, (err, pushed) => {
        if (err) throw err;
        sendAsset = () => pushed.end("style");
        stream.end("index");
      });
    });
    await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
    const { port } = server.address() as { port: number };
    const client = connect(`http://127.0.0.1:${port}`);
    try {
      const asset = new Promise<string>((resolve, reject) => {
        client.once("stream", pushed => {
          const data: Buffer[] = [];
          pushed.on("data", (chunk: Buffer) => data.push(chunk));
          pushed.once("end", () => resolve(Buffer.concat(data).toString()));
          pushed.once("error", reject);
        });
      });
      const page = requestText(client, "/").then(body => {
        server.close();
        setImmediate(sendAsset);
        return body;
      });
      expect(await Promise.all([page, asset])).toEqual(["index", "style"]);
    } finally {
      client.destroy();
      if (server.listening) server.close();
    }
  });

  it("supports server push via pushStream and createPushResponse, and respects enablePush: false", async () => {
    const server = createServer((req, res) => {
      if (req.url === "/push-compat") {
        res.createPushResponse({ ":path": "/pushed.txt" }, (err, pushRes) => {
          expect(err).toBeNull();
          pushRes.writeHead(200, { "content-type": "text/plain" });
          pushRes.end("pushed-compat-body");
          res.end("main-compat");
        });
        return;
      }

      if (req.url === "/push-disabled") {
        expect(req.stream.pushAllowed).toBe(false);
        try {
          req.stream.pushStream({ ":path": "/denied.txt" }, () => {
            throw new Error("Disabled push must fail synchronously");
          });
          res.end("unexpected-ok");
        } catch (error) {
          res.end((error as NodeJS.ErrnoException).code!);
        }
        return;
      }

      res.stream.pushStream({ ":path": "/asset.js" }, (err, pushStream) => {
        expect(err).toBeNull();
        pushStream.respond({ ":status": 200, "content-type": "application/javascript" });
        pushStream.end("console.log('pushed')");
        res.end("main-native");
      });
    });

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const addr = server.address() as { port: number };

    try {
      const pushed = await new Promise<{
        main1: string;
        main2: string;
        pushes: Array<{ path: unknown; status: unknown; body: string }>;
      }>((resolve, reject) => {
        const client = connect(`http://127.0.0.1:${addr.port}`);
        client.on("error", reject);
        const pushes: Array<{ path: unknown; status: unknown; body: string }> = [];
        const pushPromises: Promise<void>[] = [];

        client.on("stream", (pushedStream, requestHeaders) => {
          pushPromises.push(
            new Promise<void>((resPush) => {
              let status: unknown;
              const chunks: Buffer[] = [];
              pushedStream.on("push", (h: Record<string, unknown>) => {
                status = h[":status"];
              });
              pushedStream.on("data", (c: Buffer) => chunks.push(c));
              pushedStream.on("end", () => {
                pushes.push({
                  path: requestHeaders[":path"],
                  status,
                  body: Buffer.concat(chunks).toString("utf8"),
                });
                resPush();
              });
            })
          );
        });

        const fetchPath = (path: string) =>
          new Promise<string>((resReq, rejReq) => {
            const req = client.request({ ":path": path });
            const out: Buffer[] = [];
            req.on("data", (c: Buffer) => out.push(c));
            req.on("end", () => resReq(Buffer.concat(out).toString("utf8")));
            req.on("error", rejReq);
          });

        Promise.all([fetchPath("/push-native"), fetchPath("/push-compat")])
          .then(async ([main1, main2]) => {
            await Promise.all(pushPromises);
            client.close(() => resolve({ main1, main2, pushes }));
          })
          .catch(reject);
      });

      expect(pushed.main1).toBe("main-native");
      expect(pushed.main2).toBe("main-compat");
      expect(pushed.pushes.length).toBe(2);
      const assetPush = pushed.pushes.find((p) => p.path === "/asset.js");
      const compatPush = pushed.pushes.find((p) => p.path === "/pushed.txt");
      expect(assetPush).toEqual({
        path: "/asset.js",
        status: 200,
        body: "console.log('pushed')",
      });
      expect(compatPush).toEqual({
        path: "/pushed.txt",
        status: 200,
        body: "pushed-compat-body",
      });

      const disabledCode = await new Promise<string>((resolve, reject) => {
        const client = connect(`http://127.0.0.1:${addr.port}`, {
          settings: { enablePush: false },
        });
        client.on("error", reject);
        const req = client.request({ ":path": "/push-disabled" });
        const out: Buffer[] = [];
        req.on("data", (c: Buffer) => out.push(c));
        req.on("end", () => {
          client.close(() => resolve(Buffer.concat(out).toString("utf8")));
        });
        req.on("error", reject);
      });

      expect(disabledCode).toBe("ERR_HTTP2_PUSH_DISABLED");
    } finally {
      server.close();
    }
  });
});
