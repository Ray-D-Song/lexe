// EventTarget registrations share the native dispatch machinery with
// EventEmitter. Keep DOM identity, lifetime and options local to this prototype.
(function (proto, add, remove, list) {
  "use strict";
  const records = new WeakMap();
  const resistStop = Symbol.for("lexe.event.resistStop");

  function find(target, type, listener, capture) {
    return list.call(target, type).find((callback) => {
      const r = records.get(callback);
      return r && r.listener === listener && r.capture === capture;
    });
  }

  function detach(callback) {
    const record = records.get(callback);
    if (!record) return;
    records.delete(callback);
    if (record.abort) record.signal.removeEventListener("abort", record.abort);
  }

  // A long-lived signal should never keep the target or listener alive.
  function onAbort(targetRef, type, callbackRef) {
    return () => {
      const target = targetRef.deref();
      const callback = callbackRef.deref();
      if (target && callback && records.has(callback)) {
        detach(callback);
        remove.call(target, type, callback);
      }
    };
  }

  proto.addEventListener = function addEventListener(type, listener, options) {
    if (listener == null) return;
    if (typeof listener !== "function" && typeof listener !== "object") {
      throw new TypeError("The event listener must be a function or an object");
    }
    type = String(type);
    const capture = options === true || !!options?.capture;
    const once = !!options?.once;
    const signal = options?.signal;
    if (signal !== undefined) {
      if (
        typeof signal?.aborted !== "boolean" ||
        typeof signal.addEventListener !== "function" ||
        typeof signal.removeEventListener !== "function"
      ) {
        throw new TypeError("The signal option must be an AbortSignal");
      }
      if (signal.aborted) return;
    }
    if (find(this, type, listener, capture)) return;
    function callback(event) {
      // A preceding listener can remove or abort this registration while
      // the dispatcher is iterating a snapshot.
      if (!records.has(callback)) return;
      if (once) detach(callback);
      if (typeof listener === "function") return Reflect.apply(listener, this, [event]);
      return listener.handleEvent(event);
    }
    const record = { listener, capture, signal };
    records.set(callback, record);
    const key = globalThis.__lexeEventEmitterCtor?.kMaxEventTargetListeners;
    const limit = (key && this[key]) ??
      (typeof AbortSignal === "function" && this instanceof AbortSignal ? 0 : undefined);
    add.call(this, type, callback, { once, limit, [resistStop]: !!options?.[resistStop] });
    if (signal) {
      record.abort = onAbort(new WeakRef(this), type, new WeakRef(callback));
      signal.addEventListener("abort", record.abort, { once: true, [resistStop]: true });
    }
  };

  proto.removeEventListener = function removeEventListener(type, listener, options) {
    if (listener == null) return;
    type = String(type);
    const callback = find(this, type, listener, options === true || !!options?.capture);
    if (callback) {
      detach(callback);
      remove.call(this, type, callback);
    }
  };

  proto[Symbol.for("lexe.event.listeners")] = function (type) {
    return list.call(this, type).map((callback) => records.get(callback)?.listener ?? callback);
  };
});
