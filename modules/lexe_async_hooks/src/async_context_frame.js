// SPDX-License-Identifier: Apache-2.0
((enabled, executionAsyncId, register, track) => {
  "use strict";
  // Each resource inherits one reference. Copy the frame only when the
  // current execution changes a store, never for an ordinary async init.
  const frames = new Map();
  let registered = false;

  function forget(id) {
    if (frames.delete(id) && !frames.size) track(0);
  }

  function ensureHook() {
    if (registered) return;
    register({
      init(id, type, trigger) {
        let frame = frames.get(executionAsyncId());
        // A native callback can enqueue follow-up work after leaving JS.
        if (!frame && trigger > 1 &&
            (type === "Timeout" || type === "Immediate" || type === "TickObject" ||
             type === "Microtask" || type === "HTTPINCOMINGMESSAGE")) {
          frame = frames.get(trigger);
        }
        if (frame) frames.set(id, frame);
      },
      destroy: forget,
    });
    registered = true;
  }

  return class AsyncContextFrame extends Map {
    static get enabled() { return enabled; }
    static current() { return enabled ? frames.get(executionAsyncId()) : undefined; }

    static set(frame) {
      if (!enabled) return;
      const id = executionAsyncId();
      if (!frame) return forget(id);
      ensureHook();
      if (!frames.size) track(1);
      frames.set(id, frame);
    }

    static exchange(frame) {
      const prior = this.current();
      this.set(frame);
      return prior;
    }

    static disable(store) {
      const frame = this.current();
      if (!frame) return;
      frame.disable(store);
      if (!frame.size) forget(executionAsyncId());
    }

    disable(store) { this.delete(store); }

    constructor(store, data) {
      super(AsyncContextFrame.current());
      if (arguments.length) this.set(store, data);
    }
  };
})
