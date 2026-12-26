(function install(proto, promises, validateWrite) {
  const isIterable = data => data != null && typeof data === "object" &&
    !ArrayBuffer.isView(data) &&
    (typeof data[Symbol.asyncIterator] === "function" || typeof data[Symbol.iterator] === "function");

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
        if (closing.has(this) && !streams.get(this)?.size) {
          const syscall = name.endsWith("File") ? (name === "readFile" ? "read" : "write") : name;
          return Promise.reject(Object.assign(new Error("file closed"), { code: "EBADF", syscall }));
        }
        return run(this, operation, args);
      };
    }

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
})
