// SPDX-License-Identifier: Apache-2.0
(update, isAsync) => {
  const listeners = { init: [], before: [], after: [], settled: [] };
  let active = 0;
  function dispatch(kind, promise, parent) {
    for (const listener of listeners[kind]) {
      try {
        if (kind === "init") listener(promise, parent);
        else listener(promise);
      } catch (error) {
        // Leave the promise's settlement and the other observers untouched.
        process.nextTick(() => {
          throw error;
        });
      }
    }
  }

  function check(kind, fn) {
    if (
      typeof fn !== "function" ||
      isAsync(fn) ||
      Object.prototype.toString.call(fn) === "[object AsyncGeneratorFunction]"
    ) {
      const error = new TypeError('The "' + kind + 'Hook" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
  }

  function subscribe(kind, fn) {
    check(kind, fn);
    // Copy on subscription changes. The hot path uses a stable list without
    // allocating a snapshot on each Promise notification.
    listeners[kind] = [...listeners[kind], fn];
    if (active++ === 0) update(dispatch);
    let stopped = false;
    return function stop() {
      if (stopped) return;
      stopped = true;
      const callbacks = listeners[kind].slice();
      callbacks.splice(callbacks.indexOf(fn), 1);
      listeners[kind] = callbacks;
      if (--active === 0) update(null);
    };
  }

  return {
    onInit: (fn) => subscribe("init", fn),
    onBefore: (fn) => subscribe("before", fn),
    onAfter: (fn) => subscribe("after", fn),
    onSettled: (fn) => subscribe("settled", fn),
    createHook(hooks = {}) {
      const entries = Object.keys(listeners)
        .map((kind) => [kind, hooks[kind]])
        .filter(([, fn]) => fn !== undefined);
      for (const [kind, fn] of entries) check(kind, fn);
      const stops = entries.map(([kind, fn]) => subscribe(kind, fn));
      return function stop() {
        for (const off of stops) off();
      };
    },
  };
};
