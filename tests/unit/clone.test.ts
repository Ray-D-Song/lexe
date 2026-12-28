import assert from "node:assert/strict";

describe("structuredClone", () => {
  it("round trips deeply nested cyclic graphs without recursive native calls", async () => {
    const { serialize, deserialize } = await import("node:v8");
    const root: any = {};
    let item = root;
    for (let i = 0; i < 4096; i++) item = item.next = { i };
    item.back = root;
    const result = deserialize(serialize(root));
    let cursor = result;
    for (let i = 0; i < 4096; i++) cursor = cursor.next;
    assert.equal(cursor.i, 4095);
    assert.equal(cursor.back, result);
  });

  it("retains sparse arrays, boxed values and cycles through serialization and worker messages", async () => {
    const { serialize, deserialize } = await import("node:v8");
    const { Worker } = await import("node:worker_threads");
    const array: any = new Array(1_000_000);
    const box = Object(9223372036854775809n);
    box.valueOf = () => assert.fail("must read the internal primitive");
    array[51] = undefined;
    array[999_998] = box;
    array["00"] = box;
    array.self = array;
    const graph = [array, box, Object(-0), Object(false), Object("text")];
    function verify([copy, bigint, number, bool, text]: any[]) {
      assert.equal(copy.length, 1_000_000);
      assert.deepEqual(Object.keys(copy), ["51", "999998", "00", "self"]);
      assert.equal(copy.self, copy);
      assert.equal(copy["00"], bigint);
      assert.equal(copy[999_998], bigint);
      assert.equal(bigint.valueOf(), 9223372036854775809n);
      assert.ok(Object.is(number.valueOf(), -0));
      assert.equal(bool.valueOf(), false);
      assert.equal(text.valueOf(), "text");
    }
    verify(structuredClone(graph));
    verify(deserialize(serialize(graph)));
    const worker = new Worker(`
      const { parentPort, workerData } = require("node:worker_threads");
      parentPort.postMessage(workerData);
    `, { eval: true, workerData: graph });
    try {
      verify(await new Promise<any[]>((resolve, reject) => {
        worker.once("message", resolve);
        worker.once("error", reject);
      }));
    } finally {
      await worker.terminate();
    }
  });

  it("uses native brands and slots when cloning collections, dates and regexps", () => {
    const fail = () => assert.fail("must not invoke user overrides");
    const set = new Set([1, 2]);
    const map = new Map([[set, set]]);
    Object.defineProperty(set, Symbol.iterator, { value: fail });
    Object.defineProperty(map, Symbol.iterator, { value: fail });
    const re = /a/gi;
    Object.defineProperties(re, { flags: { get: fail }, global: { get: fail } });
    const date = new Date(1234);
    Object.setPrototypeOf(date, null);
    const fake = Object.create(Map.prototype);
    fake.answer = 42;
    const copy = structuredClone({ map, set, re, date, fake });
    assert.equal(copy.map.get(copy.set), copy.set);
    assert.deepEqual([...copy.set], [1, 2]);
    assert.equal(copy.re.flags, "gi");
    assert.equal(copy.date.getTime(), 1234);
    assert.deepEqual(copy.fake, { answer: 42 });
  });

  it("rejects uncloneable internal slots before detaching transferables", () => {
    const buf = new ArrayBuffer(16);
    const fn = () => 3;
    const text = Function.prototype.toString.call(fn);
    Object.defineProperty(fn, "toString", { get() { assert.fail("user toString"); } });
    assert.throws(() => structuredClone(fn), {
      name: "DataCloneError", message: text + " could not be cloned.",
    });
    for (const value of [
      Object(Symbol("box")), new WeakRef({}), new FinalizationRegistry(() => {}),
      [1].values(), new Set().entries(), new Map().keys(), (function* () {})(),
      Promise.resolve(1),
    ]) {
      assert.throws(() => structuredClone({ buf, value }, { transfer: [buf] }), { name: "DataCloneError" });
      assert.equal(buf.byteLength, 16);
    }
  });

  it("preserves nested collections, graph identity and cycles across clone boundaries", async () => {
    const { serialize, deserialize } = await import("node:v8");
    const { MessageChannel } = await import("node:worker_threads");
    const key = { id: 1 };
    const map = new Map<unknown, unknown>();
    const set = new Set<unknown>([1, 2, 3]);
    map.set(key, set);
    map.set("self", map);
    map.set("child", new Map([[key, key]]));
    set.add(map);
    set.add(set);
    const input = { map, set, key, refs: [key, key, map] };

    function check(copy: typeof input) {
      expect(copy.map === map).toBe(false);
      expect(copy.key).not.toBe(key);
      expect(copy.refs[0] === copy.key && copy.refs[1] === copy.key).toBe(true);
      expect(copy.refs[2] === copy.map).toBe(true);
      expect(copy.map.get(copy.key) === copy.set).toBe(true);
      expect(copy.map.get("self") === copy.map).toBe(true);
      const child = copy.map.get("child") as Map<object, object>;
      expect(child.get(copy.key) === copy.key).toBe(true);
      expect([...copy.set].slice(0, 3)).toEqual([1, 2, 3]);
      expect(copy.set.has(copy.map)).toBe(true);
      expect(copy.set.has(copy.set)).toBe(true);
    }
    check(structuredClone(input));
    check(deserialize(serialize(input)));
    const { port1, port2 } = new MessageChannel();
    try {
      const result = new Promise<typeof input>((resolve) => {
        port2.once("message", resolve);
      });
      port1.postMessage(input);
      check(await result);
    } finally {
      port1.close();
      port2.close();
    }
  });

  it("reuses a buffer across views and transfers it only once", async () => {
    const { serialize, deserialize } = await import("node:v8");
    const buffer = new ArrayBuffer(16);
    const words = new Uint16Array(buffer, 4, 2);
    const view = new DataView(buffer, 2, 6);
    words[0] = 123;
    const input = { buffer, words, view, alias: buffer };
    const copy = structuredClone(input);
    const roundTrip = deserialize(serialize(input));
    const moved = structuredClone(input, { transfer: [buffer] });
    expect(buffer.byteLength).toBe(0);
    for (const result of [copy, roundTrip, moved]) {
      expect(result.buffer).not.toBe(buffer);
      expect(result.alias).toBe(result.buffer);
      expect(result.words.buffer).toBe(result.buffer);
      expect(result.view.buffer).toBe(result.buffer);
      expect(result.words.byteOffset).toBe(4);
      expect(result.words.length).toBe(2);
      expect(result.words[0]).toBe(123);
      expect(result.view.byteOffset).toBe(2);
      expect(result.view.byteLength).toBe(6);
    }
  });

  it("shares memory through distinct wrappers and retains views in queued messages", async () => {
    const { serialize } = await import("node:v8");
    const { MessageChannel } = await import("node:worker_threads");
    const memory = new SharedArrayBuffer(16);
    const words = new Int32Array(memory, 4, 2);
    const input = { memory, words, alias: memory, empty: new SharedArrayBuffer(0) };
    function check(copy: typeof input) {
      expect(copy.memory).not.toBe(memory);
      expect(copy.alias).toBe(copy.memory);
      expect(copy.words.buffer).toBe(copy.memory);
      expect(copy.words.byteOffset).toBe(4);
      expect(copy.words.length).toBe(2);
      expect(copy.empty.byteLength).toBe(0);
      Atomics.add(copy.words, 1, 3);
    }
    check(structuredClone(input));
    expect(Atomics.load(words, 1)).toBe(3);
    expect(() => structuredClone(memory, { transfer: [memory as any] })).toThrow();
    expect(() => serialize(memory)).toThrow();
    const { port1, port2 } = new MessageChannel();
    try {
      const received = new Promise<typeof input>((resolve) => port2.once("message", resolve));
      port1.postMessage(input);
      check(await received);
      expect(Atomics.load(words, 1)).toBe(6);
    } finally {
      port1.close();
      port2.close();
    }
  });

  it("Clones a simple object", () => {
    const originalObject = { foo: "bar", num: 42 };
    const clonedObject = structuredClone(originalObject);

    expect(clonedObject).toStrictEqual(originalObject);
    originalObject.foo += "extra";
    expect(clonedObject).not.toStrictEqual(originalObject);
  });

  it("Clones an array", () => {
    const originalArray = [1, 2, 3, 4, 5];
    const clonedArray = structuredClone(originalArray);
    expect(clonedArray).toStrictEqual(originalArray);
  });

  it("Clones an array of objects", () => {
    let obj = { foo: "bar" };
    const originalArray = [obj, obj, obj, obj, obj];
    const clonedArray = structuredClone(originalArray);
    expect(clonedArray).toStrictEqual(originalArray);
    expect(clonedArray[0]).not.toBe(originalArray[0]);
  });

  it("Clones nested objects", () => {
    const originalObject = { foo: { bar: { baz: "qux" } } };
    const clonedObject = structuredClone(originalObject);
    expect(clonedObject).toStrictEqual(originalObject);
  });

  it("Handles circular references", () => {
    const originalObject: any = { foo: { bar: "baz", arr: [1, 2, 3] } };
    originalObject.foo.circularRef = originalObject;
    originalObject.foo.circularRef2 = originalObject;
    originalObject.foo.circularRef3 = originalObject.foo;
    originalObject.ref2 = originalObject;
    const clonedObject = structuredClone(originalObject);
    expect(clonedObject).toStrictEqual(originalObject);
  });

  it("Clones a Map", () => {
    const originalMap = new Map([
      ["key1", "value1"],
      ["key2", "value2"],
    ]);
    const clonedMap = structuredClone(originalMap);
    expect(clonedMap).toStrictEqual(originalMap);
  });

  it("Clones a Set", () => {
    const originalSet = new Set([1, 2, 3, 4, 5]);
    const clonedSet = structuredClone(originalSet);
    expect(clonedSet).toStrictEqual(originalSet);
  });

  it("Clones a Date object", () => {
    const originalDate = new Date("2022-01-31T12:00:00Z");
    const clonedDate = structuredClone(originalDate);
    expect(clonedDate.getTime()).toEqual(originalDate.getTime());
  });

  it("Clones a Buffer", () => {
    const buffer = Buffer.alloc(11);
    buffer.write("hello world");
    const clonedBuffer = structuredClone(buffer);
    expect(clonedBuffer.buffer).toEqual(buffer.buffer);
    buffer.set([1, 2, 3, 4, 5, 6, 7, 8]);
    expect(clonedBuffer).not.toStrictEqual(buffer);
  });

  it("rejects invalid transfers and uncloneable values before detaching buffers", () => {
    const buffer = new ArrayBuffer(8);
    const invalid: any[] = [[buffer, buffer], [buffer, []], [new Uint8Array(2)]];
    for (const transfer of invalid) {
      expect(() => structuredClone({ buffer }, { transfer })).toThrow();
      expect(buffer.byteLength).toBe(8);
    }
    for (const bad of [new WeakMap(), new WeakSet(), () => {}, Symbol("not transferable")]) {
      expect(() => structuredClone({ buffer, bad }, { transfer: [buffer] })).toThrow();
      expect(buffer.byteLength).toBe(8);
    }
    function* interrupted() {
      yield buffer;
      throw new Error("stopped");
    }
    expect(() => structuredClone(null, { transfer: interrupted() as any })).toThrow("stopped");
    expect(buffer.byteLength).toBe(8);
    structuredClone(null, { transfer: new Set([buffer]) as any });
    expect(buffer.byteLength).toBe(0);
    expect(() => structuredClone(buffer)).toThrow();
    expect(() => structuredClone(null, { transfer: [buffer] })).toThrow();
  });

  it("keeps own __proto__ keys and repeated errors on the wire", async () => {
    const { serialize, deserialize } = await import("node:v8");
    const error = new TypeError("failure", { cause: null });
    error.cause = { parent: error };
    const input = { ["__proto__"]: { key: 1 }, error, alias: error };
    const result = deserialize(serialize(input));
    expect(Object.hasOwn(result, "__proto__")).toBe(true);
    expect(Object.getPrototypeOf(result)).toBe(Object.prototype);
    for (const copy of [result, structuredClone(input)]) {
      expect(copy.error).toBeInstanceOf(TypeError);
      expect(copy.error.message).toBe("failure");
      expect(copy.alias).toBe(copy.error);
      expect(copy.error.cause.parent).toBe(copy.error);
      expect(Object.keys(copy.error)).toEqual([]);
    }
  });

  it("Clones DOMException, Blob, and File", async () => {
    const err = new DOMException("bad state", "InvalidStateError");
    const clonedErr = structuredClone(err);
    expect(clonedErr).not.toBe(err);
    expect(clonedErr).toBeInstanceOf(DOMException);
    expect(clonedErr.name).toBe("InvalidStateError");
    expect(clonedErr.message).toBe("bad state");
    expect(clonedErr.code).toBe(11);

    const blob = new Blob(["hello blob"], { type: "text/plain" });
    const clonedBlob = structuredClone(blob);
    expect(clonedBlob).not.toBe(blob);
    expect(clonedBlob).toBeInstanceOf(Blob);
    expect(clonedBlob.size).toBe(10);
    expect(clonedBlob.type).toBe("text/plain");
    expect(await clonedBlob.text()).toBe("hello blob");

    const file = new File(["file body"], "doc.txt", {
      type: "text/markdown",
      lastModified: 1700000000000,
    });
    const clonedFile = structuredClone(file);
    expect(clonedFile).not.toBe(file);
    expect(clonedFile).toBeInstanceOf(File);
    expect(clonedFile).toBeInstanceOf(Blob);
    expect(clonedFile.name).toBe("doc.txt");
    expect(clonedFile.type).toBe("text/markdown");
    expect(clonedFile.lastModified).toBe(1700000000000);
    expect(await clonedFile.text()).toBe("file body");
  });

  it("Clones CryptoKey", async () => {
    const key = await crypto.subtle.generateKey(
      { name: "AES-GCM", length: 256 },
      true,
      ["encrypt", "decrypt"]
    );
    const clonedKey = structuredClone(key);
    expect(clonedKey).not.toBe(key);
    expect(clonedKey).toBeInstanceOf(CryptoKey);
    expect(clonedKey.type).toBe("secret");
    expect(clonedKey.extractable).toBe(true);
    expect(clonedKey.usages).toEqual(["encrypt", "decrypt"]);

    const iv = new Uint8Array(12);
    const pt = new TextEncoder().encode("secret message");
    const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, key, pt);
    const dec = await crypto.subtle.decrypt({ name: "AES-GCM", iv }, clonedKey, ct);
    expect(new TextDecoder().decode(dec)).toBe("secret message");
  });

  it("Transfers MessagePort and rejects non-transferred MessagePort", async () => {
    const { port1, port2 } = new MessageChannel();

    let nonTransferredErr: any;
    try {
      structuredClone(port1);
    } catch (e) {
      nonTransferredErr = e;
    }
    expect(nonTransferredErr).toBeInstanceOf(DOMException);
    expect(nonTransferredErr.name).toBe("DataCloneError");

    const moved = structuredClone({ port: port1 }, { transfer: [port1] });
    expect(moved.port).toBeInstanceOf(MessagePort);
    expect(moved.port).not.toBe(port1);

    // Original port1 was detached; postMessage on it does nothing.
    port1.postMessage("ignored");

    // Re-transferring an already detached port throws DataCloneError.
    let detachedErr: any;
    try {
      structuredClone(port1, { transfer: [port1] });
    } catch (e) {
      detachedErr = e;
    }
    expect(detachedErr).toBeInstanceOf(DOMException);
    expect(detachedErr.name).toBe("DataCloneError");

    const received = await new Promise<unknown>((resolve) => {
      moved.port.onmessage = (ev: any) => resolve(ev.data);
      port2.postMessage("ping-after-transfer");
    });
    expect(received).toBe("ping-after-transfer");

    const reply = await new Promise<unknown>((resolve) => {
      port2.once("message", resolve);
      moved.port.postMessage("pong-after-transfer");
    });
    expect(reply).toBe("pong-after-transfer");

    moved.port.close();
    port2.close();
  });

  it("Clones Blob, File, DOMException, CryptoKey, and transfers MessagePort across Worker", async () => {
    const { Worker } = await import("node:worker_threads");
    const { port1, port2 } = new MessageChannel();
    const key = await crypto.subtle.generateKey(
      { name: "HMAC", hash: "SHA-256" },
      false,
      ["sign", "verify"]
    );
    const file = new File(["worker-file"], "w.txt", { type: "text/plain" });
    const blob = new Blob(["worker-blob"], { type: "application/octet-stream" });
    const err = new DOMException("oops", "NotFoundError");

    const code = `
      import { parentPort, workerData } from "node:worker_threads";
      const sig = await crypto.subtle.sign("HMAC", workerData.key, new TextEncoder().encode("abc"));
      const fileText = await workerData.file.text();
      const blobText = await workerData.blob.text();
      workerData.port.on("message", (msg) => {
        workerData.port.postMessage({
          got: msg,
          sigLen: sig.byteLength,
          fileName: workerData.file.name,
          fileText,
          blobText,
          errName: workerData.err.name,
          isDom: workerData.err instanceof DOMException,
        });
      });
    `;
    const url = new URL(
      "data:text/javascript;base64," + Buffer.from(code).toString("base64")
    );
    const worker = new Worker(url, {
      workerData: { port: port1, key, file, blob, err },
      transferList: [port1],
    } as any);
    await new Promise<void>((resolve) => worker.once("online", resolve));

    const reply1 = await new Promise<any>((resolve) => {
      port2.on("message", resolve);
      port2.postMessage("hello-worker-data-port");
    });
    expect(reply1).toEqual({
      got: "hello-worker-data-port",
      sigLen: 32,
      fileName: "w.txt",
      fileText: "worker-file",
      blobText: "worker-blob",
      errName: "NotFoundError",
      isDom: true,
    });

    const { port1: p1, port2: p2 } = new MessageChannel();
    const w2Code = `
      import { parentPort, workerData } from "node:worker_threads";
      const fileText = await workerData.file.text();
      const blobText = await workerData.blob.text();
      const sig = await crypto.subtle.sign("HMAC", workerData.key, new TextEncoder().encode("abc"));
      parentPort.on("message", (msg) => {
        msg.port.on("message", (v) => {
          msg.port.postMessage({
            got: v,
            sigLen: sig.byteLength,
            fileText,
            blobText,
            errName: workerData.err.name,
            isDom: workerData.err instanceof DOMException,
          });
        });
      });
    `;
    await worker.terminate();
    port2.close();

    const w2 = new Worker(
      new URL("data:text/javascript;base64," + Buffer.from(w2Code).toString("base64")),
      { workerData: { key, file, blob, err } }
    );
    await new Promise<void>((resolve) => w2.once("online", resolve));
    w2.postMessage({ port: p1 }, [p1]);

    const reply = await new Promise<any>((resolve) => {
      p2.on("message", resolve);
      p2.postMessage("hello-worker-port");
    });

    expect(reply).toEqual({
      got: "hello-worker-port",
      sigLen: 32,
      fileText: "worker-file",
      blobText: "worker-blob",
      errName: "NotFoundError",
      isDom: true,
    });

    p2.close();
    await w2.terminate();
  });
});
