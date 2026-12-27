"use strict";

// Node's test/common gates TLS/http2 suites on Boolean(process.versions.openssl).
// Expose a test-runner-only marker when TLS/crypto is enabled so those suites run rather than skipping.
if (process.features?.tls && process.env.LEXE_UPSTREAM_ASSUME_TLS !== "0" && !process.versions.openssl) {
  try {
    process.versions.openssl = "3.5.0";
  } catch {
    Object.defineProperty(process, "versions", {
      value: { ...process.versions, openssl: "3.5.0" },
      configurable: true,
    });
  }
}
