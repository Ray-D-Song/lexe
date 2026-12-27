import Module from "node:module";
import v8 from "node:v8";
import legacy from "v8";
import {
  DefaultDeserializer,
  DefaultSerializer,
  Deserializer,
  Serializer,
  cachedDataVersionTag,
  deserialize,
  getHeapCodeStatistics,
  getHeapSpaceStatistics,
  getHeapStatistics,
  serialize,
  setFlagsFromString,
} from "node:v8";

it("node:v8 should match v8", () => {
  expect(v8.getHeapStatistics).toBe(legacy.getHeapStatistics);
});

it("Module.isBuiltin recognizes v8", () => {
  expect(Module.isBuiltin("v8")).toBe(true);
  expect(Module.isBuiltin("node:v8")).toBe(true);
  expect(Module.builtinModules).toContain("v8");
});

function assertSafeNumber(v: unknown, label: string) {
  expect(typeof v).toBe("number");
  expect(Number.isFinite(v as number)).toBeTruthy();
  expect(v as number).toBeGreaterThanOrEqual(0);
  expect(v as number).toBeLessThanOrEqual(Number.MAX_SAFE_INTEGER);
  if ((v as number) < 0) {
    throw new Error(`${label} negative`);
  }
}

it("getHeapStatistics returns finite non-negative fields", () => {
  const stats = getHeapStatistics();
  const keys = [
    "total_heap_size",
    "total_heap_size_executable",
    "total_physical_size",
    "total_available_size",
    "used_heap_size",
    "heap_size_limit",
    "malloced_memory",
    "peak_malloced_memory",
    "does_zap_garbage",
    "number_of_native_contexts",
    "number_of_detached_contexts",
    "total_global_handles_size",
    "used_global_handles_size",
    "external_memory",
    "total_allocated_bytes",
  ] as const;

  for (const key of keys) {
    assertSafeNumber(stats[key], key);
  }

  expect(stats.heap_size_limit).toBeGreaterThanOrEqual(stats.used_heap_size);
  expect(stats.total_available_size).toBeGreaterThanOrEqual(0);
  // Unconfigured QuickJS limit must not report as 0.
  expect(stats.heap_size_limit).toBeGreaterThan(0);
});

it("accounts for live backing stores once across views, transfer and detach", () => {
  const size = 2 ** 20;
  const before = process.memoryUsage();
  const initial = getHeapStatistics().external_memory;
  const source = new ArrayBuffer(size);
  const view = new Uint8Array(source);
  view[10] = 42;
  const after = process.memoryUsage();
  expect(after.arrayBuffers - before.arrayBuffers).toBe(size);
  expect(after.external - before.external).toBe(size);
  expect(after.heapUsed - before.heapUsed).toBeLessThan(size);
  expect(getHeapStatistics().external_memory - initial).toBe(size);
  const moved = source.transfer();
  expect(view.byteLength).toBe(0);
  expect(new Uint8Array(moved)[10]).toBe(42);
  expect(process.memoryUsage().arrayBuffers - before.arrayBuffers).toBe(size);
  moved.transfer(0);
  expect(process.memoryUsage().arrayBuffers).toBe(before.arrayBuffers);
});

it("counts a shared backing store once across cloned wrappers", () => {
  const before = process.memoryUsage().arrayBuffers;
  const shared = new SharedArrayBuffer(65536);
  const clone = structuredClone(shared);
  expect(process.memoryUsage().arrayBuffers - before).toBe(65536);
  new Uint8Array(shared)[0] = 42;
  expect(new Uint8Array(clone)[0]).toBe(42);
});

it("reports retained, newly allocated and code bytes without counting a second C++ heap", () => {
  const spaces = getHeapSpaceStatistics();
  expect(spaces.map(s => s.space_name)).toEqual(["new_space", "old_space", "code_space"]);
  for (const space of spaces) {
    assertSafeNumber(space.space_size, "space_size");
    assertSafeNumber(space.space_used_size, "space_used_size");
    assertSafeNumber(space.space_available_size, "space_available_size");
    expect(space.physical_space_size).toBe(space.space_size);
  }
  expect(spaces[2].space_used_size).toBeGreaterThan(0);
  const cpp = (v8 as any).getCppHeapStatistics("brief");
  expect(cpp.detail_level).toBe("brief");
  expect(cpp.used_size_bytes).toBe(0);
  expect(() => (v8 as any).setHeapSnapshotNearHeapLimit(0)).toThrow(RangeError);
});

it("getHeapCodeStatistics returns four safe fields", () => {
  const code = getHeapCodeStatistics();
  assertSafeNumber(code.code_and_metadata_size, "code_and_metadata_size");
  assertSafeNumber(code.bytecode_and_metadata_size, "bytecode_and_metadata_size");
  assertSafeNumber(code.external_script_source_size, "external_script_source_size");
  assertSafeNumber(code.cpu_profiler_metadata_size, "cpu_profiler_metadata_size");
});

it("setFlagsFromString is a no-op for strings and TypeError otherwise", () => {
  expect(setFlagsFromString("--example")).toBeUndefined();
  expect(() => setFlagsFromString(42 as unknown as string)).toThrow(TypeError);
  expect(() => (setFlagsFromString as Function)()).toThrow(TypeError);
});

it("cachedDataVersionTag returns a stable positive uint32", () => {
  const tag = cachedDataVersionTag();
  expect(Number.isInteger(tag)).toBe(true);
  expect(tag).toBeGreaterThan(0);
  expect(tag).toBeLessThanOrEqual(0xffffffff);
  expect(cachedDataVersionTag()).toBe(tag);
});

it("serialize and deserialize roundtrip structured values as Buffer", () => {
  const cyclic: Record<string, unknown> = {
    n: 42,
    big: 12345678901234567890n,
    date: new Date("2025-01-01T00:00:00.000Z"),
    re: /abc/gi,
    map: new Map<unknown, unknown>([["k", new Set([1, 2, 3])]]),
    bytes: new Uint8Array([10, 20, 30]),
  };
  cyclic.self = cyclic;

  const buf = serialize(cyclic);
  expect(Buffer.isBuffer(buf)).toBe(true);

  const out = deserialize(buf) as typeof cyclic;
  expect(out).not.toBe(cyclic);
  expect(out.self).toBe(out);
  expect(out.n).toBe(42);
  expect(out.big).toBe(12345678901234567890n);
  expect((out.date as Date).toISOString()).toBe("2025-01-01T00:00:00.000Z");
  expect((out.re as RegExp).source).toBe("abc");
  expect((out.re as RegExp).flags).toBe("gi");
  expect([...((out.map as Map<unknown, Set<number>>).get("k")!)]).toEqual([1, 2, 3]);
  expect([...(out.bytes as Uint8Array)]).toEqual([10, 20, 30]);

  expect(() => serialize(() => {})).toThrow();
});

it("Serializer/Deserializer and Default* support primitives, ArrayBuffer transfer, and custom host objects", () => {
  const ser = new DefaultSerializer();
  ser.writeHeader();
  ser.writeUint32(300);
  ser.writeUint64(0x01020304, 0x05060708);
  ser.writeDouble(3.5);
  ser.writeRawBytes(Buffer.from("hi"));
  const ab = new ArrayBuffer(4);
  new Uint8Array(ab).set([7, 8, 9, 10]);
  ser.transferArrayBuffer(0, ab);
  ser.writeValue(ab);
  ser.writeValue({ ok: true });
  const encoded = ser.releaseBuffer();
  expect(Buffer.isBuffer(encoded)).toBe(true);

  const des = new DefaultDeserializer(encoded);
  expect(des.getWireFormatVersion()).toBe(0);
  expect(des.readHeader()).toBe(true);
  expect(des.getWireFormatVersion()).toBe(15);
  expect(des.readUint32()).toBe(300);
  expect(des.readUint64()).toEqual([0x01020304, 0x05060708]);
  expect(des.readDouble()).toBe(3.5);
  const raw = des.readRawBytes(2);
  expect(Buffer.isBuffer(raw)).toBe(true);
  expect(raw.toString()).toBe("hi");

  const movedAb = new ArrayBuffer(4);
  new Uint8Array(movedAb).set([7, 8, 9, 10]);
  des.transferArrayBuffer(0, movedAb);
  expect(des.readValue()).toBe(movedAb);
  expect(des.readValue()).toEqual({ ok: true });

  class CustomSerializer extends Serializer {
    constructor() {
      super();
      (this as unknown as { _setTreatArrayBufferViewsAsHostObjects(v: boolean): void })._setTreatArrayBufferViewsAsHostObjects(true);
    }
    _writeHostObject(obj: unknown) {
      if (obj instanceof Int16Array) {
        this.writeUint32(obj[0] >>> 0);
        this.writeUint32(obj[1] >>> 0);
        return;
      }
      throw new Error("bad host object");
    }
  }
  class CustomDeserializer extends Deserializer {
    _readHostObject() {
      return new Int16Array([this.readUint32(), this.readUint32()]);
    }
  }

  const cs = new CustomSerializer();
  cs.writeHeader();
  cs.writeValue(new Int16Array([11, 29]));
  const cbuf = cs.releaseBuffer();
  const cd = new CustomDeserializer(cbuf);
  cd.readHeader();
  const pt = cd.readValue() as Int16Array;
  expect(pt).toBeInstanceOf(Int16Array);
  expect([...pt]).toEqual([11, 29]);
});

it("shares promise hooks with async local storage and stops delivery synchronously", async () => {
  const { AsyncLocalStorage } = await import("node:async_hooks");
  const { promiseHooks } = await import("node:v8");
  const storage = new AsyncLocalStorage<number>();
  expect(() => promiseHooks.onBefore(async () => {})).toThrow(/beforeHook/);
  await storage.run(9, async () => {
    const parents = new Map<Promise<unknown>, Promise<unknown> | undefined>();
    const events: string[] = [];
    let child: Promise<void>;
    const stop = promiseHooks.createHook({
      init(promise, parent) { parents.set(promise, parent); },
      before(promise) { if (promise === child) events.push("before"); },
      after(promise) { if (promise === child) events.push("after"); },
      settled(promise) { if (promise === child) events.push("settled"); },
    });
    try {
      const parent = Promise.resolve();
      child = parent.then(() => { events.push(String(storage.getStore())); });
      await child;
      expect(parents.get(child)).toBe(parent);
      expect(events).toEqual(["before", "9", "settled", "after"]);
    } finally {
      stop();
      stop();
    }
    expect(parents.has(Promise.resolve())).toBe(false);
  });
  storage.disable();
});

it("round-trips Buffer views and aliases without calling a user-supplied constructor", () => {
  const source = Buffer.from([1, 2, 3, 4]);
  const sub = new Uint16Array(source.buffer, source.byteOffset, 2);
  Object.defineProperty(sub, "constructor", {
    get() {
      throw new Error("constructor must not be read");
    },
  });
  const { copy, view } = deserialize(serialize({ copy: source, view: sub }));
  expect(Buffer.isBuffer(copy)).toBe(true);
  expect(view).toBeInstanceOf(Uint16Array);
  expect(view.buffer).toBe(copy.buffer);
  expect(view.byteOffset).toBe(copy.byteOffset);
  expect(view.length).toBe(2);
  expect(copy.equals(source)).toBe(true);
});
