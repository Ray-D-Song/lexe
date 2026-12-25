// Run one registered Lexe WPT wrapper, with the same callback adapter on both engines.
import { pathToFileURL } from "node:url";
const [file, name] = process.argv.slice(2);
// The Web Platform Test harness expects a worker-like global on both sides.
globalThis.self ??= globalThis;
const tests = new Map();
globalThis.describe = (_suite, register) => register();
globalThis.it = (title, fn) => {
  if (tests.has(title)) throw Error("Duplicate test " + title);
  tests.set(title, fn);
};
await import(pathToFileURL(file).href);
if (!name) console.log("@@audit " + JSON.stringify({ names: [...tests.keys()] }));
else {
  if (!tests.has(name)) throw Error("Missing registration " + name);
  const fn = tests.get(name);
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("WPT done timeout")), 5000);
    const done = (e) => {
      clearTimeout(timer);
      e ? reject(e) : resolve();
    };
    try {
      const value = fn(done);
      if (fn.length === 0) Promise.resolve(value).then(() => done(), done);
    } catch (e) {
      done(e);
    }
  });
  console.log('@@audit {"done":true}');
}
