(function install(proto, promises, validateWrite) {
  const isIterable = data => data != null && typeof data === "object" &&
    !ArrayBuffer.isView(data) &&
    (typeof data[Symbol.asyncIterator] === "function" || typeof data[Symbol.iterator] === "function");

  // Native Drop owns the descriptors. This registry only reports a missed
  // close, and must follow ownership when a handle moves to another isolate.
  let warned = false;
  const abandoned = new FinalizationRegistry(fd => {
    process.emitWarning(`Closing file descriptor ${fd} on garbage collection`);
    if (warned) return;
    warned = true;
    process.emitWarning(
      "Closing a FileHandle object on garbage collection is deprecated. " +
      "Please close FileHandle objects explicitly using FileHandle.prototype.close(). " +
      "In the future, an error will be thrown if a file descriptor is closed during garbage collection.",
      "DeprecationWarning", "DEP0137");
  });

  if (!Object.hasOwn(proto, "createReadStream")) {
    // A native operation borrows the file until its promise settles. Queue
    // overlapping operations on this handle only, including the final close.
    const active = new WeakMap();
    const closing = new WeakMap();
    const streams = new WeakMap();
    Object.defineProperty(proto, Symbol.for("lexe.internal.fileHandleBusy"), {
      get() { return active.has(this) || closing.has(this) || !!streams.get(this)?.size; },
    });
    Object.defineProperty(proto, Symbol.for("lexe.internal.fileHandleStream"), {
      value(stream) {
        let owned = streams.get(this);
        if (!owned) streams.set(this, owned = new Set());
        owned.add(stream);
        return () => {
          if (owned.delete(stream) && !owned.size) closing.get(this)?.start();
        };
      },
    });

    async function run(handle, operation, args) {
      let queue = active.get(handle);
      if (queue) await new Promise(resolve => queue.push(resolve));
      else active.set(handle, queue = []);
      try {
        return await Reflect.apply(operation, handle, args);
      } finally {
        if (queue.length) queue.shift()();
        else active.delete(handle);
      }
    }

    const close = proto.close;
    proto.close = function closeHandle() {
      const pending = closing.get(this);
      if (pending) return pending.done;
      abandoned.unregister(this);
      // A stream owns a reference until its final write and optional sync
      // have settled. Ask every owner to finish before queuing native close.
      let start;
      const done = new Promise((resolve, reject) => {
        start = () => run(this, close, []).then(resolve, reject);
      });
      closing.set(this, { done, start });
      const owned = streams.get(this);
      if (owned?.size) {
        for (const stream of [...owned]) stream.close();
      } else {
        start();
      }
      this.emit("close");
      return done;
    };
    Object.defineProperty(proto, Symbol.asyncDispose, { value: proto.close, configurable: true });

    const syscalls = {
      stat: "fstat", chmod: "fchmod", chown: "fchown", utimes: "futimes",
      truncate: "ftruncate", datasync: "fdatasync", sync: "fsync",
      readFile: "read", writeFile: "write", appendFile: "write",
    };
    for (const name of ["read", "readv", "readFile", "write", "writev", "writeFile",
                        "appendFile", "stat", "truncate", "chmod", "chown", "utimes", "datasync", "sync"]) {
      const native = proto[name];
      const operation = name === "writeFile" || name === "appendFile"
        ? async function write(data, options) {
            if (!isIterable(data)) return native.call(this, data, options);
            validateWrite(options);
            for await (const chunk of data) await native.call(this, chunk, options);
          }
        : native;
      proto[name] = function (...args) {
        if (!Object.prototype.isPrototypeOf.call(proto, this)) {
          return Promise.reject(Object.assign(new Error("handle must be an instance of FileHandle"), {
            code: "ERR_INTERNAL_ASSERTION",
          }));
        }
        if (closing.has(this) && !streams.get(this)?.size) {
          const syscall = syscalls[name] || name;
          return Promise.reject(Object.assign(new Error("file closed"), { code: "EBADF", syscall }));
        }
        return run(this, operation, args);
      };
    }

    proto.readLines = function readLines(options) {
      return require("node:readline").createInterface({
        input: this.createReadStream(options),
        crlfDelay: Infinity,
      });
    };

    const consumed = new WeakSet();
    proto.readableWebStream = function readableWebStream(options = {}) {
      if (closing.has(this) || consumed.has(this) || this.fd < 0) {
        throw Object.assign(new Error("FileHandle is closed or already in use"), { code: "ERR_INVALID_STATE" });
      }
      const { type = "bytes", autoClose = false } = options;
      if (type !== "bytes") {
        process.emitWarning('A non-"bytes" options.type has no effect. A byte-oriented steam is always created.', "ExperimentalWarning");
      }
      const handle = this;
      let release;
      function finish(controller) {
        if (!release) return;
        release();
        release = null;
        if (controller) {
          controller.close();
          controller.byobRequest?.respond(0);
        }
        if (autoClose && !closing.has(handle)) return handle.close();
      }
      return new ReadableStream({
        type: "bytes",
        autoAllocateChunkSize: 16384,
        start(controller) {
          consumed.add(handle);
          release = handle[Symbol.for("lexe.internal.fileHandleStream")]({
            close() { finish(controller); },
          });
        },
        async pull(controller) {
          const request = controller.byobRequest;
          try {
            const { bytesRead } = await handle.read(request.view);
            if (!release) return; // cancelled during I/O
            if (!bytesRead) return finish(controller);
            request.respond(bytesRead);
          } catch (err) {
            if (!release) return;
            await finish();
            throw err;
          }
        },
        cancel() { return finish(); },
      });
    };

    proto.createReadStream = function (options) {
      return require("node:fs").createReadStream(null, { ...options, fd: this });
    };
    proto.createWriteStream = function (options) {
      return require("node:fs").createWriteStream(null, { ...options, fd: this });
    };
  }

  for (const name of ["readFile", "writeFile", "appendFile"]) {
    const native = promises[name];
    promises[name] = function (file, ...args) {
      if (Object.prototype.isPrototypeOf.call(proto, file)) return proto[name].apply(file, args);
      if (name !== "readFile" && isIterable(args[0])) return writeIterable(file, name, ...args);
      return native(file, ...args);
    };
  }
  async function writeIterable(file, name, data, options) {
    validateWrite(options);
    const handle = await promises.open(file, options?.flag ?? (name === "appendFile" ? "a" : "w"), options?.mode);
    try {
      await handle[name](data, options);
    } finally {
      await handle.close();
    }
  }

  return (source, target, fd) => {
    if (target) abandoned.register(target, fd, target);
    if (source) abandoned.unregister(source);
  };
})
