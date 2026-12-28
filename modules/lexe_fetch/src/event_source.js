// SPDX-License-Identifier: Apache-2.0
(() => {
  "use strict";
  const CONNECTING = 0, OPEN = 1, CLOSED = 2;
  const request = globalThis.fetch;
  const UTF8Decoder = globalThis.TextDecoder;
  let warned = false;

  // A CR at the end of a network chunk already terminates a line. Ignore
  // one leading LF on the next nonempty chunk in case it was a split CRLF.
  async function readLines(body, signal, consume) {
    const reader = body.getReader();
    const decoder = new UTF8Decoder();
    let pending = "", afterCR = false;
    try {
      while (!signal.aborted) {
        const { value, done } = await reader.read();
        if (signal.aborted) return;
        const text = decoder.decode(value, { stream: !done });
        if (text) {
          let start = afterCR && text[0] === "\n" ? 1 : 0;
          afterCR = false;
          for (let i = start; i < text.length; i++) {
            if (text[i] !== "\r" && text[i] !== "\n") continue;
            const line = pending + text.slice(start, i);
            pending = "";
            // Complete events in one decoded chunk have already arrived.
            // A close from a listener cancels future reads, not this batch.
            consume(line);
            if (text[i] === "\r") {
              if (text[i + 1] === "\n") i++;
              else afterCR = i + 1 === text.length;
            }
            start = i + 1;
          }
          pending += text.slice(start);
        }
        // EOF never dispatches an event lacking its terminating blank line.
        if (done) return;
      }
    } finally {
      reader.releaseLock();
    }
  }

  class EventSource extends EventTarget {
    #url;
    #withCredentials;
    #state = CONNECTING;
    #lastId = "";
    #retry = 3000;
    #controller;
    #timer;
    #handlers = Object.create(null);

    constructor(url, init = undefined) {
      super();
      if (!arguments.length)
        throw new TypeError("EventSource constructor: 1 argument required, but 0 found.");
      if (init != null && typeof init !== "object" && typeof init !== "function")
        throw new TypeError("EventSource constructor: Expected an options object.");
      this.#withCredentials = Boolean(init?.withCredentials);
      const input = `${url}`;
      try {
        this.#url = new URL(input).href;
      } catch (err) {
        throw new DOMException(String(err), "SyntaxError");
      }
      if (!warned) {
        warned = true;
        process.emitWarning("EventSource is experimental, expect them to change at any time.",
          "Warning", "UNDICI-ES");
      }
      this.#connect();
    }

    get readyState() { return this.#state; }
    get url() { return this.#url; }
    get withCredentials() { return this.#withCredentials; }

    close() {
      if (this.#state === CLOSED) return;
      this.#state = CLOSED;
      clearTimeout(this.#timer);
      this.#controller?.abort();
      this.#controller = undefined;
    }

    #setHandler(type, callback) {
      let entry = this.#handlers[type];
      if (typeof callback !== "function") {
        if (entry) this.removeEventListener(type, entry.listener);
        delete this.#handlers[type];
      } else if (entry) {
        entry.callback = callback;
      } else {
        entry = { callback, listener: event => entry.callback.call(this, event) };
        this.#handlers[type] = entry;
        this.addEventListener(type, entry.listener);
      }
    }

    get onopen() { return this.#handlers.open?.callback ?? null; }
    set onopen(callback) { this.#setHandler("open", callback); }
    get onmessage() { return this.#handlers.message?.callback ?? null; }
    set onmessage(callback) { this.#setHandler("message", callback); }
    get onerror() { return this.#handlers.error?.callback ?? null; }
    set onerror(callback) { this.#setHandler("error", callback); }

    async #connect() {
      const controller = this.#controller = new AbortController();
      const headers = { Accept: "text/event-stream", "Cache-Control": "no-cache" };
      if (this.#lastId) headers["Last-Event-ID"] = this.#lastId;
      try {
        const response = await request(this.#url, {
          headers, signal: controller.signal, cache: "no-store",
          credentials: this.#withCredentials ? "include" : "same-origin",
        });
        if (this.#state === CLOSED) return;
        const mime = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
        if (response.status !== 200 || mime !== "text/event-stream" || !response.body) {
          this.close();
          this.dispatchEvent(new Event("error"));
          return;
        }

        const origin = new URL(response.url || this.#url).origin;
        this.#state = OPEN;
        this.dispatchEvent(new Event("open"));
        if (this.#state !== OPEN) return;
        let id = this.#lastId, type = "";
        const data = [];
        await readLines(response.body, controller.signal, line => {
          if (line === "") {
            this.#lastId = id;
            if (data.length) {
              this.dispatchEvent(new MessageEvent(type || "message", {
                data: data.join("\n"), origin, lastEventId: id,
              }));
            }
            type = "";
            data.length = 0;
          } else if (line[0] !== ":") {
            const colon = line.indexOf(":");
            const field = colon < 0 ? line : line.slice(0, colon);
            const value = colon < 0 ? "" : line.slice(colon + (line[colon + 1] === " " ? 2 : 1));
            if (field === "event") type = value;
            else if (field === "data") data.push(value);
            else if (field === "id" && !value.includes("\0")) id = value;
            else if (field === "retry" && /^\d+$/.test(value))
              this.#retry = Math.min(Number(value), 0x7fffffff);
          }
        });
      } catch {
        // Both interrupted reads and network failures reconnect. Closing
        // aborts the active fetch and prevents reconnection.
      }
      if (this.#state === CLOSED) return;
      this.#controller = undefined;
      this.#state = CONNECTING;
      this.dispatchEvent(new Event("error"));
      if (this.#state === CONNECTING) this.#timer = setTimeout(() => this.#connect(), this.#retry);
    }
  }

  for (const key of Object.getOwnPropertyNames(EventSource.prototype)) {
    if (key !== "constructor")
      Object.defineProperty(EventSource.prototype, key, { enumerable: true });
  }
  for (const [name, value] of Object.entries({ CONNECTING, OPEN, CLOSED })) {
    for (const target of [EventSource, EventSource.prototype])
      Object.defineProperty(target, name, { value, enumerable: true });
  }
  Object.defineProperty(globalThis, "EventSource", {
    value: EventSource, writable: true, configurable: true,
  });
})();
