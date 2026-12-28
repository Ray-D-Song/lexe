((proto, names, alias) => {
  const { addEventListener, removeEventListener } = proto;
  for (const name of names) {
    const type = alias ?? name;
    const slots = new WeakMap();
    function dispatch(event) {
      const handler = slots.get(this);
      if (handler) return Reflect.apply(handler, this, [event]);
    }
    Object.defineProperty(proto, "on" + name, {
      enumerable: true,
      configurable: true,
      get() { return slots.get(this) ?? null; },
      set(handler) {
        if (typeof handler === "function") {
          // Replacing an attribute listener preserves its registration order.
          if (!slots.has(this)) addEventListener.call(this, type, dispatch);
          slots.set(this, handler);
        } else if (slots.delete(this)) {
          removeEventListener.call(this, type, dispatch);
        }
      },
    });
  }
})
