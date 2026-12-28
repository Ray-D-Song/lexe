// SPDX-License-Identifier: Apache-2.0
// Static events.on(). Keep queued events in order, including those emitted
// immediately before an error. Only one next() consumes the terminal error.
(validators => {
  "use strict";
  const { invalidType, outOfRange } = validators;
  const done = () => ({ value: undefined, done: true });

  function watermark(value, name) {
    if (typeof value !== "number") throw invalidType(name, "of type number", value);
    if (!Number.isSafeInteger(value) || value < 1)
      throw outOfRange(name, ">= 1 && <= " + Number.MAX_SAFE_INTEGER, value);
    return value;
  }
  function aborted(signal) {
    return Object.assign(new Error("The operation was aborted", { cause: signal.reason }),
      { name: "AbortError", code: "ABORT_ERR" });
  }

  return function on(emitter, event, options = {}) {
    const node = typeof emitter?.on === "function";
    if (!node && typeof emitter?.addEventListener !== "function")
      throw invalidType("emitter", "an instance of EventEmitter or EventTarget", emitter);
    if (!options || typeof options !== "object" || Array.isArray(options))
      throw invalidType("options", "of type object", options);

    const signal = options.signal;
    if (signal !== undefined) {
      if (typeof signal?.aborted !== "boolean" || typeof signal.addEventListener !== "function")
        throw invalidType("options.signal", "an instance of AbortSignal", signal);
      if (signal.aborted) throw aborted(signal);
    }
    const high = watermark(options.highWaterMark ?? options.highWatermark ?? Number.MAX_SAFE_INTEGER, "options.highWaterMark");
    const low = watermark(options.lowWaterMark ?? options.lowWatermark ?? 1, "options.lowWaterMark");
    const queue = [], waiters = [], subscriptions = [];
    let head = 0, paused = false, finished = false, failed = false, failure;

    function listen(type, callback) {
      if (node) emitter.on(type, callback);
      else emitter.addEventListener(type, callback);
      subscriptions.push([type, callback]);
    }

    function finish() {
      if (finished) return;
      finished = true;
      for (const [type, callback] of subscriptions) {
        if (!node) emitter.removeEventListener(type, callback);
        else if (typeof emitter.off === "function") emitter.off(type, callback);
        else emitter.removeListener(type, callback);
      }
      subscriptions.length = 0;
      signal?.removeEventListener("abort", onAbort);
      if (paused) {
        paused = false;
        emitter.resume?.();
      }
      for (const waiter of waiters) waiter.resolve(done());
      waiters.length = 0;
    }

    function onData(...args) {
      if (finished) return;
      if (waiters.length) {
        waiters.shift().resolve({ value: args, done: false });
        return;
      }
      queue.push(args);
      if (!paused && queue.length - head > high && typeof emitter.pause === "function") {
        paused = true;
        emitter.pause();
      }
    }

    function onError(error) {
      if (finished) return;
      if (waiters.length) waiters.shift().reject(error);
      else {
        failed = true;
        failure = error;
      }
      finish();
    }
    function onAbort() { onError(aborted(signal)); }

    try {
      listen(event, onData);
      if (node && event !== "error") listen("error", onError);
      const close = options.close;
      for (let i = 0; i < close?.length; i++) listen(close[i], finish);
      if (signal) {
        signal.addEventListener("abort", onAbort, {
          once: true, [Symbol.for("lexe.event.resistStop")]: true,
        });
        if (signal.aborted) onAbort();
      }
    } catch (error) {
      finish();
      throw error;
    }

    return {
      [Symbol.asyncIterator]() { return this; },
      [Symbol.for("nodejs.watermarkData")]: {
        get size() { return queue.length - head; },
        get low() { return low; },
        get high() { return high; },
        get isPaused() { return paused; },
      },
      next() {
        if (head < queue.length) {
          const value = queue[head];
          queue[head++] = undefined;
          if (head === queue.length || (head >= 512 && head * 2 >= queue.length)) {
            queue.splice(0, head);
            head = 0;
          }
          if (paused && queue.length - head < low) {
            paused = false;
            emitter.resume?.();
          }
          return Promise.resolve({ value, done: false });
        }
        if (failed) {
          failed = false;
          const error = failure;
          failure = undefined;
          return Promise.reject(error);
        }
        if (finished) return Promise.resolve(done());
        return new Promise((resolve, reject) => waiters.push({ resolve, reject }));
      },
      return() {
        finish();
        return Promise.resolve(done());
      },
      throw(error) {
        if (!(error instanceof Error))
          throw invalidType("EventEmitter.AsyncIterator", "an instance of Error", error);
        onError(error);
      },
    };
  };
})
