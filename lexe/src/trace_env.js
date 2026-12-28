// SPDX-License-Identifier: Apache-2.0
// Inspect startup configuration, including options consumed by native
// components before process.env existed. Only report names, never values.
(() => {
  const { env, platform } = process;
  const groups = {
    loader: ["NODE_OPTIONS", "NODE_PATH", platform === "win32" ? "USERPROFILE" : "HOME",
             "NODE_COMPILE_CACHE", "NODE_DISABLE_COMPILE_CACHE"],
    diagnostics: ["NODE_V8_COVERAGE", "NODE_NO_WARNINGS", "NODE_REDIRECT_WARNINGS", "NODE_DEBUG", "NODE_DEBUG_NATIVE"],
    tls: ["NODE_EXTRA_CA_CERTS", "NODE_TLS_REJECT_UNAUTHORIZED", "NODE_USE_SYSTEM_CA"],
    ipc: ["NODE_CHANNEL_FD", "NODE_CHANNEL_SERIALIZATION_MODE", "NODE_UNIQUE_ID", "WATCH_REPORT_DEPENDENCIES"],
  };
  for (const [group, keys] of Object.entries(groups)) {
    const present = keys.filter(key => env[key] !== undefined);
    if (present.length) process._rawDebug("[--trace-env] bootstrap " + group + " set: " + present.join(", "));
  }
  // These have no equivalent on the bundled Intl, Rust TLS and QuickJS
  // backends. Make it explicit when an application tries to use them.
  for (const key of ["NODE_ICU_DATA", "OPENSSL_CONF"]) {
    if (env[key]) process._rawDebug("[--trace-env] ignored backend option " + key);
  }
})();
