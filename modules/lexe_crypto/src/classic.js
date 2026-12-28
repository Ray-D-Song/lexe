// The public Node stream APIs share the same incremental native contexts
// as the direct update/digest and update/final APIs.
(function installCrypto(crypto, validators, keyTypes) {
  "use strict";
  const { invalidType, coded, outOfRange, validateFunction, received } = validators;
  const bytes = "of type string or an instance of Buffer, TypedArray, or DataView";
  const string = (name, value) => {
    if (typeof value !== "string") throw invalidType(name, "of type string", value);
    return value;
  };
  const object = (name, value) => {
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      throw invalidType(name, "of type object", value);
    }
  };
  function integer(name, n, min = 0, max = 0xffffffff) {
    if (typeof n !== "number") throw invalidType(name, "of type number", n);
    if (!Number.isInteger(n)) throw outOfRange(name, "an integer", n);
    if (n < min || n > max) throw outOfRange(name, `>= ${min} && <= ${max}`, n);
    return n;
  }
  const invalidValue = (name, value) =>
    coded(
      TypeError,
      "ERR_INVALID_ARG_VALUE",
      `The argument '${name}' is invalid. Received ${require("node:util").inspect(value)}`
    );
  function input(name, data) {
    if (typeof data !== "string" && !ArrayBuffer.isView(data)) throw invalidType(name, bytes, data);
  }
  function secret(key, encoding) {
    if (crypto.KeyObject && key instanceof crypto.KeyObject) {
      if (key.type !== "secret")
        throw coded(
          TypeError,
          "ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE",
          `Invalid key object type ${key.type}, expected secret.`
        );
      return key.export();
    }
    if (typeof key === "string") return encoding ? Buffer.from(key, encoding) : key;
    if (ArrayBuffer.isView(key) || require("node:util").types.isAnyArrayBuffer(key)) return key;
    throw invalidType(
      "key",
      "of type string or an instance of ArrayBuffer, Buffer, TypedArray, DataView, KeyObject, or CryptoKey",
      key
    );
  }

  const { randomUUID, hash, createHash, createHmac } = crypto;
  crypto.randomUUID = function randomUUIDWithOptions(options) {
    if (options !== undefined) {
      object("options", options);
      const { disableEntropyCache } = options;
      if (disableEntropyCache !== undefined && typeof disableEntropyCache !== "boolean")
        throw invalidType("options.disableEntropyCache", "of type boolean", disableEntropyCache);
    }
    // The native implementation already obtains fresh entropy for every call.
    return randomUUID();
  };
  function canonical(algorithm) {
    return algorithm.toLowerCase().replace(/^sha-(1|224|256|384|512)$/, "sha$1");
  }
  crypto.hash = function oneShot(algorithm, data, outputEncoding = "hex") {
    string("algorithm", algorithm);
    input("input", data);
    string("outputEncoding", outputEncoding);
    if (outputEncoding !== "buffer" && !Buffer.isEncoding(outputEncoding))
      throw invalidValue("outputEncoding", outputEncoding);
    return hash(canonical(algorithm), data, outputEncoding);
  };

  const streams = new WeakMap();
  const lazy = Object.create(null);
  let Transform;
  // Direct use should not allocate the Readable and Writable queues.
  for (const name of ["_readableState", "_writableState"]) {
    Object.defineProperty(lazy, name, {
      configurable: true,
      get() {
        const state = streams.get(this);
        if (!state) return;
        Transform.call(this, state.options);
        this._writableState.decodeStrings = false;
        return this[name];
      },
      set(value) {
        Object.defineProperty(this, name, { value, enumerable: true, configurable: true, writable: true });
      },
    });
  }
  function initialize(self, state) {
    if (!Transform && typeof require === "function") {
      Transform = require("node:stream").Transform;
      Object.setPrototypeOf(lazy, Transform.prototype);
    }
    streams.set(self, state);
    return self;
  }
  const warned = new Set();
  function deprecated(name, code) {
    if (!warned.has(code)) {
      warned.add(code);
      process.emitWarning(`crypto.${name} constructor is deprecated.`, "DeprecationWarning", code);
    }
  }
  function outputSize(algorithm, options) {
    const n = options?.outputLength;
    if (n === undefined) return;
    integer("options.outputLength", n, 0, 0x7fffffff);
    const size =
      algorithm === "md5" ? 16 : algorithm === "sha1" ? 20 : Number(/(224|256|384|512)$/.exec(algorithm)?.[1]) / 8;
    if (!algorithm.startsWith("shake") && n !== size) {
      throw coded(Error, "ERR_OSSL_EVP_NOT_XOF_OR_INVALID_LENGTH", "not XOF or invalid length");
    }
    return n;
  }
  function makeHash(self, algorithm, options, copy) {
    algorithm = canonical(string("algorithm", algorithm));
    const n = outputSize(algorithm, options);
    const ctx = copy
      ? n === undefined
        ? copy.copy()
        : copy.copy(n)
      : n === undefined
        ? createHash(algorithm)
        : createHash(algorithm, n);
    return initialize(self, { ctx, algorithm, options });
  }
  function makeHmac(self, algorithm, key, options) {
    algorithm = canonical(string("hmac", algorithm));
    const ctx = createHmac(algorithm, secret(key, options?.encoding));
    return initialize(self, { ctx, algorithm, options, hmac: true });
  }
  function Hash(algorithm, options) {
    deprecated("Hash", "DEP0179");
    return makeHash(new.target ? this : Object.create(Hash.prototype), algorithm, options);
  }
  function Hmac(algorithm, key, options) {
    deprecated("Hmac", "DEP0181");
    return makeHmac(new.target ? this : Object.create(Hmac.prototype), algorithm, key, options);
  }
  const finalized = () => coded(Error, "ERR_CRYPTO_HASH_FINALIZED", "Digest already called");
  const digestMethods = {
    update(data, encoding) {
      const state = streams.get(this);
      if (state.done || state.output) throw finalized();
      input("data", data);
      state.ctx.update(data, encoding);
      return this;
    },
    digest(encoding) {
      const state = streams.get(this);
      if (state.done && !state.hmac) throw finalized();
      const enc = encoding ? String(encoding) : "buffer";
      const result = state.done ? Buffer.alloc(0) : state.output || state.ctx.digest();
      state.done = true;
      state.output = undefined;
      return enc === "buffer" || !Buffer.isEncoding(enc) ? result : result.toString(enc);
    },
    _transform(chunk, encoding, callback) {
      try {
        this.update(chunk, encoding);
      } catch (err) {
        return callback(err);
      }
      callback();
    },
    _flush(callback) {
      const state = streams.get(this);
      try {
        state.output = state.ctx.digest();
      } catch (err) {
        return callback(err);
      }
      callback(null, Buffer.from(state.output));
    },
  };
  for (const fn of [Hash, Hmac]) {
    Object.setPrototypeOf(fn.prototype, lazy);
    Object.assign(fn.prototype, digestMethods);
  }
  Hash.prototype.copy = function copy(options) {
    const state = streams.get(this);
    if (state.done || state.output) throw finalized();
    return makeHash(Object.create(Hash.prototype), state.algorithm, options, state.ctx);
  };
  crypto.Hash = Hash;
  crypto.Hmac = Hmac;
  crypto.createHash = (algorithm, options) => makeHash(Object.create(Hash.prototype), algorithm, options);
  crypto.createHmac = (algorithm, key, options) => makeHmac(Object.create(Hmac.prototype), algorithm, key, options);

  // No provider in this build supports switching into FIPS mode. Never
  // report success for a request to enable it or allow a writable flag.
  crypto.setFips = function setFips(enabled) {
    if (!require("node:worker_threads").isMainThread) {
      throw coded(Error, "ERR_WORKER_UNSUPPORTED_OPERATION", "Calling crypto.setFips() is not supported in workers");
    }
    if (enabled) throw coded(Error, "ERR_CRYPTO_UNSUPPORTED_OPERATION", "fips mode not supported");
  };
  for (const name of ["webcrypto", "subtle", "getRandomValues"]) {
    const value = crypto[name];
    Object.defineProperty(crypto, name, { enumerable: true, configurable: false, get() { return value; } });
  }
  const random = crypto.randomBytes;
  for (const name of ["prng", "rng", "pseudoRandomBytes"]) {
    function set(value) {
      Object.defineProperty(this, name, { value, writable: true, configurable: true, enumerable: false });
    }
    Object.defineProperty(crypto, name, {
      enumerable: false, configurable: true,
      get() {
        const value = process.execArgv.includes("--pending-deprecation")
          ? require("node:util").deprecate(random, "crypto." + name + " is deprecated.", "DEP0115")
          : random;
        set.call(this, value);
        return value;
      },
      set,
    });
  }

  // The effective cipher list is a per-module override. Reading or
  // assigning it materializes an ordinary writable property.
  const { constants } = crypto;
  const defaultList = constants.defaultCipherList;
  function setCipherList(value) {
    Object.defineProperty(this, "defaultCipherList", {
      value, enumerable: true, configurable: true, writable: true,
    });
  }
  Object.defineProperty(constants, "defaultCipherList", {
    enumerable: true,
    configurable: true,
    get() { setCipherList.call(this, defaultList); return defaultList; },
    set: setCipherList,
  });

  Object.defineProperty(crypto, "fips", {
    enumerable: false,
    configurable: false,
    get: crypto.getFips,
    set: crypto.setFips,
  });

  // Only full providers expose the remaining classic APIs.
  if (!crypto.hkdf) return;

  crypto.setEngine = function setEngine(id, flags) {
    string("id", id);
    if (flags && typeof flags !== "number") throw invalidType("flags", "of type number", flags);
    // The crypto provider is selected at build time. Never report a
    // successful switch to an engine this build cannot load.
    throw coded(Error, "ERR_CRYPTO_CUSTOM_ENGINE_NOT_SUPPORTED", "Custom engines are not supported");
  };

  const certificate = crypto.X509Certificate.prototype;
  const issuer = Symbol.for("lexe.x509.issuer");
  Object.defineProperty(certificate, "issuerCertificate", {
    configurable: true,
    get() { return this[issuer]; },
  });
  for (const [method, name] of [["checkHost", "name"], ["checkEmail", "email"], ["checkIP", "ip"]]) {
    const check = certificate[method];
    certificate[method] = function (input, options = {}) {
      string(name, input);
      object("options", options);
      const { subject = "default" } = options;
      const flags = { __proto__: null, subject };
      string("options.subject", flags.subject);
      if (!["default", "always", "never"].includes(flags.subject)) throw invalidValue("options.subject", flags.subject);
      for (const key of ["wildcards", "partialWildcards", "multiLabelWildcards", "singleLabelSubdomains"]) {
        flags[key] = options[key];
        if (flags[key] !== undefined && typeof flags[key] !== "boolean")
          throw invalidType("options." + key, "of type boolean", flags[key]);
      }
      if (input.includes("\0")) throw invalidValue(name, input);
      return check.call(this, input, method === "checkEmail" ? flags.subject : flags);
    };
  }
  const { checkIssued, checkPrivateKey, verify: verifyCertificate } = certificate;
  const X509Certificate = crypto.X509Certificate;
  certificate.checkIssued = function checkIssuer(other) {
    if (!(other instanceof X509Certificate)) throw invalidType("otherCert", "an instance of X509Certificate", other);
    return checkIssued.call(this, other);
  };
  certificate.checkPrivateKey = function checkKey(key) {
    if (!(key instanceof KeyObject)) throw invalidType("pkey", "an instance of KeyObject", key);
    return checkPrivateKey.call(this, key);
  };
  certificate.verify = function verify(key) {
    if (!(key instanceof KeyObject)) throw invalidType("pkey", "an instance of KeyObject", key);
    if (key.type !== "public") throw invalidValue("pkey", key);
    return verifyCertificate.call(this, key);
  };

  const { hkdf, hkdfSync, pbkdf2, pbkdf2Sync, scrypt, scryptSync, generateKey, generateKeySync } = crypto;
  const byteSource = (name, value) => {
    if (typeof value !== "string" && !ArrayBuffer.isView(value) && !require("node:util").types.isAnyArrayBuffer(value))
      throw invalidType(name, "of type string or an instance of ArrayBuffer, Buffer, TypedArray, or DataView", value);
  };
  const maxInt = 0x7fffffff;
  function validateHkdf(digest, ikm, salt, info, length) {
    string("digest", digest);
    if (!(ikm instanceof crypto.KeyObject)) byteSource("ikm", ikm);
    byteSource("salt", salt);
    byteSource("info", info);
    integer("length", length, 0, require("node:buffer").kMaxLength);
    const size = typeof info === "string" ? Buffer.byteLength(info) : info.byteLength;
    if (size > 1024) throw outOfRange("info", "not more than 1024 bytes", size);
  }
  crypto.hkdf = function derive(digest, ikm, salt, info, length, callback) {
    validateHkdf(digest, ikm, salt, info, length);
    validateFunction(callback);
    return hkdf(canonical(digest), ikm, salt, info, length, callback);
  };
  crypto.hkdfSync = function deriveSync(digest, ikm, salt, info, length) {
    validateHkdf(digest, ikm, salt, info, length);
    return hkdfSync(canonical(digest), ikm, salt, info, length);
  };
  function validatePbkdf2(password, salt, iterations, keylen, digest) {
    string("digest", digest);
    byteSource("password", password);
    byteSource("salt", salt);
    integer("iterations", iterations, 1, maxInt);
    integer("keylen", keylen, 0, maxInt);
  }
  crypto.pbkdf2 = function derive(password, salt, iterations, keylen, digest, callback) {
    if (typeof digest === "function") digest = undefined;
    validatePbkdf2(password, salt, iterations, keylen, digest);
    validateFunction(callback);
    return pbkdf2(password, salt, iterations, keylen, canonical(digest), callback);
  };
  crypto.pbkdf2Sync = function deriveSync(password, salt, iterations, keylen, digest) {
    validatePbkdf2(password, salt, iterations, keylen, digest);
    return pbkdf2Sync(password, salt, iterations, keylen, canonical(digest));
  };

  function scryptOptions(password, salt, keylen, options) {
    byteSource("password", password);
    byteSource("salt", salt);
    integer("keylen", keylen, 0, maxInt);
    // Snapshot accessors once. Native bounds and allocations must use the
    // exact same values as these checks.
    function option(name, alias, fallback) {
      const n = options?.[name];
      if (n !== undefined) integer(name, n);
      const alt = options?.[alias];
      if (alt !== undefined && n !== undefined)
        throw coded(
          TypeError,
          "ERR_INCOMPATIBLE_OPTION_PAIR",
          `Option "${name}" cannot be used in combination with option "${alias}"`
        );
      if (alt !== undefined) integer(alias, alt);
      return n || alt || fallback;
    }
    const N = option("N", "cost", 16384);
    const r = option("r", "blockSize", 8);
    const p = option("p", "parallelization", 1);
    let maxmem = options?.maxmem;
    if (maxmem !== undefined) integer("maxmem", maxmem, 0, Number.MAX_SAFE_INTEGER);
    return { N, r, p, maxmem: maxmem || 32 * 1024 * 1024 };
  }
  crypto.scrypt = function derive(password, salt, keylen, options, callback) {
    if (callback === undefined) {
      callback = options;
      options = undefined;
    }
    const params = scryptOptions(password, salt, keylen, options);
    validateFunction(callback);
    return scrypt(password, salt, keylen, params, callback);
  };
  crypto.scryptSync = function deriveSync(password, salt, keylen, options) {
    return scryptSync(password, salt, keylen, scryptOptions(password, salt, keylen, options));
  };

  function keyOptions(type, options) {
    string("type", type);
    object("options", options);
    if (type !== "hmac" && type !== "aes")
      throw coded(
        TypeError,
        "ERR_INVALID_ARG_VALUE",
        `The argument 'type' must be a supported key type. Received '${type}'`
      );
    const length = options.length;
    if (type === "hmac") integer("options.length", length, 8, maxInt);
    else if (![128, 192, 256].includes(length))
      throw coded(
        TypeError,
        "ERR_INVALID_ARG_VALUE",
        `The property 'options.length' must be one of: 128, 192, 256. Received ${length}`
      );
    return { length };
  }
  crypto.generateKey = function generate(type, options, callback) {
    const params = keyOptions(type, options);
    validateFunction(callback);
    return generateKey(type, params, callback);
  };
  crypto.generateKeySync = function generateSync(type, options) {
    return generateKeySync(type, keyOptions(type, options));
  };

  function unsigned(name, n) {
    if (typeof n === "bigint") {
      if (n < 0n) throw outOfRange(name, ">= 0", n + "n");
      return;
    }
    if (!ArrayBuffer.isView(n) && !require("node:util").types.isAnyArrayBuffer(n))
      throw invalidType(name, "of type bigint or an instance of ArrayBuffer, Buffer, TypedArray, or DataView", n);
  }
  function primeOptions(size, options = {}) {
    integer("size", size, 1, maxInt);
    object("options", options);
    const { bigint, safe, add, rem } = options;
    if (bigint !== undefined && typeof bigint !== "boolean")
      throw invalidType("options.bigint", "of type boolean", bigint);
    if (safe !== undefined && typeof safe !== "boolean") throw invalidType("options.safe", "of type boolean", safe);
    if (add !== undefined) unsigned("options.add", add);
    if (rem !== undefined) unsigned("options.rem", rem);
    return { bigint, safe, add, rem };
  }
  function checkOptions(candidate, options = {}) {
    unsigned("candidate", candidate);
    object("options", options);
    const checks = options.checks;
    if (checks !== undefined) integer("options.checks", checks, 0, maxInt);
    return { checks };
  }
  const { generatePrime, generatePrimeSync, checkPrime, checkPrimeSync } = crypto;
  crypto.generatePrimeSync = (size, options) => generatePrimeSync(size, primeOptions(size, options));
  crypto.checkPrimeSync = (candidate, options) => checkPrimeSync(candidate, checkOptions(candidate, options));
  function withOptions(fn, validate) {
    return function (value, options, callback) {
      if (typeof options === "function") {
        callback = options;
        options = undefined;
      }
      const params = validate(value, options);
      validateFunction(callback);
      return fn(value, params, callback);
    };
  }
  crypto.generatePrime = withOptions(generatePrime, primeOptions);
  crypto.checkPrime = withOptions(checkPrime, checkOptions);

  // These constructors are callable both with and without new. Keep
  // native prototypes so objects from the factories have the same identity.
  function callable(name, create) {
    const Native = crypto[name];
    const Ctor = {
      [name]: function (...args) {
        const value = create(...args);
        if (new.target && new.target !== Ctor) Object.setPrototypeOf(value, new.target.prototype);
        return value;
      },
    }[name];
    Ctor.prototype = Native.prototype;
    Object.defineProperty(Ctor.prototype, "constructor", { value: Ctor, writable: true, configurable: true });
    Object.setPrototypeOf(Ctor, Native);
    crypto[name] = Ctor;
    return Ctor;
  }
  const { createDiffieHellman, createDiffieHellmanGroup, createECDH, ECDH } = crypto;
  function dh(sizeOrKey, encoding, generator, genEncoding) {
    if (typeof sizeOrKey === "number") integer("sizeOrKey", sizeOrKey, -0x80000000, maxInt);
    else byteSource("sizeOrKey", sizeOrKey);
    if (
      encoding != null &&
      (typeof encoding !== "string" || (encoding && encoding !== "buffer" && !Buffer.isEncoding(encoding)))
    ) {
      genEncoding = generator;
      generator = encoding;
      encoding = undefined;
    }
    if (typeof generator === "number") integer("generator", generator, -0x80000000, maxInt);
    else if (generator != null) byteSource("generator", generator);
    if (generator === 0) generator = 2;
    if (typeof sizeOrKey === "number") return createDiffieHellman(sizeOrKey, generator, genEncoding);
    return createDiffieHellman(sizeOrKey, encoding, generator, genEncoding);
  }
  const group = (name) => createDiffieHellmanGroup(string("name", name).toLowerCase());
  callable("DiffieHellman", dh);
  callable("DiffieHellmanGroup", group);
  const ecdh = (curve) => createECDH(string("curve", curve));
  callable("ECDH", ecdh);
  crypto.createDiffieHellman = function createDiffieHellman(...args) { return dh(...args); };
  crypto.createDiffieHellmanGroup = crypto.getDiffieHellman = function getDiffieHellman(name) { return group(name); };
  crypto.createECDH = function createECDH(curve) { return ecdh(curve); };
  // Keep the native incremental digest on the Writable itself. In
  // particular, end(chunk) has to update it before sign/verify returns.
  const { sign, verify } = crypto;
  for (const name of ["Sign", "Verify"]) {
    const create = crypto["create" + name];
    const Ctor = callable(name, (algorithm, options) => {
      const instance = create(string("algorithm", algorithm));
      const { Writable } = require("node:stream");
      if (Object.getPrototypeOf(Ctor.prototype) !== Writable.prototype)
        Object.setPrototypeOf(Ctor.prototype, Writable.prototype);
      Writable.call(instance, options);
      return instance;
    });
    crypto["create" + name] = function (algorithm, options) {
      return new Ctor(algorithm, options);
    };
    const proto = Ctor.prototype;
    const update = proto.update;
    proto.update = function updateData(data, encoding) {
      input("data", data);
      return update.call(this, data, encoding);
    };
    proto._write = function _write(data, encoding, callback) {
      this.update(data, encoding);
      callback();
    };
  }
  const streamVerify = crypto.Verify.prototype.verify;
  crypto.Verify.prototype.verify = function verify(key, signature, encoding) {
    if (typeof signature !== "string" && !ArrayBuffer.isView(signature) && !(signature instanceof ArrayBuffer))
      throw invalidType("signature", "of type string or an instance of ArrayBuffer, Buffer, TypedArray, or DataView", signature);
    return streamVerify.call(this, key, signature, encoding);
  };
  function checkSignInput(algorithm, data, callback) {
    if (algorithm != null) string("algorithm", algorithm);
    if (callback !== undefined) validateFunction(callback);
    if (typeof data !== "string" && !ArrayBuffer.isView(data) && !(data instanceof ArrayBuffer))
      throw invalidType("data", "an instance of Buffer, TypedArray, or DataView", data);
  }
  crypto.sign = function (algorithm, data, key, callback) {
    checkSignInput(algorithm, data, callback);
    return callback === undefined ? sign(algorithm, data, key) : sign(algorithm, data, key, callback);
  };
  crypto.verify = function (algorithm, data, key, signature, callback) {
    checkSignInput(algorithm, data, callback);
    if (!ArrayBuffer.isView(signature))
      throw invalidType("signature", "an instance of Buffer, TypedArray, or DataView", signature);
    return callback === undefined ? verify(algorithm, data, key, signature) : verify(algorithm, data, key, signature, callback);
  };
  for (const ctor of [crypto.DiffieHellman, crypto.DiffieHellmanGroup, crypto.ECDH, crypto.Sign, crypto.Verify]) {
    const proto = ctor.prototype;
    for (const key of Object.getOwnPropertyNames(proto)) {
      if (key !== "constructor" && typeof Object.getOwnPropertyDescriptor(proto, key).value === "function")
        Object.defineProperty(proto, key, { enumerable: true });
    }
  }
  Object.defineProperty(crypto.ECDH, "convertKey", {
    configurable: true,
    enumerable: true,
    writable: true,
    value(key, curve, inputEncoding, outputEncoding, format) {
      byteSource("key", key);
      string("curve", curve);
      if (format !== undefined && !["uncompressed", "compressed", "hybrid"].includes(format))
        throw coded(TypeError, "ERR_CRYPTO_ECDH_INVALID_FORMAT", "Invalid ECDH format: " + format);
      return ECDH.convertKey(key, curve, inputEncoding, outputEncoding, format);
    },
  });

  const { diffieHellman } = crypto;
  crypto.diffieHellman = function derive(options, callback) {
    object("options", options);
    if (callback !== undefined) validateFunction(callback);
    const { privateKey, publicKey } = options;
    if (!(privateKey instanceof crypto.KeyObject))
      throw invalidType("options.privateKey", "an instance of KeyObject", privateKey);
    if (!(publicKey instanceof crypto.KeyObject))
      throw invalidType("options.publicKey", "an instance of KeyObject", publicKey);
    if (
      privateKey.type !== "private" ||
      publicKey.type === "secret" ||
      privateKey.asymmetricKeyType !== publicKey.asymmetricKeyType
    )
      throw coded(Error, "ERR_CRYPTO_INCOMPATIBLE_KEY", "Incompatible key types for Diffie-Hellman");
    const keys = { privateKey, publicKey };
    return callback === undefined ? diffieHellman(keys) : diffieHellman(keys, callback);
  };

  const { getCipherInfo } = crypto;
  crypto.getCipherInfo = function info(nameOrNid, options) {
    if (typeof nameOrNid === "number") integer("nameOrNid", nameOrNid, -0x80000000, maxInt);
    else if (typeof nameOrNid !== "string") throw invalidType("nameOrNid", "of type string or number", nameOrNid);
    if (options === undefined) return getCipherInfo(nameOrNid);
    object("options", options);
    const { keyLength, ivLength } = options;
    if (keyLength !== undefined) integer("options.keyLength", keyLength, -0x80000000, maxInt);
    if (ivLength !== undefined) integer("options.ivLength", ivLength, -0x80000000, maxInt);
    return getCipherInfo(nameOrNid, { keyLength, ivLength });
  };

  function uintOption(options, key) {
    const n = options?.[key];
    if (n == null) return undefined;
    if (!Number.isInteger(n) || n < 0 || n > 0xffffffff) {
      throw coded(TypeError, "ERR_INVALID_ARG_VALUE",
        `The property 'options.${key}' is invalid. Received ${require("node:util").inspect(n)}`);
    }
    return n;
  }
  function invalidState(operation) {
    return coded(Error, "ERR_CRYPTO_INVALID_STATE", `Invalid state for operation ${operation}`);
  }
  function checkMessageLength(state, length) {
    if (length > state.maxLength)
      throw coded(RangeError, "ERR_CRYPTO_INVALID_MESSAGELEN", "Invalid message length");
  }
  function cipherError(err) {
    switch (err.message) {
      case "Invalid key length":
        return coded(RangeError, "ERR_CRYPTO_INVALID_KEYLEN", err.message);
      case "Invalid initialization vector":
      case "Invalid IV length":
        return coded(TypeError, "ERR_CRYPTO_INVALID_IV", "Invalid initialization vector");
      case "bad decrypt":
      case "wrong final block length": {
        const bad = err.message === "bad decrypt";
        const code = bad ? "ERR_OSSL_BAD_DECRYPT" : "ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH";
        const library = "Provider routines";
        return Object.assign(coded(Error, code, `error:${bad ? "1C800064" : "1C80006B"}:${library}::${err.message}`), {
          library,
          reason: err.message,
        });
      }
    }
    if (err.message?.startsWith("Unknown cipher:")) return coded(Error, "ERR_CRYPTO_UNKNOWN_CIPHER", "Unknown cipher");
    if (err.message?.startsWith("Invalid authentication tag length") || err.message?.startsWith("authTagLength required"))
      return coded(TypeError, "ERR_CRYPTO_INVALID_AUTH_TAG", err.message);
    return err;
  }
  function decoder(state, encoding) {
    if (!encoding || encoding === "buffer") return;
    if (state.decoder && encoding === state.decoder.encoding) return state.decoder;
    const next = new (require("node:string_decoder").StringDecoder)(encoding);
    if (state.decoder && state.decoder.encoding !== next.encoding)
      throw coded(Error, "ERR_ASSERTION", "Cannot change encoding");
    return (state.decoder ||= next);
  }
  const cipherMethods = {
    update(data, inputEncoding, outputEncoding) {
      const state = streams.get(this);
      input("data", data);
      const decode = decoder(state, outputEncoding);
      if (typeof data === "string") data = Buffer.from(data, inputEncoding === "buffer" ? undefined : inputEncoding);
      checkMessageLength(state, state.processed + data.byteLength);
      const result = state.ctx.update(data);
      state.updated = true;
      state.processed += data.byteLength;
      return decode ? decode.write(result) : result;
    },
    final(outputEncoding) {
      const state = streams.get(this);
      if (state.finalized) throw invalidState("final");
      state.finalized = true;
      if (state.ccm && !state.updated && state.encrypt)
        throw coded(Error, "ERR_OSSL_TAG_NOT_SET", "error:1C800077:Provider routines::tag not set");
      if (state.length !== undefined && state.processed !== state.length)
        throw new Error("Unsupported state or unable to authenticate data");
      let result;
      try {
        result = state.ctx.final();
      } catch (err) {
        throw cipherError(err);
      }
      // Finish authentication before choosing an output decoder. A bad
      // tag must never be masked by a change in the encoding argument.
      const decode = decoder(state, outputEncoding);
      return decode ? decode.end(result) : result;
    },
    setAutoPadding(autoPadding = true) {
      streams.get(this).ctx.setAutoPadding(!!autoPadding);
      return this;
    },
    setAAD(aad, options) {
      const state = streams.get(this);
      byteSource("buffer", aad);
      const length = uintOption(options, "plaintextLength");
      if (state.finalized) throw invalidState("setAAD");
      if (state.ccm) {
        if (length === undefined)
          throw coded(TypeError, "ERR_MISSING_ARGS", "options.plaintextLength required for CCM mode with AAD");
        checkMessageLength(state, length);
      }
      if (typeof aad === "string") aad = Buffer.from(aad, options?.encoding);
      try {
        state.ctx.setAAD(aad);
      } catch (err) {
        if (/^Invalid state|^setAAD /.test(err.message)) throw invalidState("setAAD");
        throw err;
      }
      if (state.ccm) state.length = length;
      return this;
    },
    _transform(data, encoding, callback) {
      let result;
      try {
        result = this.update(data, encoding);
      } catch (err) {
        return callback(err);
      }
      callback(null, result);
    },
    _flush(callback) {
      let result;
      try {
        result = this.final();
      } catch (err) {
        return callback(err);
      }
      callback(null, result);
    },
  };
  function installCipher(name, factory) {
    const create = crypto[factory];
    function make(self, cipher, key, iv, options) {
      string("cipher", cipher);
      const encoding = options?.encoding;
      key = secret(key, encoding);
      if (iv !== null) byteSource("iv", iv);
      if (typeof iv === "string") iv = Buffer.from(iv, encoding);
      const authTagLength = uintOption(options, "authTagLength");
      let ctx;
      try {
        ctx = create(cipher, key, iv, { authTagLength });
      } catch (err) {
        throw cipherError(err);
      }
      const ccm = /-ccm$/i.test(cipher);
      return initialize(self, {
        ctx,
        options,
        ccm,
        encrypt: name === "Cipheriv",
        maxLength: ccm ? 2 ** (8 * (15 - iv.byteLength)) - 1 : Infinity,
        processed: 0,
        implicitGcm: authTagLength === undefined && /-gcm$/i.test(cipher),
      });
    }
    const Ctor = {
      [name]: function (cipher, key, iv, options) {
        return make(new.target ? this : Object.create(Ctor.prototype), cipher, key, iv, options);
      },
    }[name];
    Object.setPrototypeOf(Ctor.prototype, lazy);
    Object.assign(Ctor.prototype, cipherMethods);
    crypto[name] = Ctor;
    crypto[factory] = (cipher, key, iv, options) => make(Object.create(Ctor.prototype), cipher, key, iv, options);
  }
  installCipher("Cipheriv", "createCipheriv");
  installCipher("Decipheriv", "createDecipheriv");
  crypto.Cipheriv.prototype.getAuthTag = function getAuthTag() {
    try {
      return streams.get(this).ctx.getAuthTag();
    } catch (err) {
      if (/^Invalid state|^getAuthTag /.test(err.message)) throw invalidState("getAuthTag");
      throw err;
    }
  };
  crypto.Decipheriv.prototype.setAuthTag = function setAuthTag(tag, encoding) {
    const state = streams.get(this);
    byteSource("buffer", tag);
    if (typeof tag === "string") tag = Buffer.from(tag, encoding);
    if (state.finalized || state.tagSet) throw invalidState("setAuthTag");
    try {
      state.ctx.setAuthTag(tag);
      state.tagSet = true;
    } catch (err) {
      throw cipherError(err);
    }
    if (state.implicitGcm && tag.byteLength < 16 && !warned.has("DEP0182")) {
      warned.add("DEP0182");
      process.emitWarning(
        "Using AES-GCM authentication tags of less than 128 bits without specifying the authTagLength " +
          "option when initializing decryption is deprecated.",
        "DeprecationWarning",
        "DEP0182"
      );
    }
    return this;
  };

  const { KeyObject, createPrivateKey, createPublicKey, createSecretKey } = crypto;
  const { equals } = KeyObject.prototype;
  const { export: exportKey, toCryptoKey } = keyTypes.secret;
  const invalidOption = (name, value) =>
    coded(
      TypeError,
      "ERR_INVALID_ARG_VALUE",
      `The property 'options.${name}' is invalid. Received ${require("node:util").inspect(value)}`
    );
  callable("KeyObject", (type, handle) => {
    if (!["public", "private", "secret"].includes(type)) throw invalidValue("type", type);
    object("handle", handle);
    throw coded(TypeError, "ERR_ILLEGAL_CONSTRUCTOR", "Illegal constructor");
  });
  Object.defineProperty(crypto.KeyObject, "from", {
    configurable: true,
    writable: true,
    value(key) {
      if (!require("node:util").types.isCryptoKey(key)) throw invalidType("key", "an instance of CryptoKey", key);
      return KeyObject.from(key);
    },
  });
  KeyObject.prototype.equals = function same(other) {
    if (!(other instanceof KeyObject)) throw invalidType("otherKeyObject", "an instance of KeyObject", other);
    return equals.call(this, other);
  };
  keyTypes.secret.export = keyTypes.private.export = keyTypes.public.export = function serialize(options) {
    if (this.type !== "secret" || options !== undefined) object("options", options);
    return options === undefined ? exportKey.call(this) : exportKey.call(this, options);
  };
  keyTypes.secret.toCryptoKey = keyTypes.asymmetric.toCryptoKey = function convert(algorithm, extractable, usages) {
    const name = (typeof algorithm === "string" ? algorithm : algorithm?.name)?.toUpperCase();
    if (name === "HKDF" || name === "PBKDF2") {
      if (extractable) throw new DOMException(name + " keys are not extractable", "SyntaxError");
      if (Array.isArray(usages) && usages.some((usage) => usage !== "deriveBits" && usage !== "deriveKey"))
        throw new DOMException(`Unsupported key usage for a ${name} key`, "SyntaxError");
    }
    if (["ED25519", "ED448", "X25519", "X448"].includes(name) && this.asymmetricKeyType !== name.toLowerCase())
      throw new DOMException("Invalid key type", "DataError");
    if (this.asymmetricKeyType === "ec") {
      const curve = { prime256v1: "P-256", secp384r1: "P-384", secp521r1: "P-521" }[
        this.asymmetricKeyDetails?.namedCurve
      ];
      if (curve && algorithm.namedCurve && curve !== algorithm.namedCurve)
        throw new DOMException("Named curve mismatch", "DataError");
    }
    return toCryptoKey.call(this, algorithm, !!extractable, usages);
  };
  crypto.createSecretKey = (key, encoding) => {
    byteSource("key", key);
    return createSecretKey(key, encoding);
  };
  crypto.createPublicKey = function publicKey(key) {
    if (key instanceof KeyObject && key.type !== "private")
      throw coded(
        TypeError,
        "ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE",
        `Invalid key object type ${key.type}, expected private.`
      );
    return createPublicKey(key);
  };
  crypto.createPrivateKey = function privateKey(key) {
    if (key instanceof KeyObject) throw invalidType("key", "a string, Buffer, TypedArray, DataView, or object", key);
    if (key?.format === "der" && key.type === "spki") throw invalidOption("type", key.type);
    return createPrivateKey(key);
  };

  // SPKAC is a legacy signed public-key request format. These operations
  // inspect an existing request. They do not establish certificate trust.
  const spkac = crypto.Certificate;
  function Certificate() {
    if (!new.target) return new Certificate();
  }
  for (const method of ["verifySpkac", "exportChallenge", "exportPublicKey"]) {
    Certificate[method] = Certificate.prototype[method] = function inspect(request, encoding) {
      byteSource("spkac", request);
      const value = typeof request === "string" ? Buffer.from(request, encoding) : request;
      integer("spkac", value.byteLength, 0, maxInt);
      return spkac(method, value);
    };
  }
  crypto.Certificate = Certificate;

  const { generateKeyPair, generateKeyPairSync } = crypto;
  function pairOptions(type, options) {
    string("type", type);
    if (options !== undefined) object("options", options);
    if (type !== "rsa-pss" || !options) return options;
    function digest(name, alias) {
      const current = options[name],
        old = options[alias];
      if (current !== undefined) string(`options.${name}`, current);
      if (old !== undefined) {
        process.emitWarning(
          `"options.${alias}" is deprecated, use "options.${name}" instead.`,
          "DeprecationWarning",
          "DEP0154"
        );
        string(`options.${alias}`, old);
        if (current && current !== old) throw invalidOption(`options.${alias}`, old);
      }
      return current || old;
    }
    const { modulusLength, publicExponent, saltLength, publicKeyEncoding, privateKeyEncoding } = options;
    return {
      modulusLength,
      publicExponent,
      saltLength,
      publicKeyEncoding,
      privateKeyEncoding,
      hashAlgorithm: digest("hashAlgorithm", "hash"),
      mgf1HashAlgorithm: digest("mgf1HashAlgorithm", "mgf1Hash"),
    };
  }
  crypto.generateKeyPairSync = function pairSync(type, options) {
    return generateKeyPairSync(type, pairOptions(type, options));
  };
  crypto.generateKeyPair = function pair(type, options, callback) {
    if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    validateFunction(callback);
    return generateKeyPair(type, pairOptions(type, options), callback);
  };
  Object.defineProperty(crypto.generateKeyPair, Symbol.for("nodejs.util.promisify.custom"), {
    configurable: true,
    value(type, options) {
      return new Promise((resolve, reject) =>
        crypto.generateKeyPair(type, options, (err, publicKey, privateKey) =>
          err ? reject(err) : resolve({ publicKey, privateKey })
        )
      );
    },
  });
});
