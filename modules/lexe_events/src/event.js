((reinitialize, now, isEvent) => {
  function check(value) {
    if (!isEvent(value))
      throw Object.assign(new TypeError('Value of "this" must be of type Event'), { code: "ERR_INVALID_THIS" });
  }
  const EventCtor = globalThis.Event;
  if (!EventCtor) return;
  const proto = EventCtor.prototype;
  for (const ctor of [EventCtor, globalThis.CustomEvent])
    Object.defineProperty(ctor, "length", { value: 1, configurable: true });
  const targetSym = Symbol.for("lexe.event.target");
  const currentTargetSym = Symbol.for("lexe.event.currentTarget");
  const phaseSym = Symbol.for("lexe.event.eventPhase");
  const defaultPreventedSym = Symbol.for("lexe.event.defaultPrevented");
  const stoppedSym = Symbol.for("lexe.event.stopped");
  const stopImmSym = Symbol.for("lexe.event.stopImmediate");
  const tsSym = Symbol.for("lexe.event.timeStamp");

  Object.defineProperty(proto, Symbol.for("nodejs.util.inspect.custom"), {
    configurable: true,
    writable: true,
    value(depth, options, inspect) {
      check(this);
      const name = this.constructor?.name || "Event";
      if (depth < 0) return name;
      const { type, defaultPrevented, cancelable, timeStamp } = this;
      return name + " " + inspect({ type, defaultPrevented, cancelable, timeStamp }, options);
    },
  });

  const phases = { NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 };
  for (const [k, v] of Object.entries(phases)) {
    Object.defineProperty(EventCtor, k, { value: v, enumerable: true, configurable: false, writable: false });
  }

  Object.defineProperties(proto, {
    target: {
      configurable: true,
      enumerable: true,
      get() { check(this); return targetSym in this ? this[targetSym] : null; },
    },
    srcElement: {
      configurable: true,
      enumerable: true,
      get() { check(this); return this.target; },
    },
    currentTarget: {
      configurable: true,
      enumerable: true,
      get() { check(this); return currentTargetSym in this ? this[currentTargetSym] : null; },
    },
    eventPhase: {
      configurable: true,
      enumerable: true,
      get() { check(this); return phaseSym in this ? this[phaseSym] : 0; },
    },
    defaultPrevented: {
      configurable: true,
      enumerable: true,
      get() { check(this); return Boolean(this[defaultPreventedSym]); },
    },
    returnValue: {
      configurable: true,
      enumerable: true,
      get() { check(this); return !this.cancelable || !this.defaultPrevented; },
    },
    cancelBubble: {
      configurable: true,
      enumerable: true,
      get() { check(this); return Boolean(this[stoppedSym]); },
      set(val) { check(this); if (val) this[stoppedSym] = true; },
    },
    timeStamp: {
      configurable: true,
      enumerable: true,
      get() {
        check(this);
        if (!(tsSym in this)) {
          Object.defineProperty(this, tsSym, {
            value: now(),
            configurable: true,
            enumerable: false,
            writable: true,
          });
        }
        return this[tsSym];
      },
    },
  });

  proto.initEvent = function initEvent(type, bubbles = false, cancelable = false) {
    if (!arguments.length) {
      const error = new TypeError('The "type" argument must be specified');
      error.code = "ERR_MISSING_ARGS";
      throw error;
    }
    if (this[phaseSym] !== 2) reinitialize(this, `${type}`, !!bubbles, !!cancelable);
  };

  const Message = globalThis.MessageEvent;
  const getData = Object.getOwnPropertyDescriptor(Message.prototype, "data").get;
  Message.prototype.initMessageEvent = function initMessageEvent(
    type, bubbles = false, cancelable = false, data = null,
    origin = "", lastEventId = "", source = null, ports = [],
  ) {
    getData.call(this);
    if (!arguments.length) throw new TypeError("MessageEvent.initMessageEvent requires a type");
    // Node's MessageEvent initializer returns a new event, leaving this intact.
    return new Message(type, { bubbles, cancelable, data, origin, lastEventId, source, ports });
  };

  if (typeof proto.preventDefault !== "function") {
    proto.preventDefault = function preventDefault() {
      check(this);
      if (this.cancelable) this[defaultPreventedSym] = true;
    };
  }
  if (typeof proto.stopPropagation !== "function") {
    proto.stopPropagation = function stopPropagation() {
      check(this);
      this[stoppedSym] = true;
    };
  }
  if (typeof proto.stopImmediatePropagation !== "function") {
    proto.stopImmediatePropagation = function stopImmediatePropagation() {
      check(this);
      this[stoppedSym] = true;
      this[stopImmSym] = true;
    };
  }
  if (typeof proto.composedPath !== "function") {
    proto.composedPath = function composedPath() {
      check(this);
      const ct = currentTargetSym in this ? this[currentTargetSym] : null;
      return ct ? [ct] : [];
    };
  }
})
