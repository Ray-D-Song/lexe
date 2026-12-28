(() => {
  const active = new Set();
  const origins = new WeakMap();
  const composites = new WeakMap();
  const timed = new WeakSet();
  const timeouts = new WeakMap();
  const timers = new FinalizationRegistry(handle => handle.close());
  const dependantKey = Symbol("kDependantSignals");
  const Ref = WeakRef;
  const deref = Function.call.bind(Ref.prototype.deref);

  // An edge contains no strong reference to either signal. Each endpoint
  // registers just once, even for a source shared by many short-lived tasks.
  const lostSource = new FinalizationRegistry(origin => {
    for (const ref of origin.dependents) {
      const signal = deref(ref);
      const links = composites.get(signal);
      if (links && links.sources.delete(origin) && !links.sources.size) active.delete(signal);
    }
    origin.dependents.clear();
  });
  function unlink(links) {
    for (const origin of links.sources) origin.dependents.delete(links.ref);
    links.sources.clear();
  }
  const lostComposite = new FinalizationRegistry(unlink);

  function originFor(signal) {
    let origin = origins.get(signal);
    if (!origin) {
      origin = { ref: new Ref(signal), dependents: new Set() };
      origins.set(signal, origin);
      lostSource.register(signal, origin);
      if (Object.isExtensible(signal)) {
        Object.defineProperty(signal, dependantKey, { value: origin.dependents, configurable: true });
      }
    }
    return origin;
  }

  return {
    compose(signal, inputs) {
      const links = { ref: new Ref(signal), sources: new Set() };
      composites.set(signal, links);
      for (const input of inputs) {
        const nested = composites.get(input);
        if (nested) {
          for (const origin of nested.sources) links.sources.add(origin);
        } else {
          links.sources.add(originFor(input));
        }
      }
      for (const origin of links.sources) {
        const source = deref(origin.ref);
        if (!source) {
          links.sources.delete(origin);
          continue;
        }
        origin.dependents.add(links.ref);
        // Timers can fire without a live controller. Only a live composite
        // needs to keep them alive, never a registry's held value.
        if (timed.has(source)) {
          if (!timeouts.has(signal)) timeouts.set(signal, new Set());
          timeouts.get(signal).add(source);
        }
      }
      if (links.sources.size) lostComposite.register(signal, links);
    },
    dependents(signal) {
      const targets = [];
      const origin = origins.get(signal);
      if (origin) {
        for (const ref of origin.dependents) {
          const target = deref(ref);
          if (target) targets.push(target);
        }
        origin.dependents.clear();
      }
      return targets;
    },
    retain(signal, listening) {
      if (listening && (timed.has(signal) || composites.get(signal)?.sources.size)) active.add(signal);
      else active.delete(signal);
    },
    release(signal) {
      active.delete(signal);
      if (timed.has(signal)) timers.unregister(signal);
      const links = composites.get(signal);
      if (links) unlink(links);
      timeouts.delete(signal);
    },
    trackTimer(signal, handle) {
      timed.add(signal);
      timers.register(signal, handle, signal);
    },
  };
})()
