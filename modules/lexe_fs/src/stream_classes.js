(function (fs, makeRead, makeWrite, validatePath, isHandle, builtinRead, streamRead) {
  "use strict";
  const { Readable, Writable } = require("node:stream");
  const { Buffer } = require("node:buffer");

  function invalid(name, expected) {
    throw Object.assign(
      new TypeError(`The "${name}" argument must be ${expected}`),
      {
        code: "ERR_INVALID_ARG_TYPE",
      }
    );
  }

  function position(value, name) {
    if (value === undefined) return;
    if (typeof value !== "number") invalid(name, "of type number");
    if (Number.isSafeInteger(value) && value >= 0) return;
    const requirement = Number.isInteger(value)
      ? `>= 0 && <= ${Number.MAX_SAFE_INTEGER}`
      : "an integer";
    const received =
      Math.abs(value) > 2 ** 32
        ? String(value).replace(/\B(?=(\d{3})+(?!\d))/g, "_")
        : String(value);
    throw Object.assign(
      new RangeError(
        `The value of "${name}" is out of range. It must be ${requirement}. Received ${received}`
      ),
      { code: "ERR_OUT_OF_RANGE" }
    );
  }

  function create(factory, path, options, stream) {
    // Capture enumerable options once. In particular, a second get of fd can
    // select another file after validation, or fall back to truncating path.
    const opts = Object.create(null);
    if (typeof options === "string") opts.encoding = options;
    else if (options != null) {
      if (typeof options !== "object")
        invalid("options", "of type string or object");
      for (const name in options) opts[name] = options[name];
    }
    const { fd, signal, encoding, defaultEncoding } = opts;
    const handle = fd != null && isHandle(fd);
    if (fd == null) {
      path = validatePath(path);
    } else {
      path = undefined;
      if (handle && opts.fs) {
        throw Object.assign(
          new Error("The FileHandle with fs method is not implemented"),
          {
            code: "ERR_METHOD_NOT_IMPLEMENTED",
          }
        );
      }
      const number = handle ? fd.fd : fd;
      if (typeof number !== "number")
        invalid("options.fd", "of type number or FileHandle");
      if (!Number.isInteger(number) || number < 0 || number > 0x7fffffff) {
        throw Object.assign(
          new RangeError('The value of "fd" is out of range'),
          {
            code: "ERR_OUT_OF_RANGE",
          }
        );
      }
    }
    position(opts.start, "start");
    if (factory === makeRead && opts.end !== Infinity)
      position(opts.end, "end");
    if (
      signal !== undefined &&
      (signal === null ||
        typeof signal !== "object" ||
        !("aborted" in signal) ||
        (!signal.aborted && typeof signal.addEventListener !== "function"))
    ) {
      invalid("options.signal", "an instance of AbortSignal");
    }
    if (encoding && encoding !== "buffer" && !Buffer.isEncoding(encoding)) {
      throw Object.assign(
        new TypeError(
          `The argument 'encoding' is invalid. Received '${encoding}'`
        ),
        {
          code: "ERR_INVALID_ARG_VALUE",
        }
      );
    }
    if (
      factory === makeWrite &&
      (encoding === "buffer" ||
        (defaultEncoding && !Buffer.isEncoding(defaultEncoding)))
    ) {
      throw Object.assign(
        new TypeError("Unknown encoding: " + (defaultEncoding || encoding)),
        {
          code: "ERR_UNKNOWN_ENCODING",
        }
      );
    }
    const ops = opts.fs;
    if (ops != null) {
      function check(name) {
        const fn = ops[name];
        if (typeof fn === "function") return;
        const actual =
          fn == null
            ? String(fn)
            : "type " +
              typeof fn +
              " (" +
              require("node:util").inspect(fn) +
              ")";
        throw Object.assign(
          new TypeError(
            'The "options.fs.' +
              name +
              '" property must be of type function. Received ' +
              actual
          ),
          {
            code: "ERR_INVALID_ARG_TYPE",
          }
        );
      }
      if (fd == null) check("open");
      if (opts.autoClose !== false) check("close");
      if (factory === makeRead) check("read");
      else {
        if (
          ops.writev != null ||
          (typeof ops.write === "function" && ops.writev === null)
        )
          check("writev");
        if (ops.write != null || ops.writev == null) check("write");
        if (opts.flush) check("fsync");
      }
    }
    return factory(stream, path, opts, handle, openStream, builtinRead, streamRead);
  }

  // An overridden open() is responsible for the descriptor. Never open the
  // supplied path as well, even if the override completes asynchronously.
  const warned = new Set();
  function open() {
    const name = this instanceof ReadStream ? "ReadStream" : "WriteStream";
    if (warned.has(name)) return;
    warned.add(name);
    process.emitWarning(
      `${name}.prototype.open() is deprecated`,
      "DeprecationWarning",
      "DEP0135"
    );
  }
  function openStream(stream, ops, resolve, reject) {
    if (stream.open !== open) {
      const emit = stream.emit;
      stream.emit = function (event, ...args) {
        if (event === "open" || event === "error") {
          stream.emit = emit;
          if (event === "error") return reject(args[0]);
          if (stream.fd == null) stream.fd = args[0];
          resolve();
        }
        return emit.call(this, event, ...args);
      };
      try {
        stream.open();
      } catch (error) {
        stream.emit = emit;
        reject(error);
      }
      return;
    }
    ops.open(stream.path, stream.flags, stream.mode, (err, fd) => {
      if (err) return reject(err);
      stream.fd = fd;
      stream.emit("open", fd);
      stream.emit("ready");
      resolve();
    });
  }

  function ReadStream(path, options) {
    return create(
      makeRead,
      path,
      options,
      this instanceof ReadStream ? this : Object.create(ReadStream.prototype)
    );
  }
  function WriteStream(path, options) {
    return create(
      makeWrite,
      path,
      options,
      this instanceof WriteStream ? this : Object.create(WriteStream.prototype)
    );
  }
  for (const [Stream, Base] of [
    [ReadStream, Readable],
    [WriteStream, Writable],
  ]) {
    Object.setPrototypeOf(Stream, Base);
    Object.setPrototypeOf(Stream.prototype, Base.prototype);
    Stream.prototype.open = open;
    Object.defineProperty(Stream.prototype, "pending", {
      configurable: true,
      get() {
        return this.fd === null;
      },
    });
  }
  // Library patches to the modern constructor must affect the factory
  // without changing the independent legacy FileReadStream alias.
  const constructors = { ReadStream, WriteStream, FileReadStream: ReadStream, FileWriteStream: WriteStream };
  for (const name of Object.keys(constructors)) {
    Object.defineProperty(fs, name, {
      enumerable: true, configurable: true,
      get() { return constructors[name]; },
      set(value) { constructors[name] = value; },
    });
  }
  fs.createReadStream = function createReadStream(path, options) {
    return new constructors.ReadStream(path, options);
  };
  fs.createWriteStream = function createWriteStream(path, options) {
    return new constructors.WriteStream(path, options);
  };
});
