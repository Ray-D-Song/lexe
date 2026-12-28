import { spawnCapture } from "./test-utils";

it("streams split UTF-8 events, reconnects with Last-Event-ID and cancels an open request", async () => {
  const child = await spawnCapture(process.execPath, ["--no-warnings", "--experimental-eventsource", "-e", `
    const http = require("node:http");
    const assert = require("node:assert/strict");
    assert.throws(() => new EventSource(), { name: "TypeError" });
    assert.throws(() => new EventSource("not a URL"), { name: "SyntaxError" });
    let count = 0;
    const events = [];
    const timer = setTimeout(() => process.exit(2), 5000);
    const server = http.createServer((req, res) => {
      assert.equal(req.headers.accept, "text/event-stream");
      res.writeHead(200, { "Content-Type": "text/event-stream; charset=utf-8" });
      if (++count === 1) {
        const bytes = Buffer.from("\\uFEFF:comment\\r\\nretry: 10\\rid: 42\\r\\nevent: item\\ndata: 你\\r\\ndata: two\\r\\n\\r\\ndata: unfinished");
        const i = bytes.indexOf(0xe4) + 1;
        res.write(bytes.subarray(0, i));
        setTimeout(() => {
          res.write(bytes.subarray(i, i + 3));
          setTimeout(() => res.end(bytes.subarray(i + 3)), 10);
        }, 10);
        return;
      }
      assert.equal(count, 2);
      assert.equal(req.headers["last-event-id"], "42");
      res.on("close", () => {
        assert.deepEqual(events, ["open", ["你\\ntwo", "42"], "retry", "open", "back"]);
        server.close();
        clearTimeout(timer);
        console.log("closed");
      });
      res.write("id: invalid\\0id\\ndata: back\\n\\n");
    });
    server.listen(0, "127.0.0.1", () => {
      const url = "http://127.0.0.1:" + server.address().port;
      const source = new EventSource(url, { withCredentials: true });
      assert.equal(source.url, url + "/");
      assert.equal(source.withCredentials, true);
      assert.equal(source.readyState, EventSource.CONNECTING);
      source.onopen = function(event) {
        assert.equal(this, source);
        assert.equal(event.target, source);
        assert.equal(source.readyState, source.OPEN);
        events.push("open");
      };
      source.addEventListener("item", event => {
        assert.equal(event.origin, url);
        events.push([event.data, event.lastEventId]);
      });
      source.onerror = () => {
        assert.equal(source.readyState, EventSource.CONNECTING);
        events.push("retry");
      };
      source.onmessage = event => {
        assert.equal(event.lastEventId, "42");
        events.push(event.data);
        source.close();
        source.close();
        assert.equal(source.readyState, source.CLOSED);
      };
    });
  `]);
  expect(child).toEqual({ code: 0, stdout: "closed\n", stderr: "" });
});

it("treats an invalid event stream MIME type as terminal and honors the disabling flag", async () => {
  const invalid = await spawnCapture(process.execPath, ["--no-warnings", "--experimental-eventsource", "-e", `
    const source = new EventSource("data:text/plain,not-stream");
    source.onerror = () => console.log(source.readyState === EventSource.CLOSED);
  `]);
  expect(invalid).toEqual({ code: 0, stdout: "true\n", stderr: "" });
  const off = await spawnCapture(process.execPath, [
    "--experimental-eventsource", "--no-experimental-eventsource", "-p", "typeof EventSource",
  ]);
  expect(off).toEqual({ code: 0, stdout: "undefined\n", stderr: "" });
});

it("reports thrown and rejected listeners without treating them as stream failures", async () => {
  const child = await spawnCapture(process.execPath, ["--no-warnings", "--experimental-eventsource", "-e", `
    const source = new EventSource("data:text/event-stream,data%3Aone%0A%0Adata%3Atwo%0A%0A");
    const errors = [], messages = [];
    process.on("uncaughtException", error => errors.push(error.message));
    source.onopen = () => { throw new Error("open"); };
    source.onerror = () => { source.close(); process.exitCode = 1; };
    source.addEventListener("message", async () => { throw new Error("message"); }, { once: true });
    source.onmessage = event => {
      messages.push(event.data);
      source.close();
    };
    process.on("exit", () => console.log(messages.join(","), errors.sort().join(",")));
  `]);
  expect(child).toEqual({ code: 0, stdout: "one,two message,open\n", stderr: "" });
});
