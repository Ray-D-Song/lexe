"use strict";
const path = require("node:path");
const Module = require("node:module");

// Lexe may retain preload arguments in argv. This harness takes exactly one
// positional argument, always last, even when the executable uses --import.
const testFile = process.argv.length >= 3 ? process.argv.at(-1) : undefined;
if (!testFile) {
  console.error("Usage: harness.cjs <test-file>");
  process.exit(2);
}

const resolvedTest = path.resolve(testFile);
const collectCounts = process.env.LEXE_AUDIT_TEST_COUNT === "1";
delete process.env.LEXE_AUDIT_TEST_COUNT;
process.env.NODE_SKIP_FLAG_CHECK = "1";
process.argv = [process.execPath, resolvedTest];

if (!process.config || typeof process.config !== "object") {
  Object.defineProperty(process, "config", {
    value: { target_defaults: {}, variables: {} },
    configurable: true,
    writable: true,
  });
}
if (!process.config.variables || typeof process.config.variables !== "object") {
  process.config.variables = {};
}
if (process.config.variables.v8_enable_i18n_support === undefined) {
  process.config.variables.v8_enable_i18n_support = true;
}

// Node gates TypeScript fixtures on the build-time amaro option. Exercise
// Lexe's own TypeScript implementation under the same tests.
if (typeof Module.stripTypeScriptTypes === "function") process.config.variables.node_use_amaro = true;

if (typeof process.features !== "object" || process.features === null) {
  Object.defineProperty(process, "features", {
    value: {
      inspector: false,
      debug: false,
      uv: true,
      ipv6: true,
      tls_alpn: true,
      tls_sni: true,
      tls_ocsp: false,
      tls: true,
    },
    configurable: true,
    writable: true,
  });
}

require("./assume-tls.cjs");

// Launch through the same entry path as the CLI. Requiring or importing the
// file here turns the test into a dependency, changing require.main,
// process.mainModule, import.meta.main and detection of ambiguous .js files.
// A synchronous main must finish without a surrounding top-level await.
// Otherwise the harness adds Promise reactions to the program's async graph.
const completion = Module.runMain(resolvedTest);

// Standalone Lexe scripts normally run the registered node:test plan silently.
// Only take ownership of that plan when the Node control emitted a summary.
async function reportCounts() {
  const { run } = require("node:test");
  const result = await run();
  if (result && typeof result.pass === "number") {
    const { pass, fail, skip, todo } = result;
    for (const item of result.failed ?? []) console.error(item.name, item.error);
    // A prompt or application write may leave stdout mid-line.
    console.log("\n# tests", pass + fail + skip + todo);
    console.log("# fail", fail);
    console.log("# skipped", skip);
    console.log("# todo", todo);
  }
}

if (collectCounts) {
  if (completion) completion.then(reportCounts);
  else reportCounts();
}
