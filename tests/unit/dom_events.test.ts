import { getEventListeners } from "node:events";

describe("DOM Events", () => {
  it("reads passive on add even for a null listener and skips options on its removal", () => {
    const target = new EventTarget();
    const accessed: string[] = [];
    const options = {
      get capture() { accessed.push("capture"); return false; },
      get passive() { accessed.push("passive"); return false; },
      get unknown() { throw new Error("unrelated option"); },
    };
    target.addEventListener("event", null, options);
    expect(accessed).toEqual(["capture", "passive"]);
    accessed.length = 0;
    target.removeEventListener("event", null, options);
    expect(accessed).toEqual([]);
  });

  it("trusts only the abort event dispatched by the runtime", () => {
    const controller = new AbortController();
    const trust: boolean[] = [];
    controller.signal.addEventListener("abort", event => trust.push(event.isTrusted));
    controller.signal.dispatchEvent(new Event("abort"));
    controller.abort();
    expect(trust).toEqual([false, true]);
  });

  it("tracks listener objects by identity and removes aborted listeners during dispatch", () => {
    const target = new EventTarget();
    const ac = new AbortController();
    const seen: string[] = [];
    const handler = {
      handleEvent(event: Event) {
        expect(this).toBe(handler);
        seen.push(event.type);
      },
    };
    target.addEventListener("ping", handler, { signal: ac.signal });
    target.addEventListener("ping", handler);
    expect(getEventListeners(target, "ping")).toEqual([handler]);
    target.dispatchEvent(new Event("ping"));
    target.removeEventListener("ping", handler);
    expect(getEventListeners(ac.signal, "abort")).toHaveLength(0);

    target.addEventListener("ping", () => ac.abort(), { once: true });
    target.addEventListener("ping", handler, { signal: ac.signal });
    target.dispatchEvent(new Event("ping"));
    target.addEventListener("ping", handler, { signal: ac.signal });
    target.dispatchEvent(new Event("ping"));
    expect(getEventListeners(target, "ping")).toHaveLength(0);
    expect(seen).toEqual(["ping"]);
  });

  it("reinitializes derived events only between dispatches", () => {
    const event = new CustomEvent("before", { detail: 7, composed: true });
    expect(Object.hasOwn(CustomEvent.prototype, "type")).toBe(false);
    expect(() => (event as any).initEvent()).toThrow(TypeError);
    event.initEvent("during", true, true);
    const getType = Object.getOwnPropertyDescriptor(Event.prototype, "type")!.get!;
    expect(getType.call(event)).toBe("during");
    expect(event.composed && event.bubbles && event.cancelable).toBe(true);
    const target = new EventTarget();
    let code = "";
    target.addEventListener("during", () => {
      event.initEvent("ignored");
      try { target.dispatchEvent(event); } catch (e: any) { code = e.code; }
      event.preventDefault();
    });
    expect(target.dispatchEvent(event)).toBe(false);
    expect(code).toBe("ERR_EVENT_RECURSION");
    expect(event.type).toBe("during");
    event.initEvent("after");
    expect([event.type, event.bubbles, event.cancelable, event.detail]).toEqual(["after", false, false, 7]);
    expect(event.returnValue).toBe(true);
    (event as any)[Symbol.for("lexe.event.isTrusted")] = true;
    expect(event.isTrusted).toBe(false);
  });

  it("returns a fresh MessageEvent from the legacy initializer", () => {
    const original = new MessageEvent("original", { data: 1 });
    const next = (original as any).initMessageEvent("new", true, true, 2, "origin", "id");
    expect(next).toBeInstanceOf(MessageEvent);
    expect([next.type, next.data, next.origin, next.lastEventId]).toEqual(["new", 2, "origin", "id"]);
    expect([original.type, original.data]).toEqual(["original", 1]);
    expect(Object.isFrozen(next.ports)).toBe(true);
    expect(() => next.initMessageEvent.call(new Event("x"), "y")).toThrow();
  });

  it("supports Event phases, preventDefault, stopImmediatePropagation, and composedPath", () => {
    const ev = new Event("submit", { bubbles: true, cancelable: true, composed: true });
    expect(ev.type).toBe("submit");
    expect(ev.bubbles).toBe(true);
    expect(ev.cancelable).toBe(true);
    expect(ev.composed).toBe(true);
    expect(ev.eventPhase).toBe(Event.NONE);
    expect(ev.defaultPrevented).toBe(false);
    expect(ev.returnValue).toBe(true);
    expect(ev.isTrusted).toBe(false);
    expect(typeof ev.timeStamp).toBe("number");
    expect(ev.target).toBeNull();
    expect(ev.currentTarget).toBeNull();
    expect(ev.composedPath()).toEqual([]);

    const target = new EventTarget();
    const seen: string[] = [];
    let phaseDuringDispatch = -1;
    let pathDuringDispatch: unknown[] = [];

    target.addEventListener("submit", (e: any) => {
      seen.push("first");
      phaseDuringDispatch = e.eventPhase;
      pathDuringDispatch = e.composedPath();
      expect(e.target).toBe(target);
      expect(e.srcElement).toBe(target);
      expect(e.currentTarget).toBe(target);
      e.preventDefault();
      e.stopImmediatePropagation();
    });

    target.addEventListener("submit", () => {
      seen.push("second");
    });

    const notCancelled = target.dispatchEvent(ev);
    expect(notCancelled).toBe(false);
    expect(seen).toEqual(["first"]);
    expect(phaseDuringDispatch).toBe(Event.AT_TARGET);
    expect(pathDuringDispatch).toEqual([target]);
    expect(ev.defaultPrevented).toBe(true);
    expect(ev.returnValue).toBe(false);
    expect(ev.cancelBubble).toBe(true);
    expect(ev.target).toBe(target);
    expect(ev.currentTarget).toBeNull();
    expect(ev.eventPhase).toBe(Event.NONE);
  });

  it("warns about null listeners only when registration would be active", async () => {
    const target = new EventTarget();
    const warnings: string[] = [];
    const collect = (warning: any) => {
      if (warning.target === target) warnings.push(warning.name + ":" + warning.type);
    };
    process.on("warning", collect);
    try {
      target.addEventListener("active", null);
      target.removeEventListener("active", null);
      target.addEventListener("inactive", null, { signal: AbortSignal.abort() });
      await new Promise<void>(resolve => process.nextTick(resolve));
      expect(warnings).toEqual(["AddEventListenerArgumentTypeWarning:active"]);
      expect(getEventListeners(target, "active")).toEqual([]);
    } finally {
      process.off("warning", collect);
    }
  });

  it("preserves propagation state without consuming skipped once listeners", () => {
    const target = new EventTarget();
    const stopped = new Event("ping");
    stopped.stopImmediatePropagation();
    let calls = 0;
    target.addEventListener("ping", () => calls++, { once: true });
    target.dispatchEvent(stopped);
    target.dispatchEvent(stopped);
    expect(stopped.cancelBubble).toBe(true);
    expect(calls).toBe(0);

    const other = new Event("ping");
    other.stopPropagation();
    target.dispatchEvent(other);
    expect(other.cancelBubble).toBe(true);
    expect(calls).toBe(1);
  });

  it("ignores preventDefault when cancelable is false and supports ErrorEvent & CloseEvent", () => {
    const nonCancelable = new CustomEvent("ping", { detail: { ok: true }, bubbles: true });
    nonCancelable.preventDefault();
    expect(nonCancelable.defaultPrevented).toBe(false);
    expect(nonCancelable.bubbles).toBe(true);
    expect(nonCancelable.detail).toEqual({ ok: true });
    expect(nonCancelable instanceof Event).toBe(true);

    const boom = new TypeError("kaboom");
    const errEv = new ErrorEvent("error", {
      message: "failed",
      filename: "app.ts",
      lineno: 42,
      colno: 7,
      error: boom,
      cancelable: true,
    });
    expect(errEv instanceof Event).toBe(true);
    expect(errEv.type).toBe("error");
    expect(errEv.message).toBe("failed");
    expect(errEv.filename).toBe("app.ts");
    expect(errEv.lineno).toBe(42);
    expect(errEv.colno).toBe(7);
    expect(errEv.error).toBe(boom);

    const defaultErr = new ErrorEvent("error");
    expect(defaultErr.message).toBe("");
    expect(defaultErr.filename).toBe("");
    expect(defaultErr.lineno).toBe(0);
    expect(defaultErr.colno).toBe(0);
    expect(defaultErr.error).toBeUndefined();

    const et = new EventTarget();
    let handled = false;
    et.addEventListener("error", (e: any) => {
      handled = true;
      e.preventDefault();
    });
    // Unhandled "error" on EventTarget must not throw; preventDefault cancels dispatchEvent return.
    expect(new EventTarget().dispatchEvent(new ErrorEvent("error"))).toBe(true);
    expect(et.dispatchEvent(errEv)).toBe(false);
    expect(handled).toBe(true);

    const closeEv = new CloseEvent("close", {
      wasClean: true,
      code: 1000,
      reason: "normal closure",
    });
    expect(closeEv instanceof Event).toBe(true);
    expect(closeEv.wasClean).toBe(true);
    expect(closeEv.code).toBe(1000);
    expect(closeEv.reason).toBe("normal closure");

    const defaultClose = new CloseEvent("close");
    expect(defaultClose.wasClean).toBe(false);
    expect(defaultClose.code).toBe(0);
    expect(defaultClose.reason).toBe("");
  });
});

it("validates EventTarget receivers and does not accept lookalike events", async () => {
  const { default: assert } = await import("node:assert/strict");
  const target = new EventTarget();
  const missing = { code: "ERR_MISSING_ARGS" };
  assert.throws(() => new (Event as any)(), missing);
  assert.throws(() => new (CustomEvent as any)(), missing);
  assert.throws(() => (target as any).addEventListener("x"), missing);
  assert.throws(() => target.dispatchEvent({ type: "x" } as Event), { code: "ERR_INVALID_ARG_TYPE" });
  assert.throws(() => Reflect.get(Event.prototype, "target", {}), { code: "ERR_INVALID_THIS" });
  assert.throws(() => target.dispatchEvent.call({}, new Event("x")), { code: "ERR_INVALID_THIS" });
  assert.throws(() => target.addEventListener.call({}, "x", () => {}), { code: "ERR_INVALID_THIS" });
});

it("shares listener identity and cancellation across the MessagePort APIs", async () => {
  const { MessageChannel } = await import("node:worker_threads");
  const { port1, port2 } = new MessageChannel();
  try {
    const received: unknown[] = [];
    const listener = (input: unknown) => received.push(input);
    const controller = new AbortController();
    port1.on("foo", listener);
    port1.addEventListener("foo", listener);
    expect(getEventListeners(port1, "foo")).toEqual([listener]);
    const event = new CustomEvent("foo", { detail: "detail" });
    port1.dispatchEvent(event);
    port1.emit("foo", "raw");
    expect(received).toEqual([event, "raw"]);
    port1.removeEventListener("foo", listener);
    expect(port1.listenerCount("foo")).toBe(0);
    port1.addEventListener("foo", listener, { signal: controller.signal });
    controller.abort();
    expect(port1.listenerCount("foo")).toBe(0);
    expect(port1.emit("foo", 1)).toBe(false);
    port1.once("foo", listener);
    port1.emit("foo", 2);
    expect(port1.listenerCount("foo")).toBe(0);
    expect(received).toEqual([event, "raw", 2]);
  } finally {
    port1.close();
    port2.close();
  }
});
