// SPDX-License-Identifier: Apache-2.0
const requestTraces = new WeakMap();
function beginRequest(message, serverSide) {
  message._startedAt = perfStart();
  const id = traceRequest(serverSide, null);
  if (id != null) {
    requestTraces.set(message, id);
    message.once("close", () => finishTrace(message, serverSide));
  }
}
function finishTrace(message, serverSide) {
  const id = requestTraces.get(message);
  if (id != null) {
    requestTraces.delete(message);
    traceRequest(serverSide, id);
  }
}
function reportPerf(message, serverSide) {
  finishTrace(message, serverSide);
  if (message._startedAt == null) return;
  const req = serverSide ? message.req : message;
  const res = serverSide ? message : message.res;
  perfReport(serverSide, message._startedAt, {
    req: {
      method: req.method,
      url: serverSide ? req.url : req.path,
      headers: serverSide ? req.headers : req.getHeaders(),
    },
    res: {
      statusCode: res.statusCode,
      statusMessage: res.statusMessage,
      headers: serverSide ? res.getHeaders() : res.headers,
    },
  });
}
// These options cannot be represented safely by a public, string-valued
// socket pool key. A request with its own TLS context gets a private socket.
const privateFields = [
  "key",
  "pfx",
  "passphrase",
  "privateKeyIdentifier",
  "privateKeyEngine",
  "session",
  "secureContext",
  "pskCallback",
  "checkServerIdentity",
  "ALPNProtocols",
  "allowPartialTrustChain",
];
const isolated = Symbol("private TLS connection");
const poolKey = Symbol("agent pool key");
function customTLS(options) {
  return privateFields.some((name) => options[name] != null);
}
const defaults = { keepAlive: true, scheduling: "lifo", timeout: 5000 };
Object.assign(http, {
  Agent,
  ClientRequest,
  Server,
  ServerResponse,
  OutgoingMessage,
  IncomingMessage,
  createServer: (opts, listener) => new Server(opts, listener),
  request,
  get,
  validateHeaderName,
  validateHeaderValue,
  _connectionListener: connectionListener,
});
let httpAgent = new Agent(defaults);
Object.defineProperty(http, "globalAgent", {
  enumerable: true,
  configurable: true,
  get: () => httpAgent,
  set(value) { httpAgent = value; },
});
for (const name of ["maxHeaderSize", "CloseEvent", "MessageEvent", "WebSocket"]) {
  const value = http[name];
  Object.defineProperty(http, name, { enumerable: true, configurable: true, get: () => value });
}
return function installHttps(https, NativeAgent, globalAgent) {
  const tls = require("node:tls");
  function HttpsServer(options, listener) {
    if (typeof options === "function") {
      listener = options;
      options = undefined;
    }
    const opts = normalizeServerOptions(options);
    if (!opts.ALPNCallback) opts.ALPNProtocols ??= ["http/1.1"];
    if (Array.isArray(opts.ALPNProtocols)) opts.ALPNProtocols = [...opts.ALPNProtocols];
    const server = new tls.Server(opts);
    if (opts.ALPNProtocols) tls.convertALPNProtocols(opts.ALPNProtocols, server);
    if (opts.ALPNCallback) server.ALPNCallback = opts.ALPNCallback;
    Object.setPrototypeOf(server, (new.target || HttpsServer).prototype);
    server.on("tlsClientError", (error, socket) => {
      if (!server.emit("clientError", error, socket)) socket?.destroy();
    });
    return initServer(server, opts, listener, true);
  }
  inherit(HttpsServer, tls.Server);
  installServerMethods(HttpsServer, tls.Server);
  const sessions = new WeakMap();
  function HttpsAgent(opts, instance) {
    const agent = instance ?? new NativeAgent(opts);
    Object.setPrototypeOf(agent, (new.target || HttpsAgent).prototype);
    Agent.call(agent, opts);
    agent.protocol = "https:";
    agent.defaultPort = 443;
    agent.maxCachedSessions = opts?.maxCachedSessions ?? 100;
    sessions.set(agent, new Map());
    return agent;
  }
  inherit(HttpsAgent, Agent);
  HttpsAgent.prototype.createConnection = function (port, host, options) {
    const cb = typeof host === "function" ? host : typeof options === "function" ? options : undefined;
    const input = typeof port === "object" ? port : typeof host === "object" ? host : options;
    const opts = { ...this.options, ...input };
    if (typeof port === "number") opts.port = port;
    if (typeof host === "string") opts.host = host;
    if (opts.servername === undefined && opts.host && !net.isIP(opts.host)) opts.servername = opts.host;
    if (opts.checkServerIdentity === undefined) delete opts.checkServerIdentity;
    const cache = sessions.get(this);
    const key = opts._agentKey;
    if (!cache || !key || !(this.maxCachedSessions > 0) || customTLS(opts)) {
      return tls.connect(opts, cb);
    }
    let session = cache.get(key);
    if (session) opts.session = session;
    const socket = tls.connect(opts, cb);
    socket.on("session", (value) => {
      if (this.maxCachedSessions < 1) return;
      cache.delete(key);
      while (cache.size >= this.maxCachedSessions) cache.delete(cache.keys().next().value);
      session = value;
      cache.set(key, value);
    });
    socket.once("close", (hadError) => {
      if (hadError && cache.get(key) === session) cache.delete(key);
    });
    return socket;
  };
  HttpsAgent.prototype.getName = function (opts = {}) {
    const name = Agent.prototype.getName.call(this, opts);
    return [
      name,
      opts.ca,
      opts.cert,
      opts.clientCertEngine,
      opts.ciphers,
      opts.key,
      opts.pfx,
      opts.rejectUnauthorized,
      opts.servername !== opts.host ? opts.servername : "",
      opts.minVersion,
      opts.maxVersion,
      opts.secureProtocol,
      opts.crl,
      opts.honorCipherOrder,
      opts.ecdhCurve,
      opts.dhparam,
      opts.secureOptions,
      opts.sessionIdContext,
      JSON.stringify(opts.sigalgs),
      opts.privateKeyIdentifier,
      opts.privateKeyEngine,
    ].join(":");
  };
  HttpsAgent.prototype[poolKey] = function (opts) {
    if (!customTLS(opts)) return this.getName(opts);
    const safe = { ...opts };
    for (const field of privateFields) delete safe[field];
    return this.getName(safe) + ":private";
  };
  function secureRequest(input, options, callback) {
    const opts = normalizeOptions(input, options);
    opts._defaultAgent = https.globalAgent;
    return new ClientRequest(opts, typeof options === "function" ? options : callback);
  }
  Object.assign(https, {
    Agent: HttpsAgent,
    Server: HttpsServer,
    createServer: (opts, cb) => new HttpsServer(opts, cb),
    globalAgent: new HttpsAgent(defaults, globalAgent),
    request: secureRequest,
    get(input, options, cb) {
      const req = secureRequest(input, options, cb);
      req.end();
      return req;
    },
  });
};
