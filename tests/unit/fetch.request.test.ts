describe("Request class", () => {
  it("validates URL, method and request policy before taking an input body", () => {
    const url = "https://example.com/";
    expect(() => (Request as any)(url)).toThrow(TypeError);
    for (const input of ["http://[bad", "https://a:b@example.com/", "relative"]) {
      expect(() => new Request(input)).toThrow(TypeError);
    }
    const source = new Request(url, { method: "POST", body: "still available" });
    for (const options of [
      { method: "bad method" }, { method: "connect" }, { method: "GET" },
      { mode: "navigate" }, { mode: "CORS" }, { mode: "no-cors", method: "PUT" },
      { window: 1 }, { cache: "invalid" }, { cache: "only-if-cached" },
    ]) {
      expect(() => new Request(source, options as RequestInit)).toThrow(TypeError);
      expect(source.bodyUsed).toBe(false);
    }
    const valid = new Request(url, { mode: "same-origin", cache: "only-if-cached", window: null });
    expect(valid.cache).toBe("only-if-cached");
  });

  it("converts string-like input once and reserves the body before resolving", async () => {
    let calls = 0;
    const body = { toString() { calls++; return "coerced"; } } as any;
    const request = new Request("https://example.test", { method: "POST", body });
    expect(request.headers.get("content-type")).toBe("text/plain;charset=UTF-8");
    const result = request.blob();
    expect(request.bodyUsed).toBe(true);
    expect(() => request.clone()).toThrow(TypeError);
    expect(() => new Request(request)).toThrow(TypeError);
    expect(await new Request(request, { body: "next" }).text()).toBe("next");
    expect(await (await result).text()).toBe("coerced");
    expect(calls).toBe(1);
  });

  it("should construct a new Request object with the provided URL", () => {
    const url = "https://example.com";
    const request = new Request(url);
    expect(request.url).toEqual(new URL(url).href);
  });

  it("publishes Web IDL methods and never treats a script request as a navigation", () => {
    const request = new Request("https://example.com/");
    expect(request.isHistoryNavigation).toBe(false);
    expect(request.clone().isReloadNavigation).toBe(false);
    for (const [ctor, prop] of [[Request, "body"], [Response, "json"], [Headers, "set"], [FormData, "has"]] as const) {
      expect(Object.keys(ctor.prototype)).toContain(prop);
      expect(Object.getOwnPropertyDescriptor(ctor.prototype, Symbol.toStringTag)?.value).toBe(ctor.name);
    }
    expect(Object.keys(Response)).toContain("redirect");
  });

  it("should set the method to GET by default", () => {
    const request = new Request("https://example.com");
    expect(request.method).toEqual("GET");
  });

  it("should set the mode to cors by default", () => {
    const request = new Request("https://example.com");
    expect(request.mode).toEqual("cors");
  });

  it("uses the default cache mode unless explicitly overridden", () => {
    const request = new Request("https://example.com");
    expect(request.cache).toEqual("default");
    expect(new Request(request, { cache: "no-store" }).clone().cache).toBe("no-store");
  });

  it("should set the bodyUsed to false by default", () => {
    const request = new Request("https://example.com");
    expect(request.bodyUsed).toBeFalsy();
  });

  it("publishes Web IDL methods and never treats a script request as a navigation", () => {
    const request = new Request("https://example.com/");
    expect(request.isHistoryNavigation).toBe(false);
    expect(request.clone().isReloadNavigation).toBe(false);
    for (const [ctor, prop] of [[Request, "body"], [Response, "json"], [Headers, "set"], [FormData, "has"]] as const) {
      expect(Object.keys(ctor.prototype)).toContain(prop);
      expect(Object.getOwnPropertyDescriptor(ctor.prototype, Symbol.toStringTag)?.value).toBe(ctor.name);
    }
    expect(Object.keys(Response)).toContain("redirect");
  });

  it("should set the method to the provided value", () => {
    const method = "POST";
    const request = new Request("https://example.com", { method });
    expect(request.method).toEqual(method);
  });

  it("should set the headers to an empty object by default", () => {
    const request = new Request("https://example.com");
    const headers = new Headers();
    expect(request.headers.entries()).toEqual(headers.entries());
  });

  it("should set the headers to the provided value", () => {
    const headers = { "Content-Type": "application/json" };
    const headerValue = new Headers(headers);
    const request = new Request("https://example.com", { headers });
    expect(request.headers).toStrictEqual(headerValue);
  });

  it("should set the body to null by default", () => {
    const request = new Request("https://example.com");
    expect(request.body).toEqual(null);
  });

  it("should set the body to the provided value", async () => {
    const body = "hello world!";
    const request = new Request("https://example.com", {
      body,
      method: "POST",
    });
    expect(request.body).toBeInstanceOf(ReadableStream);
    expect(request.bodyUsed).toBeFalsy();
    // Read the body to verify content
    const text = await request.text();
    expect(text).toStrictEqual(body);
  });

  it("should accept another request object as argument", () => {
    const oldRequest = new Request("https://example.com", {
      headers: { From: "webmaster@example.org" },
    });
    expect(oldRequest.headers.get("From")).toEqual("webmaster@example.org");
    const newRequest = new Request(oldRequest, {
      headers: { From: "developer@example.org" },
    });
    expect(newRequest.url).toEqual("https://example.com/");
    expect(newRequest.headers.get("From")).toEqual("developer@example.org");
  });

  it("should accept a signal as an option", () => {
    const controller = new AbortController();
    const request = new Request("http://localhost", {
      signal: controller.signal,
    });
    expect(request.signal).toEqual(controller.signal);
  });

  it("should accept null or undefined as signal options", () => {
    // @ts-ignore
    const reqNull = new Request("http://localhost", { signal: null });
    expect(reqNull.signal).toBeUndefined();
    // @ts-ignore
    const reqUndef = new Request("http://localhost", { signal: undefined });
    expect(reqUndef.signal).toBeUndefined();
  });

  it("should fail if the signal option is not an object", () => {
    expect(() => {
      // @ts-ignore
      new Request("http://localhost", { signal: "type error" });
    }).toThrow(/property is not an AbortSignal/);
  });

  it("should fail if the signal option is not an valid object", () => {
    expect(() => {
      new Request("http://localhost", {
        // @ts-ignore
        signal: new Request("http://localhost"),
      });
    }).toThrow(/property is not an AbortSignal/);
  });

  it("should return the provided body via text() and set bodyUsed to true", async () => {
    const body = "Hello, world!";
    const request = new Request("http://localhost", {
      body: body,
      method: "POST",
    });
    expect(request.bodyUsed).toBeFalsy();
    expect(await request.text()).toStrictEqual(body);
    expect(request.bodyUsed).toBeTruthy();
  });

  it("should set the body to a JSON object if a JSON object is provided", async () => {
    const jsonBody = { key: "value" };
    const request = new Request("http://localhost", {
      body: JSON.stringify(jsonBody),
      method: "POST",
    });
    expect(request.bodyUsed).toBeFalsy();
    expect(await request.json()).toStrictEqual(jsonBody);
    expect(request.bodyUsed).toBeTruthy();
  });

  it("should set the body to a bytes object if a bytes object is provided", async () => {
    const myArray = new Uint8Array([1, 2, 3]);
    const request = new Request("http://localhost", {
      body: myArray,
      method: "POST",
    });
    expect(request.bodyUsed).toBeFalsy();
    expect(await request.bytes()).toStrictEqual(myArray);
    expect(request.bodyUsed).toBeTruthy();
  });

  it("should set the body to a Blob if a Blob is provided", async () => {
    const blob = new Blob(["Hello, world!"], { type: "text/plain" });
    const request = new Request("http://localhost", {
      body: blob,
      method: "POST",
    });
    expect(request.bodyUsed).toBeFalsy();
    const res = await request.blob();
    expect(request.bodyUsed).toBeTruthy();
    expect(res.size).toEqual(blob.size);
    expect(res.type).toEqual("text/plain");
  });

  it("should set the body to a Blob if Blob and content-type are provided", async () => {
    const blob = new Blob(["Hello, world!"], { type: "text/html" });
    const request = new Request("http://localhost", {
      body: blob,
      method: "POST",
      headers: { "content-type": "text/plain" },
    });
    const res = await request.blob();
    expect(res.size).toEqual(blob.size);
    expect(res.type).toEqual("text/plain");
  });

  it("should ignore request options which are not an object", async () => {
    const request = new Request("http://localhost", undefined);
    expect(request instanceof Request).toBeTruthy();
  });

  // ── Body with GET/HEAD should throw ──

  it("should throw when body is set with GET method", () => {
    expect(() => {
      new Request("http://localhost", { method: "GET", body: "data" });
    }).toThrow();
  });

  it("should throw when body is set with HEAD method", () => {
    expect(() => {
      new Request("http://localhost", { method: "HEAD", body: "data" });
    }).toThrow();
  });

  it("should allow body with PUT method", () => {
    const req = new Request("http://localhost", {
      method: "PUT",
      body: "data",
    });
    expect(req.method).toEqual("PUT");
  });

  it("should allow body with PATCH method", () => {
    const req = new Request("http://localhost", {
      method: "PATCH",
      body: "data",
    });
    expect(req.method).toEqual("PATCH");
  });

  it("should allow body with DELETE method", () => {
    const req = new Request("http://localhost", {
      method: "DELETE",
      body: "data",
    });
    expect(req.method).toEqual("DELETE");
  });

  // ── Body transfer from another Request ──

  it("should mark original body as used when constructing from another Request", async () => {
    const original = new Request("http://localhost", {
      method: "POST",
      body: "transferred",
    });
    const stream = original.body!;
    const derived = new Request(original);
    expect(original.body).toBe(stream);
    expect(stream.locked).toBe(true);
    expect(derived.body).not.toBe(stream);
    expect(original.bodyUsed).toBeTruthy();
    expect(await derived.text()).toEqual("transferred");
  });

  it("should throw when reading body of a transferred Request", async () => {
    const original = new Request("http://localhost", {
      method: "POST",
      body: "transferred",
    });
    new Request(original);
    await expect(original.text()).rejects.toThrow();
  });

  // ── Unusable body: disturbed ──

  it("should reject json() after text() has been called", async () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: JSON.stringify({ a: 1 }),
    });
    await req.text();
    await expect(req.json()).rejects.toThrow();
  });

  // ── Unusable body: locked ──

  it("should reject text() when body stream is locked by a reader", async () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: "locked",
    });
    const reader = req.body.getReader();
    await expect(req.text()).rejects.toThrow();
    reader.releaseLock();
  });

  // ── clone() edge cases ──

  it("should throw when cloning a Request with used body", async () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: "data",
    });
    await req.text();
    expect(() => req.clone()).toThrow();
  });

  it("should independently consume cloned Request bodies", async () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: "clone test",
    });
    const cloned = req.clone();
    expect(await req.text()).toEqual("clone test");
    expect(await cloned.text()).toEqual("clone test");
  });

  // ── Null body consumption ──

  it("should return empty string from text() on GET request (null body)", async () => {
    const req = new Request("http://localhost");
    expect(await req.text()).toEqual("");
  });

  it("should return empty ArrayBuffer from arrayBuffer() on GET request", async () => {
    const req = new Request("http://localhost");
    const buf = await req.arrayBuffer();
    expect(buf.byteLength).toEqual(0);
  });

  // ── Content-Type auto-setting ──

  it("should auto-set Content-Type for string body", () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: "text",
    });
    expect(req.headers.get("content-type")).toEqual("text/plain;charset=UTF-8");
  });

  it("should auto-set Content-Type for Blob body with type", () => {
    const blob = new Blob(["data"], { type: "application/octet-stream" });
    const req = new Request("http://localhost", {
      method: "POST",
      body: blob,
    });
    expect(req.headers.get("content-type")).toEqual("application/octet-stream");
  });

  it("should auto-set Content-Type for URLSearchParams body", () => {
    const params = new URLSearchParams({ a: "1" });
    const req = new Request("http://localhost", {
      method: "POST",
      body: params,
    });
    expect(req.headers.get("content-type")).toEqual(
      "application/x-www-form-urlencoded;charset=UTF-8"
    );
  });

  it("should not override explicit Content-Type header", () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: "text",
      headers: { "Content-Type": "application/json" },
    });
    expect(req.headers.get("content-type")).toEqual("application/json");
  });

  it("should not set Content-Type for ArrayBuffer body", () => {
    const buf = new ArrayBuffer(4);
    const req = new Request("http://localhost", {
      method: "POST",
      body: buf,
    });
    expect(req.headers.get("content-type")).toBeNull();
  });

  // ── Request.body returns ReadableStream ──

  it("should return same ReadableStream on multiple body accesses", () => {
    const req = new Request("http://localhost", {
      method: "POST",
      body: "test",
    });
    const body1 = req.body;
    const body2 = req.body;
    expect(body1).toBe(body2);
  });

  it("should return ReadableStream for FormData body", async () => {
    const fd = new FormData();
    fd.append("key", "value");
    const req = new Request("http://localhost", {
      method: "POST",
      body: fd,
    });
    expect(req.body).toBeInstanceOf(ReadableStream);
  });

  it("should return ReadableStream for URLSearchParams body", async () => {
    const params = new URLSearchParams({ foo: "bar" });
    const req = new Request("http://localhost", {
      method: "POST",
      body: params,
    });
    expect(req.body).toBeInstanceOf(ReadableStream);
    expect(await req.text()).toEqual("foo=bar");
  });

  it("should pass through ReadableStream body unchanged", () => {
    const stream = new ReadableStream({
      start(c) {
        c.close();
      },
    });
    const req = new Request("http://localhost", {
      method: "POST",
      body: stream,
      duplex: "half",
    });
    expect(req.body).toBe(stream);
  });

  // ── ReadableStream as Request body ──

  it("should accept ReadableStream as body with POST and duplex half", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("stream body"));
        controller.close();
      },
    });
    const req = new Request("http://localhost", {
      method: "POST",
      body: stream,
      duplex: "half",
    });
    expect(await req.text()).toEqual("stream body");
  });

  it("should reject disturbed ReadableStream as Request body", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("data"));
        controller.close();
      },
    });
    const reader = stream.getReader();
    await reader.read();
    reader.releaseLock();
    expect(() => {
      new Request("http://localhost", {
        method: "POST",
        body: stream,
        duplex: "half",
      });
    }).toThrow();
  });

  it("should reject locked ReadableStream as Request body", () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.close();
      },
    });
    stream.getReader(); // locks
    expect(() => {
      new Request("http://localhost", {
        method: "POST",
        body: stream,
        duplex: "half",
      });
    }).toThrow();
  });
});

it("preserves request policy and repairs lone surrogates when cloning a string body", async () => {
  const url = "https://example.test/";
  const request = new Request(url, {
    method: "POST",
    body: "a\ud800",
    credentials: "include",
    referrer: "https://ref.example",
    referrerPolicy: "no-referrer",
  });
  const copy = request.clone();
  expect(copy.credentials).toBe("include");
  expect(copy.referrer).toBe("https://ref.example/");
  expect(copy.referrerPolicy).toBe("no-referrer");
  expect(await copy.text()).toBe("a\ufffd");
  await expect(copy.text()).rejects.toThrow(TypeError);
  expect(() => new Request(url, { credentials: "bad" as any })).toThrow(TypeError);
  expect(() => new Request(url, { referrer: "bad" })).toThrow(TypeError);
});

it("overrides a consumed Request body without reading the initializer twice", async () => {
  const request = new Request("https://example.test", { method: "POST", body: "original" });
  expect(await request.text()).toBe("original");
  let calls = 0;
  const next = new Request(request, { get body() { calls++; return "new"; } });
  expect(calls).toBe(1);
  expect(await next.text()).toBe("new");
  expect(() => new Request(request)).toThrow(TypeError);
  await expect(fetch("https://example.test", { method: "HEAD", body: "x" })).rejects.toThrow(TypeError);
});
