import { createHook, executionAsyncId } from "node:async_hooks";
import fs from "node:fs";
import defaultImport from "node:net";
import { getEventListeners } from "node:events";
import legacyImport from "net";
import os from "node:os";
import path from "node:path";

it("reports pending and bytesRead as live read-only socket properties", () => {
  const socket = new defaultImport.Socket();
  try {
    expect(socket.pending).toBe(true);
    expect(Reflect.set(socket, "pending", false)).toBe(false);
    expect(Reflect.set(socket, "bytesRead", 42)).toBe(false);
    expect("blockList" in socket).toBe(false);
    expect("autoSelectFamilyAttemptedAddresses" in socket).toBe(false);
    const { Duplex } = require("node:stream");
    expect(socket.emit).toBe(Duplex.prototype.emit);
    expect(socket.push).toBe(Duplex.prototype.push);
    expect(socket.write).toBe(Duplex.prototype.write);
    socket.emit("connect");
    expect(socket.pending).toBe(true);
    socket.push(Buffer.from("queued"));
    expect(socket.bytesRead).toBe(0);
    expect(Reflect.set(socket, "destroyed", true)).toBe(true);
    expect(socket.destroyed).toBe(true);
    Reflect.set(socket, "destroyed", false);
    expect(socket.destroyed).toBe(false);
    expect(socket.pause()).toBe(socket);
    expect(socket.resume()).toBe(socket);
  } finally {
    socket.destroy();
  }
});

it("keeps a reconnected socket open when the old transport finishes closing", async () => {
  const remote: number[] = [];
  const local: number[] = [];
  const server = defaultImport.createServer((conn) => {
    remote.push(conn.remotePort!);
    conn.end("ok");
  });
  const client = new defaultImport.Socket();
  const body: string[] = [];
  client.on("data", (chunk) => body.push(chunk.toString()));
  await new Promise<void>((resolve, reject) => {
    server.on("error", reject).listen(0, "127.0.0.1", resolve);
  });
  try {
    const { port } = server.address() as import("node:net").AddressInfo;
    await new Promise<void>((resolve, reject) => {
      client.on("error", reject);
      const connect = () => {
        if (local.length === 3) return resolve();
        client.once("close", connect);
        client.connect(port, "127.0.0.1", () => local.push(client.localPort!));
      };
      connect();
    });
    expect(remote).toEqual(local);
    expect(body.join("")).toBe("okokok");
  } finally {
    client.destroy();
    server.close();
  }
});

it("node:net should be the same as net", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

it("delivers both payload and EOF in the client TCPWRAP scope", async () => {
  const server = defaultImport.createServer(peer => peer.end("x"));
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const wraps = new Set<number>();
  const reads: number[] = [];
  const hook = createHook({
    init(id, type) { if (type === "TCPWRAP") wraps.add(id); },
  }).enable();
  const client = new defaultImport.Socket();
  try {
    const push = client.push;
    client.push = function (chunk, encoding) {
      reads.push(executionAsyncId());
      return push.call(this, chunk, encoding);
    };
    await new Promise<void>((resolve, reject) => {
      client.on("error", reject).once("close", () => resolve());
      client.connect((server.address() as defaultImport.AddressInfo).port, "127.0.0.1");
      client.resume();
    });
    expect(wraps.has(reads[0])).toBe(true);
    expect(reads).toEqual([reads[0], reads[0]]);
  } finally {
    hook.disable();
    client.destroy();
    server.close();
  }
});

it("counts corked bytes and respects paused onread views through EOF", async () => {
  let sent = 0;
  const server = defaultImport.createServer(socket => {
    socket.cork();
    socket.write("41ff00", "hex");
    socket.write("BC");
    sent = socket.bytesWritten;
    socket.end();
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  const bytes: number[] = [];
  const view = new Uint8Array(2);
  let paused = false;
  try {
    await new Promise<void>((resolve, reject) => {
      const socket = defaultImport.connect({
        host: "127.0.0.1", port: (server.address() as any).port,
        onread: {
          buffer: view,
          callback(nread, buffer) {
            if (paused || buffer !== view) reject(new Error("unexpected onread delivery"));
            bytes.push(...buffer.subarray(0, nread));
            paused = true;
            setImmediate(() => { paused = false; socket.resume(); });
            return false;
          },
        },
      });
      socket.on("data", () => reject(new Error("duplicate delivery")));
      socket.on("error", reject);
      socket.on("end", resolve);
    });
    expect(sent).toBe(5);
    expect(bytes).toEqual([65, 255, 0, 66, 67]);
  } finally {
    server.close();
  }
});

it("aborts a connected socket once and frees the abort listener on close", async () => {
  const server = defaultImport.createServer((socket) => socket.on("error", () => {}));
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as defaultImport.AddressInfo;
  const ac = new AbortController();
  const events: string[] = [];
  const socket = defaultImport.createConnection({ port, host: "127.0.0.1", signal: ac.signal });
  try {
    socket.on("error", (err: any) => events.push([err.name, err.code, err.cause].join("/")));
    socket.once("connect", () => {
      events.push("connect");
      ac.abort("stop");
    });
    const failed = await new Promise<boolean>((resolve) => socket.once("close", resolve));
    expect(failed).toBe(true);
    expect(events).toEqual(["connect", "AbortError/ABORT_ERR/stop"]);
    expect(getEventListeners(ac.signal, "abort")).toHaveLength(0);
  } finally {
    socket.destroy();
    server.close();
  }
});

it("normalizes the initial keep-alive delay on the public Socket", () => {
  const socket = new defaultImport.Socket();
  try {
    for (const delay of [-1, NaN, Infinity, -Infinity, 999, 1000]) {
      expect(socket.setKeepAlive(true, delay)).toBe(socket);
    }
  } finally {
    socket.destroy();
  }
});

describe("net.isIP", () => {
  const { isIP } = defaultImport;

  it("classifies IPv4 and IPv6", () => {
    expect(isIP("127.0.0.1")).toBe(4);
    expect(isIP("::1")).toBe(6);
    expect(isIP("2001:db8::1")).toBe(6);
  });

  it("accepts IPv6 zone IDs", () => {
    expect(isIP("fe80::1%lo0")).toBe(6);
  });

  it("rejects illegal zone IDs (Node parity)", () => {
    // Empty zone, multiple zones, IPv4 with zone → 0
    expect(isIP("fe80::1%")).toBe(0);
    expect(isIP("fe80::1%a%b")).toBe(0);
    expect(isIP("127.0.0.1%x")).toBe(0);
    // Disallowed zone characters (Node returns 0)
    expect(isIP("fe80::1%a/b")).toBe(0);
    expect(isIP("fe80::1%a_b")).toBe(0);
    expect(isIP("fe80::1%🚀")).toBe(0);
    // Allowed zone charset: alnum, '.', ':', '-'
    expect(isIP("fe80::1%a:b")).toBe(6);
    expect(isIP("fe80::1%a.b")).toBe(6);
    expect(isIP("fe80::1%a-b")).toBe(6);
  });

  it("rejects hostnames, non-strings, empty, and whitespace", () => {
    expect(isIP("localhost")).toBe(0);
    expect(isIP("example.com")).toBe(0);
    expect(isIP("")).toBe(0);
    expect(isIP(" 127.0.0.1")).toBe(0);
    expect(isIP("127.0.0.1 ")).toBe(0);
    expect(isIP(null as any)).toBe(0);
    expect(isIP(undefined as any)).toBe(0);
    expect(isIP(4 as any)).toBe(0);
  });
});

describe("net.Server address()", () => {
  const { createServer } = defaultImport;

  it("returns null before listen (Node parity)", () => {
    const server = createServer();
    // Node returns null, not undefined: code that probes the port before
    // listening relies on the two being distinguishable.
    expect(server.address()).toBeNull();
    expect(server.address()).not.toBeUndefined();
  });

  it("returns address/family/port inside the listen callback", async () => {
    const server = createServer();
    const addr: any = await new Promise((resolve) => {
      server.listen(0, "127.0.0.1", () => resolve(server.address()));
    });
    expect(addr).not.toBeNull();
    expect(addr.address).toBe("127.0.0.1");
    expect(addr.family).toBe("IPv4");
    expect(typeof addr.port).toBe("number");
    expect(addr.port).toBeGreaterThan(0);
    await new Promise<void>((resolve) => server.close(() => resolve()));
  });

  it("returns null again after close (Node parity)", async () => {
    const server = createServer();
    await new Promise<void>((resolve) => {
      server.listen(0, "127.0.0.1", () => resolve());
    });
    expect(server.address()).not.toBeNull();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    expect(server.address()).toBeNull();
  });

  it("tracks listening state, chains listen/close, and returns null err from getConnections", async () => {
    const server = createServer();
    expect(server.listening).toBe(false);
    const listenRet = await new Promise<any>((resolve) => {
      const r = server.listen({ port: 0, host: "127.0.0.1", backlog: 16 }, () => resolve(r));
    });
    expect(listenRet).toBe(server);
    expect(server.listening).toBe(true);

    const connInfo = await new Promise<{ err: any; count: number }>((resolve) => {
      server.getConnections((err, count) => resolve({ err, count }));
    });
    expect(connInfo).toEqual({ err: null, count: 0 });

    const closeRet = await new Promise<any>((resolve) => {
      const r = server.close(() => resolve(r));
    });
    expect(closeRet).toBe(server);
    expect(server.listening).toBe(false);
  });
});

describe("net.Socket timeout, resetAndDestroy, and destroySoon", () => {
  const { createServer, connect, Socket } = defaultImport;

  it("validates setTimeout arguments and fires idle timeout", async () => {
    const idleSock = new Socket();
    expect(idleSock.timeout).toBeUndefined();
    expect(() => (idleSock as any).setTimeout(undefined)).toThrow(TypeError);
    expect(() => (idleSock as any).setTimeout("50")).toThrow(TypeError);
    expect(() => idleSock.setTimeout(-1)).toThrow(RangeError);
    expect(() => idleSock.setTimeout(Infinity)).toThrow(RangeError);

    const server = createServer((conn) => {
      conn.resume();
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as any).port;

    const client = connect(port, "127.0.0.1");
    await new Promise<void>((resolve) => client.on("connect", resolve));

    let timeouts = 0;
    await new Promise<void>((resolve) => {
      const ret = client.setTimeout(35, () => {
        timeouts++;
        resolve();
      });
      expect(ret).toBe(client);
      expect(client.timeout).toBe(35);
    });
    expect(timeouts).toBe(1);

    // Disabling timeout via 0 clears any pending timer
    client.setTimeout(0);
    expect(client.timeout).toBe(0);
    await new Promise((r) => setTimeout(r, 60));
    expect(timeouts).toBe(1);

    client.destroy();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  });

  it("resets idle timer when sending or receiving data", async () => {
    let serverConn: any;
    const server = createServer((conn) => {
      serverConn = conn;
      conn.resume();
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as any).port;

    const client = connect(port, "127.0.0.1");
    await new Promise<void>((resolve) => client.on("connect", resolve));

    let firedAt = 0;
    const start = Date.now();
    client.setTimeout(80, () => {
      firedAt = Date.now();
    });

    await new Promise((r) => setTimeout(r, 45));
    client.write("ping");
    await new Promise((r) => setTimeout(r, 45));
    serverConn.write("pong");
    await new Promise((r) => setTimeout(r, 45));
    // Active pings kept resetting the 80ms timer past 135ms total
    expect(firedAt).toBe(0);

    // Once quiet for >80ms, it fires
    await new Promise<void>((resolve) => client.once("timeout", () => resolve()));
    expect(Date.now() - start).toBeGreaterThanOrEqual(170);

    client.destroy();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  });

  it("handles destroySoon() and resetAndDestroy()", async () => {
    const received: Buffer[] = [];
    const serverErrors: NodeJS.ErrnoException[] = [];
    const server = createServer((conn) => {
      conn.on("data", (chunk) => received.push(Buffer.from(chunk)));
      conn.on("error", (err) => serverErrors.push(err));
    });
    const nextPeer = () =>
      new Promise<defaultImport.Socket>((resolve) => server.once("connection", resolve));
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as any).port;

    // 1. Unconnected resetAndDestroy emits ERR_SOCKET_CLOSED
    const unconnected = new Socket();
    const unconnErr = await new Promise<any>((resolve) => {
      unconnected.on("error", resolve);
      const ret = unconnected.resetAndDestroy();
      expect(ret).toBe(unconnected);
    });
    expect(unconnErr?.code).toBe("ERR_SOCKET_CLOSED");
    expect(unconnected.destroyed).toBe(true);

    // 2. destroySoon() flushes write before destroying
    const first = nextPeer();
    const s1 = connect(port, "127.0.0.1");
    await new Promise<void>((resolve) => s1.on("connect", resolve));
    const peer1 = await first;
    const gracefulClose = new Promise<boolean>((resolve) => peer1.once("close", resolve));
    s1.write("hello-destroy-soon");
    await new Promise<void>((resolve) => {
      s1.once("close", () => resolve());
      s1.destroySoon();
    });
    expect(await gracefulClose).toBe(false);
    expect(serverErrors).toHaveLength(0);
    expect(Buffer.concat(received).toString()).toBe("hello-destroy-soon");
    expect(s1.destroyed).toBe(true);
    expect(s1.writableEnded).toBe(true);

    // 3. Connected resetAndDestroy()
    const second = nextPeer();
    const s2 = connect(port, "127.0.0.1");
    await new Promise<void>((resolve) => s2.on("connect", resolve));
    const peer2 = await second;
    const resetClose = new Promise<boolean>((resolve) => peer2.once("close", resolve));
    await new Promise<void>((resolve) => {
      s2.once("close", () => resolve());
      const ret = s2.resetAndDestroy();
      expect(ret).toBe(s2);
    });
    expect(s2.destroyed).toBe(true);
    expect(await resetClose).toBe(true);
    expect(serverErrors).toHaveLength(1);
    expect(serverErrors[0]).toMatchObject({ code: "ECONNRESET", syscall: "read" });

    await new Promise<void>((resolve) => server.close(() => resolve()));
  });
});

describe("net Happy-Eyeballs and Server options", () => {
  const { createServer, connect } = defaultImport;

  it("supports Happy-Eyeballs autoSelectFamily and records attempted addresses", async () => {
    const server = createServer((conn) => {
      conn.end("ok");
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as any).port;

    const sock = connect({
      host: "localhost",
      port,
      autoSelectFamily: true,
      autoSelectFamilyAttemptTimeout: 25,
    });
    const payload = await new Promise<string>((resolve, reject) => {
      const chunks: Buffer[] = [];
      sock.on("data", (c) => chunks.push(Buffer.from(c)));
      sock.on("end", () => resolve(Buffer.concat(chunks).toString()));
      sock.on("error", reject);
    });
    expect(payload).toBe("ok");
    expect(Array.isArray(sock.autoSelectFamilyAttemptedAddresses)).toBe(true);
    expect(Object.hasOwn(sock, "autoSelectFamilyAttemptedAddresses")).toBe(true);
    expect(sock.autoSelectFamilyAttemptedAddresses).toBe(sock.autoSelectFamilyAttemptedAddresses);
    expect(sock.autoSelectFamilyAttemptedAddresses.length).toBeGreaterThanOrEqual(1);
    expect(sock.autoSelectFamilyAttemptedAddresses.some((a) => a.includes(`127.0.0.1:${port}`))).toBe(
      true
    );

    await new Promise<void>((resolve) => server.close(() => resolve()));
  });

  it("supports pauseOnConnect, noDelay, keepAlive, highWaterMark, and maxConnections drop", async () => {
    let pausedOnConnect = false;
    let bytesReadOnConnect = -1;
    let bytesReadWhilePaused = -1;
    let readableLenWhilePaused = -1;
    let firstConn: any;
    let seenData = "";
    let acceptedHwms: number[] = [];

    const server = createServer(
      {
        pauseOnConnect: true,
        noDelay: true,
        keepAlive: true,
        keepAliveInitialDelay: 1000,
        highWaterMark: 4096,
      },
      (conn) => {
        acceptedHwms.push(conn.writableHighWaterMark);
        if (!firstConn) firstConn = conn;
        pausedOnConnect = conn.isPaused();
        bytesReadOnConnect = conn.bytesRead;
        setTimeout(() => {
          bytesReadWhilePaused = conn.bytesRead;
          readableLenWhilePaused = conn.readableLength;
          conn.on("data", (chunk) => {
            seenData += Buffer.from(chunk).toString();
          });
          conn.resume();
        }, 40);
      }
    );
    server.maxConnections = 1;
    expect(server.maxConnections).toBe(1);

    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as any).port;

    const dropPromise = new Promise<any>((resolve) => {
      server.once("drop", resolve);
    });

    const c1 = connect(port, "127.0.0.1");
    await new Promise<void>((resolve) => c1.on("connect", resolve));
    c1.write("buffered-while-paused");

    // 2nd connection exceeds maxConnections=1 and must emit "drop"
    const c2 = connect(port, "127.0.0.1");
    c2.on("error", () => {});
    const dropped = await dropPromise;
    expect(dropped.localAddress).toBe("127.0.0.1");
    expect(dropped.localPort).toBe(port);
    expect(typeof dropped.remotePort).toBe("number");

    await new Promise((r) => setTimeout(r, 90));
    expect(pausedOnConnect).toBe(true);
    expect(bytesReadOnConnect).toBe(0);
    expect(bytesReadWhilePaused).toBe(0);
    expect(readableLenWhilePaused).toBe(0);
    expect(seenData).toBe("buffered-while-paused");
    expect(acceptedHwms).toEqual([4096]);

    c1.destroy();
    c2.destroy();
    firstConn?.destroy();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  });

  it("handles destroy() after reading from a Unix domain socket without ENOTCONN crashes", async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-net-uds-"));
    const sockPath = path.join(tmpDir, "test.sock");
    const server = defaultImport.createServer((conn) => {
      conn.on("data", () => {
        conn.write("reply");
        conn.end();
      });
    });
    await new Promise<void>((resolve) => server.listen(sockPath, () => resolve()));

    try {
      const sock = defaultImport.createConnection({ path: sockPath });
      const errors: Error[] = [];
      sock.on("error", (err) => errors.push(err));
      await new Promise<void>((resolve) => sock.once("connect", () => resolve()));
      sock.write("ping");
      const chunks: Buffer[] = [];
      for await (const chunk of sock.iterator({ destroyOnReturn: false })) {
        chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
        break;
      }
      sock.destroy();
      await new Promise((r) => setTimeout(r, 80));
      expect(Buffer.concat(chunks).toString()).toBe("reply");
      expect(errors).toEqual([]);
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});

it("preserves the address brand and shares only the BlockList table across clones", () => {
  const { SocketAddress, BlockList } = defaultImport;
  const address = SocketAddress.parse("[::1]:8443")!;
  const list = new BlockList();
  const copy = structuredClone({ address, list });
  expect(SocketAddress.isSocketAddress(copy.address)).toBe(true);
  expect(copy.address.toJSON()).toEqual(address.toJSON());
  expect(copy.list === list).toBe(false);
  copy.list.addAddress("127.0.0.1");
  expect(list.check("127.0.0.1")).toBe(true);
  expect(SocketAddress.parse("127.1:80")?.address).toBe("127.0.0.1");
  expect(SocketAddress.parse("bad.example:443")).toBeUndefined();
  expect(() => SocketAddress.parse(42 as any)).toThrow(TypeError);
});

it("retains the original listening descriptor when a server is adopted", async () => {
  if (process.platform === "win32") return;
  const first = defaultImport.createServer();
  await new Promise<void>(resolve => first.listen(0, "127.0.0.1", resolve));
  const port = (first.address() as { port: number }).port;
  const next = defaultImport.createServer(socket => socket.end("ok"));
  const ready = new Promise<void>((resolve, reject) => {
    next.once("error", reject);
    next.listen({ fd: (first as any)._handle.fd }, resolve);
  });
  first.close();
  await ready;
  try {
    const received = await new Promise<string>((resolve, reject) => {
      const client = defaultImport.connect(port, "127.0.0.1");
      client.on("error", reject);
      client.on("data", chunk => resolve(chunk.toString()));
    });
    expect(received).toBe("ok");
  } finally {
    await new Promise<void>(resolve => next.close(() => resolve()));
  }
});

it("tracks native handle identity across ref, unref and close", async () => {
  const assert = require("node:assert/strict");
  const handles = () => (process as any)._getActiveHandles();
  assert.throws(() => (defaultImport.connect as any)({}), { code: "ERR_MISSING_ARGS" });
  const server = defaultImport.createServer();
  const incoming = new Promise<import("node:net").Socket>(resolve => server.once("connection", resolve));
  await new Promise<void>((resolve, reject) => server.on("error", reject).listen(0, "127.0.0.1", resolve));
  const client = defaultImport.connect((server.address() as import("node:net").AddressInfo).port, "127.0.0.1");
  try {
    const accepted = await incoming;
    const active = handles();
    for (const handle of [client, accepted, server]) {
      expect(active.includes(handle)).toBe(true);
      handle.unref();
      expect(handles().includes(handle)).toBe(false);
      handle.ref();
      expect(handles().includes(handle)).toBe(true);
    }
    const native = (server as any)._handle;
    const get = native.getsockname;
    try {
      native.getsockname = () => -1;
      assert.throws(() => server.address(), { syscall: "address", errno: -1 });
    } finally {
      native.getsockname = get;
      accepted.destroy();
    }
  } finally {
    client.destroy();
    await new Promise(resolve => server.close(resolve));
  }
  expect(handles().includes(server)).toBe(false);
});
