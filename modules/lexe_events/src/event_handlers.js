((proto, names) => {
  const { addEventListener, removeEventListener } = proto;
  for (const name of names) {
    const slots = new WeakMap();
    function dispatch(event) {
      const handler = slots.get(this);
      if (handler) Reflect.apply(handler, this, [event]);
    }
    Object.defineProperty(proto, "on" + name, {
      enumerable: true,
      configurable: true,
      get() { return slots.get(this) ?? null; },
      set(handler) {
        if (typeof handler === "function") {
          // Replacing an attribute listener preserves its registration order.
          if (!slots.has(this)) addEventListener.call(this, name, dispatch);
          slots.set(this, handler);
        } else if (slots.delete(this)) {
          removeEventListener.call(this, name, dispatch);
        }
      },
    });
  }
})
