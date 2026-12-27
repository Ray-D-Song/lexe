(function runScriptInThisContext(evaluate, source, print, stdin) {
  if (evaluate && !stdin) {
    globalThis.__dirname = ".";
    globalThis.__filename = "[eval]";
  }
  if (globalThis.process) process._eval = source;
  const load = !stdin && globalThis.require;
  if (typeof load === "function")
    for (const name of load("node:module").builtinModules) {
      if (!/^[a-z][a-z0-9_]*$/.test(name) || name in globalThis) continue;
      const set = (value) =>
        Object.defineProperty(globalThis, name, {
          value,
          writable: true,
          configurable: true,
        });
      Object.defineProperty(globalThis, name, {
        configurable: true,
        get() {
          const value = load("node:" + name);
          if (Object.getOwnPropertyDescriptor(globalThis, name)?.configurable) set(value);
          return value;
        },
        set,
      });
    }
  if (!evaluate) return;
  // Node's script eval gives the crypto identifier its module binding while
  // globalThis.crypto remains WebCrypto. A block permits lexical shadowing.
  if (typeof load === "function" && globalThis.crypto && /\bcrypto\b/.test(source)) {
    // A parameter may be redeclared with var. Print mode instead needs
    // script completion values, as with any other expression passed to -p.
    source = print
      ? 'let crypto = require("node:crypto");{' + source + "\n}"
      : "(crypto => {{" + source + '\n}})(require("node:crypto"))';
  }
  const result = evaluate(source, stdin);
  if (!print) return result;
  // Observe the final state even if the program exits before a promise
  // settles. Do not assimilate thenables or handle a rejection on its behalf.
  const log = console.log.bind(console);
  if (globalThis.process) process.once("exit", () => log(result));
  else log(result);
});
