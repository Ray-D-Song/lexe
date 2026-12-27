// Install before the entry point can capture a reference. Startup I/O is
// excluded until the first event-loop turn.
(() => {
  const fs = require("node:fs");
  let running = false;
  setImmediate(() => {
    running = true;
  }).unref();
  for (const name of Object.keys(fs)) {
    if (!name.endsWith("Sync") || typeof fs[name] !== "function") continue;
    fs[name] = new Proxy(fs[name], {
      apply(fn, receiver, args) {
        if (running) {
          const stack = String(new Error().stack).split("\n").slice(1).join("\n");
          process.stderr.write(
            `(node:${process.pid}) WARNING: Detected use of sync API\n    at ${name} (node:fs)\n${stack}`
          );
        }
        return Reflect.apply(fn, receiver, args);
      },
    });
  }
})();
