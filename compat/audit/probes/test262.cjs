"use strict";
const fs = require("node:fs");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const [harness, input] = process.argv.slice(2);
const { includes, async: asynchronous, mode, file, negative, direct } = JSON.parse(input);
const { Script, runInThisContext, constants } = direct
  ? { runInThisContext: globalThis.eval }
  : require("node:vm");
// The test may replace Array.prototype[Symbol.iterator]. A host console
// wrapper that spreads its arguments would then lose a successful assertion.
const { writeSync } = fs;
const render = String;
const print = (text) => {
  writeSync(1, render(text) + "\n");
};
const complete = () => print("Test262:Complete");
function fail(error) {
  let message = "Test failed without a printable error";
  try {
    message = render(error);
    if (error?.stack && !error.stack.includes(message)) message += "\n" + error.stack;
  } catch {}
  writeSync(2, message + "\n");
}

function install() {
  globalThis.print = print;
  globalThis.$262 = {
    global: globalThis,
    evalScript: (source) => runInThisContext(source),
    detachArrayBuffer: (buffer) => {
      structuredClone(buffer, { transfer: [buffer] });
    },
  };
  if (mode === "raw") return;
  for (const name of ["sta.js", "assert.js", ...(asynchronous ? ["doneprintHandle.js"] : []), ...includes]) {
    runInThisContext(fs.readFileSync(path.join(harness, name), "utf8"), { filename: name });
  }
}

async function main() {
  install();
  let phase = "parse";
  let script;
  if (mode === "module") {
    // Preserve relative imports of sibling fixtures. Give plain .js files ESM
    // semantics without modifying the upstream tree.
    fs.writeFileSync("package.json", '{"type":"module"}');
    const dir = path.dirname(file);
    for (const name of fs.readdirSync(dir)) {
      if (name.endsWith("_FIXTURE.js") || name === path.basename(file) || name.endsWith(".json"))
        fs.copyFileSync(path.join(dir, name), name);
    }
  }
  try {
    if (mode === "module") {
      await import(pathToFileURL(path.resolve(path.basename(file))).href);
    } else {
      const code = (mode === "strict" ? '"use strict";\n' : "") + fs.readFileSync(file, "utf8");
      if (direct) {
        // Independent positive-test control. The test runs in a fresh CommonJS
        // wrapper, with the standard helpers installed by indirect global eval.
        const target = path.resolve("case.cjs");
        fs.writeFileSync(target, code, { flag: "wx" });
        require(target);
      } else {
        const options = { filename: file };
        if (constants?.USE_MAIN_CONTEXT_DEFAULT_LOADER)
          options.importModuleDynamically = constants.USE_MAIN_CONTEXT_DEFAULT_LOADER;
        script = new Script(code, options);
        phase = "runtime";
        script.runInThisContext();
      }
    }
  } catch (e) {
    if (negative && e?.name === negative.type && (mode === "module" || phase === negative.phase)) {
      complete();
      return;
    }
    throw e;
  }
  if (negative) throw Error("Expected " + negative.type + " during " + negative.phase);
  if (!asynchronous) complete();
}
main().catch((e) => {
  fail(e);
  process.exitCode = 1;
});
