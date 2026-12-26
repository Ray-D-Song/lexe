// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! `fs.createWriteStream` built on embedded `stream.Writable`.
//!
//! The shared factory validates and snapshots options before opening the path.

pub(crate) const CREATE_WRITE_STREAM_IMPL_JS: &str = r#"(function createWriteStreamImpl(path, opts, isFileHandle, openStream) {
    const fdOpt = opts.fd ?? null;
    const flags = opts.flags === undefined ? "w" : opts.flags;
    const encoding = opts.encoding || opts.defaultEncoding || "utf8";
    const mode = opts.mode === undefined ? 0o666 : opts.mode;
    const autoClose = opts.autoClose === undefined ? true : Boolean(opts.autoClose);
    const flush = opts.flush ?? false;
    if (typeof flush !== "boolean") {
      const err = new TypeError('The "options.flush" property must be of type boolean');
      err.code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    const emitClose = opts.emitClose === undefined ? true : Boolean(opts.emitClose);
    const highWaterMark = opts.highWaterMark == null ? 16 * 1024 : opts.highWaterMark;
    const start = opts.start;
    const customFs = opts.fs == null ? null : opts.fs;
    const signal = opts.signal == null ? null : opts.signal;

    if (typeof highWaterMark !== "number" || !Number.isInteger(highWaterMark) || highWaterMark <= 0) {
      throw new RangeError('The value of "options.highWaterMark" is out of range. It must be a positive integer.');
    }
    if (customFs !== null) {
      if (
        typeof customFs !== "object" ||
        (typeof customFs.write !== "function" && typeof customFs.writev !== "function")
      ) {
        const err = new TypeError('The "options.fs.write" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (fdOpt === null && typeof customFs.open !== "function") {
        const err = new TypeError('The "options.fs.open" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (flush && typeof customFs.fsync !== "function") {
        const err = new TypeError('The "options.fs.fsync" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (autoClose && typeof customFs.close !== "function") {
        const err = new TypeError('The "options.fs.close" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
    }

    const { Writable } = require("stream");
    const fs = require("fs");
    const { Buffer } = require("buffer");

    let fileHandle = isFileHandle ? fdOpt : null;
    let releaseHandle;
    let openPromise = null;
    let position = start === undefined ? null : start;
    let closed = false;
    let pendingWrite = null;
    let forceClose = false;
    let abortCleanup = null;

    function makeAbortError(sig) {
      const err = new Error("The operation was aborted", { cause: sig.reason });
      err.name = "AbortError";
      err.code = "ABORT_ERR";
      return err;
    }

    function detachAbort() {
      if (abortCleanup) {
        abortCleanup();
        abortCleanup = null;
      }
    }

    function ensureOpen() {
      if (openPromise !== null) return openPromise;
      openPromise = new Promise((resolve, reject) => {
        if (stream.destroyed) {
          resolve();
          return;
        }
        openStream(stream, customFs || fs, resolve, reject);
      });
      return openPromise;
    }

    function closeUnderlying(cb) {
      detachAbort();
      // Never close (and potentially recycle) a descriptor during a write.
      if (pendingWrite) {
        const finishClose = () => closeUnderlying(cb);
        pendingWrite.then(finishClose, finishClose);
        return;
      }
      if (closed) {
        if (typeof cb === "function") cb(null);
        return;
      }
      closed = true;
      const fh = fileHandle;
      const fd = stream.fd;
      fileHandle = null;
      stream.fd = null;
      if (fd == null) return cb(null);
      const ops = customFs || fs;
      function close(syncErr) {
        const done = (err) => cb(syncErr || err || null);
        if (fh) {
          releaseHandle?.();
          fh.close().then(() => done(), done);
        } else ops.close(fd, done);
      }
      if (!flush) close();
      else if (fh) fh.sync().then(() => close(), close);
      else ops.fsync(fd, close);
    }

    function toBuffer(chunk, enc) {
      if (Buffer.isBuffer(chunk)) return chunk;
      if (typeof chunk === "string") {
        const resolvedEnc = enc && enc !== "buffer" ? enc : encoding;
        return Buffer.from(chunk, resolvedEnc || "utf8");
      }
      if (chunk instanceof Uint8Array) return Buffer.from(chunk);
      throw new TypeError('The "chunk" argument must be of type string or Buffer');
    }

    const ops = customFs || fs;

    async function writeAll(buffers, vector) {
      let left = 0;
      for (const buf of buffers) left += buf.length;
      let stalls = 0;
      await ensureOpen();
      do {
        if (stream.destroyed) {
          throw Object.assign(new Error("Cannot call write after a stream was destroyed"), {
            code: "ERR_STREAM_DESTROYED"
          });
        }
        let n;
        try {
          const buf = buffers[0];
          if (fileHandle) {
            n = (await fileHandle.write(buf, 0, buf.length, position)).bytesWritten;
          } else {
            n = await new Promise((resolve, reject) => {
              const done = (err, count) => err ? reject(err) : resolve(count);
              if (vector) ops.writev(stream.fd, buffers, position, done);
              else ops.write(stream.fd, buf, 0, buf.length, position, done);
            });
          }
        } catch (err) {
          if (err.code !== "EAGAIN") throw err;
          n = 0;
        }
        if (!Number.isInteger(n) || n < 0 || n > left || (n === 0 && ++stalls > 5)) {
          throw Object.assign(new Error("write failed"), { code: "ERR_SYSTEM_ERROR" });
        }
        if (n === 0) continue;
        stalls = 0;
        stream.bytesWritten += n;
        if (position !== null) stream.pos = position += n;
        left -= n;
        if (left > 0) {
          // Skip complete buffers and retain only the unwritten suffix.
          let first = 0;
          while (n >= buffers[first].length) n -= buffers[first++].length;
          buffers = buffers.slice(first);
          if (n) buffers[0] = buffers[0].subarray(n);
        }
      } while (left > 0);
    }

    function submit(buffers, vector, cb) {
      pendingWrite = writeAll(buffers, vector);
      const done = (err) => {
        pendingWrite = null;
        cb(err);
      };
      pendingWrite.then(() => done(), done);
    }

    const writableOpts = {
      highWaterMark,
      decodeStrings: false,
      defaultEncoding: encoding,
      autoDestroy: autoClose,
      emitClose,
      write(chunk, enc, cb) {
        try {
          submit([toBuffer(chunk, enc)], !fileHandle && typeof ops.write !== "function", cb);
        } catch (err) {
          cb(err);
        }
      },
      final(cb) {
        ensureOpen().then(() => cb(), cb);
      },
      destroy(err, cb) {
        detachAbort();
        if (autoClose || forceClose) {
          closeUnderlying((closeErr) => cb(err || closeErr));
        } else {
          releaseHandle?.();
          cb(err);
        }
      },
    };

    if (!fileHandle && typeof ops.writev === "function") {
      writableOpts.writev = function (chunks, cb) {
        try {
          submit(chunks.map(({ chunk, encoding }) => toBuffer(chunk, encoding)), true, cb);
        } catch (err) {
          cb(err);
        }
      };
    }

    const stream = new Writable(writableOpts);
    stream.path = path;
    stream.flags = flags;
    stream.mode = mode;
    stream.start = start;
    stream.pos = position;
    stream.bytesWritten = 0;
    stream.autoClose = autoClose;

    if (fdOpt !== null) {
      stream.fd = isFileHandle ? fdOpt.fd : fdOpt;
      openPromise = Promise.resolve();
      queueMicrotask(() => {
        if (!stream.destroyed) stream.emit("ready");
      });
    } else {
      stream.fd = null;
      queueMicrotask(() => {
        if (!stream.destroyed && !(signal && signal.aborted)) {
          ensureOpen().catch((err) => {
            if (!stream.destroyed) stream.destroy(err);
          });
        }
      });
    }

    stream.destroySoon = stream.end;
    stream.close = function (cb) {
      forceClose = true;
      if (typeof cb === "function") {
        if (stream.closed) {
          queueMicrotask(() => cb(null));
        } else {
          stream.once("close", () => cb(null));
        }
      }
      if (stream.destroyed) {
        if (!closed) closeUnderlying(() => {
          if (emitClose) stream.emit("close");
        });
        return;
      }
      // close() is graceful. destroy() before finish drops buffered writes.
      if (!autoClose) {
        if (stream.writableFinished) return stream.destroy();
        stream.once("finish", () => stream.destroy());
      }
      if (!stream.writableEnded) stream.end();
    };

    if (signal !== null) {
      if (signal.aborted) {
        queueMicrotask(() => {
          if (!stream.destroyed) stream.destroy(makeAbortError(signal));
        });
      } else if (typeof signal.addEventListener === "function") {
        const onAbort = () => {
          if (!stream.destroyed) stream.destroy(makeAbortError(signal));
        };
        signal.addEventListener("abort", onAbort, { once: true });
        abortCleanup = () => {
          if (typeof signal.removeEventListener === "function") {
            signal.removeEventListener("abort", onAbort);
          }
        };
      }
    }

    if (fileHandle) releaseHandle = fileHandle[Symbol.for("lexe.internal.fileHandleStream")](stream);
    return stream;
})"#;
