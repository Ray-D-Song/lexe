// The public overloads are resolved once, before invoking the native spawn
// routines. Options are own properties, while env intentionally enumerates
// inherited string keys as well.
(function (api, validators) {
  "use strict";
  const { invalidType, outOfRange, coded, validateFunction } = validators;
  const { spawn, spawnSync, fork, execSync, execFileSync } = api;
  const proto = api.ChildProcess.prototype;
  const isObject = (v) => !!v && typeof v === "object" && !Array.isArray(v);
  let warnedShell = false;
  function string(value, name) {
    if (typeof value !== "string") throw invalidType(name, "of type string", value);
    if (value.includes("\0")) {
      throw coded(TypeError, "ERR_INVALID_ARG_VALUE", "The " + name + " must be a string without null bytes");
    }
    return value;
  }
  function command(value, name) {
    if (string(value, name) === "") {
      throw coded(TypeError, "ERR_INVALID_ARG_VALUE", "The argument '" + name + "' cannot be empty. Received ''");
    }
    return value;
  }
  function pathValue(v, name) {
    if (v instanceof URL) return require("node:url").fileURLToPath(v);
    if (name === "options.cwd" && Buffer.isBuffer(v)) return string(v.toString(), name);
    return string(v, name);
  }
  function checkedSignal(value, allowZero) {
    if (typeof value !== "string" && typeof value !== "number")
      throw invalidType("signal", "of type string or number", value);
    if (allowZero && value === 0) return 0;
    const signals = require("node:os").constants.signals;
    const name = typeof value === "string" ? value.toUpperCase() : null;
    if (name ? Object.hasOwn(signals, name) : Object.values(signals).includes(value))
      return name ? signals[name] : value;
    throw coded(TypeError, "ERR_UNKNOWN_SIGNAL", "Unknown signal: " + value);
  }
  function normalize(args, options, nullable, forFork) {
    if (isObject(args)) {
      options = args;
      args = [];
    } else if (args == null) {
      args = [];
    } else if (!Array.isArray(args)) {
      throw invalidType("args", "an instance of Array", args);
    }
    if (options !== undefined && !(nullable && options === null) && !isObject(options))
      throw invalidType("options", "of type object", options);
    const opts = { __proto__: null, ...options };
    if (opts.cwd != null) opts.cwd = pathValue(opts.cwd, "options.cwd");
    for (const key of ["argv0", "execPath"]) {
      if ((key !== "execPath" || forFork) && opts[key] != null) string(opts[key], "options." + key);
    }
    for (const key of ["uid", "gid"]) {
      const id = opts[key];
      if (id != null && !Object.is(id, id | 0)) throw invalidType("options." + key, "of type int32", id);
    }
    for (const key of ["windowsHide", "windowsVerbatimArguments", "detached"]) {
      if (opts[key] != null && typeof opts[key] !== "boolean")
        throw invalidType("options." + key, "of type boolean", opts[key]);
    }
    if (opts.timeout != null && (!Number.isSafeInteger(opts.timeout) || opts.timeout < 0))
      throw outOfRange("timeout", "a non-negative integer", opts.timeout);
    if (opts.maxBuffer != null && !(typeof opts.maxBuffer === "number" && opts.maxBuffer >= 0))
      throw outOfRange("maxBuffer", "a positive number", opts.maxBuffer);
    if (opts.killSignal != null) opts.killSignal = checkedSignal(opts.killSignal, false);
    if (forFork) {
      opts.shell = false;
      // Cluster passes through the inherited array. As with omitted
      // execArgv, do not evaluate the parent's inline script in the child.
      if (opts.execArgv === process.execArgv) opts.execArgv = undefined;
      if (opts.execArgv != null) {
        if (!Array.isArray(opts.execArgv)) throw invalidType("options.execArgv", "an instance of Array", opts.execArgv);
        opts.execArgv = opts.execArgv.map((v, i) => string(v, "options.execArgv[" + i + "]"));
      }
    } else if (opts.shell != null && typeof opts.shell !== "boolean") {
      string(opts.shell, "options.shell");
    }
    if (opts.shell && args.length && !warnedShell) {
      warnedShell = true;
      globalThis.process?.emitWarning?.(
        "Passing args to a child process with shell option true can lead to security " +
          "vulnerabilities, as the arguments are not escaped, only concatenated.",
        "DeprecationWarning",
        "DEP0190"
      );
    }
    return [args, opts];
  }
  api.spawn = function spawnChild(file, args, options) {
    return spawn(command(file, "file"), ...normalize(args, options, false, false));
  };
  api.spawnSync = function spawnChildSync(file, args, options) {
    return spawnSync(command(file, "file"), ...normalize(args, options, false, false));
  };
  api.execSync = function execCommand(commandLine, options) {
    return execSync(command(commandLine, "command"), normalize([], options, true, false)[1]);
  };
  api.execFileSync = function execProgram(file, args, options) {
    return execFileSync(command(file, "file"), ...normalize(args, options, true, false));
  };
  if (fork)
    api.fork = function forkModule(modulePath, args, options) {
      const file = pathValue(modulePath, "modulePath");
      const [argv, opts] = normalize(args, options, true, true);
      if (opts.execArgv == null) {
        const inherited = [];
        for (let i = 0; i < process.execArgv.length; i++) {
          const flag = process.execArgv[i];
          if (["-e", "-p", "--eval", "--print", "-pe", "-ep"].includes(flag)) {
            const count =
              ["-p", "--print"].includes(flag) && ["-e", "--eval"].includes(process.execArgv[i + 1]) ? 2 : 1;
            if (process._eval !== undefined && process.execArgv[i + count] === process._eval) {
              i += count;
              continue;
            }
          }
          if (/^--(?:eval|print)=/.test(flag) && flag.slice(flag.indexOf("=") + 1) === process._eval) continue;
          inherited.push(flag);
          if (["-r", "--require", "--import"].includes(flag)) inherited.push(process.execArgv[++i]);
        }
        opts.execArgv = inherited;
      }
      // Append the cluster override only after filtering inherited eval
      // flags. The caller's array must remain intact for the next worker.
      const port = opts[Symbol.for("lexe.cluster.inspectPort")];
      if (port !== undefined) opts.execArgv.push("--inspect-port=" + port);
      return fork(command(file, "modulePath"), argv, opts);
    };
  proto.spawn = function (options) {
    if (!isObject(options)) throw invalidType("options", "of type object", options);
    const opts = { __proto__: null, ...options };
    if (opts.envPairs !== undefined) {
      if (!Array.isArray(opts.envPairs)) throw invalidType("options.envPairs", "an instance of Array", opts.envPairs);
      opts.env = Object.create(null);
      for (const pair of opts.envPairs) {
        const i = pair.indexOf("=", 1);
        if (i !== -1) opts.env[pair.slice(0, i)] = pair.slice(i + 1);
      }
    }
    const file = command(opts.file, "options.file");
    if (opts.args !== undefined && !Array.isArray(opts.args))
      throw invalidType("options.args", "an instance of Array", opts.args);
    const argv = opts.args || [];
    if (argv.length) opts.argv0 = argv[0];
    spawn(file, ...normalize(argv.slice(1), opts, false, false), this);
    return 0;
  };
  const kill = proto.kill;
  proto.kill = function (signal) {
    return kill.call(this, signal == null ? "SIGTERM" : checkedSignal(signal, true));
  };
  proto[Symbol.dispose] = function () {
    if (!this.killed) this.kill();
  };

  const DEFAULT_MAX_BUFFER = 1024 * 1024;
  const runExec = (isExec, target, args, options, callback) => {
    // An explicitly supplied undefined encoding requests binary output.
    if (callback != null) validateFunction(callback);
    if (options != null && !isObject(options)) throw invalidType("options", "of type object", options);
    options = { __proto__: null, encoding: "utf8", ...options };
    const encoding = Buffer.isEncoding(options.encoding) ? options.encoding : null;
    const maxBuffer = options.maxBuffer === undefined ? DEFAULT_MAX_BUFFER : options.maxBuffer;
    const killSignal = options.killSignal === undefined ? "SIGTERM" : options.killSignal;
    const spawnOpts = {
      __proto__: null,
      cwd: options.cwd,
      env: options.env,
      shell: isExec ? (options.shell === false ? false : options.shell || true) : options.shell,
      uid: options.uid,
      gid: options.gid,
      argv0: options.argv0,
      timeout: options.timeout,
      maxBuffer,
      killSignal,
      signal: options.signal,
      windowsHide: options.windowsHide,
      windowsVerbatimArguments: options.windowsVerbatimArguments,
    };
    const child = api.spawn(target, args, spawnOpts);
    const cmd = [target, ...args].join(" ");
    const stdoutChunks = [];
    const stderrChunks = [];
    let exitedError = null;
    let maxBufferErr = null;
    let settled = false;

    const collect = (stream, chunks) =>
      encoding || stream?.readableEncoding ? chunks.join("") : Buffer.concat(chunks);

    const finish = (err) => {
      if (settled) return;
      settled = true;
      if (typeof callback === "function") {
        const stdout = collect(child.stdout, stdoutChunks);
        const stderr = collect(child.stderr, stderrChunks);
        if (err && !maxBufferErr && !exitedError) {
          err.stdout = stdout;
          err.stderr = stderr;
        }
        callback(err || null, stdout, stderr);
      }
    };

    const bindPipe = (stream, chunks, name) => {
      if (!stream) return;
      if (encoding) stream.setEncoding(encoding);
      let remaining = maxBuffer;
      stream.on("data", (chunk) => {
        if (maxBufferErr || settled) return;
        if (remaining !== Infinity) {
          const enc = stream.readableEncoding;
          const size = enc ? Buffer.byteLength(chunk, enc) : chunk.length;
          if (size > remaining) {
            // Node counts bytes but slices the stream's actual chunk (text or Buffer).
            chunks.push(chunk.slice(0, remaining));
            maxBufferErr = new RangeError(name + " maxBuffer length exceeded");
            maxBufferErr.code = "ERR_CHILD_PROCESS_STDIO_MAXBUFFER";
            child.stdout?.destroy();
            child.stderr?.destroy();
            child.kill(killSignal);
            return;
          }
          remaining -= size;
        }
        chunks.push(chunk);
      });
    };

    bindPipe(child.stdout, stdoutChunks, "stdout");
    bindPipe(child.stderr, stderrChunks, "stderr");

    child.on("error", (err) => {
      err.cmd = cmd;
      exitedError = err;
      child.stdout?.destroy();
      child.stderr?.destroy();
      finish(err);
    });
    child.on("close", (code, signal) => {
      if (maxBufferErr) return finish(maxBufferErr);
      if (exitedError) return finish(exitedError);
      if (code === 0 && !signal) return finish(null);
      const err = new Error("Command failed: " + cmd + "\n" + collect(child.stderr, stderrChunks).toString());
      // QuickJS supplies the frames only. Callers of execFile also use stack
      // to retain the captured stderr when reporting a failed command.
      if (typeof err.stack === "string" && err.stack.startsWith("    at ")) {
        err.stack = String(err) + "\n" + err.stack.trimEnd();
      }
      err.code = code < 0 ? require("node:util").getSystemErrorName(code) : code;
      err.killed = child.killed;
      err.signal = signal;
      err.cmd = cmd;
      finish(err);
    });
    return child;
  };

  const methods = {
    exec(command, options, callback) {
      if (typeof options === "function") {
        callback = options;
        options = {};
      }
      return runExec(true, command, [], options, callback);
    },
    execFile(file, args, options, callback) {
      if (typeof args === "function") {
        callback = args;
        args = [];
        options = {};
      } else if (args != null && !Array.isArray(args)) {
        if (options != null) callback = options;
        options = args;
        args = [];
      } else if (typeof options === "function") {
        callback = options;
        options = {};
      }
      return runExec(false, file, args ?? [], options, callback);
    },
  };
  for (const method of Object.values(methods)) {
    Object.defineProperty(method, Symbol.for("nodejs.util.promisify.custom"), {
      configurable: true,
      value: { [method.name](...args) {
        let complete;
        const pending = new Promise((resolve, reject) => {
          complete = (error, stdout, stderr) => {
            if (error) reject(Object.assign(error, { stdout, stderr }));
            else resolve({ stdout, stderr });
          };
        });
        // Argument validation throws synchronously, even after promisify().
        pending.child = method(...args, complete);
        return pending;
      } }[method.name],
    });
  }
  Object.assign(api, methods);
});
