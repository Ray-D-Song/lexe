// SPDX-License-Identifier: Apache-2.0
// Use the public socket factories so the same resolution, TLS policy and
// custom connection options apply before the native session takes over.
(function (http2, validators) {
  "use strict";
  if (typeof require !== "function") return;
  const { coded, invalidType, validateFunction } = validators;
  const nativeConnect = http2.connect;

  function connect(authority, input, listener) {
    if (typeof input === "function") {
      listener = input;
      input = undefined;
    }
    if (listener !== undefined) validateFunction(listener, "listener");
    if (input != null && typeof input !== "object") throw invalidType("options", "of type object", input);
    const options = { ...input };
    const url = typeof authority === "string" ? new URL(authority) : authority;
    if (!url || typeof url !== "object")
      throw invalidType("authority", "of type string or an instance of URL", authority);
    const protocol = url.protocol || options.protocol || "https:";
    if (protocol !== "http:" && protocol !== "https:")
      throw coded(Error, "ERR_HTTP2_UNSUPPORTED_PROTOCOL", 'protocol "' + protocol + '" is unsupported.');
    const secure = protocol === "https:";
    const hostname = String(url.hostname || url.host || "localhost").replace(/^\[|\]$/g, "");
    const host = hostname.includes(":") ? "[" + hostname + "]" : hostname;
    const port = url.port || options.port || (secure ? "443" : "80");
    const origin = protocol + "//" + host + ":" + port;
    if (options.settings !== undefined) http2.getPackedSettings(options.settings);
    if (options.createConnection !== undefined) {
      validateFunction(options.createConnection, "options.createConnection");
      const factory = options.createConnection;
      options.createConnection = () => factory(url, input);
    } else {
      const opts = { host: hostname, port, noDelay: true, ...options };
      options.createConnection = () => {
        const net = require("node:net");
        if (!secure) return net.connect(opts);
        opts.ALPNProtocols = ["h2"];
        if (opts.servername == null && !net.isIP(hostname)) opts.servername = hostname;
        return require("node:tls").connect(opts);
      };
    }
    const session = nativeConnect(origin, options, listener);
    if (secure) session.originSet = [new URL(origin).origin];
    return session;
  }

  const connectPromise = (authority, options) =>
    new Promise((resolve, reject) => {
      const session = connect(authority, options, () => {
        session.removeListener("error", reject);
        resolve(session);
      });
      session.once("error", reject);
    });
  Object.defineProperty(connectPromise, "name", { value: "connect" });
  connect[Symbol.for("nodejs.util.promisify.custom")] = connectPromise;
  http2.connect = connect;
});
