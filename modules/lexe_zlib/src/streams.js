(function () {
  "use strict";

  function constants() {
    // Node exposes zlib mode/flush/strategy constants; callers mostly pass them
    // straight back, so stable numeric values are enough.
    const c = {
      __proto__: null,
      DEFLATE: 1,
      INFLATE: 2,
      GZIP: 3,
      GUNZIP: 4,
      DEFLATERAW: 5,
      INFLATERAW: 6,
      UNZIP: 7,
      ZLIB_VERNUM: 4880,
      Z_NO_FLUSH: 0,
      Z_PARTIAL_FLUSH: 1,
      Z_SYNC_FLUSH: 2,
      Z_FULL_FLUSH: 3,
      Z_FINISH: 4,
      Z_BLOCK: 5,
      Z_OK: 0,
      Z_STREAM_END: 1,
      Z_NEED_DICT: 2,
      Z_ERRNO: -1,
      Z_STREAM_ERROR: -2,
      Z_DATA_ERROR: -3,
      Z_MEM_ERROR: -4,
      Z_BUF_ERROR: -5,
      Z_VERSION_ERROR: -6,
      Z_NO_COMPRESSION: 0,
      Z_BEST_SPEED: 1,
      Z_BEST_COMPRESSION: 9,
      Z_DEFAULT_COMPRESSION: -1,
      Z_DEFAULT_STRATEGY: 0,
      Z_FILTERED: 1,
      Z_HUFFMAN_ONLY: 2,
      Z_RLE: 3,
      Z_FIXED: 4,
      Z_MIN_WINDOWBITS: 8,
      Z_MAX_WINDOWBITS: 15,
      Z_DEFAULT_WINDOWBITS: 15,
      Z_MIN_CHUNK: 64,
      Z_MAX_CHUNK: Infinity,
      Z_DEFAULT_CHUNK: 16384,
      Z_MIN_MEMLEVEL: 1,
      Z_MAX_MEMLEVEL: 9,
      Z_DEFAULT_MEMLEVEL: 8,
      Z_MIN_LEVEL: -1,
      Z_MAX_LEVEL: 9,
      Z_DEFAULT_LEVEL: -1,
      BROTLI_OPERATION_PROCESS: 0,
      BROTLI_OPERATION_FLUSH: 1,
      BROTLI_OPERATION_FINISH: 2,
      BROTLI_OPERATION_EMIT_METADATA: 3,
      BROTLI_PARAM_MODE: 0,
      BROTLI_PARAM_QUALITY: 1,
      BROTLI_PARAM_SIZE_HINT: 5,
      BROTLI_MIN_QUALITY: 0,
      BROTLI_MAX_QUALITY: 11,
      BROTLI_DEFAULT_QUALITY: 11,
    };
    return c;
  }

  function build(createEncoder, createDecoder, api, validators) {
    const { Transform } = require("node:stream");
    const { kMaxLength } = require("node:buffer");
    const { coded, invalidType, outOfRange, validateFunction, validateNumber } = validators;
    const completed = Symbol();
    const flushKind = Symbol();
    const binary = "an instance of Buffer, TypedArray, DataView, or ArrayBuffer";

    function bytes(x, name, strings) {
      if (strings && typeof x === "string") return x;
      if (ArrayBuffer.isView(x)) return x;
      if (x instanceof ArrayBuffer || (typeof SharedArrayBuffer !== "undefined" && x instanceof SharedArrayBuffer))
        return new Uint8Array(x);
      throw invalidType(name, (strings ? "of type string or " : "") + binary, x);
    }

    function number(name, x, min, max, fallback) {
      if ((x === undefined && fallback !== undefined) || Number.isNaN(x)) return fallback;
      if (typeof x === "number" && !Number.isFinite(x)) throw outOfRange(name, "a finite number", x);
      return Math.trunc(validateNumber(x, name, min, max));
    }

    function codecParams(encoding, decompress, opts) {
      const br = encoding === "br";
      const params = Object.create(null);
      for (const [key, value] of Object.entries(opts.params ?? {})) {
        const id = Number(key);
        if (!Number.isInteger(id) || id < 0 || id > (br ? 8 : decompress ? 100 : 402) || id in params) {
          throw coded(
            RangeError,
            br ? "ERR_BROTLI_INVALID_PARAM" : "ERR_ZSTD_INVALID_PARAM",
            key + " is not a valid " + (br ? "Brotli" : "zstd") + " parameter"
          );
        }
        if (typeof value !== "number" && typeof value !== "boolean")
          throw invalidType("options.params[" + key + "]", "of type number or boolean", value);
        params[id] = Number(value) | 0;
      }
      if (br) {
        if (![undefined, 0, 1].includes(params[4]) || ![undefined, 0, 1].includes(params[6]))
          throw coded(Error, "ERR_ZLIB_INITIALIZATION_FAILED", "Initialization failed");
        opts.level = Math.min(11, Math.max(0, params[1] ?? 11));
      } else {
        const valid = (id) =>
          decompress
            ? id === 100
            : (id >= 100 && id <= 107) ||
              (id >= 160 && id <= 164) ||
              (id >= 200 && id <= 202) ||
              (id >= 400 && id <= 402);
        if (
          Object.keys(params).some((key) => !valid(+key)) ||
          (decompress && params[100] && (params[100] < 10 || params[100] > 31)) ||
          params[107] < 0 ||
          params[107] > 9
        ) {
          throw coded(Error, "ERR_ZLIB_INITIALIZATION_FAILED", "Setting parameter failed");
        }
        opts.level = decompress ? 0 : (params[100] ?? opts.level ?? 3);
        if (opts.pledgedSrcSize !== undefined)
          opts.pledgedSrcSize = number("options.pledgedSrcSize", opts.pledgedSrcSize, 0, Number.MAX_SAFE_INTEGER);
      }
      opts.params = params;
    }

    function normalize(encoding, decompress, options) {
      const opts = { ...options };
      const br = encoding === "br",
        zstd = encoding === "zstd";
      const max = br ? 3 : zstd ? 2 : 5;
      opts.chunkSize = number("options.chunkSize", opts.chunkSize, 64, Infinity, 16384);
      opts.flush = number("options.flush", opts.flush, 0, max, 0);
      opts.finishFlush = number("options.finishFlush", opts.finishFlush, 0, max, br || zstd ? 2 : 4);
      opts.maxOutputLength = number("options.maxOutputLength", opts.maxOutputLength, 1, kMaxLength, kMaxLength);
      if (br || zstd) {
        codecParams(encoding, decompress, opts);
      } else {
        const autoWindow = decompress && encoding !== "deflate-raw" && !opts.windowBits;
        opts.windowBits = autoWindow
          ? 15
          : number("options.windowBits", opts.windowBits, encoding === "gzip" && !decompress ? 9 : 8, 15, 15);
        if (encoding === "deflate-raw" && !decompress && opts.windowBits === 8) opts.windowBits = 9;
        opts.memLevel = number("options.memLevel", opts.memLevel, 1, 9, 8);
        opts.level = number("options.level", opts.level, -1, 9, -1);
        opts.strategy = number("options.strategy", opts.strategy, 0, 4, 0);
        if (opts.dictionary !== undefined) opts.dictionary = bytes(opts.dictionary, "options.dictionary", false);
      }
      return opts;
    }

    const crc32 = api.crc32;
    api.crc32 = (data, value = 0) => {
      if (typeof data !== "string" && !ArrayBuffer.isView(data))
        throw invalidType("data", "of type string or an instance of Buffer, TypedArray, or DataView", data);
      validateNumber(value, "value", 0, 0xffffffff);
      return crc32(data, value);
    };

    class ZlibBase extends Transform {
      get bytesWritten() {
        return this._handle ? this._handle.bytesWritten() : this._bytesWritten;
      }

      _transform(chunk, _enc, cb) {
        this._pump(chunk, cb);
      }

      _read(size) {
        const cb = this._resumeDecode;
        if (!cb) return super._read(size);
        this._resumeDecode = null;
        this._pump(undefined, cb);
      }

      _pump(chunk, cb) {
        try {
          if (this._finished) return process.nextTick(cb);
          if (!this._handle) throw new Error("zlib handle is closed");
          const opts = this._options;
          const kind = chunk && chunk[flushKind];
          if (chunk) this._submitted += chunk.length;
          let out;
          if (chunk === undefined) {
            out = this._pendingOutput || this._handle.push();
            this._pendingOutput = null;
          } else if (kind !== undefined) {
            // A flush queued behind the last write must include the trailer
            // before its callback can read the compressed data.
            if (this.writableEnded && !this.writableLength) out = this._finish();
            else out = this._handle.flush(kind);
          } else {
            out = this._handle.push(chunk);
            if (opts.flush && !this._decompress) out = Buffer.concat([out, this._handle.flush(opts.flush)]);
          }
          // A consumer may attach its pipe immediately after end(). Give
          // it the chance to cancel before queuing more compressed data.
          if (chunk !== undefined && out.length) process.nextTick(() => this._deliver(out, cb));
          else this._deliver(out, cb);
        } catch (err) {
          cb(err);
        }
      }

      _deliver(out, cb) {
        try {
          while (this._handle) {
            const size = Math.min(this._options.chunkSize, out.length);
            const ready = !size || this.push(size === out.length ? out : out.subarray(0, size));
            if (!this._handle) break;
            const rest = size < out.length;
            if (!rest && !this._handle.hasMoreOutput()) break;
            if (!ready) {
              if (rest) this._pendingOutput = out.subarray(size);
              this._resumeDecode = cb;
              return;
            }
            out = rest ? out.subarray(size) : this._handle.push();
          }
          // An unconsumed suffix means the decoder saw the last member,
          // even when the writer hasn't called end() yet.
          if (this._handle && this._decompress && !this._finished && this.bytesWritten < this._submitted) {
            this._finished = true;
            this.push(null);
          }
          process.nextTick(cb);
        } catch (err) {
          cb(err);
        }
      }

      _finish() {
        this._finished = true;
        this._bytesWritten = this._handle.bytesWritten();
        const { finishFlush, pledgedSrcSize } = this._options;
        if (
          this._encoding === "zstd" &&
          !this._decompress &&
          pledgedSrcSize !== undefined &&
          this._bytesWritten !== pledgedSrcSize
        )
          throw coded(Error, "ZSTD_error_srcSize_wrong", "Src size is incorrect");
        if (finishFlush !== (this._encoding === "br" || this._encoding === "zstd" ? 2 : 4))
          return this._handle.flush(finishFlush);
        return this._handle.finish();
      }

      _flush(cb) {
        try {
          if (!this._finished && this._handle) {
            const tail = this._finish();
            if (tail.length) this.push(tail);
          }
          cb();
        } catch (err) {
          cb(err);
        }
      }

      _destroy(err, cb) {
        const pending = this._resumeDecode;
        this._pendingOutput = null;
        this._resumeDecode = null;
        if (this._handle) {
          this._bytesWritten = this._handle.bytesWritten();
          this._handle.close();
          this._handle = null;
        }
        this._closed = true;
        if (pending) pending(err);
        cb(err);
      }

      flush(kind, cb) {
        if (typeof kind === "function") {
          cb = kind;
          kind = undefined;
        }
        if (kind === undefined) {
          kind = this._encoding === "br" || this._encoding === "zstd" ? 1 : 3;
        }
        if (this.writableFinished) {
          if (typeof cb === "function") process.nextTick(cb);
        } else if (this.writableEnded) {
          if (typeof cb === "function") this.once("end", cb);
        } else {
          // A flush belongs in the write queue. This preserves ordering
          // across cork/uncork and lets Writable emit drain before cb.
          const marker = Buffer.alloc(0);
          marker[flushKind] = kind;
          this.write(marker, "", cb);
        }
      }

      reset() {
        if (this._closed || this.destroyed) return;
        if (this._handle && this._handle.alive()) {
          this._handle.reset();
        } else {
          const prev = this._bytesWritten;
          this._handle = this._decompress
            ? createDecoder(this._encoding, this._options)
            : createEncoder(this._encoding, this._options);
          this._bytesWritten = prev;
        }
        this._finished = false;
        this._submitted = this.bytesWritten;
      }

      close(cb) {
        if (this._closed || this.destroyed) {
          if (typeof cb === "function") queueMicrotask(cb);
          return;
        }
        if (typeof cb === "function") {
          this.once("close", cb);
        }
        this.destroy();
      }
    }

    class Zlib extends ZlibBase {
      params(level, strategy, cb) {
        level = number("level", level, -1, 9);
        strategy = number("strategy", strategy, 0, 4);
        if (!this._handle || !this._handle.alive() || (level === this._level && strategy === this._strategy)) {
          if (typeof cb === "function") process.nextTick(cb);
          return;
        }
        // Do not publish bytes from the new parameters ahead of an
        // earlier write, including when that write is still corked.
        this.flush(2 /* Z_SYNC_FLUSH */, (err) => {
          if (!err && this._handle) {
            try {
              const out = this._handle.params(level, strategy);
              this._level = level;
              this._strategy = strategy;
              if (out?.length) this.push(out);
            } catch (error) {
              err = error;
            }
          }
          if (typeof cb === "function") cb(err);
          else if (err) this.destroy(err);
        });
      }
    }
    class Brotli extends Zlib {}
    class Zstd extends ZlibBase {}

    let warnedConstructor = false;
    function makeTransform(encoding, decompress) {
      function Engine(options, state, consumed) {
        if (!(this instanceof Engine)) {
          if (!warnedConstructor && encoding !== "zstd") {
            warnedConstructor = true;
            process.emitWarning(`Instantiating ${Engine.name} without the 'new' keyword has been deprecated.`,
              "DeprecationWarning", "DEP0184");
          }
          return new Engine(options);
        }
        const opts = normalize(encoding, decompress, options);
        Transform.call(this, {
          ...opts,
          objectMode: false,
          readableObjectMode: false,
          writableObjectMode: false,
          decodeStrings: true,
        });
        this._encoding = encoding;
        this._decompress = decompress;
        this._options = opts;
        this._level = opts.level;
        this._strategy = opts.strategy;
        this._handle =
          state === completed ? null : decompress ? createDecoder(encoding, opts) : createEncoder(encoding, opts);
        this._finished = state === completed;
        this._closed = false;
        this._bytesWritten = state === completed ? consumed : 0;
        this._submitted = this._bytesWritten;
      }
      // Legacy .call(this, opts) and ES subclasses share the same base.
      const Parent = encoding === "br" ? Brotli : encoding === "zstd" ? Zstd : Zlib;
      Object.setPrototypeOf(Engine, Parent);
      Engine.prototype = Object.create(Parent.prototype);
      Object.defineProperty(Engine.prototype, "constructor", { value: Engine, configurable: true, writable: true });
      Engine.normalize = (opts) => normalize(encoding, decompress, opts);
      return Engine;
    }

    const classes = {
      Gzip: makeTransform("gzip", false),
      Gunzip: makeTransform("gzip", true),
      Deflate: makeTransform("deflate", false),
      Inflate: makeTransform("deflate", true),
      DeflateRaw: makeTransform("deflate-raw", false),
      InflateRaw: makeTransform("deflate-raw", true),
      Unzip: makeTransform("unzip", true),
      BrotliCompress: makeTransform("br", false),
      BrotliDecompress: makeTransform("br", true),
      ZstdCompress: makeTransform("zstd", false),
      ZstdDecompress: makeTransform("zstd", true),
    };

    const factories = {
      createGzip: (options) => new classes.Gzip(options),
      createGunzip: (options) => new classes.Gunzip(options),
      createDeflate: (options) => new classes.Deflate(options),
      createInflate: (options) => new classes.Inflate(options),
      createDeflateRaw: (options) => new classes.DeflateRaw(options),
      createInflateRaw: (options) => new classes.InflateRaw(options),
      createUnzip: (options) => new classes.Unzip(options),
      createBrotliCompress: (options) => new classes.BrotliCompress(options),
      createBrotliDecompress: (options) => new classes.BrotliDecompress(options),
      createZstdCompress: (options) => new classes.ZstdCompress(options),
      createZstdDecompress: (options) => new classes.ZstdDecompress(options),
    };

    // Reuse the actual Transform class for info.engine, without allocating a
    // second native codec or running the input through it a second time.
    for (const [name, Engine] of Object.entries(classes)) {
      Object.defineProperty(Engine, "name", { value: name, configurable: true });
      const key = name[0].toLowerCase() + name.slice(1);
      const sync = api[key + "Sync"],
        asyncFn = api[key];
      const finish = (result) =>
        Buffer.isBuffer(result)
          ? result
          : {
              buffer: result.buffer,
              engine: new Engine(undefined, completed, result.bytesWritten),
            };
      const parse = Engine.normalize;
      delete Engine.normalize;
      api[key + "Sync"] = (input, opts) => finish(sync(bytes(input, "buffer", true), parse(opts)));
      api[key] = (input, opts, callback) => {
        if (typeof opts === "function") {
          callback = opts;
          opts = undefined;
        }
        validateFunction(callback);
        return asyncFn(bytes(input, "buffer", true), parse(opts), (err, result) =>
          err ? callback(err) : callback(null, finish(result))
        );
      };
    }
    return Object.assign({}, classes, factories);
  }

  function lockConstants(table) {
    for (const key of Object.keys(table))
      Object.defineProperty(table, key, { configurable: false, writable: false });
  }

  return { build, constants, lockConstants };
})();
