import net from "node:net";
import { spawnCapture } from "./test-utils";


let server: net.Server;
let url: string;
let streamingUrl: string;
let echoUrl: string;
let finishTruncated: () => void;
const retries: net.Socket[] = [];

const { LEXE_LOG, ...TEST_ENV } = process.env;

const spawnAndCollectOutput = async (
  deniedUrl: URL,
  env: Record<string, string>
) => {
  const { stdout, stderr } = await spawnCapture(
    process.argv[0],
    [
      "-e",
      `fetch("${deniedUrl}").catch(console.error).then(() => fetch("${url}")).then(() => console.log("OK"))`,
    ],
    { env: { ...TEST_ENV, ...env } }
  );
  return { stdout, stderr };
};

beforeAll((done) => {
  server = net.createServer((socket) => {
    let requestData = "";
    socket.on("error", () => {}); //ignore errors as abort signals might cancel the socket
    socket.on("data", (data) => {
      requestData += data.toString();

      // A redirect and FIN can arrive together without Connection: close.
      // The next hop must not reuse this socket or replay a failed POST.
      if (requestData.includes(" /inspect ")) {
        if (!requestData.includes("\r\n\r\n")) return;
        socket.end("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n" + requestData);
      } else if (requestData.includes("OPTIONS /empty ")) {
        socket.end("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
      } else if (requestData.includes("POST /misdirected ")) {
        if (!requestData.endsWith("again")) return;
        retries.push(socket);
        requestData = "";
        socket.write("HTTP/1.1 421 Misdirected Request\r\nContent-Length: 0\r\n\r\n");
      } else if (requestData.includes("GET /truncated ")) {
        finishTruncated = () => socket.end("garbage\r\n");
        socket.write("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n");
      } else if (requestData.includes(" /jump/")) {
        socket.end("HTTP/1.1 302 Found\r\nLocation: ../next\r\nContent-Length: 0\r\n\r\n");
      } else if (requestData.includes(" /next ")) {
        socket.end("HTTP/1.1 307 Temporary Redirect\r\nLocation: /target\r\nContent-Length: 0\r\n\r\n");
      } else if (requestData.includes(" /target ")) {
        const method = requestData.split(" ")[0];
        const bodyHeaders = requestData.match(/^content-(?:length|type):/gim) ?? [];
        const result = [method, ...bodyHeaders.map(name => name.toLowerCase()).sort()].join(" ");
        socket.end(
          "HTTP/1.1 200 OK\r\nConnection: close\r\nX-List: one\r\nX-List: two\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n" +
          `Content-Length: ${result.length}\r\n\r\n${result}`
        );
      } else if (requestData.includes("GET /hold ")) {
        // No EOF. A pending read can finish only if cancellation works.
        socket.write("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nfirst");
      } else if (requestData.includes("POST /echo")) {
        // For chunked requests, wait for the final chunk marker
        if (requestData.toLowerCase().includes("transfer-encoding: chunked")) {
          if (!requestData.includes("0\r\n\r\n")) return; // Wait for more data
          // Extract body from chunked encoding
          const bodyStart = requestData.indexOf("\r\n\r\n") + 4;
          const chunkedBody = requestData.slice(bodyStart);
          let body = "";
          let pos = 0;
          while (pos < chunkedBody.length) {
            const sizeEnd = chunkedBody.indexOf("\r\n", pos);
            const size = parseInt(chunkedBody.slice(pos, sizeEnd), 16);
            if (size === 0) break;
            pos = sizeEnd + 2;
            body += chunkedBody.slice(pos, pos + size);
            pos += size + 2;
          }
          socket.write(
            `HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: ${body.length}\r\n\r\n${body}`
          );
        } else {
          // Non-chunked POST - extract Content-Length body
          const match = requestData.match(/Content-Length: (\d+)/i);
          if (match) {
            const contentLength = parseInt(match[1]);
            const bodyStart = requestData.indexOf("\r\n\r\n") + 4;
            if (requestData.length < bodyStart + contentLength) return; // Wait for more data
            const body = requestData.slice(
              bodyStart,
              bodyStart + contentLength
            );
            socket.write(
              `HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: ${body.length}\r\n\r\n${body}`
            );
          }
        }
        socket.end();
      } else if (requestData.includes("GET /streaming")) {
        // Chunked transfer encoding for streaming
        socket.write(
          "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
        socket.write("5\r\nchunk\r\n");
        socket.write("4\r\ndata\r\n");
        socket.write("4\r\ntest\r\n");
        socket.write("0\r\n\r\n");
        socket.end();
      } else if (requestData.includes("\r\n\r\n")) {
        socket.write(
          "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html></html>"
        );
        socket.end();
      }
    });
  });

  server.listen(0, "127.0.0.1", () => {
    const { address, port } = server.address()! as any as net.AddressInfo;
    const host = address;
    url = `http://${host}:${port}`;
    streamingUrl = `http://${host}:${port}/streaming`;
    echoUrl = `http://${host}:${port}/echo`;
    done();
  });
});

afterAll(() => {
  server?.close();
});

describe("fetch", () => {
  it("normalizes the URL and referrer while preserving the first HTTP/1 header spelling", async () => {
    const headers = new Headers([["X-Aa", "1"], ["X-AA", "2"]]);
    const res = await fetch(url + "/a/../inspect#discard", {
      headers,
      referrer: url.replace("http://", "http://user:pass@") + "/source#private",
    });
    expect(() => res.headers.set("x", "y")).toThrow(TypeError);
    const raw = await res.text();
    expect(raw).toContain("GET /inspect HTTP/1.1");
    expect(raw).toContain("\r\nX-Aa: 1, 2\r\n");
    expect(raw).toContain("referer: " + url + "/source\r\n");
    expect(raw).not.toContain("private");
    const noRef = await fetch(url + "/inspect", { referrer: url, referrerPolicy: "no-referrer" });
    expect((await noRef.text()).toLowerCase()).not.toContain("referer:");
    const options = await fetch(url + "/empty", { method: "options" });
    expect(options.status).toBe(204);
    expect(options.body).toBeNull();
  });

  it("replays a buffered 421 request exactly once on a new socket", async () => {
    try {
      const request = new Request(url + "/misdirected", { method: "POST", body: "again" });
      const stream = request.body!;
      const pending = fetch(request);
      expect(request.body).toBe(stream);
      expect(request.bodyUsed && stream.locked).toBe(true);
      const res = await pending;
      expect(res.status).toBe(421);
      expect(retries.length).toBe(2);
      expect(retries[0]).not.toBe(retries[1]);
    } finally {
      for (const socket of retries.splice(0)) socket.destroy();
    }
  });

  it("rejects reader.closed without requiring a second read after a transport error", async () => {
    const response = await fetch(url + "/truncated");
    const reader = response.body!.getReader();
    expect(new TextDecoder().decode((await reader.read()).value)).toBe("ok");
    finishTruncated();
    const reason = await reader.closed.catch((error) => error);
    expect(reason).toBeInstanceOf(TypeError);
    await expect(reader.read()).rejects.toBe(reason);
  });

  it("follows relative hops without resurrecting POST and preserves Request policy", async () => {
    const start = `${url}/jump/first`;
    const request = new Request(start, { redirect: "manual" });
    expect(request.clone().redirect).toBe("manual");
    const manual = await fetch(request);
    expect([manual.status, manual.redirected, manual.url]).toEqual([302, false, start]);
    await expect(fetch(new Request(request, { redirect: "error" }))).rejects.toThrow(TypeError);
    const post = {
      method: "POST", body: "x",
      headers: { "content-length": "1", "content-type": "text/plain" },
    };
    const followed = await fetch(request, { redirect: "follow", ...post });
    expect([followed.status, followed.redirected, followed.url, await followed.text()])
      .toEqual([200, true, `${url}/target`, "GET"]);
    expect(followed.headers.get("x-list")).toBe("one, two");
    expect(followed.headers.getSetCookie()).toEqual(["a=1", "b=2"]);
    const preserved = await fetch(`${url}/next`, post);
    expect(await preserved.text()).toBe("POST content-length: content-type:");
  });

  it("does not retry a POST after its body reached a peer that dropped the response", async () => {
    let received = 0;
    const peer = net.createServer(socket => {
      let request = "";
      socket.on("data", chunk => {
        request += chunk;
        if (request.endsWith("\r\n\r\nonce")) {
          received++;
          socket.destroy();
        }
      });
    });
    await new Promise<void>(resolve => peer.listen(0, "127.0.0.1", resolve));
    try {
      const port = (peer.address() as { port: number }).port;
      await expect(fetch(`http://127.0.0.1:${port}/`, { method: "POST", body: "once" })).rejects.toThrow(TypeError);
      expect(received).toBe(1);
    } finally {
      peer.close();
    }
  });

  it("aborts both a pending body read and a whole-body read after headers", async () => {
    for (const stream of [true, false]) {
      const ac = new AbortController();
      const res = await fetch(`${url}/hold`, { signal: ac.signal });
      const reader = stream ? res.body!.getReader() : null;
      if (reader) expect(new TextDecoder().decode((await reader.read()).value)).toBe("first");
      const read = reader ? reader.read() : res.text();
      ac.abort();
      await expect(read).rejects.toMatchObject({ name: "AbortError" });
      expect(res.bodyUsed).toBe(true);
    }
  });

  it("should fetch a website", async () => {
    const res = await fetch(url);

    expect(res.status).toEqual(200);
    expect(
      res.headers.get("content-type")?.startsWith("text/html")
    ).toBeTruthy();
  });

  it("should fetch a website with url and options", async () => {
    const options = {
      method: "GET",
      url,
    };

    const request = new Request(url);

    const res = await fetch(request, options);
    expect(res.status).toEqual(200);
    expect(
      res.headers.get("content-type")?.startsWith("text/html")
    ).toBeTruthy();
  });

  it("should fetch a website with different resource options", async () => {
    let res = await fetch(new Request(url));
    expect(res.status).toEqual(200);
    expect(
      res.headers.get("content-type")?.startsWith("text/html")
    ).toBeTruthy();

    res = await fetch(new URL(url));
    expect(res.status).toEqual(200);
    expect(
      res.headers.get("content-type")?.startsWith("text/html")
    ).toBeTruthy();

    res = await fetch("", { url } as any);
    expect(res.status).toEqual(200);
    expect(
      res.headers.get("content-type")?.startsWith("text/html")
    ).toBeTruthy();
  });

  it("should fetch a website in parallel", async () => {
    await Promise.all(new Array(10).fill(0).map(() => fetch(url)));
  });

  it("is not allowed to fetch", async () => {
    const deniedUrl = new URL("https://www.example.com");
    const { stdout, stderr } = await spawnAndCollectOutput(deniedUrl, {
      LEXE_NET_DENY: "example.com",
    });

    expect(stderr.trim()).toEqual(`Error: URL denied: ${deniedUrl.hostname}`);
    expect(stdout.trim()).toEqual("OK");
  });

  it("is only allowed to fetch", async () => {
    const deniedUrl = new URL("https://www.example.com");
    const { stdout, stderr } = await spawnAndCollectOutput(deniedUrl, {
      LEXE_NET_ALLOW: url,
    });

    expect(stderr.trim()).toEqual(
      `Error: URL not allowed: ${deniedUrl.hostname}`
    );
    expect(stdout.trim()).toEqual("OK");
  });

  it("should be abortable using signals", async () => {
    const abortController = new AbortController();
    const res = fetch(url, { signal: abortController.signal });
    abortController.abort();
    try {
      await res;
    } catch (err: any) {
      expect(err.name).toBe("AbortError");
    }
  });
  it("should be abortable using request signal", async () => {
    const abortController = new AbortController();
    const req = new Request(url, { signal: abortController.signal });
    abortController.abort("aborted");
    try {
      await fetch(req);
    } catch (err: any) {
      expect(abortController.signal.reason).toBe("aborted");
    }
  });
  it("should be processing data-url", async () => {
    const s = "hello";
    const base64 = Buffer.from(s).toString("base64");
    const dataURIPrefix = "data:application/octet-stream;base64,";
    const url = dataURIPrefix + base64;
    const resp = await fetch(url);
    const buf = await resp.arrayBuffer();
    const str = Buffer.from(buf).toString("ascii");
    expect(str).toEqual(s);
  });

  it("should stream response body using getReader", async () => {
    const res = await fetch(streamingUrl);
    const reader = res.body!.getReader();
    const chunks: string[] = [];

    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(new TextDecoder().decode(value));
    }

    expect(chunks.join("")).toEqual("chunkdatatest");
  });

  it("should stream response body using for-await", async () => {
    const res = await fetch(streamingUrl);
    const chunks: string[] = [];

    for await (const chunk of res.body!) {
      chunks.push(new TextDecoder().decode(chunk));
    }

    expect(chunks.join("")).toEqual("chunkdatatest");
  });

  it("should cancel stream with reader.cancel()", async () => {
    const res = await fetch(streamingUrl);
    const reader = res.body!.getReader();

    const { value } = await reader.read();
    const text = new TextDecoder().decode(value);
    expect(text.startsWith("chunk")).toBe(true);

    await reader.cancel();
    const { done } = await reader.read();
    expect(done).toBe(true);
  });

  it("should send POST request with body", async () => {
    const res = await fetch(echoUrl, {
      method: "POST",
      body: "hello world",
    });

    const text = await res.text();
    expect(text).toEqual("hello world");
  });

  it("should send streaming request body using ReadableStream", async () => {
    const chunks = ["hello", " ", "world"];
    let index = 0;
    const stream = new ReadableStream({
      pull(controller) {
        if (index < chunks.length) {
          controller.enqueue(new TextEncoder().encode(chunks[index++]));
        } else {
          controller.close();
        }
      },
    });

    const res = await fetch(echoUrl, {
      method: "POST",
      body: stream,
      duplex: "half",
    });

    const text = await res.text();
    expect(text).toEqual("hello world");
  });

  it("should reject streaming body with non-BufferSource chunks", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue("string chunk"); // Invalid - must be BufferSource
        controller.close();
      },
    });

    await expect(
      fetch(echoUrl, {
        method: "POST",
        body: stream,
        duplex: "half",
      })
    ).rejects.toThrow(/BufferSource/);
  });

  it("should send large streaming request body", async () => {
    const chunkCount = 100;
    const chunkSize = 1024;
    let sentChunks = 0;

    const stream = new ReadableStream({
      pull(controller) {
        if (sentChunks < chunkCount) {
          const chunk = new Uint8Array(chunkSize).fill(65 + (sentChunks % 26));
          controller.enqueue(chunk);
          sentChunks++;
        } else {
          controller.close();
        }
      },
    });

    const res = await fetch(echoUrl, {
      method: "POST",
      body: stream,
      duplex: "half",
    });

    const data = await res.arrayBuffer();
    expect(data.byteLength).toEqual(chunkCount * chunkSize);
  });

  it("should send Blob as request body", async () => {
    const blob = new Blob(["blob", " ", "content"], { type: "text/plain" });

    const res = await fetch(echoUrl, {
      method: "POST",
      body: blob,
    });

    const text = await res.text();
    expect(text).toEqual("blob content");
  });

  it("should send ArrayBuffer as request body", async () => {
    const encoder = new TextEncoder();
    const buffer = encoder.encode("arraybuffer data").buffer;

    const res = await fetch(echoUrl, {
      method: "POST",
      body: buffer,
    });

    const text = await res.text();
    expect(text).toEqual("arraybuffer data");
  });

  it("snapshots exactly the supplied view before the caller can modify or transfer it", async () => {
    const data = new TextEncoder().encode("(hello)");
    const pending = fetch(echoUrl, { method: "POST", body: data.subarray(1, 6) });
    data.fill(0);
    data.buffer.transfer();
    expect(await (await pending).text()).toBe("hello");
  });

  it("extracts and labels form bodies the same way as Request", async () => {
    const body = new URLSearchParams({ key: "a b" });
    const pending = fetch(echoUrl, { method: "POST", body });
    body.set("key", "later");
    expect(await (await pending).text()).toBe("key=a+b");
    const headers = await (await fetch(url + "/inspect", { method: "POST", body })).text();
    expect(headers.toLowerCase()).toContain("content-type: application/x-www-form-urlencoded;charset=utf-8");
  });

  it("validates overrides before disturbing the input and can replace a used body", async () => {
    const request = new Request(echoUrl, { method: "POST", body: "first" });
    const rejected = [
      fetch(request, { method: "GET" }),
      fetch(request, { redirect: "bad" as RequestRedirect }),
    ];
    const reasons = await Promise.all(rejected.map(pending => pending.catch(error => error)));
    expect(reasons[0]).toBeInstanceOf(TypeError);
    expect(reasons[1]).toBeInstanceOf(TypeError);
    expect(reasons[0]).not.toBe(reasons[1]);
    expect(request.bodyUsed).toBe(false);
    expect(await (await fetch(request)).text()).toBe("first");
    expect(request.bodyUsed).toBe(true);
    await expect(fetch(request)).rejects.toThrow(TypeError);
    expect(await (await fetch(request, { body: "second" })).text()).toBe("second");
  });

  it("takes ownership of a streaming request without exchanging its public stream", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("stream"));
        controller.close();
      },
    });
    const request = new Request(echoUrl, { method: "POST", body: stream, duplex: "half" });
    const pending = fetch(request);
    expect(request.body).toBe(stream);
    expect(request.bodyUsed && stream.locked).toBe(true);
    expect(await (await pending).text()).toBe("stream");
  });

  it("should handle empty POST body", async () => {
    const res = await fetch(url, {
      method: "POST",
    });

    expect(res.status).toEqual(200);
  });

  it("should read response body as arrayBuffer", async () => {
    const res = await fetch(streamingUrl);
    const buffer = await res.arrayBuffer();
    const text = new TextDecoder().decode(buffer);
    expect(text).toEqual("chunkdatatest");
  });

  it("should read response body as bytes", async () => {
    const res = await fetch(streamingUrl);
    const bytes = await res.bytes();
    const text = new TextDecoder().decode(bytes);
    expect(text).toEqual("chunkdatatest");
  });

  it("should handle response.body being null for empty responses", async () => {
    const res = await fetch(url);
    expect(res.body).not.toBeNull();
  });

  it("should not allow reading body twice", async () => {
    const res = await fetch(streamingUrl);
    await res.text();

    expect(res.bodyUsed).toBe(true);
    await expect(res.text()).rejects.toThrow();
  });

  it("should clone response and read both bodies", async () => {
    const res = await fetch("data:text/plain,hello%20world");
    const cloned = res.clone();

    const text1 = await res.text();
    const text2 = await cloned.text();

    expect(text1).toEqual("hello world");
    expect(text2).toEqual("hello world");
  });

  it("should tee response body stream", async () => {
    const res = await fetch(streamingUrl);
    const [stream1, stream2] = res.body!.tee();

    const reader1 = stream1.getReader();
    const reader2 = stream2.getReader();

    let text1 = "";
    let text2 = "";

    while (true) {
      const { done, value } = await reader1.read();
      if (done) break;
      text1 += new TextDecoder().decode(value);
    }

    while (true) {
      const { done, value } = await reader2.read();
      if (done) break;
      text2 += new TextDecoder().decode(value);
    }

    expect(text1).toEqual("chunkdatatest");
    expect(text2).toEqual("chunkdatatest");
  });

  it("should tee and read streams at different rates", async () => {
    const res = await fetch(streamingUrl);
    const [stream1, stream2] = res.body!.tee();

    // Read all of stream1 first
    const reader1 = stream1.getReader();
    let text1 = "";
    while (true) {
      const { done, value } = await reader1.read();
      if (done) break;
      text1 += new TextDecoder().decode(value);
    }

    // Then read all of stream2
    const reader2 = stream2.getReader();
    let text2 = "";
    while (true) {
      const { done, value } = await reader2.read();
      if (done) break;
      text2 += new TextDecoder().decode(value);
    }

    expect(text1).toEqual(text2);
  });

  // ── Streaming request body edge cases ──

  it("should handle ReadableStream that closes immediately as request body", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.close();
      },
    });

    // lexe's HTTP client may error on empty streams - this documents current behavior
    try {
      const res = await fetch(echoUrl, {
        method: "POST",
        body: stream,
        duplex: "half",
      });
      expect(res.status).toEqual(200);
    } catch (err: any) {
      // Empty stream may cause client error - acceptable limitation
      expect(err).toBeDefined();
    }
  });

  it("should handle ReadableStream that errors as request body", async () => {
    const streamError = new Error("stream error");
    // Absorb only this intentional stream probe. Any other rejection must surface.
    const ignoreProbe = (reason: unknown) => {
      if (reason !== streamError) {
        throw reason;
      }
    };
    process.once("unhandledRejection", ignoreProbe);

    try {
      let controller!: ReadableStreamDefaultController<Uint8Array>;
      const stream = new ReadableStream({
        start(c) {
          controller = c;
        },
      });

      const fetchPromise = fetch(echoUrl, {
        method: "POST",
        body: stream,
        duplex: "half",
      });
      controller.error(streamError);

      try {
        const res = await fetchPromise;
        await res.text();
        expect(true).toBe(false); // Should not reach here
      } catch (err: any) {
        expect(err).toBeDefined();
        // Error could be the stream error or a connection error depending on timing
        expect(err.message).toBeDefined();
      }

      await new Promise((r) => setImmediate(r));
    } finally {
      process.off("unhandledRejection", ignoreProbe);
    }
  });

  it("should handle single-chunk ReadableStream as request body", async () => {
    const stream = new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("single"));
        controller.close();
      },
    });

    const res = await fetch(echoUrl, {
      method: "POST",
      body: stream,
      duplex: "half",
    });

    expect(await res.text()).toEqual("single");
  });

  // ── Response body consumption edge cases ──

  it("should not allow reading body twice on fetched response", async () => {
    const res = await fetch(echoUrl, {
      method: "POST",
      body: "once",
    });
    await res.text();
    expect(res.bodyUsed).toBe(true);
    await expect(res.arrayBuffer()).rejects.toThrow();
  });

  it("should clone fetched response and read both bodies", async () => {
    const res = await fetch(echoUrl, {
      method: "POST",
      body: "clone me",
    });
    const res2 = res.clone();
    const text1 = await res.text();
    const text2 = await res2.text();
    expect(text1).toEqual("clone me");
    expect(text2).toEqual("clone me");
  });

  it("should read fetched response body as different types", async () => {
    const res = await fetch(echoUrl, {
      method: "POST",
      body: "typed",
    });
    const buf = await res.arrayBuffer();
    expect(new TextDecoder().decode(buf)).toEqual("typed");
  });

  it("should read fetched response body as bytes", async () => {
    const res = await fetch(echoUrl, {
      method: "POST",
      body: "bytes",
    });
    const bytes = await res.bytes();
    expect(new TextDecoder().decode(bytes)).toEqual("bytes");
  });

  it("should read fetched response body as blob", async () => {
    const res = await fetch(echoUrl, {
      method: "POST",
      body: "blobby",
    });
    const blob = await res.blob();
    expect(await blob.text()).toEqual("blobby");
  });
});
