// EventTarget and NodeEventTarget share the native listener table. Keep
// DOM registration identity, options and dispatch payloads here.
(function (proto, add, remove, list, native, validators) {
  "use strict";
  const { names, dispatch, isTarget, isEvent } = native;
  const { invalidType } = validators;
  const records = new WeakMap();
  const payloads = new WeakMap();
  const anchors = new WeakMap();
  const resistStop = Symbol.for("lexe.event.resistStop");
  const weakHandler = Symbol.for("lexe.event.weakHandler");
  const nodeListener = Symbol.for("lexe.event.nodeListener");
  const changed = Symbol.for("lexe.event.listenersChanged");
  const collected = new FinalizationRegistry(({ target, type, callback }) => {
    const owner = target.deref();
    const fn = callback.deref();
    if (owner && fn) detach(owner, type, fn);
  });

  function check(target) {
    if (!isTarget(target))
      throw Object.assign(new TypeError('Value of "this" must be of type EventTarget'), { code: "ERR_INVALID_THIS" });
  }
  function missing(message) {
    throw Object.assign(new TypeError(message), { code: "ERR_MISSING_ARGS" });
  }
  function checkListener(listener, options, argc) {
    if (argc < 2) missing('The "type" and "listener" arguments must be specified');
    if (listener != null && typeof listener !== "function" && typeof listener !== "object")
      throw invalidType("listener", "an instance of EventListener", listener);
    if (options != null && typeof options !== "boolean" &&
        (typeof options !== "object" || Array.isArray(options)))
      throw invalidType("options", "of type object", options);
  }

  // Reporting an exception is separate from dispatch. A failed listener
  // cannot interrupt later listeners or escape into a network error path.
  function reportListenerError(error) {
    const schedule = globalThis[Symbol.for("lexe.process")]?.nextTick ?? queueMicrotask;
    schedule(() => { throw error; });
  }

  function original(record) {
    return record.weak ? record.ref.deref() : record.listener;
  }

  function find(target, type, listener, capture) {
    return list.call(target, type).find(callback => {
      const r = records.get(callback);
      return r && original(r) === listener && r.capture === capture;
    });
  }

  function detach(target, type, callback, fired = false) {
    const record = records.get(callback);
    if (!record) return;
    records.delete(callback);
    if (record.weak) {
      collected.unregister(callback);
      anchors.get(record.anchor.deref())?.delete(callback);
    }
    if (record.abort) record.signal.removeEventListener("abort", record.abort);
    // Native once listeners are removed before the callback is invoked.
    if (!fired) remove.call(target, type, callback);
    target[changed]?.(type, false);
  }

  function onAbort(targetRef, type, callbackRef) {
    return () => {
      const target = targetRef.deref();
      const callback = callbackRef.deref();
      if (target && callback) detach(target, type, callback);
    };
  }

  function wrap(type, record) {
    return function callback(event) {
      // An earlier listener may remove this registration mid-dispatch.
      if (!records.has(callback)) return;
      const listener = original(record);
      if (record.once || !listener) detach(this, type, callback, record.once);
      if (!listener) return;
      try {
        const arg = record.node && payloads.has(event) ? payloads.get(event) : event;
        const result = typeof listener === "function"
          ? Reflect.apply(listener, this, [arg])
          : listener.handleEvent(arg);
        if (result != null) {
          const then = result.then;
          if (typeof then === "function")
            Reflect.apply(then, result, [undefined, reportListenerError]);
        }
      } catch (error) {
        reportListenerError(error);
      }
    };
  }

  proto.addEventListener = function addEventListener(type, listener, options = undefined) {
    check(this);
    checkListener(listener, options, arguments.length);
    const once = !!options?.once;
    const capture = options === true || !!options?.capture;
    // Node converts the full add dictionary, even for null listeners. Code
    // commonly uses this getter for passive option feature detection.
    void options?.passive;
    const signal = options?.signal;
    if (signal !== undefined) {
      if (typeof signal?.aborted !== "boolean" ||
          typeof signal.addEventListener !== "function" ||
          typeof signal.removeEventListener !== "function")
        throw invalidType("options.signal", "an instance of AbortSignal", signal);
      if (signal.aborted) return;
    }
    if (listener == null) {
      const warning = Object.assign(new Error(`addEventListener called with ${listener} which has no effect.`), {
        name: "AddEventListenerArgumentTypeWarning", target: this, type
      });
      globalThis[Symbol.for("lexe.process")]?.emitWarning(warning);
      return;
    }
    type = `${type}`;
    if (find(this, type, listener, capture)) return;
    const anchor = options?.[weakHandler];
    const weak = anchor != null && (typeof anchor === "object" || typeof anchor === "function");
    const record = { capture, signal, once, weak, node: !!options?.[nodeListener] };
    const callback = wrap(type, record);
    if (weak) {
      record.ref = new WeakRef(listener);
      record.anchor = new WeakRef(anchor);
      let group = anchors.get(anchor);
      if (!group) anchors.set(anchor, group = new WeakMap());
      group.set(callback, listener);
      collected.register(listener, { target: new WeakRef(this), type, callback: new WeakRef(callback) }, callback);
    } else {
      record.listener = listener;
    }
    records.set(callback, record);
    const events = globalThis.__lexeEventEmitterCtor;
    const limit = (events && this[events.kMaxEventTargetListeners]) ??
      (typeof AbortSignal === "function" && this instanceof AbortSignal ? 0 : events?.defaultMaxListeners ?? 10);
    add.call(this, type, callback, { once, weak, limit, [resistStop]: !!options?.[resistStop] });
    if (signal) {
      record.abort = onAbort(new WeakRef(this), type, new WeakRef(callback));
      signal.addEventListener("abort", record.abort, { once: true, [resistStop]: true });
    }
    this[changed]?.(type, true);
  };

  proto.removeEventListener = function removeEventListener(type, listener, options = undefined) {
    check(this);
    checkListener(listener, options, arguments.length);
    if (listener == null) return;
    type = `${type}`;
    const callback = find(this, type, listener, options === true || !!options?.capture);
    if (callback) detach(this, type, callback);
  };

  proto.dispatchEvent = function dispatchEvent(event) {
    check(this);
    if (!arguments.length) missing('The "event" argument must be specified');
    if (!isEvent(event)) throw invalidType("event", "an instance of Event", event);
    return dispatch.call(this, event);
  };

  proto[Symbol.for("lexe.event.listeners")] = function (type) {
    return list.call(this, type).map(callback => {
      const record = records.get(callback);
      return record ? original(record) : callback;
    }).filter(Boolean);
  };
  proto[Symbol.for("lexe.event.names")] = names;
  proto[Symbol.for("lexe.event.clear")] = function (type) {
    for (const callback of list.call(this, type)) detach(this, type, callback);
  };
  proto[Symbol.for("lexe.event.deliver")] = function (event, data) {
    payloads.set(event, data);
    try { return this.dispatchEvent(event); }
    finally { payloads.delete(event); }
  };
});
