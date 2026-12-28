import dgram from "dgram";
import { BlockList } from "node:net";
import defaultImport from "node:dgram";
import { spawnCapture } from "./test-utils";

describe("dgram module", () => {
  it("node:dgram should be the same as dgram", () => {
    expect(defaultImport).toStrictEqual(dgram);
  });

  it("should export createSocket function", () => {
    expect(typeof dgram.createSocket).toBe("function");
  });

  it("should export Socket class", () => {
    expect(typeof dgram.Socket).toBe("function");
  });

  it("stops UDP reception during a message without closing the endpoint or losing sends", async () => {
    const socket = dgram.createSocket("udp4") as dgram.Socket & {
      _stopReceiving(): void;
      readonly _receiving: boolean;
    };
    const peer = dgram.createSocket("udp4");
    const seen: string[] = [];
    try {
      for (const s of [socket, peer]) await new Promise<void>((resolve) => s.bind(0, "127.0.0.1", resolve));
      const { address, port } = socket.address();
      expect(socket._receiving).toBe(true);
      const source = await new Promise<number>((resolve, reject) => {
        socket.on("error", reject);
        peer.on("error", reject);
        socket.on("message", (data) => {
          seen.push(data.toString());
          socket._stopReceiving();
          socket.send("ack", peer.address().port, address);
        });
        peer.once("message", (_, info) => resolve(info.port));
        peer.send("first", port, address);
        peer.send("second", port, address);
      });
      expect(source).toBe(port);
      expect(socket._receiving).toBe(false);
      expect(socket.address().port).toBe(port);
      expect(seen).toStrictEqual(["first"]);
    } finally {
      socket.close();
      peer.close();
    }
  });

  it("checks live UDP send rules on both send and connect without connecting on rejection", async () => {
    const rules = new BlockList();
    const client = dgram.createSocket({ type: "udp4", sendBlockList: rules });
    const events: string[] = [];
    client.on("connect", () => events.push("connected"));
    client.on("error", () => events.push("error"));
    try {
      await new Promise<void>((resolve) => client.bind(0, "127.0.0.1", resolve));
      const { address, port } = client.address();
      rules.addSubnet("127.0.0.0", 8);
      const blocked = (err?: NodeJS.ErrnoException | null) => events.push(err?.code ?? "sent");
      await new Promise<void>((resolve) => {
        client.send("blocked", port, address, (err) => {
          blocked(err);
          resolve();
        });
      });
      await new Promise<void>((resolve) => {
        client.connect(port, address, (err?: NodeJS.ErrnoException) => {
          blocked(err);
          resolve();
        });
      });
      expect(() => client.remoteAddress()).toThrow();
      expect(events).toEqual(["ERR_IP_BLOCKED", "ERR_IP_BLOCKED"]);
    } finally {
      client.close();
    }
  });

  it("should create a UDP4 socket", () => {
    const socket = dgram.createSocket("udp4");
    expect(socket).toBeDefined();
  });

  it("should create a UDP6 socket", () => {
    const socket = dgram.createSocket("udp6");
    expect(socket).toBeDefined();
  });

  it("should create a socket with options object", () => {
    const socket = dgram.createSocket({ type: "udp4" });
    expect(socket).toBeDefined();
  });

  it("should bind and close a socket", async () => {
    const socket = dgram.createSocket("udp4");

    await new Promise<void>((resolve) => {
      socket.bind(() => {
        resolve();
      });
    });

    const address = socket.address();
    expect(address).toBeDefined();
    expect(address.port).toBeGreaterThan(0);
    expect(address.family).toBe("IPv4");

    await new Promise<void>((resolve) => {
      socket.close(() => {
        resolve();
      });
    });
  });

  it("should send and receive messages", async () => {
    const server = dgram.createSocket("udp4");
    const client = dgram.createSocket("udp4");

    const testMessage = "Hello, UDP!";

    await new Promise<void>((resolve, reject) => {
      let messageReceived = false;

      server.on("message", (msg, rinfo) => {
        try {
          expect(msg.toString()).toBe(testMessage);
          expect(rinfo.address).toBeDefined();
          expect(rinfo.port).toBeGreaterThan(0);
          expect(rinfo.family).toBe("IPv4");
          messageReceived = true;
        } catch (err) {
          reject(err);
        }
      });

      server.on("listening", () => {
        const address = server.address();

        client.send(testMessage, address.port, "127.0.0.1", (err) => {
          if (err) {
            reject(err);
          }
        });

        // Wait a bit for message to arrive
        setTimeout(() => {
          try {
            expect(messageReceived).toBe(true);
            client.close();
            server.close();
            resolve();
          } catch (err) {
            reject(err);
          }
        }, 100);
      });

      server.on("error", (err) => {
        reject(err);
      });

      server.bind(0); // Bind to random port
    });
  }, 5000);

  it("should emit listening event", async () => {
    const socket = dgram.createSocket("udp4");

    await new Promise<void>((resolve) => {
      socket.on("listening", () => {
        const address = socket.address();
        expect(address).toBeDefined();
        socket.close();
        resolve();
      });

      socket.bind(0);
    });
  });

  it("should emit close event", async () => {
    const socket = dgram.createSocket("udp4");

    await new Promise<void>((resolve) => {
      socket.on("close", () => {
        resolve();
      });

      socket.bind(() => {
        socket.close();
      });
    });
  });

  it("supports createSocket callback and reports rinfo.size", async () => {
    const serverMessages: Array<{ text: string; size: number; family: string }> = [];
    const server = dgram.createSocket("udp4", (msg, rinfo) => {
      serverMessages.push({
        text: msg.toString(),
        size: rinfo.size,
        family: rinfo.family,
      });
    });
    await new Promise<void>((r) => server.bind(0, "127.0.0.1", r));
    const port = server.address().port;

    const client = dgram.createSocket("udp4");
    await new Promise<void>((r) => client.send("ping-size", port, "127.0.0.1", () => r()));
    await new Promise((r) => setTimeout(r, 40));

    expect(serverMessages).toEqual([{ text: "ping-size", size: 9, family: "IPv4" }]);
    await server[Symbol.asyncDispose]();
    await client[Symbol.asyncDispose]();
  });

  it("supports connect, remoteAddress, send overloads, disconnect, and sending to a new peer", async () => {
    const peerA = dgram.createSocket("udp4");
    const peerB = dgram.createSocket("udp4");
    const gotA: string[] = [];
    const gotB: string[] = [];
    peerA.on("message", (msg) => gotA.push(msg.toString()));
    peerB.on("message", (msg) => gotB.push(msg.toString()));

    await new Promise<void>((r) => peerA.bind(0, "127.0.0.1", r));
    await new Promise<void>((r) => peerB.bind(0, "127.0.0.1", r));
    const portA = peerA.address().port;
    const portB = peerB.address().port;

    const client = dgram.createSocket("udp4");
    expect(() => client.remoteAddress()).toThrow();
    try {
      client.remoteAddress();
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("ERR_SOCKET_DGRAM_NOT_CONNECTED");
    }
    try {
      client.disconnect();
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("ERR_SOCKET_DGRAM_NOT_CONNECTED");
    }
    try {
      client.connect(0);
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("ERR_SOCKET_BAD_PORT");
    }

    let connectEventFired = false;
    client.on("connect", () => {
      connectEventFired = true;
    });
    await new Promise<void>((r) => client.connect(portA, "127.0.0.1", r));
    expect(connectEventFired).toBe(true);
    expect(client.remoteAddress()).toEqual({
      address: "127.0.0.1",
      family: "IPv4",
      port: portA,
    });

    try {
      client.connect(portB, "127.0.0.1");
      throw new Error("duplicate connect should fail");
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("ERR_SOCKET_DGRAM_IS_CONNECTED");
    }

    try {
      client.send(Buffer.from("abcd"), 0, 2, portA, "127.0.0.1");
      throw new Error("connected send with destination should fail");
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("ERR_SOCKET_DGRAM_IS_CONNECTED");
    }

    await new Promise<void>((r, rej) =>
      client.send("one", (err) => (err ? rej(err) : r()))
    );
    await new Promise<void>((r, rej) =>
      client.send(Buffer.from("xxtwoyy"), 2, 3, (err) => (err ? rej(err) : r()))
    );
    await new Promise<void>((r, rej) =>
      client.send(["thr", Buffer.from("ee")], (err) => (err ? rej(err) : r()))
    );

    // Queue counters drain back to 0 once sent.
    expect(client.getSendQueueCount()).toBe(0);
    expect(client.getSendQueueSize()).toBe(0);

    client.disconnect();
    try {
      client.remoteAddress();
      throw new Error("remoteAddress after disconnect should fail");
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("ERR_SOCKET_DGRAM_NOT_CONNECTED");
    }

    // Must actually reach peerB after OS disconnect.
    await new Promise<void>((r, rej) =>
      client.send("to-b", portB, "127.0.0.1", (err) => (err ? rej(err) : r()))
    );
    await new Promise((r) => setTimeout(r, 50));

    expect(gotA).toEqual(["one", "two", "three"]);
    expect(gotB).toEqual(["to-b"]);

    await client[Symbol.asyncDispose]();
    await client[Symbol.asyncDispose]();
    await peerA[Symbol.asyncDispose]();
    await peerB[Symbol.asyncDispose]();
  });

  it("validates buffer options separately from setters and leaves zero sizes at OS defaults", async () => {
    for (const size of [-1, 1.5, Infinity, 2 ** 32]) {
      expect(() => dgram.createSocket({ type: "udp4", recvBufferSize: size })).toThrow(RangeError);
    }
    expect(() => dgram.createSocket({ type: "udp4", sendBufferSize: "1" as any })).toThrow(TypeError);
    const defaults = dgram.createSocket("udp4");
    const zero = dgram.createSocket({ type: "udp4", recvBufferSize: 0, sendBufferSize: 0 });
    try {
      for (const socket of [defaults, zero]) {
        await new Promise<void>((resolve, reject) => {
          socket.once("error", reject);
          socket.bind(0, "127.0.0.1", resolve);
        });
      }
      expect(zero.getRecvBufferSize()).toBe(defaults.getRecvBufferSize());
      expect(zero.getSendBufferSize()).toBe(defaults.getSendBufferSize());
    } finally {
      defaults.close();
      zero.close();
    }
  });

  it("reports a buffer size overflow after binding without emitting listening or a bind error", async () => {
    const child = await spawnCapture(process.execPath, ["-e", `
      const socket = require("node:dgram").createSocket({ type: "udp4", recvBufferSize: 2 ** 31 });
      process.once("uncaughtException", (err) => {
        console.log(err.code, err.info.code, err.info.syscall, socket.address().address);
        socket.close();
      });
      socket.once("error", () => process.exit(2));
      socket.bind(0, "127.0.0.1", () => process.exit(3));
    `]);
    expect(child.code).toBe(0);
    expect(child.stdout.trim()).toBe("ERR_SOCKET_BUFFER_SIZE EINVAL uv_recv_buffer_size 127.0.0.1");
  });

  it("supports broadcast, TTL, multicast, buffer size controls, options, and AbortSignal", async () => {
    const unbound = dgram.createSocket("udp4");
    for (const fn of [
      () => unbound.getRecvBufferSize(),
      () => unbound.getSendBufferSize(),
      () => unbound.setRecvBufferSize(32768),
      () => unbound.setSendBufferSize(32768),
    ]) {
      try {
        fn();
        throw new Error("expected ERR_SOCKET_BUFFER_SIZE");
      } catch (e: unknown) {
        const err = e as NodeJS.ErrnoException & { info: NodeJS.ErrnoException };
        expect(err.name).toBe("SystemError");
        expect(err.code).toBe("ERR_SOCKET_BUFFER_SIZE");
        expect(err.info.code).toBe(process.platform === "win32" ? "ENOTSOCK" : "EBADF");
        expect(err.errno).toBe(err.info.errno);
        expect(err.syscall).toBe(err.info.syscall);
      }
    }
    for (const fn of [() => unbound.setBroadcast(true), () => unbound.setTTL(64)]) {
      try {
        fn();
        throw new Error("expected EBADF");
      } catch (e: unknown) {
        expect((e as { code?: string }).code).toBe("EBADF");
      }
    }
    unbound.close();

    const ac = new AbortController();
    const sock = dgram.createSocket({
      type: "udp4",
      reuseAddr: true,
      recvBufferSize: 65536,
      sendBufferSize: 65536,
      signal: ac.signal,
    });
    await new Promise<void>((r) => sock.bind(0, "127.0.0.1", r));

    expect(sock.setBroadcast(true)).toBeUndefined();
    expect(sock.setTTL(64)).toBe(64);
    expect(sock.setMulticastTTL(2)).toBe(2);
    expect(sock.setMulticastLoopback(true)).toBe(true);
    expect(sock.setMulticastInterface("127.0.0.1")).toBeUndefined();

    try {
      sock.setTTL(0);
      throw new Error("expected EINVAL");
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("EINVAL");
    }
    try {
      sock.setMulticastTTL(-1);
      throw new Error("expected EINVAL");
    } catch (e: unknown) {
      expect((e as { code?: string }).code).toBe("EINVAL");
    }

    sock.addMembership("224.0.0.1", "127.0.0.1");
    sock.dropMembership("224.0.0.1", "127.0.0.1");

    sock.addSourceSpecificMembership("127.0.0.1", "232.0.0.1", "127.0.0.1");
    sock.dropSourceSpecificMembership("127.0.0.1", "232.0.0.1", "127.0.0.1");

    const initial = sock.getRecvBufferSize();
    for (const invalid of [1.5, -1, 2 ** 32, NaN, Infinity, "8192", undefined]) {
      expect(() => sock.setRecvBufferSize(invalid as any)).toThrow(TypeError);
    }
    expect(() => sock.setSendBufferSize(2 ** 31)).toThrow(/uv_send_buffer_size returned EINVAL/);
    sock.setRecvBufferSize(0);
    expect(sock.getRecvBufferSize()).toBe(initial);
    sock.setRecvBufferSize(131072);
    sock.setSendBufferSize(131072);
    expect(sock.getRecvBufferSize()).toBeGreaterThan(0);
    expect(sock.getSendBufferSize()).toBeGreaterThan(0);

    const closed = new Promise<void>((r) => sock.once("close", r));
    ac.abort();
    await closed;
  });

  it("supports IPv6 udp6 bind and loopback datagrams", async () => {
    const server = dgram.createSocket({ type: "udp6", ipv6Only: true });
    const client = dgram.createSocket("udp6");
    const recvd: Array<{ text: string; size: number; family: string }> = [];
    server.on("message", (msg, rinfo) => {
      recvd.push({
        text: msg.toString(),
        size: rinfo.size,
        family: rinfo.family,
      });
    });

    await new Promise<void>((r) => server.bind(0, "::1", r));
    const port = server.address().port;
    expect(server.address().family).toBe("IPv6");

    await new Promise<void>((r, rej) =>
      client.send("hello-v6", port, "::1", (err) => (err ? rej(err) : r()))
    );
    await new Promise((r) => setTimeout(r, 40));

    expect(recvd).toEqual([{ text: "hello-v6", size: 8, family: "IPv6" }]);
    await client[Symbol.asyncDispose]();
    await server[Symbol.asyncDispose]();
  });
});

it("queues implicit binds and preserves the order of datagrams across async lookup", async () => {
  const receiver = dgram.createSocket("udp4");
  const sender = dgram.createSocket({
    type: "udp4",
    lookup(host, _opts, done) {
      process.nextTick(() => done(null, "127.0.0.1", 4));
    },
  });
  try {
    await new Promise<void>(resolve => receiver.bind(0, "127.0.0.1", resolve));
    const received: string[] = [];
    const complete = new Promise<void>((resolve, reject) => {
      sender.once("error", reject);
      receiver.on("message", data => {
        received.push(data.toString());
        if (received.length === 2) resolve();
      });
    });
    sender.send("a", receiver.address().port, "loop.test");
    sender.send("b", receiver.address().port, "loop.test");
    await complete;
    expect(received).toEqual(["a", "b"]);
    expect(sender.address().port).toBeGreaterThan(0);
  } finally {
    sender.close();
    receiver.close();
  }
});

it("drops callbacks from failed UDP bindings before the socket is bound successfully", async () => {
  const reserved = dgram.createSocket("udp4");
  const socket = dgram.createSocket("udp4");
  let stale = 0;
  try {
    await new Promise<void>((resolve) => reserved.bind(0, "127.0.0.1", resolve));
    const { port, address } = reserved.address();
    for (let i = 0; i < 2; i++) {
      const error = await new Promise<NodeJS.ErrnoException>((resolve) => {
        socket.once("error", resolve);
        socket.bind(port, address, () => stale++);
      });
      expect(error.code).toBe("EADDRINUSE");
      expect(socket.listenerCount("listening")).toBe(0);
    }
    await new Promise<void>((resolve) => socket.bind(0, address, resolve));
    expect(stale).toBe(0);
    expect(socket.listenerCount("error")).toBe(0);
  } finally {
    socket.close();
    reserved.close();
  }
});
