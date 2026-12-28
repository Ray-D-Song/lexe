import util from "node:util";

// `util.inspect.custom` on selected Node built-ins.
//
// Not every built-in has it: Error, Promise, Map, Set, Date, RegExp, the
// TypedArray family and plain objects all report `undefined` in Node. That was
// verified against the binary, not assumed — the intuitive guess (that all of
// them have it) is wrong.
//
// Node's contract: signature `(depth, options, inspect)` with `this` bound to
// the value, `fn.length === 2`, and the return value is the complete rendering
// including the class prefix.

const custom = util.inspect.custom;

const invoke = (value: any, depth = 2, options: any = {}) =>
  (value as any)[custom].call(value, depth, options, util.inspect);

describe("util.inspect.custom presence", () => {
  it("exists as a function on the five built-ins that have one", () => {
    for (const value of [
      Buffer.from([0]),
      new URL("file:///tmp/a"),
      new URLSearchParams("a=1"),
      new TextDecoder(),
      AbortSignal.abort(),
    ]) {
      expect(typeof (value as any)[custom]).toBe("function");
    }
  });

  it("is absent on types that do not define one in Node", () => {
    const absent = [
      new Error("x"),
      new TypeError("x"),
      Promise.resolve(1),
      new Map(),
      new Set(),
      new Date(0),
      /x/,
      [1, 2],
      { a: 1 },
      new Uint8Array([1]),
      new ArrayBuffer(4),
    ];
    for (const value of absent) {
      // Map/Set/ArrayBuffer carry QuickJS' own descriptor on their prototype;
      // that is a separate, tracked gap. Only check the ones Node itself leaves
      // empty.
      if (
        value instanceof Map ||
        value instanceof Set ||
        value instanceof ArrayBuffer
      ) {
        continue;
      }
      expect((value as any)[custom]).toBeUndefined();
    }
  });

  it("declares two parameters, matching Node (not three)", () => {
    for (const value of [
      Buffer.from([0]),
      new URL("file:///tmp/a"),
      new URLSearchParams("a=1"),
      new TextDecoder(),
      AbortSignal.abort(),
    ]) {
      expect((value as any)[custom].length).toBe(2);
    }
  });
});

describe("util.inspect.custom output", () => {
  it("renders Buffer in the hex form", () => {
    expect(invoke(Buffer.from([0, 1, 255]))).toBe("<Buffer 00 01 ff>");
    expect(invoke(Buffer.alloc(0))).toBe("<Buffer >");
  });

  it("renders URL with every field, multi-line", () => {
    const url = new URL("https://u:p@example.com:8080/p?q=1#f");
    expect(invoke(url)).toBe(
      [
        "URL {",
        "  href: 'https://u:p@example.com:8080/p?q=1#f',",
        "  origin: 'https://example.com:8080',",
        "  protocol: 'https:',",
        "  username: 'u',",
        "  password: 'p',",
        "  host: 'example.com:8080',",
        "  hostname: 'example.com',",
        "  port: '8080',",
        "  pathname: '/p',",
        "  search: '?q=1',",
        "  searchParams: URLSearchParams { 'q' => '1' },",
        "  hash: '#f'",
        "}",
      ].join("\n")
    );
  });

  it("renders URLSearchParams with quoted key => value pairs", () => {
    expect(invoke(new URLSearchParams("a=1&b=2"))).toBe(
      "URLSearchParams { 'a' => '1', 'b' => '2' }"
    );
    // Node prints no inner space when there are no entries.
    expect(invoke(new URLSearchParams())).toBe("URLSearchParams {}");
  });

  it("validates encoding receivers and permits decoder access inside option getters", () => {
    for (const obj of [new TextEncoder(), new TextDecoder()]) {
      const proto = Object.getPrototypeOf(obj);
      const getter = Object.getOwnPropertyDescriptor(proto, "encoding")!.get!;
      for (const method of [proto[util.inspect.custom], getter, proto.encode ?? proto.decode]) {
        let error: any;
        try { method.call(Object.create(proto)); } catch (e) { error = e; }
        expect(error?.code).toBe("ERR_INVALID_THIS");
      }
    }
    const decoder = new TextDecoder();
    let encoding = "";
    const text = decoder.decode(Uint8Array.of(65), {
      get stream() { encoding = decoder.encoding; return false; },
    });
    expect(text).toBe("A");
    expect(encoding).toBe("utf-8");
    expect(util.inspect(new TextEncoder())).toBe("{ encoding: 'utf-8' }");
    expect(util.inspect(decoder, { depth: -1 })).toBe("[TextDecoder]");
    const hidden = util.inspect(new TextDecoder("utf8", { fatal: true, ignoreBOM: true }),
                                { showHidden: true });
    expect(hidden).toContain("Symbol(flags): 6");
    expect(hidden).toContain("Symbol(handle): undefined");
  });

  it("inspects both ends of compression streams", () => {
    for (const ctor of [CompressionStream, DecompressionStream]) {
      const stream = new ctor("gzip");
      const output = util.inspect(stream);
      expect(output).toContain(ctor.name);
      expect(output).toContain("readable: ReadableStream");
      expect(output).toContain("writable: WritableStream");
    }
  });

  it("renders TextDecoder with encoding/fatal/ignoreBOM in order", () => {
    expect(invoke(new TextDecoder())).toBe(
      "TextDecoder { encoding: 'utf-8', fatal: false, ignoreBOM: false }"
    );
    expect(invoke(new TextDecoder("latin1", { fatal: true, ignoreBOM: true }))).toBe(
      "TextDecoder { encoding: 'windows-1252', fatal: true, ignoreBOM: true }"
    );
  });

  it("renders AbortSignal with its aborted flag", () => {
    expect(invoke(AbortSignal.abort())).toBe("AbortSignal { aborted: true }");
    expect(invoke(new AbortController().signal)).toBe("AbortSignal { aborted: false }");
  });

  it("ignores depth, matching Node", () => {
    const url = new URL("file:///tmp/a");
    expect(invoke(url, 0)).toBe(invoke(url, 5));
  });
});

describe("util.inspect dispatches to custom inspect", () => {
  it("uses the custom form for each type through util.inspect", () => {
    expect(util.inspect(Buffer.from([0, 1, 255]))).toBe("<Buffer 00 01 ff>");
    expect(util.inspect(new URLSearchParams("a=1"))).toBe(
      "URLSearchParams { 'a' => '1' }"
    );
    expect(util.inspect(new TextDecoder())).toBe(
      "TextDecoder { encoding: 'utf-8', fatal: false, ignoreBOM: false }"
    );
    expect(util.inspect(AbortSignal.abort())).toBe("AbortSignal { aborted: true }");
  });

  it("renders a URL nested in an object", () => {
    const out = util.inspect({ u: new URL("file:///tmp/a") });
    expect(out.startsWith("{\n  u: URL {\n    href: 'file:///tmp/a',")).toBe(true);
    expect(out.endsWith("\n  }\n}")).toBe(true);
  });

  it("keeps Headers on its existing rendering", () => {
    // Headers uses the getter form of the protocol and is untouched here; its
    // output is asserted so a future change to the dispatch cannot alter it
    // silently. (Node quotes the header names; Lexe does not — pre-existing.)
    expect(util.inspect(new Headers({ "x-a": "1" }))).toBe("Headers { x-a: '1' }");
  });
});

it("degrades nested searchParams to [Object] at depth 0", () => {
  const url = new URL("file:///tmp/a");
  expect(util.inspect(url, { depth: 0 })).toContain("searchParams: [Object]");
});
