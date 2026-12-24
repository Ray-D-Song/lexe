(function (events) {
  function Agent(options) {
    if (!(this instanceof Agent)) return new Agent(options);
    this.options = { ...options };
    this.protocol = "http:";
    this.defaultPort = 80;
    this.keepAlive = Boolean(options?.keepAlive);
    this.keepAliveMsecs = options?.keepAliveMsecs ?? 1000;
    this.maxSockets = options?.maxSockets || Infinity;
    this.maxFreeSockets = options?.maxFreeSockets ?? 256;
    this.maxTotalSockets = options?.maxTotalSockets ?? Infinity;
    this.scheduling = options?.scheduling ?? "lifo";
    if (typeof this.maxTotalSockets !== "number") {
      const value = this.maxTotalSockets;
      const received = typeof value === "string" ? "type string ('" + value + "')" : String(value);
      const error = new TypeError('The "maxTotalSockets" argument must be of type number. Received ' + received);
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!(this.maxTotalSockets >= 1)) {
      const error = new RangeError('The value of "maxTotalSockets" must be at least 1');
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    if (this.scheduling !== "fifo" && this.scheduling !== "lifo") {
      const error = new TypeError("The argument 'scheduling' must be one of: 'fifo', 'lifo'. Received '" + this.scheduling + "'");
      error.code = "ERR_INVALID_ARG_VALUE";
      throw error;
    }
    this.totalSocketCount = 0;
    this.sockets = Object.create(null);
    this.freeSockets = Object.create(null);
    this.requests = Object.create(null);
  }
  Object.setPrototypeOf(Agent.prototype, events);
  Agent.defaultMaxSockets = Infinity;
  Agent.prototype.getName = function (options = {}) {
    let name = (options.host || options.hostname || "localhost") + ":" +
      (options.port || "") + ":" + (options.localAddress || "");
    if (options.family === 4 || options.family === 6) name += ":" + options.family;
    if (options.socketPath) name += ":" + options.socketPath;
    return name;
  };
  return Agent;
})
