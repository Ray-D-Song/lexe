// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
pub mod text_decoder;
pub mod text_encoder;

use lexe_logging::{format_inspect, format_values_with_options, FormatOptions};
use lexe_utils::{
    class::CUSTOM_INSPECT_SYMBOL_DESCRIPTION,
    module::{export_default, ModuleInfo},
};
use rquickjs::{
    function::{Func, Opt},
    module::{Declarations, Exports, ModuleDef},
    object::Property,
    prelude::Rest,
    ArrayBuffer, Class, Ctx, Function, Object, Result, Symbol, Value,
};
use std::collections::HashMap;
use text_decoder::TextDecoder;
use text_encoder::TextEncoder;

fn create_promisify<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    ctx.eval(
        r#"(function () {
  const kCustomPromisifiedSymbol = Symbol.for("nodejs.util.promisify.custom");

  function promisify(original) {
    if (typeof original !== "function") {
      throw new TypeError('The "original" argument must be of type function');
    }

    const custom = original[kCustomPromisifiedSymbol];
    if (custom !== undefined) {
      if (typeof custom !== "function") {
        throw new TypeError('The "util.promisify.custom" argument must be of type function');
      }
      return custom;
    }

    return function (...args) {
      return new Promise((resolve, reject) => {
        original.call(this, ...args, (error, value) => {
          if (error) reject(error);
          else resolve(value);
        });
      });
    };
  }
  promisify.custom = kCustomPromisifiedSymbol;
  return promisify;
})()"#,
    )
}

fn create_to_usv_string<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    ctx.eval(
        r#"(function () {
  return function toUSVString(value) {
    const string = String(value);
    let result = "";
    for (let i = 0; i < string.length; i++) {
      const codeUnit = string.charCodeAt(i);
      if (codeUnit >= 0xd800 && codeUnit <= 0xdbff) {
        if (i + 1 < string.length) {
          const next = string.charCodeAt(i + 1);
          if (next >= 0xdc00 && next <= 0xdfff) {
            result += string[i] + string[i + 1];
            i += 1;
            continue;
          }
        }
        result += "\uFFFD";
        continue;
      }
      if (codeUnit >= 0xdc00 && codeUnit <= 0xdfff) {
        result += "\uFFFD";
        continue;
      }
      result += string[i];
    }
    return result;
  };
})()"#,
    )
}

fn create_debuglog<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    ctx.eval(
        r#"(function () {
  const cache = new Map();
  const patterns = (globalThis.process?.env?.NODE_DEBUG || "").toUpperCase().split(",").filter(Boolean);
  // Only '*' is special. Scan with one backtracking point instead of
  // compiling an unbounded regular expression from an environment value.
  function matches(section, pattern) {
    let i = 0, j = 0, star = -1, retry = 0;
    while (i < section.length) {
      if (pattern[j] === "*") {
        star = j++;
        retry = i;
      } else if (section[i] === pattern[j]) {
        i++;
        j++;
      } else if (star >= 0) {
        i = ++retry;
        j = star + 1;
      } else return false;
    }
    while (pattern[j] === "*") j++;
    return j === pattern.length;
  }
  const noop = () => {};
  function logger(set, enabled) {
    if (!enabled) return noop;
    if (cache.has(set)) return cache.get(set);
    if (set === "HTTP" || set === "HTTP2") {
      process.emitWarning(`Setting the NODE_DEBUG environment variable to '${set.toLowerCase()}' can expose sensitive data ` +
        "(such as passwords, tokens and authentication headers) in the resulting log.");
    }
    const { formatWithOptions, inspect } = require("node:util");
    const log = (...args) => {
      const colors = !!process.stderr.hasColors?.();
      const pid = colors ? inspect(process.pid, { colors }) : process.pid;
      process.stderr.write(`${set} ${pid}: ${formatWithOptions({ colors }, ...args)}\n`);
    };
    cache.set(set, log);
    return log;
  }
  return function debuglog(set, callback) {
    set = String(set).toUpperCase();
    let enabled, log;
    const isEnabled = () => enabled ??= patterns.some(pattern => matches(set, pattern));
    function debug(...args) {
      if (!log) {
        log = logger(set, isEnabled());
        if (callback) callback(log);
      }
      log(...args);
    }
    Object.defineProperty(debug, "enabled", { configurable: true, enumerable: true, get: isEnabled });
    return debug;
  };
})()"#,
    )
}

/// Shared `util.types` / `util/types` object, cached once per isolate via a
/// non-enumerable `Symbol.for` key so all entry points return the same object.
fn get_or_create_types_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    install_type_predicates(ctx)?;
    ctx.eval(
        r#"(function () {
  const KEY = Symbol.for("nodejs.util.types");
  if (Object.prototype.hasOwnProperty.call(globalThis, KEY) && globalThis[KEY]) {
    return globalThis[KEY];
  }

  const internalTag = globalThis.__lexeInternalTag;
  const errorIsError = typeof Error.isError === "function" ? Error.isError : null;

  // Map QuickJS's native `JS_GetClassID` tag instead of `Object.prototype.toString`,
  // so forged `Symbol.toStringTag` properties cannot spoof built-in types.
  const tagOf = (value) => {
    if (value === null || value === undefined || !internalTag) return "";
    return internalTag(value);
  };

  // A real Error has its own `stack`/`message` slots; `Object.create(Error.prototype)`
  // does not, and Node reports `false` for it.
  const hasOwnErrorSlot = (value) => {
    try {
      return typeof value.stack === "string" && typeof value.name === "string";
    } catch {
      return false;
    }
  };

  const types = {
    isProxy(value) {
      return typeof value === "object" && value !== null && globalThis.__lexeIsProxy
        ? globalThis.__lexeIsProxy(value)
        : false;
    },
    isPromise(value) {
      return typeof value === "object" && value !== null && globalThis.__lexeIsPromise
        ? globalThis.__lexeIsPromise(value)
        : false;
    },
    isArrayBuffer(value) {
      // A SharedArrayBuffer is a distinct type in Node, so exclude it here.
      return typeof value === "object" && value !== null
        && !!globalThis.__lexeIsArrayBuffer
        && globalThis.__lexeIsArrayBuffer(value)
        && !globalThis.__lexeIsSharedArrayBuffer(value);
    },
    isSharedArrayBuffer(value) {
      return typeof value === "object" && value !== null
        && !!globalThis.__lexeIsSharedArrayBuffer
        && globalThis.__lexeIsSharedArrayBuffer(value);
    },
    isAnyArrayBuffer(value) {
      // Matches Node: either kind of ArrayBuffer.
      return types.isArrayBuffer(value) || types.isSharedArrayBuffer(value);
    },

    // --- ArrayBufferView / TypedArray family ------------------------------
    isArrayBufferView(value) {
      return ArrayBuffer.isView(value);
    },
    isTypedArray(value) {
      return types.isArrayBufferView(value) && !types.isDataView(value);
    },
    isDataView(value) {
      return tagOf(value) === "DataView";
    },
    isUint8Array(value) {
      return tagOf(value) === "Uint8Array";
    },
    isUint8ClampedArray(value) {
      return tagOf(value) === "Uint8ClampedArray";
    },
    isUint16Array(value) {
      return tagOf(value) === "Uint16Array";
    },
    isUint32Array(value) {
      return tagOf(value) === "Uint32Array";
    },
    isInt8Array(value) {
      return tagOf(value) === "Int8Array";
    },
    isInt16Array(value) {
      return tagOf(value) === "Int16Array";
    },
    isInt32Array(value) {
      return tagOf(value) === "Int32Array";
    },
    isFloat16Array(value) {
      return tagOf(value) === "Float16Array";
    },
    isFloat32Array(value) {
      return tagOf(value) === "Float32Array";
    },
    isFloat64Array(value) {
      return tagOf(value) === "Float64Array";
    },
    isBigInt64Array(value) {
      return tagOf(value) === "BigInt64Array";
    },
    isBigUint64Array(value) {
      return tagOf(value) === "BigUint64Array";
    },

    // --- collections and iterators ---------------------------------------
    isMap(value) {
      return tagOf(value) === "Map";
    },
    isSet(value) {
      return tagOf(value) === "Set";
    },
    isWeakMap(value) {
      return tagOf(value) === "WeakMap";
    },
    isWeakSet(value) {
      return tagOf(value) === "WeakSet";
    },
    isMapIterator(value) {
      // Only an actual map iterator has this tag; a plain object cannot fake
      // it because the tag is not a property.
      return tagOf(value) === "Map Iterator";
    },
    isSetIterator(value) {
      return tagOf(value) === "Set Iterator";
    },

    // --- other built-ins --------------------------------------------------
    isDate(value) {
      // Brand check: works across realms and rejects a Symbol.toStringTag
      // forgery, which `Object.prototype.toString` alone would accept.
      if (typeof value !== "object" || value === null) {
        return false;
      }
      try {
        Date.prototype.getTime.call(value);
        return true;
      } catch {
        return false;
      }
    },
    isRegExp(value) {
      if (typeof value !== "object" || value === null) {
        return false;
      }
      try {
        Object.getOwnPropertyDescriptor(RegExp.prototype, "source").get.call(value);
        return true;
      } catch {
        return false;
      }
    },
    isNativeError(value) {
      if (typeof value !== "object" || value === null) {
        return false;
      }
      if (errorIsError) {
        return errorIsError(value);
      }
      // Fallback when Error.isError is unavailable: `Object.create(Error.prototype)`
      // lacks the internal Error slot and is rejected.
      return Error.prototype.isPrototypeOf(value)
        && Object.prototype.toString.call(value) === "[object Error]"
        && typeof value.message === "string"
        && hasOwnErrorSlot(value);
    },
    isArgumentsObject(value) {
      return tagOf(value) === "Arguments";
    },
    isGeneratorFunction(value) {
      const tag = tagOf(value);
      return tag === "GeneratorFunction" || tag === "AsyncGeneratorFunction";
    },
    isGeneratorObject(value) {
      const tag = tagOf(value);
      return tag === "Generator" || tag === "AsyncGenerator";
    },
    isAsyncFunction(value) {
      const tag = tagOf(value);
      return tag === "AsyncFunction" || tag === "AsyncGeneratorFunction";
    },
    isModuleNamespaceObject(value) {
      return tagOf(value) === "Module";
    },

    // --- boxed primitives -------------------------------------------------
    isStringObject(value) {
      // A primitive also tags as `[object String]`; only an object wrapper is
      // an object here.
      return typeof value === "object" && value !== null && tagOf(value) === "String";
    },
    isNumberObject(value) {
      // A primitive also tags as `[object Number]`; only an object wrapper is
      // an object here.
      return typeof value === "object" && value !== null && tagOf(value) === "Number";
    },
    isBooleanObject(value) {
      // A primitive also tags as `[object Boolean]`; only an object wrapper is
      // an object here.
      return typeof value === "object" && value !== null && tagOf(value) === "Boolean";
    },
    isBigIntObject(value) {
      // A primitive also tags as `[object BigInt]`; only an object wrapper is
      // an object here.
      return typeof value === "object" && value !== null && tagOf(value) === "BigInt";
    },
    isSymbolObject(value) {
      // A primitive also tags as `[object Symbol]`; only an object wrapper is
      // an object here.
      return typeof value === "object" && value !== null && tagOf(value) === "Symbol";
    },
    isBoxedPrimitive(value) {
      return types.isStringObject(value) || types.isNumberObject(value)
        || types.isBooleanObject(value) || types.isBigIntObject(value)
        || types.isSymbolObject(value);
    },

    // Native object checks use hooks from the corresponding subsystem.
    isExternal(value) {
      return typeof value === "object" && value !== null
        && !!globalThis.__lexeIsExternal
        ? globalThis.__lexeIsExternal(value)
        : false;
    },
    isKeyObject(value) {
      return typeof value === "object" && value !== null
        && !!globalThis.__lexeIsKeyObject
        ? globalThis.__lexeIsKeyObject(value)
        : false;
    },
    isCryptoKey(value) {
      return typeof value === "object" && value !== null
        && !!globalThis.__lexeIsCryptoKey
        ? globalThis.__lexeIsCryptoKey(value)
        : false;
    },
  };

  for (const key of ["isKeyObject", "isCryptoKey"]) {
    Object.defineProperty(types, key, { configurable: false, writable: false });
  }
  Object.defineProperty(globalThis, KEY, {
    value: types,
    enumerable: false,
    configurable: true,
    writable: true,
  });
  return types;
})()"#,
    )
}

/// `MIMEType`/`MIMEParams` and the utility functions `util` was missing.
///
/// Behaviours follow Node 24, obtained by probing it rather than from the docs:
/// `getSystemErrorName`/`getSystemErrorMessage` reject non-negative codes with
/// `ERR_OUT_OF_RANGE`; `MIMEType` lowercases type/subtype but keeps parameter
/// case, and `toString()` drops the space after `;`.
const UTIL_EXTRAS_JS: &str = r#"(function (validators) {
  "use strict";
  const {invalidType,outOfRange}=validators;

  // --- MIME ---------------------------------------------------------------
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

  const MIME_VALUE = /^[\t\x20-\x7e\x80-\xff]*$/;
  function invalidMime(part) {
    const error = new TypeError("Invalid MIME " + part);
    Object.defineProperty(error, "toString", { value() { return this.name + " [" + this.code + "]: " + this.message; }, configurable: true, writable: true });
    error.code = "ERR_INVALID_MIME_SYNTAX";
    return error;
  }

  class MIMEParams {
    #entries = new Map();
    constructor() {}
    get(name) {
      const entry = this.#entries.get(String(name));
      return entry === undefined ? null : entry;
    }
    set(name, value) {
      const key = String(name);
      const text = String(value);
      if (!TOKEN.test(key)) throw invalidMime("parameter name");
      if (!MIME_VALUE.test(text)) throw invalidMime("parameter value");
      this.#entries.set(key, text);
    }
    delete(name) {
      this.#entries.delete(String(name));
    }
    has(name) {
      return this.#entries.has(String(name));
    }
    *entries() {
      // Insertion order, as in Node.
      for (const entry of this.#entries.entries()) yield entry;
    }
    *keys() {
      for (const [key] of this.entries()) yield key;
    }
    *values() {
      for (const [, value] of this.entries()) yield value;
    }
    forEach(fn, thisArg) {
      for (const [key, value] of this.entries()) fn.call(thisArg, value, key, this);
    }
    toString() {
      const parts = [];
      for (const [key, value] of this.entries()) {
        const quoted = TOKEN.test(value) ? value : '"' + value.replace(/["\\]/g, '\\$&') + '"';
        parts.push(key + "=" + quoted);
      }
      return parts.join(";");
    }
    toJSON() { return this.toString(); }
    [Symbol.iterator]() {
      return this.entries();
    }
  }

  class MIMEType {
    #type = "";
    #subtype = "";
    #params = new MIMEParams();
    constructor(input) {
      const text = String(input);
      const semi = text.indexOf(";");
      const essence = semi === -1 ? text : text.slice(0, semi);
      const slash = essence.indexOf("/");
      if (slash === -1) {
        throw invalidMime("type");
      }
      const type = essence.slice(0, slash).replace(/^[\t \n\r]+/, "").toLowerCase();
      const subtype = essence.slice(slash + 1).replace(/[\t \n\r]+$/, "").toLowerCase();
      if (!TOKEN.test(type) || !TOKEN.test(subtype)) {
        throw invalidMime("type");
      }
      this.#type = type;
      this.#subtype = subtype;
      // Only unquoted semicolons separate parameters. Ignore malformed
      // entries and retain the first occurrence of each parsed name.
      let i = semi === -1 ? text.length : semi;
      while (i < text.length) {
        i++;
        while (i < text.length && /[\t \n\r]/.test(text[i])) i++;
        const start = i;
        while (i < text.length && text[i] !== "=" && text[i] !== ";") i++;
        if (text[i] !== "=") continue;
        const name = text.slice(start, i++).toLowerCase();
        let value = "";
        if (text[i] === '"') {
          i++;
          while (i < text.length) {
            const c = text[i++];
            if (c === '"') break;
            value += c === "\\" && i < text.length ? text[i++] : c;
          }
          while (i < text.length && text[i] !== ";") i++;
        } else {
          const from = i;
          while (i < text.length && text[i] !== ";") i++;
          value = text.slice(from, i).replace(/[\t \n\r]+$/, "");
          if (!value) continue;
        }
        if (TOKEN.test(name) && MIME_VALUE.test(value) && !this.#params.has(name)) {
          this.#params.set(name, value);
        }
      }
    }
    get type() { return this.#type; }
    set type(value) {
      const text = String(value).toLowerCase();
      if (!TOKEN.test(text)) throw invalidMime("type");
      this.#type = text;
    }
    get subtype() { return this.#subtype; }
    set subtype(value) {
      const text = String(value).toLowerCase();
      if (!TOKEN.test(text)) throw invalidMime("subtype");
      this.#subtype = text;
    }
    get essence() { return this.#type + "/" + this.#subtype; }
    get params() { return this.#params; }
    toString() {
      const params = this.#params.toString();
      return params ? this.essence + ";" + params : this.essence;
    }
    toJSON() { return this.toString(); }
  }

  // --- system errors ------------------------------------------------------
  // A representative slice of the C errno table. `code: -1` is EPERM on the
  // platforms Lexe targets; the lookup tolerates absence.
  const SYSTEM_ERRORS = new Map([
    [-1, ["EPERM", "operation not permitted"]],
    [-2, ["ENOENT", "no such file or directory"]],
    [-3, ["ESRCH", "no such process"]],
    [-4, ["EINTR", "interrupted system call"]],
    [-5, ["EIO", "i/o error"]],
    [-6, ["ENXIO", "no such device or address"]],
    [-7, ["E2BIG", "argument list too long"]],
    [-9, ["EBADF", "bad file descriptor"]],
    [-11, ["EAGAIN", "resource temporarily unavailable"]],
    [-12, ["ENOMEM", "not enough memory"]],
    [-13, ["EACCES", "permission denied"]],
    [-14, ["EFAULT", "bad address"]],
    [-16, ["EBUSY", "resource busy or locked"]],
    [-17, ["EEXIST", "file already exists"]],
    [-18, ["EXDEV", "cross-device link not permitted"]],
    [-19, ["ENODEV", "no such device"]],
    [-20, ["ENOTDIR", "not a directory"]],
    [-21, ["EISDIR", "illegal operation on a directory"]],
    [-22, ["EINVAL", "invalid argument"]],
    [-23, ["ENFILE", "file table overflow"]],
    [-24, ["EMFILE", "too many open files"]],
    [-25, ["ENOTTY", "inappropriate ioctl for device"]],
    [-27, ["EFBIG", "file too large"]],
    [-28, ["ENOSPC", "no space left on device"]],
    [-29, ["ESPIPE", "invalid seek"]],
    [-30, ["EROFS", "read-only file system"]],
    [-31, ["EMLINK", "too many links"]],
    [-32, ["EPIPE", "broken pipe"]],
    [-34, ["ERANGE", "result out of range"]],
    [-36, ["ENAMETOOLONG", "name too long"]],
    [-39, ["ENOTEMPTY", "directory not empty"]],
    [-40, ["ELOOP", "too many symbolic links encountered"]],
    // Network family (Node reports these as negative errno too).
    [-97, ["EAFNOSUPPORT", "address family not supported by protocol"]],
    [-98, ["EADDRINUSE", "address already in use"]],
    [-99, ["EADDRNOTAVAIL", "address not available"]],
    [-100, ["ENETDOWN", "network is down"]],
    [-101, ["ENETUNREACH", "network is unreachable"]],
    [-103, ["ECONNABORTED", "software caused connection abort"]],
    [-104, ["ECONNRESET", "connection reset by peer"]],
    [-105, ["ENOBUFS", "no buffer space available"]],
    [-106, ["EISCONN", "socket is already connected"]],
    [-107, ["ENOTCONN", "socket is not connected"]],
    [-110, ["ETIMEDOUT", "connection timed out"]],
    [-111, ["ECONNREFUSED", "connection refused"]],
    [-113, ["EHOSTUNREACH", "host is unreachable"]],
  ]);

  const getSystemErrorMap = () => SYSTEM_ERRORS;

  function getSystemErrorName(err) {
    // Node rejects a non-negative code here too (`ERR_OUT_OF_RANGE`).
    if (typeof err !== "number" || !Number.isInteger(err) || err >= 0) {
      const error = new RangeError(
        'The value of "err" is out of range. It must be a negative integer. Received ' + err
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    const entry = SYSTEM_ERRORS.get(err);
    if (entry) return entry[0];
    return "Unknown system error " + err;
  }

  function getSystemErrorMessage(err) {
    if (typeof err !== "number" || !Number.isInteger(err) || err >= 0) {
      const error = new RangeError(
        'The value of "err" is out of range. It must be a negative integer. Received ' + err
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    const entry = SYSTEM_ERRORS.get(err);
    return entry ? entry[1] : "Unknown system error " + err;
  }

  // --- signals ------------------------------------------------------------
  const SIGNAL_NUMBERS = {
    SIGINT: 2, SIGILL: 4, SIGABRT: 6, SIGFPE: 8, SIGKILL: 9, SIGSEGV: 11,
    SIGPIPE: 13, SIGALRM: 14, SIGTERM: 15, SIGHUP: 1, SIGQUIT: 3, SIGTRAP: 5,
    SIGBUS: 7, SIGUSR1: 10, SIGUSR2: 12, SIGCHLD: 17, SIGCONT: 18, SIGSTOP: 19,
    SIGTSTP: 20, SIGTTIN: 21, SIGTTOU: 22, SIGURG: 23, SIGXCPU: 24,
    SIGXFSZ: 25, SIGVTALRM: 26, SIGPROF: 27, SIGWINCH: 28, SIGIO: 29,
    SIGPWR: 30, SIGSYS: 31,
  };

  function convertProcessSignalToExitCode(signal) {
    if (typeof signal !== "string" || !(signal in SIGNAL_NUMBERS)) {
      const error = new TypeError('Unknown signal: ' + signal);
      error.code = "ERR_UNKNOWN_SIGNAL";
      throw error;
    }
    return 128 + SIGNAL_NUMBERS[signal];
  }

  // --- diff ---------------------------------------------------------------
  // A linear-space LCS split keeps large diffs from allocating a matrix of
  // string lengths. String inputs are indexed as UTF-16 code units.
  function diff(actual, expected) {
    function validate(name, v) {
      if (typeof v === "string") return;
      if (!Array.isArray(v)) throw invalidType(name, "of type string", v);
      for (let i=0; i<v.length; i++)
        if (typeof v[i] !== "string") throw invalidType(name+"["+i+"]", "of type string", v[i]);
    }
    validate("actual", actual);
    validate("expected", expected);
    const result = [];
    if (actual === expected) return result;
    function score(start, stop, b, n, step) {
      const row = new Uint32Array(n+1);
      for (let i=start; i!==stop; i+=step) {
        let prev = 0;
        for (let j=1; j<=n; j++) {
          const old = row[j];
          row[j] = actual[i] === expected[b + (j-1)*step] ? prev+1 : Math.max(old,row[j-1]);
          prev = old;
        }
      }
      return row;
    }
    function split(lo, mid, hi, b, n) {
      const left = score(lo, mid, b, n, 1);
      const right = score(hi-1, mid-1, b+n-1, n, -1);
      let best = -1, at = b;
      for(let j=0; j<=n; ++j) {
        const size = left[j] + right[n-j];
        if(size>best) {best=size;at=b+j;}
      }
      return at;
    }
    function walk(a, end, b, stop) {
      while (a<end && b<stop && actual[a]===expected[b]) {
        result.push([0,actual[a++]]);
        ++b;
      }
      const tail=end;
      while (a<end && b<stop && actual[end-1]===expected[stop-1]) {--end;--stop;}
      if (end-a>1 && b<stop) {
        const mid=a+Math.floor((end-a)/2);
        const pivot=split(a,mid,end,b,stop-b);
        walk(a,mid,b,pivot);
        walk(mid,end,pivot,stop);
      } else {
        if (a<end && b<stop) {
          const pos=expected.indexOf(actual[a],b);
          if(pos>=b && pos<stop){
            while(b<pos) result.push([-1,expected[b++]]);
            result.push([0,actual[a++]]);
            ++b;
          }
        }
        while(a<end) result.push([1,actual[a++]]);
        while(b<stop) result.push([-1,expected[b++]]);
      }
      for(let i=end;i<tail;i++)result.push([0,actual[i]]);
    }
    walk(0,actual.length,0,expected.length);
    return result;
  }

  // --- call sites ---------------------------------------------------------
  function getCallSites(frames, options) {
    if (frames !== null && typeof frames === "object" && !Array.isArray(frames) && options === undefined) {
      options=frames;
      frames=undefined;
    }
    if (frames === undefined) frames=10;
    if (typeof frames !== "number") throw invalidType("frameCount","of type number",frames);
    if (!(frames >= 1 && frames <= 200)) throw outOfRange("frameCount",">= 1 && <= 200",frames);
    if(options !== undefined && (!options || typeof options!=="object" || Array.isArray(options)))
      throw invalidType("options","of type object",options);
    if(options?.sourceMap !== undefined && typeof options.sourceMap !== "boolean")
      throw invalidType("options.sourceMap","of type boolean",options.sourceMap);
    const limit=Math.trunc(frames);
    const previousLimit = Error.stackTraceLimit;
    Error.stackTraceLimit = limit + 2;
    // Capture a plain stack rather than using `captureStackTrace(holder, fn)`:
    // the filtered form trims everything up to `fn`, and since this helper is
    // the innermost frame it would leave nothing at all.
    let stack;
    try { stack = new Error().stack || ""; } finally { Error.stackTraceLimit = previousLimit; }
    const sites = [];
    const lines = stack.split("\n");
    for (let i = 1; i < lines.length; i++) {
      const line = lines[i];
      const match = /^\s*at\s+(?:(.*?)\s+\()?(.*?):(\d+):(\d+)\)?$/.exec(line);
      if (!match) continue;
      // Skip this helper's own frame.
      if (match[1] === "getCallSites" || match[1] === "getCallSite") continue;
      let scriptName = match[2];
      let lineNumber = Number(match[3]);
      let column = Number(match[4]);
      if ((options?.sourceMap ?? process.sourceMapsEnabled) && !/^(?:lexe:|node:|\[eval\])/.test(scriptName)) {
        const origin = process.getBuiltinModule("module")?.findSourceMap(scriptName)?.findOrigin(lineNumber, column);
        if (origin?.fileName) {
          scriptName = origin.fileName.startsWith("file:") ? process.getBuiltinModule("url").fileURLToPath(origin.fileName) : origin.fileName;
          lineNumber = origin.lineNumber;
          column = origin.columnNumber;
        }
      }
      sites.push({
        functionName: match[1] || "<anonymous>",
        scriptName,
        scriptId: "0",
        lineNumber,
        column,
        columnNumber: column,
      });
      if (sites.length >= limit) break;
    }
    return sites;
  }

  let warnedSite = false;
  function getCallSite(...args) {
    if (!warnedSite) {
      warnedSite=true;
      process.emitWarning("The `util.getCallSite` API has been renamed to `util.getCallSites()`.", "ExperimentalWarning");
    }
    return getCallSites(...args);
  }

  function isArray(ar) {
    return Array.isArray(ar);
  }

  // Fallback mapping for BSD/macOS libuv negative errno values when not in SYSTEM_ERRORS.
  const EXTRA_ERRNO_CODES = new Map([
    [-35, "EAGAIN"],
    [-47, "EAFNOSUPPORT"],
    [-48, "EADDRINUSE"],
    [-49, "EADDRNOTAVAIL"],
    [-50, "ENETDOWN"],
    [-51, "ENETUNREACH"],
    [-53, "ECONNABORTED"],
    [-54, "ECONNRESET"],
    [-55, "ENOBUFS"],
    [-56, "EISCONN"],
    [-57, "ENOTCONN"],
    [-60, "ETIMEDOUT"],
    [-61, "ECONNREFUSED"],
    [-62, "ELOOP"],
    [-63, "ENAMETOOLONG"],
    [-65, "EHOSTUNREACH"],
    [-66, "ENOTEMPTY"],
  ]);

  // Native child_process errors use the host errno. Share the platform
  // names and messages with getSystemErrorName and getSystemErrorMap.
  if (globalThis.process?.platform === "darwin") {
    const messages = new Map(Array.from(SYSTEM_ERRORS.values(), entry => [entry[0], entry]));
    for (const [errno, code] of EXTRA_ERRNO_CODES) {
      if (messages.has(code)) SYSTEM_ERRORS.set(errno, messages.get(code));
    }
  }

  function resolveErrnoCode(err) {
    if (typeof err === "number") {
      const hit = SYSTEM_ERRORS.get(err);
      if (hit) return hit[0];
      const extra = EXTRA_ERRNO_CODES.get(err);
      if (extra) return extra;
      return "Unknown system error " + err;
    }
    return String(err);
  }

  function _errnoException(err, syscall, original) {
    const code = resolveErrnoCode(err);
    const suffix = original ? " " + original : "";
    const error = new Error(`${syscall} ${code}${suffix}`);
    error.errno = err;
    error.code = code;
    error.syscall = syscall;
    return error;
  }

  function _exceptionWithHostPort(err, syscall, address, port, additional) {
    const code = resolveErrnoCode(err);
    let details = "";
    if (port && port > 0) {
      details = `${address}:${port}`;
    } else if (address !== undefined) {
      details = String(address);
    }
    if (additional) {
      details += ` - Local (${additional})`;
    }
    const error = new Error(`${syscall} ${code}${details ? " " + details : ""}`);
    error.errno = err;
    error.code = code;
    error.syscall = syscall;
    error.address = address;
    if (port !== undefined) {
      error.port = port;
    }
    return error;
  }

  // --- aborted ------------------------------------------------------------
  function aborted(signal, resource) {
    if (typeof signal !== "object" || signal === null || typeof signal.aborted !== "boolean") {
      throw new TypeError('The "signal" argument must be an AbortSignal');
    }
    const target = resource && typeof resource === "object" ? resource : null;
    return new Promise((resolve, reject) => {
      if (signal.aborted) {
        const error = signal.reason !== undefined
          ? signal.reason
          : new Error("The operation was aborted");
        if (target && typeof target.destroy === "function") target.destroy(error);
        reject(error);
        return;
      }
      const onAbort = () => {
        const error = signal.reason !== undefined
          ? signal.reason
          : new Error("The operation was aborted");
        if (target && typeof target.destroy === "function") target.destroy(error);
        reject(error);
      };
      signal.addEventListener("abort", onAbort, { once: true });
      resolve(() => signal.removeEventListener("abort", onAbort));
    });
  }

  function inherits(ctor, superCtor) {
    if (ctor == null) throw invalidType("ctor", "of type function", ctor);
    if (superCtor == null) throw invalidType("superCtor", "of type function", superCtor);
    if (superCtor.prototype === undefined)
      throw invalidType("superCtor.prototype", "of type object", undefined);
    Object.defineProperty(ctor, "super_", {
      value: superCtor, writable: true, configurable: true
    });
    Object.setPrototypeOf(ctor.prototype, superCtor.prototype);
  }

  function rejectCallback(reason, cb) {
    if (!reason) {
      const error = Object.assign(new Error("Promise was rejected with falsy value"), {
        code: "ERR_FALSY_VALUE_REJECTION", reason
      });
      Error.captureStackTrace?.(error, rejectCallback);
      cb(error);
    } else {
      cb(reason);
    }
  }

  function callbackify(original) {
    validators.validateFunction(original, "original");
    function callbackified(...args) {
      const callback = args.pop();
      if (typeof callback !== "function") {
        throw validators.coded(TypeError, "ERR_INVALID_ARG_TYPE",
          "The last argument must be of type function. Received " + validators.received(callback));
      }
      const cb = callback.bind(this);
      Reflect.apply(original, this, args).then(
        value => process.nextTick(cb, null, value),
        reason => process.nextTick(rejectCallback, reason, cb)
      );
    }
    const descriptors = Object.getOwnPropertyDescriptors(original);
    if (typeof descriptors.name?.value === "string")
      descriptors.name.value += "Callbackified";
    if (typeof descriptors.length?.value === "number")
      descriptors.length.value++;
    for (const key of Reflect.ownKeys(descriptors))
      Object.setPrototypeOf(descriptors[key], null);
    return Object.defineProperties(callbackified, descriptors);
  }

  // --- _extend ------------------------------------------------------------
  function _extend(target, source) {
    if (source === null || typeof source !== "object") return target;
    for (const key of Object.keys(source)) target[key] = source[key];
    return target;
  }

  return {
    MIMEType,
    MIMEParams,
    getSystemErrorMap,
    getSystemErrorName,
    getSystemErrorMessage,
    convertProcessSignalToExitCode,
    diff,
    getCallSites,
    getCallSite,
    isArray,
    _errnoException,
    _exceptionWithHostPort,
    aborted,
    inherits,
    callbackify,
    _extend,
  };
})"#;

/// Add `inspect.colors`, `inspect.styles` and `inspect.defaultOptions`.
///
/// Node hangs these off the `inspect` function object, and code reads them
/// directly (`util.inspect.colors.green[0]`, `defaultOptions.depth`).
fn attach_inspect_metadata<'js>(ctx: &Ctx<'js>, default: &Object<'js>) -> Result<()> {
    let inspect: Function = default.get("inspect")?;
    let install: Function = ctx.eval(
        r#"(function (inspect, validators) {
  // ANSI open/close pairs, matching Node's names and codes.
  const colors = {
    bold: [1, 22], italic: [3, 23], underline: [4, 24], inverse: [7, 27],
    white: [37, 39], grey: [90, 39], black: [30, 39], blue: [34, 39],
    cyan: [36, 39], green: [32, 39], magenta: [35, 39], red: [31, 39],
    yellow: [33, 39],
  };
  // Node's default type-to-colour mapping.
  const styles = {
    special: "cyan", number: "yellow", bigint: "yellow", boolean: "yellow",
    undefined: "grey", null: "bold", string: "green", symbol: "green",
    date: "magenta", regexp: "red",
  };
  const defaultOptions = {
    indentationLvl: 0,
    currentDepth: 0,
    stylize: (str) => str,
    showHidden: false,
    depth: 2,
    colors: false,
    customInspect: true,
    showProxy: false,
    maxArrayLength: 100,
    maxStringLength: 10000,
    breakLength: 80,
    compact: 3,
    sorted: false,
    getters: false,
    numericSeparator: false,
  };
  Object.seal(defaultOptions);
  Object.assign(inspect, { colors, styles });
  Object.defineProperty(inspect, "defaultOptions", {
    get() { return defaultOptions; },
    set(options) {
      if (!options || typeof options !== "object")
        throw validators.invalidType("options", "of type object", options);
      Object.assign(defaultOptions, options);
    }
  });
})"#,
    )?;
    install.call::<_, ()>((inspect, lexe_utils::error::validators(ctx)?))
}

/// `MIMEType` / `MIMEParams`, plus the `util` entries that were missing.
fn install_util_extras<'js>(ctx: &Ctx<'js>, default: &Object<'js>) -> Result<()> {
    let validators = lexe_utils::error::validators(ctx)?;
    let extras: Object = ctx
        .eval::<Function, _>(UTIL_EXTRAS_JS)?
        .call((validators,))?;
    for name in [
        "MIMEType",
        "MIMEParams",
        "getSystemErrorMap",
        "getSystemErrorName",
        "getSystemErrorMessage",
        "convertProcessSignalToExitCode",
        "diff",
        "getCallSites",
        "getCallSite",
        "isArray",
        "_errnoException",
        "_exceptionWithHostPort",
        "aborted",
        "inherits",
        "callbackify",
        "_extend",
    ] {
        let value: Value = extras.get(name)?;
        default.set(name, value)?;
    }
    Ok(())
}

fn create_deprecate<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    ctx.eval::<Function, _>(
        r#"(function ({ invalidType, validateFunction }) {
  const warned = new Set();
  const proc = globalThis.process;
  return function deprecate(fn, message, code) {
    validateFunction(fn,"fn");
    if (code !== undefined && typeof code !== "string") {
      throw invalidType("code","of type string",code);
    }
    if (proc?.noDeprecation) return fn;
    let seen = false;
    function deprecated(...args) {
      if (!seen) {
        seen=true;
        if (code === undefined || !warned.has(code)) {
          if (code !== undefined) warned.add(code);
          proc?.emitWarning(message,"DeprecationWarning",code,deprecated);
        }
      }
      if (new.target) return Reflect.construct(fn,args,new.target);
      return Reflect.apply(fn,this,args);
    }
    Object.setPrototypeOf(deprecated,fn);
    if (fn.prototype) deprecated.prototype=fn.prototype;
    return deprecated;
  };
})"#,
    )?
    .call((lexe_utils::error::validators(ctx)?,))
}

/// States for the dotenv / `util.parseEnv` state machine (Node 24.3).
///
/// Quoted variants document the machine; quote bodies are resolved via
/// lookahead in `BeforeValue` (closed → multi-line; unclosed → until NL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum ParseEnvState {
    LineStart,
    Key,
    BeforeValue,
    UnquotedValue,
    SingleQuotedValue,
    DoubleQuotedValue,
    BacktickValue,
    AfterQuotedValue,
    Comment,
}

fn is_env_ws(c: char) -> bool {
    c == ' ' || c == '\t' || c == '\u{0c}'
}

/// Find the relative index of a closing quote in `rest`.
///
/// Node 24.3 does **not** treat `\"` as an escaped closer — the first matching
/// quote character ends the value (so `A="a\"b"` yields value `a\`).
fn find_closing_quote(rest: &[char], opener: char) -> Option<usize> {
    rest.iter().position(|&ch| ch == opener)
}

/// Node 24.3 `util.parseEnv` double-quote expansion: only `\n` is converted
/// to a newline. All other escape sequences (including `\r`, `\t`, `\"`, `\\`)
/// are left as literal two-character sequences in the value.
fn expand_double_quoted_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                },
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn normalize_env_key(raw_key: &str) -> Option<String> {
    let mut k = raw_key.trim().to_string();
    if let Some(rest) = k.strip_prefix("export ") {
        k = rest.trim().to_string();
    }
    if k.is_empty() {
        None
    } else {
        Some(k)
    }
}

fn store_pair(store: &mut HashMap<String, String>, raw_key: &str, value: String) {
    if let Some(k) = normalize_env_key(raw_key) {
        store.insert(k, value);
    }
}

/// Parse dotenv-style content into key/value pairs (later keys win).
///
/// Behavior matches Node 24.3 `util.parseEnv` / `Dotenv::ParseContent`:
/// UTF-8 BOM, LF/CRLF, optional `export` prefix, quoted multi-line values
/// (when a closing quote exists later), `#` comments outside quotes, invalid
/// lines ignored. Unclosed quotes take only until the first newline (including
/// the opening quote), matching Node fixtures.
pub fn parse_env_content(content: &str) -> HashMap<String, String> {
    let mut store: HashMap<String, String> = HashMap::new();

    // Strip UTF-8 BOM and normalize CRLF → LF (Node strips all `\r`).
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let normalized: String = content.chars().filter(|&c| c != '\r').collect();
    let bytes = normalized.as_str();
    let chars: Vec<char> = bytes.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut state = ParseEnvState::LineStart;
    let mut key = String::new();
    let mut value = String::new();

    while i < len {
        let c = chars[i];
        match state {
            ParseEnvState::LineStart => {
                if c == '\n' || is_env_ws(c) {
                    i += 1;
                    continue;
                }
                if c == '#' {
                    state = ParseEnvState::Comment;
                    i += 1;
                    continue;
                }
                key.clear();
                value.clear();
                key.push(c);
                state = ParseEnvState::Key;
                i += 1;
            },
            ParseEnvState::Key => {
                if c == '\n' {
                    // Invalid line (no '=').
                    key.clear();
                    state = ParseEnvState::LineStart;
                    i += 1;
                } else if c == '=' {
                    state = ParseEnvState::BeforeValue;
                    i += 1;
                } else {
                    key.push(c);
                    i += 1;
                }
            },
            ParseEnvState::BeforeValue => {
                if c == '\n' {
                    store_pair(&mut store, &key, String::new());
                    key.clear();
                    value.clear();
                    state = ParseEnvState::LineStart;
                    i += 1;
                } else if is_env_ws(c) {
                    i += 1;
                } else if c == '\'' || c == '"' || c == '`' {
                    // Lookahead for closing quote (may span lines). Double quotes
                    // treat `\"` as escaped so the quote does not close.
                    // If no closer exists in the remaining content, take only until
                    // first newline including the opening quote (Node MULTI_NOT_VALID_QUOTE).
                    let opener = c;
                    let rest = &chars[i + 1..];
                    let close_rel = find_closing_quote(rest, opener);
                    if let Some(rel) = close_rel {
                        // Closed quote found (possibly multi-line).
                        let inner: String = rest[..rel].iter().collect();
                        let v = if opener == '"' {
                            expand_double_quoted_escapes(&inner)
                        } else {
                            inner
                        };
                        store_pair(&mut store, &key, v);
                        key.clear();
                        value.clear();
                        // Advance past opening quote + inner + closing quote.
                        i = i + 1 + rel + 1;
                        state = ParseEnvState::AfterQuotedValue;
                    } else {
                        // Unclosed: value is opening quote + content until newline/EOF.
                        let mut incomplete = String::new();
                        incomplete.push(opener);
                        i += 1; // skip opener
                        while i < len && chars[i] != '\n' {
                            incomplete.push(chars[i]);
                            i += 1;
                        }
                        store_pair(&mut store, &key, incomplete);
                        key.clear();
                        value.clear();
                        if i < len && chars[i] == '\n' {
                            i += 1;
                        }
                        state = ParseEnvState::LineStart;
                    }
                } else if c == '#' {
                    store_pair(&mut store, &key, String::new());
                    key.clear();
                    value.clear();
                    state = ParseEnvState::Comment;
                    i += 1;
                } else {
                    value.push(c);
                    state = ParseEnvState::UnquotedValue;
                    i += 1;
                }
            },
            ParseEnvState::UnquotedValue => {
                if c == '\n' {
                    let v = value.trim_end_matches(|ch: char| is_env_ws(ch)).to_string();
                    store_pair(&mut store, &key, v);
                    key.clear();
                    value.clear();
                    state = ParseEnvState::LineStart;
                    i += 1;
                } else if c == '#' {
                    let v = value.trim_end_matches(|ch: char| is_env_ws(ch)).to_string();
                    store_pair(&mut store, &key, v);
                    key.clear();
                    value.clear();
                    state = ParseEnvState::Comment;
                    i += 1;
                } else {
                    value.push(c);
                    i += 1;
                }
            },
            // Quoted states are entered only via BeforeValue lookahead; kept for
            // documentation of the machine. AfterQuotedValue handles the tail.
            ParseEnvState::SingleQuotedValue
            | ParseEnvState::DoubleQuotedValue
            | ParseEnvState::BacktickValue => {
                // Unreachable in normal flow — BeforeValue handles quotes.
                i += 1;
            },
            ParseEnvState::AfterQuotedValue => {
                // After closing quote: whitespace and `#` comments (and other junk) ignored until NL.
                if c == '\n' {
                    state = ParseEnvState::LineStart;
                    i += 1;
                } else if c == '#' {
                    state = ParseEnvState::Comment;
                    i += 1;
                } else {
                    i += 1;
                }
            },
            ParseEnvState::Comment => {
                if c == '\n' {
                    state = ParseEnvState::LineStart;
                }
                i += 1;
            },
        }
    }

    // EOF flush for unfinished unquoted / empty values.
    match state {
        ParseEnvState::BeforeValue => {
            store_pair(&mut store, &key, String::new());
        },
        ParseEnvState::UnquotedValue => {
            let v = value.trim_end_matches(|ch: char| is_env_ws(ch)).to_string();
            store_pair(&mut store, &key, v);
        },
        _ => {},
    }

    store
}

fn parse_env_js<'js>(
    ctx: Ctx<'js>,
    content: rquickjs::prelude::Opt<Value<'js>>,
) -> Result<Object<'js>> {
    let value = content.0.as_ref();
    let content = value
        .and_then(Value::as_string)
        .ok_or_else(|| lexe_utils::error::invalid_arg(&ctx, "content", "string", value))?;
    let content = content.to_string()?;
    let pairs = parse_env_content(&content);

    let obj = Object::new(ctx.clone())?;
    for (k, v) in pairs {
        if k != "__proto__" {
            obj.prop(
                k,
                rquickjs::object::Property::from(v)
                    .enumerable()
                    .configurable()
                    .writable(),
            )?;
        }
    }
    Ok(obj)
}

fn create_is_deep_strict_equal<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    ctx.eval(
        r#"(function () {
  const objectToString = Object.prototype.toString;
  const hasOwn = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
  const isObjectLike = (v) => typeof v === "object" && v !== null;
  const tagOf = (v) => objectToString.call(v).slice(8, -1);

  function ownEnumerableKeys(obj) {
    const keys = Object.keys(obj);
    for (const sym of Object.getOwnPropertySymbols(obj)) {
      if (Object.getOwnPropertyDescriptor(obj, sym).enumerable) keys.push(sym);
    }
    return keys;
  }

  function bytesEqual(x, y) {
    if (x.length !== y.length) return false;
    for (let i = 0; i < x.length; i++) if (x[i] !== y[i]) return false;
    return true;
  }

  function viewBytes(view) {
    return new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
  }

  function keysEqual(a, b, keysA, keysB, seen) {
    if (keysA.length !== keysB.length) return false;
    const remaining = keysB.slice();
    for (const ka of keysA) {
      const idx = remaining.indexOf(ka);
      if (idx === -1) return false;
      remaining.splice(idx, 1);
      if (!inner(a[ka], b[ka], seen)) return false;
    }
    return true;
  }

  function mapsEqual(a, b, seen) {
    if (a.size !== b.size) return false;
    const bEntries = Array.from(b.entries());
    const used = new Array(bEntries.length).fill(false);
    for (const [ak, av] of a.entries()) {
      let found = false;
      for (let i = 0; i < bEntries.length; i++) {
        if (used[i]) continue;
        if (inner(ak, bEntries[i][0], seen) && inner(av, bEntries[i][1], seen)) {
          used[i] = true;
          found = true;
          break;
        }
      }
      if (!found) return false;
    }
    return true;
  }

  function setsEqual(a, b, seen) {
    if (a.size !== b.size) return false;
    const bItems = Array.from(b);
    const used = new Array(bItems.length).fill(false);
    for (const av of a) {
      let found = false;
      for (let i = 0; i < bItems.length; i++) {
        if (used[i]) continue;
        if (inner(av, bItems[i], seen)) {
          used[i] = true;
          found = true;
          break;
        }
      }
      if (!found) return false;
    }
    return true;
  }

  const boxed = {
    Number: Number.prototype.valueOf, String: String.prototype.valueOf,
    Boolean: Boolean.prototype.valueOf, BigInt: BigInt.prototype.valueOf,
    Symbol: Symbol.prototype.valueOf
  };
  function inner(a, b, seen) {
    if (Object.is(a, b)) return true;
    if (!isObjectLike(a) || !isObjectLike(b)) return false;

    for (const pair of seen) {
      if (pair[0] === a && pair[1] === b) return true;
    }

    const tagA = tagOf(a);
    const tagB = tagOf(b);
    if (tagA !== tagB) return false;
    if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;

    const nextSeen = seen.concat([[a, b]]);

    switch (tagA) {
      case "Date":
        if (!Object.is(a.getTime(), b.getTime())) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "RegExp":
        if (a.source !== b.source || a.flags !== b.flags) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "Number":
      case "String":
      case "Boolean":
      case "BigInt":
      case "Symbol":
        // A forged @@toStringTag or prototype does not confer the
        // internal slot of a boxed primitive. Never invoke user valueOf.
        try {
          const unbox = boxed[tagA];
          if (!Object.is(unbox.call(a), unbox.call(b))) return false;
        } catch {
          return false;
        }
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "ArrayBuffer":
      case "SharedArrayBuffer":
        if (a.byteLength !== b.byteLength) return false;
        if (!bytesEqual(new Uint8Array(a), new Uint8Array(b))) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "DataView":
        if (a.byteLength !== b.byteLength) return false;
        if (!bytesEqual(viewBytes(a), viewBytes(b))) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "Error":
        if (a.name !== b.name || a.message !== b.message) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "Promise":
      case "WeakMap":
      case "WeakSet":
        return false;
      case "Map":
        if (!mapsEqual(a, b, nextSeen)) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "Set":
        if (!setsEqual(a, b, nextSeen)) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      case "URL":
        if (a.href !== b.href) return false;
        return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
      default:
        break;
    }

    if (ArrayBuffer.isView(a)) {
      if (a.byteLength !== b.byteLength) return false;
      if (!bytesEqual(viewBytes(a), viewBytes(b))) return false;
      const isIndex = (k) => typeof k !== "symbol" && /^\d+$/.test(String(k));
      const extraA = ownEnumerableKeys(a).filter((k) => !isIndex(k));
      const extraB = ownEnumerableKeys(b).filter((k) => !isIndex(k));
      return keysEqual(a, b, extraA, extraB, nextSeen);
    }

    if (Array.isArray(a)) {
      if (a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (hasOwn(a, i) !== hasOwn(b, i)) return false;
        if (hasOwn(a, i) && !inner(a[i], b[i], nextSeen)) return false;
      }
      const isIndex = (k) => typeof k !== "symbol" && /^\d+$/.test(String(k));
      const extraA = ownEnumerableKeys(a).filter((k) => !isIndex(k));
      const extraB = ownEnumerableKeys(b).filter((k) => !isIndex(k));
      return keysEqual(a, b, extraA, extraB, nextSeen);
    }

    return keysEqual(a, b, ownEnumerableKeys(a), ownEnumerableKeys(b), nextSeen);
  }

  return function isDeepStrictEqual(val1, val2) {
    return inner(val1, val2, []);
  };
})()"#,
    )
}

fn create_strip_vt_control_characters<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    // ANSI/VT stripper aligned with Node's inspect.stripVTControlCharacters.
    ctx.eval(
        r#"(function () {
  // Consume whole OSC strings before CSI/escape commands. An OSC may
  // end with BEL, ST or ESC followed by backslash.
  const VT = /(?:\x1b\]|\x9d)[^\x07\x1b\x9c]*(?:\x07|\x1b\\|\x9c)|(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|\x1b[()][0-2A-Z]|\x1b[78=>DEHMNOZc]/g;
  return function stripVTControlCharacters(str) {
    if (typeof str !== "string") {
      throw new TypeError('The "str" argument must be of type string. Received type ' + typeof str);
    }
    if (str.indexOf("\u001B") === -1 && str.indexOf("\u009B") === -1 && str.indexOf("\u009D") === -1) return str;
    return str.replace(VT, "");
  };
})()"#,
    )
}

fn create_style_text<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    // Node 24.3 util.styleText — named styles only, strict text/options/stream checks.
    // Color enable reuses stream.getColorDepth / hasColors / isTTY (no duplicate env logic).
    ctx.eval(
        r##"(function () {
  const styles = {
    reset: [0, 0],
    bold: [1, 22],
    dim: [2, 22],
    italic: [3, 23],
    underline: [4, 24],
    blink: [5, 25],
    inverse: [7, 27],
    hidden: [8, 28],
    strikethrough: [9, 29],
    doubleunderline: [21, 24],
    black: [30, 39],
    red: [31, 39],
    green: [32, 39],
    yellow: [33, 39],
    blue: [34, 39],
    magenta: [35, 39],
    cyan: [36, 39],
    white: [37, 39],
    bgBlack: [40, 49],
    bgRed: [41, 49],
    bgGreen: [42, 49],
    bgYellow: [43, 49],
    bgBlue: [44, 49],
    bgMagenta: [45, 49],
    bgCyan: [46, 49],
    bgWhite: [47, 49],
    framed: [51, 54],
    overlined: [53, 55],
    gray: [90, 39],
    grey: [90, 39],
    redBright: [91, 39],
    greenBright: [92, 39],
    yellowBright: [93, 39],
    blueBright: [94, 39],
    magentaBright: [95, 39],
    cyanBright: [96, 39],
    whiteBright: [97, 39],
    bgGray: [100, 49],
    bgGrey: [100, 49],
    bgRedBright: [101, 49],
    bgGreenBright: [102, 49],
    bgYellowBright: [103, 49],
    bgBlueBright: [104, 49],
    bgMagentaBright: [105, 49],
    bgCyanBright: [106, 49],
    bgWhiteBright: [107, 49],
  };

  function openClose(codes) {
    return {
      open: "\u001b[" + codes[0] + "m",
      close: "\u001b[" + codes[1] + "m",
    };
  }

  function replaceClose(str, close, open) {
    let i = str.indexOf(close);
    if (i === -1) return str;
    let result = "";
    let cursor = 0;
    while (i !== -1) {
      result += str.substring(cursor, i) + close + open;
      cursor = i + close.length;
      i = str.indexOf(close, cursor);
    }
    return result + str.substring(cursor);
  }

  // Accept real Node/Lexe streams; reject plain {isTTY:true} objects.
  function isStreamLike(obj) {
    if (!obj || typeof obj !== "object") return false;
    // Classic Node streams / Lexe tty WriteStream (write+on) / Readable (pipe+on)
    if (typeof obj.write === "function" && typeof obj.on === "function") return true;
    if (typeof obj.pipe === "function" && typeof obj.on === "function") return true;
    // Web streams
    if (typeof obj.getReader === "function" && typeof obj.cancel === "function") return true;
    if (typeof obj.getWriter === "function" && typeof obj.abort === "function") return true;
    return false;
  }

  // Reuse stream.getColorDepth / hasColors / isTTY — mirrors internal/util/colors.shouldColorize.
  function shouldColorize(stream) {
    const env = (globalThis.process && process.env) || {};
    if (env.FORCE_COLOR !== undefined) {
      if (typeof stream?.getColorDepth === "function") {
        return stream.getColorDepth() > 2;
      }
      if (typeof stream?.hasColors === "function") {
        return stream.hasColors();
      }
      // FORCE_COLOR set: colorize unless TERM=dumb and no depth helper.
      return env.TERM !== "dumb";
    }
    if (stream && typeof stream.hasColors === "function") {
      return stream.hasColors();
    }
    return !!(stream && stream.isTTY && (
      typeof stream.getColorDepth === "function" ? stream.getColorDepth() > 2 : true
    ));
  }

  function styleText(format, text, options) {
    // text MUST be a string — never coerce with String(text).
    if (typeof text !== "string") {
      throw new TypeError(
        'The "text" argument must be of type string. Received type ' + typeof text
      );
    }

    // Node 24.3: null options is TypeError (not coerced to {}).
    if (options === null) {
      throw new TypeError(
        'The "options" argument must be of type object. Received null'
      );
    }
    if (options === undefined) {
      options = {};
    } else if (typeof options !== "object" || Array.isArray(options)) {
      throw new TypeError(
        'The "options" argument must be of type object. Received type ' + typeof options
      );
    }

    const validateStream = options.validateStream !== undefined ? options.validateStream : true;
    if (typeof validateStream !== "boolean") {
      throw new TypeError(
        'The "options.validateStream" property must be of type boolean. Received type ' +
          typeof validateStream
      );
    }

    let skipColorize = false;
    if (validateStream) {
      const stream =
        options.stream !== undefined && options.stream !== null
          ? options.stream
          : globalThis.process && process.stdout;
      if (!isStreamLike(stream)) {
        throw new TypeError(
          'The "options.stream" property must be an instance of Readable, Writable, or Stream'
        );
      }
      skipColorize = !shouldColorize(stream);
    }

    const formats = Array.isArray(format) ? format : [format];
    let openCodes = "";
    let closeCodes = "";
    let processed = text;

    // Only named styles from the table (no #hex / "none" extensions).
    for (let i = 0; i < formats.length; i++) {
      const key = formats[i];
      if (typeof key !== "string") {
        throw new TypeError(
          'The "format" argument must be of type string or an array of strings'
        );
      }
      if (key.charAt(0) === "#") {
        throw new TypeError(
          'The "format" argument must be a valid named style (hex colors are not supported). Received \'' +
            key +
            "'"
        );
      }
      const codes = styles[key];
      if (!codes) {
        throw new TypeError(
          'The "format" argument must be one of: ' +
            Object.keys(styles).join(", ") +
            ". Received '" +
            key +
            "'"
        );
      }
      if (skipColorize) continue;
      const sc = openClose(codes);
      openCodes += sc.open;
      closeCodes = sc.close + closeCodes;
      processed = replaceClose(processed, sc.close, sc.open);
    }

    if (skipColorize) return text;
    return openCodes + processed + closeCodes;
  }

  return styleText;
})()"##,
    )
}

use lexe_utils::class::internal_tag_for_value;

fn install_type_predicates(ctx: &Ctx<'_>) -> Result<()> {
    let globals = ctx.globals();
    if globals.contains_key("__lexeInternalTag")? {
        return Ok(());
    }

    globals.prop(
        "__lexeInternalTag",
        Property::from(Func::from(|value: Value| internal_tag_for_value(&value)))
            .writable()
            .configurable(),
    )?;
    globals.prop(
        "__lexeIsProxy",
        Property::from(Func::from(|value: Value| value.is_proxy()))
            .writable()
            .configurable(),
    )?;
    globals.prop(
        "__lexeIsPromise",
        Property::from(Func::from(|value: Value| value.is_promise()))
            .writable()
            .configurable(),
    )?;
    globals.prop(
        "__lexeIsArrayBuffer",
        Property::from(Func::from(|value: Value| {
            ArrayBuffer::from_value(value).is_some()
        }))
        .writable()
        .configurable(),
    )?;
    // `JS_CLASS_SHARED_ARRAY_BUFFER` (21) is distinct from `JS_CLASS_ARRAY_BUFFER` (20)
    // and cannot be spoofed via `.constructor` overrides.
    globals.prop(
        "__lexeIsSharedArrayBuffer",
        Property::from(Func::from(|value: Value| {
            internal_tag_for_value(&value) == "SharedArrayBuffer"
        }))
        .writable()
        .configurable(),
    )?;
    Ok(())
}

fn inspect_value<'js>(
    ctx: Ctx<'js>,
    value: Value<'js>,
    options: Opt<Value<'js>>,
    depth: Opt<Value<'js>>,
    colors: Opt<Value<'js>>,
) -> Result<String> {
    let mut format_opts = if let Some(opts_val) = options.0 {
        if let Some(obj) = opts_val.as_object() {
            FormatOptions::from_js_options(&ctx, false, false, Some(obj))?
        } else if let Some(show_hidden) = opts_val.as_bool() {
            let color = colors.0.and_then(|v| v.as_bool()).unwrap_or(false);
            let mut opts = FormatOptions::new(&ctx, color, false)?;
            opts.show_hidden = show_hidden;
            if let Some(depth_val) = depth.0 {
                if depth_val.is_null() {
                    opts.max_depth = None;
                } else if let Some(n) = depth_val.as_number() {
                    if n.is_infinite() && n.is_sign_positive() {
                        opts.max_depth = None;
                    } else if n.is_finite() {
                        opts.max_depth = Some(n.floor() as i64);
                    }
                }
            }
            opts
        } else {
            FormatOptions::new(&ctx, false, false)?
        }
    } else {
        FormatOptions::new(&ctx, false, false)?
    };
    format_inspect(&ctx, value, &mut format_opts)
}

fn format_with_options<'js>(
    ctx: Ctx<'js>,
    options: Value<'js>,
    args: rquickjs::prelude::Rest<Value<'js>>,
) -> Result<String> {
    let Some(opts_obj) = options
        .as_object()
        .filter(|o| !o.is_function() && !o.is_array())
    else {
        let invalid: Function = lexe_utils::error::validators(&ctx)?.get("invalidType")?;
        return Err(ctx.throw(invalid.call(("inspectOptions", "of type object", options))?));
    };
    let mut format_opts = FormatOptions::from_js_options(&ctx, false, false, Some(opts_obj))?;
    format_values_with_options(&ctx, args, &mut format_opts)
}

fn format_export<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<String> {
    let default_options = ctx
        .globals()
        .get::<_, Object>("__lexeInspectForCustom")
        .and_then(|obj| obj.get::<_, Function>("fn"))
        .and_then(|inspect| inspect.get::<_, Object>("defaultOptions"))
        .ok();
    let mut options = FormatOptions::from_js_options(&ctx, false, false, default_options.as_ref())?;
    format_values_with_options(&ctx, args, &mut options)
}

/// `util.parseArgs` implementation aligned with Node 24 CLI argument parsing.
const PARSE_ARGS_JS: &str = include_str!("parse_args.js");

fn create_parse_args<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    ctx.eval(PARSE_ARGS_JS)
}

/// Install `util.inspect.custom` on the five built-ins that define one in Node.
const INSPECT_CUSTOM_JS: &str = include_str!("inspect_custom.js");

fn install_custom_inspect<'js>(
    ctx: &Ctx<'js>,
    symbol: Symbol<'js>,
    inspect_fn: Value<'js>,
) -> Result<()> {
    let factory: Function<'js> = ctx.eval(INSPECT_CUSTOM_JS)?;
    let installer: Function<'js> = factory.call((symbol,))?;
    installer.call::<_, ()>((inspect_fn,))?;
    Ok(())
}

pub fn define_text_encoding_constructors(ctx: &Ctx<'_>) -> Result<()> {
    let globals = ctx.globals();
    if globals.contains_key("TextEncoder")? && globals.contains_key("TextDecoder")? {
        return Ok(());
    }

    Class::<TextEncoder>::define(&globals)?;
    Class::<TextDecoder>::define(&globals)?;
    ctx.eval::<(), _>(r#"(() => {
      for (const ctor of [TextEncoder, TextDecoder]) {
        Object.defineProperty(ctor.prototype, Symbol.toStringTag, {
          value: ctor.name, configurable: true
        });
        for (const key of Object.getOwnPropertyNames(ctor.prototype)) {
          if (key !== "constructor") Object.defineProperty(ctor.prototype, key, { enumerable: true });
        }
      }
    })()"#)?;
    Ok(())
}

fn install_transferable_abort<'js>(ctx: &Ctx<'js>, default: &Object<'js>) -> Result<()> {
    let installer: Function<'js> = ctx.eval(
        r#"(function(target) {
  target.transferableAbortController = function transferableAbortController() {
    if (typeof globalThis.__lexeTransferableAbortController !== "function") {
      throw new Error("AbortController is unavailable in this build");
    }
    return globalThis.__lexeTransferableAbortController();
  };
  target.transferableAbortSignal = function transferableAbortSignal(signal) {
    if (typeof AbortSignal !== "function" || !(signal instanceof AbortSignal)) {
      const err = new TypeError('The "signal" argument must be an instance of AbortSignal.');
      err.code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    return globalThis.__lexeTransferableAbortSignal(signal);
  };
  for (const key of ["aborted", "transferableAbortController", "transferableAbortSignal"]) {
    const value = target[key];
    Object.defineProperty(target, key, { get: () => value, configurable: true, enumerable: true });
  }
})"#,
    )?;
    installer.call::<_, ()>((default.clone(),))
}

pub struct UtilModule;

impl ModuleDef for UtilModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare(stringify!(TextDecoder))?;
        declare.declare(stringify!(TextEncoder))?;
        declare.declare("format")?;
        declare.declare("inherits")?;
        declare.declare("promisify")?;
        declare.declare("inspect")?;
        declare.declare("formatWithOptions")?;
        declare.declare("MIMEType")?;
        declare.declare("MIMEParams")?;
        declare.declare("getSystemErrorMap")?;
        declare.declare("getSystemErrorName")?;
        declare.declare("getSystemErrorMessage")?;
        declare.declare("convertProcessSignalToExitCode")?;
        declare.declare("diff")?;
        declare.declare("getCallSites")?;
        declare.declare("getCallSite")?;
        declare.declare("isArray")?;
        declare.declare("_errnoException")?;
        declare.declare("_exceptionWithHostPort")?;
        declare.declare("aborted")?;
        declare.declare("transferableAbortController")?;
        declare.declare("transferableAbortSignal")?;
        declare.declare("callbackify")?;
        declare.declare("_extend")?;
        declare.declare("debuglog")?;
        declare.declare("debug")?;
        declare.declare("toUSVString")?;
        declare.declare("types")?;
        declare.declare("deprecate")?;
        declare.declare("styleText")?;
        declare.declare("stripVTControlCharacters")?;
        declare.declare("isDeepStrictEqual")?;
        declare.declare("parseArgs")?;
        declare.declare("parseEnv")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            install_type_predicates(ctx)?;
            let globals = ctx.globals();

            let encoder: Function = globals.get(stringify!(TextEncoder))?;
            let decoder: Function = globals.get(stringify!(TextDecoder))?;
            let promisify = create_promisify(ctx)?;
            let to_usv_string = create_to_usv_string(ctx)?;
            let debuglog = create_debuglog(ctx)?;
            let types = get_or_create_types_object(ctx)?;
            let deprecate = create_deprecate(ctx)?;
            let style_text = create_style_text(ctx)?;
            let strip_vt = create_strip_vt_control_characters(ctx)?;
            let is_deep_strict_equal = create_is_deep_strict_equal(ctx)?;
            let parse_args = create_parse_args(ctx)?;

            default.set(stringify!(TextEncoder), encoder)?;
            default.set(stringify!(TextDecoder), decoder)?;
            default.set("format", Func::from(format_export))?;
            default.set("promisify", promisify)?;
            default.set("inspect", Func::from(inspect_value))?;
            // Node attaches these to the `inspect` function itself; callers read
            // `util.inspect.colors.red[0]` and `inspect.defaultOptions.depth`.
            attach_inspect_metadata(ctx, default)?;
            default.set("formatWithOptions", Func::from(format_with_options))?;
            install_util_extras(ctx, default)?;
            default.set("debuglog", debuglog.clone())?;
            default.set("debug", debuglog)?;
            default.set("toUSVString", to_usv_string)?;
            default.set("types", types)?;
            default.set("deprecate", deprecate)?;
            default.set("styleText", style_text)?;
            default.set("stripVTControlCharacters", strip_vt)?;
            default.set("isDeepStrictEqual", is_deep_strict_equal)?;
            default.set("parseArgs", parse_args)?;
            default.set("parseEnv", Func::from(parse_env_js))?;
            install_transferable_abort(ctx, default)?;
            let inspect_symbol =
                Symbol::new_global(ctx.clone(), CUSTOM_INSPECT_SYMBOL_DESCRIPTION)?;
            let inspect_value: Value = default.get("inspect")?;
            inspect_value
                .as_object()
                .expect("inspect export")
                .set("custom", inspect_symbol.clone())?;

            let set_custom_inspect_global: Function = ctx.eval(
                r#"(function (fn) {
  Object.defineProperty(globalThis, "__lexeInspectForCustom", {
    value: { fn },
    writable: true,
    enumerable: false,
    configurable: true,
  });
})"#,
            )?;
            set_custom_inspect_global.call::<_, ()>((inspect_value.clone(),))?;

            // Give the five built-ins that have `util.inspect.custom` in Node a
            // function-form implementation. See `inspect_custom.js`.
            install_custom_inspect(ctx, inspect_symbol, inspect_value)?;

            Ok(())
        })
    }
}

impl From<UtilModule> for ModuleInfo<UtilModule> {
    fn from(val: UtilModule) -> Self {
        ModuleInfo {
            name: "util",
            module: val,
        }
    }
}

/// `require("util/types")` / `require("node:util/types")` — same object as `util.types`.
pub struct UtilTypesModule;

impl ModuleDef for UtilTypesModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("isProxy")?;
        declare.declare("isPromise")?;
        declare.declare("isArrayBuffer")?;
        declare.declare("isAnyArrayBuffer")?;
        declare.declare("isSharedArrayBuffer")?;
        declare.declare("isTypedArray")?;
        declare.declare("isDataView")?;
        declare.declare("isArrayBufferView")?;
        declare.declare("isUint8Array")?;
        declare.declare("isUint8ClampedArray")?;
        declare.declare("isUint16Array")?;
        declare.declare("isUint32Array")?;
        declare.declare("isInt8Array")?;
        declare.declare("isInt16Array")?;
        declare.declare("isInt32Array")?;
        declare.declare("isFloat16Array")?;
        declare.declare("isFloat32Array")?;
        declare.declare("isFloat64Array")?;
        declare.declare("isBigInt64Array")?;
        declare.declare("isBigUint64Array")?;
        declare.declare("isDate")?;
        declare.declare("isRegExp")?;
        declare.declare("isMap")?;
        declare.declare("isSet")?;
        declare.declare("isWeakMap")?;
        declare.declare("isWeakSet")?;
        declare.declare("isMapIterator")?;
        declare.declare("isSetIterator")?;
        declare.declare("isArgumentsObject")?;
        declare.declare("isNativeError")?;
        declare.declare("isStringObject")?;
        declare.declare("isNumberObject")?;
        declare.declare("isBooleanObject")?;
        declare.declare("isBigIntObject")?;
        declare.declare("isSymbolObject")?;
        declare.declare("isBoxedPrimitive")?;
        declare.declare("isAsyncFunction")?;
        declare.declare("isGeneratorFunction")?;
        declare.declare("isGeneratorObject")?;
        declare.declare("isExternal")?;
        declare.declare("isKeyObject")?;
        declare.declare("isCryptoKey")?;
        declare.declare("isModuleNamespaceObject")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        // Export the shared types object as `default` so CJS `require("util/types")`
        // returns the same object as `require("util").types` (builtin interop merges
        // named exports onto the default object when it is an object).
        let types = get_or_create_types_object(ctx)?;
        for key in types.keys::<String>() {
            let key = key?;
            let value: Value = types.get(&key)?;
            exports.export(key.as_str(), value)?;
        }
        exports.export("default", types)?;
        Ok(())
    }
}

impl From<UtilTypesModule> for ModuleInfo<UtilTypesModule> {
    fn from(val: UtilTypesModule) -> Self {
        ModuleInfo {
            name: "util/types",
            module: val,
        }
    }
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    define_text_encoding_constructors(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_basic_and_comments() {
        let m = parse_env_content(
            r#"
A="x#y" # tail
B="one
two"
C=plain # comment
D='a#b'
export E=value
DUP=first
DUP=second
# full line comment
INVALID_LINE
=emptykey
"#,
        );
        assert_eq!(m.get("A").map(String::as_str), Some("x#y"));
        assert_eq!(m.get("B").map(String::as_str), Some("one\ntwo"));
        assert_eq!(m.get("C").map(String::as_str), Some("plain"));
        assert_eq!(m.get("D").map(String::as_str), Some("a#b"));
        assert_eq!(m.get("E").map(String::as_str), Some("value"));
        assert_eq!(m.get("DUP").map(String::as_str), Some("second"));
        assert!(!m.contains_key("INVALID_LINE"));
    }

    #[test]
    fn parse_env_double_quote_escapes() {
        // Node 24.3: only `\n` expands inside double quotes.
        // A="a\tb" → "a\\tb", A="a\rb" → "a\\rb", A="a\\b" → "a\\\\b",
        // A="a\"b" → value "a\\" (quote ends value early when unescaped).
        assert_eq!(
            parse_env_content("A=\"a\\nb\"")
                .get("A")
                .map(String::as_str),
            Some("a\nb")
        );
        assert_eq!(
            parse_env_content("A=\"a\\tb\"")
                .get("A")
                .map(String::as_str),
            Some(r"a\tb")
        );
        assert_eq!(
            parse_env_content("A=\"a\\rb\"")
                .get("A")
                .map(String::as_str),
            Some(r"a\rb")
        );
        assert_eq!(
            parse_env_content("A=\"a\\\\b\"")
                .get("A")
                .map(String::as_str),
            Some(r"a\\b")
        );
        // `\"` is NOT an escape in Node: the quote closes the string.
        // A="a\"b" → key A value "a\\" then junk `b"` ignored / separate.
        let m_quote = parse_env_content("A=\"a\\\"b\"");
        assert_eq!(m_quote.get("A").map(String::as_str), Some(r"a\"));
        let m2 = parse_env_content("S='a\\nb'");
        assert_eq!(m2.get("S").map(String::as_str), Some(r"a\nb"));
    }

    #[test]
    fn parse_env_export_and_empty() {
        let m = parse_env_content("export FOO = bar\nEMPTY=\nKEY_ONLY_COMMENT=# c\n");
        assert_eq!(m.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(m.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(m.get("KEY_ONLY_COMMENT").map(String::as_str), Some(""));
    }

    #[test]
    fn parse_env_crlf_and_bom() {
        let m = parse_env_content("\u{feff}A=1\r\nB=2\r\n");
        assert_eq!(m.get("A").map(String::as_str), Some("1"));
        assert_eq!(m.get("B").map(String::as_str), Some("2"));
    }

    #[test]
    fn parse_env_unclosed_quote_until_newline() {
        let m =
            parse_env_content("MULTI_NOT_VALID_QUOTE=\"\nMULTI_NOT_VALID=THIS\nIS NOT MULTILINE\n");
        assert_eq!(
            m.get("MULTI_NOT_VALID_QUOTE").map(String::as_str),
            Some("\"")
        );
        assert_eq!(m.get("MULTI_NOT_VALID").map(String::as_str), Some("THIS"));
    }

    #[test]
    fn parse_env_equals_in_value() {
        let m = parse_env_content("A=\"B=C\"\nB=C=D\n");
        assert_eq!(m.get("A").map(String::as_str), Some("B=C"));
        assert_eq!(m.get("B").map(String::as_str), Some("C=D"));
    }

    #[test]
    fn parse_env_backticks_and_spaced() {
        let m = parse_env_content(
            "BACKTICKS=`backticks`\nSPACED_KEY = parsed\nTRIM=    some spaced out string\n",
        );
        assert_eq!(m.get("BACKTICKS").map(String::as_str), Some("backticks"));
        assert_eq!(m.get("SPACED_KEY").map(String::as_str), Some("parsed"));
        assert_eq!(
            m.get("TRIM").map(String::as_str),
            Some("some spaced out string")
        );
    }

    #[tokio::test]
    async fn style_text_strict_validation() {
        use lexe_test::test_async_with;
        use rquickjs::CatchResultExt;

        test_async_with(|ctx| {
            Box::pin(async move {
                let style_text = create_style_text(&ctx).unwrap();

                // Single style, validateStream=false
                let styled: String = style_text
                    .call(("red", "hi", rquickjs::Object::new(ctx.clone()).and_then(
                        |o| {
                            o.set("validateStream", false)?;
                            Ok(o)
                        },
                    )
                    .unwrap()))
                    .unwrap();
                assert!(styled.contains("hi"));
                assert!(styled.contains('\u{001b}'));

                // Style array
                let opts = rquickjs::Object::new(ctx.clone()).unwrap();
                opts.set("validateStream", false).unwrap();
                let multi: String = style_text
                    .call((vec!["bold", "red"], "x", opts))
                    .unwrap();
                assert!(multi.contains("x"));
                assert!(multi.contains('\u{001b}'));

                // Non-string text (number) must throw — no String(text) coercion
                let opts = rquickjs::Object::new(ctx.clone()).unwrap();
                opts.set("validateStream", false).unwrap();
                let err = style_text
                    .call::<_, String>(("red", 42, opts))
                    .catch(&ctx)
                    .unwrap_err();
                assert!(
                    err.to_string().contains("text") || err.to_string().contains("string"),
                    "got: {err}"
                );

                // Illegal style
                let opts = rquickjs::Object::new(ctx.clone()).unwrap();
                opts.set("validateStream", false).unwrap();
                let err = style_text
                    .call::<_, String>(("not-a-style", "t", opts))
                    .catch(&ctx)
                    .unwrap_err();
                assert!(err.to_string().contains("format"), "got: {err}");

                // Hex style rejected
                let opts = rquickjs::Object::new(ctx.clone()).unwrap();
                opts.set("validateStream", false).unwrap();
                let err = style_text
                    .call::<_, String>(("#ff0000", "t", opts))
                    .catch(&ctx)
                    .unwrap_err();
                assert!(
                    err.to_string().contains("format") || err.to_string().contains("hex"),
                    "got: {err}"
                );

                // Fake stream {isTTY:true} rejected when validateStream=true
                let opts: rquickjs::Object = ctx
                    .eval(
                        r#"(function(){ return { stream: { isTTY: true } }; })()"#,
                    )
                    .unwrap();
                let err = style_text
                    .call::<_, String>(("red", "t", opts))
                    .catch(&ctx)
                    .unwrap_err();
                assert!(
                    err.to_string().contains("stream") || err.to_string().contains("Stream"),
                    "got: {err}"
                );

                // Real stream-like object (write+on) accepted; isTTY false → plain text
                let opts: rquickjs::Object = ctx
                    .eval(
                        r#"(function(){
                      const stream = {
                        isTTY: false,
                        write() {},
                        on() {},
                        hasColors() { return false; },
                        getColorDepth() { return 1; },
                      };
                      return { stream, validateStream: true };
                    })()"#,
                    )
                    .unwrap();
                let plain: String = style_text.call(("red", "plain", opts)).unwrap();
                assert_eq!(plain, "plain");

                // validateStream=false ignores fake stream
                let opts: rquickjs::Object = ctx
                    .eval(
                        r#"(function(){ return { stream: { isTTY: true }, validateStream: false }; })()"#,
                    )
                    .unwrap();
                let ok: String = style_text.call(("green", "ok", opts)).unwrap();
                assert!(ok.contains("ok"));
                assert!(ok.contains('\u{001b}'));
            })
        })
        .await;
    }

    #[tokio::test]
    async fn internal_tag_matches_quickjs_class_ids() {
        use lexe_test::test_async_with;

        test_async_with(|ctx| {
            Box::pin(async move {
                let cases = [
                    ("new Map()", "Map"),
                    ("new Set()", "Set"),
                    ("new WeakMap()", "WeakMap"),
                    ("new WeakSet()", "WeakSet"),
                    ("new Date()", "Date"),
                    ("/a/", "RegExp"),
                    ("new ArrayBuffer(4)", "ArrayBuffer"),
                    ("new SharedArrayBuffer(4)", "SharedArrayBuffer"),
                    ("new DataView(new ArrayBuffer(4))", "DataView"),
                    ("new Uint8Array(4)", "Uint8Array"),
                    ("new Uint8ClampedArray(4)", "Uint8ClampedArray"),
                    ("new BigInt64Array(1)", "BigInt64Array"),
                    ("new BigUint64Array(1)", "BigUint64Array"),
                    ("new Map().entries()", "Map Iterator"),
                    ("new Set().values()", "Set Iterator"),
                    (
                        "((function(a){ 'use strict'; return arguments; })(1))",
                        "Arguments",
                    ),
                    ("((function(a){ return arguments; })(1))", "Arguments"),
                    ("async function(){}", "AsyncFunction"),
                    ("function*(){}", "GeneratorFunction"),
                    ("(function*(){})()", "Generator"),
                    ("async function*(){}", "AsyncGeneratorFunction"),
                    ("(async function*(){})()", "AsyncGenerator"),
                    ("Object(1n)", "BigInt"),
                    ("Object(Symbol('s'))", "Symbol"),
                ];
                for (expr, expected) in cases {
                    let val: Value = ctx.eval(format!("({expr})")).unwrap();
                    assert_eq!(internal_tag_for_value(&val), expected, "expr={expr}");
                }
            })
        })
        .await;
    }
}
