// SPDX-License-Identifier: Apache-2.0
// Reuse the TCP, pipe and TLS listeners. A native session takes over only
// after protocol selection, including when a caller forwards a connection.
(function (http2, validators, codec) {
  "use strict";
  if (typeof require !== "function") return;
  const { invalidType, validateNumber, validateFunction } = validators;
  const { config, optionsKey } = codec;
  const nativeServer = http2.createServer;
  const owner = Symbol.for("lexe.http2.server");

  function create(secure, input, callback) {
    if (!secure && typeof input === "function") {
      callback = input;
      input = undefined;
    }
    if (input !== undefined && (!input || typeof input !== "object"))
      throw invalidType("options", "of type object", input);
    const options = { noDelay: true, ...input };
    if (options.settings !== undefined && (!options.settings || typeof options.settings !== "object"))
      throw invalidType("options.settings", "of type object", options.settings);
    for (const key of ["maxSessionInvalidFrames", "maxSessionRejectedStreams"]) {
      if (options[key] !== undefined) validateNumber(options[key], "options." + key, 0, Infinity);
    }
    if (callback !== undefined) validateFunction(callback, "onRequestHandler");
    const core = nativeServer(options);
    const fallback = secure && options.allowHTTP1 === true;
    let server;
    if (!secure) {
      server = require("node:net").createServer(options);
    } else {
      if (!options.ALPNCallback && !options.ALPNProtocols) {
        options.ALPNProtocols = fallback ? ["h2", "http/1.1"] : ["h2"];
      }
      if (fallback) {
        server = require("node:https").createServer({
          ...options,
          IncomingMessage: options.Http1IncomingMessage,
          ServerResponse: options.Http1ServerResponse,
        });
        // The HTTP/1 parser must not start consuming an h2 connection.
        server.removeListener("secureConnection", require("node:http")._connectionListener);
      } else {
        server = require("node:tls").createServer(options);
      }
    }
    const rejection = Symbol.for("nodejs.rejection");
    const previous = server[rejection];
    server[rejection] = function (error, event, ...args) {
      if (event === "stream") {
        const [stream] = args;
        if (stream.sentHeaders) stream.destroy(error);
        else {
          stream.respond({ ":status": 500 });
          stream.end();
        }
      } else if (event === "request") {
        const [, response] = args;
        if (response.headersSent || response.finished) response.destroy();
        else {
          for (const name of response.getHeaderNames()) response.removeHeader(name);
          response.statusCode = 500;
          response.end("Internal Server Error");
        }
      } else if (previous) previous.call(this, error, event, ...args);
      else this.emit("error", error);
    };
    core[owner] = server;
    server[optionsKey] = core[config]();
    server.timeout = 0;
    server.setTimeout = function (ms, handler) {
      if (handler !== undefined) validateFunction(handler);
      this.timeout = ms;
      if (handler) this.on("timeout", handler);
      return this;
    };
    server.updateSettings = (settings) => core.updateSettings(settings);
    if (callback) server.on("request", callback);
    const close = server.close;
    server.close = function (...args) {
      core.close();
      return close.apply(this, args);
    };

    core.on("sessionError", (...args) => server.emit("sessionError", ...args));
    core.on("session", (session) => {
      session.server = server;
      if (options.origins) session.origin(...options.origins);
      server.emit("session", session);
    });
    core.on("timeout", (session) => {
      if (!server.emit("timeout", session)) session.destroy();
    });
    core.on("stream", (...args) => server.emit("stream", ...args));
    function accept(socket) {
      if (socket.destroyed) return;
      if (socket.writableEnded) {
        socket.resume();
        return;
      }
      core.timeout = server.timeout;
      core.emit("connection", socket);
    }
    function connected(socket) {
      if (secure && socket.alpnProtocol !== "h2") {
        if (fallback && (!socket.alpnProtocol || socket.alpnProtocol === "http/1.1")) {
          require("node:http")._connectionListener.call(server, socket);
          return;
        }
        if (!server.emit("unknownProtocol", socket)) {
          const message =
            "Missing ALPN Protocol, expected `h2` to be available.\n" +
            "If this is a HTTP request: The server was not configured with the `allowHTTP1` option.\n";
          socket.end(
            "HTTP/1.0 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: " +
              message.length +
              "\r\n\r\n" +
              message
          );
          const timer = setTimeout(() => socket.destroy(), options.unknownProtocolTimeout ?? 10000);
          timer.unref();
          socket.once("close", () => clearTimeout(timer));
        }
        return;
      }
      // A connection listener can still reject or end this socket in the
      // current call stack. Pause input until the session takes ownership.
      socket.pause();
      process.nextTick(accept, socket);
    }
    server.on(secure ? "secureConnection" : "connection", connected);
    return server;
  }

  http2.createServer = (options, listener) => create(false, options, listener);
  http2.createSecureServer = (options, listener) => create(true, options, listener);
});
