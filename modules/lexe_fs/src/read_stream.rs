// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! `fs.createReadStream` built on embedded `stream.Readable`.
//!
//! The shared factory validates and snapshots options before opening the path.

pub(crate) const CREATE_READ_STREAM_IMPL_JS: &str = r#"(function createReadStreamImpl(path, opts, isFileHandle, openStream) {
    const fdOpt = opts.fd ?? null;
    const flags = opts.flags === undefined ? "r" : opts.flags;
    const mode = opts.mode === undefined ? 0o666 : opts.mode;
    const encoding = opts.encoding == null ? null : opts.encoding;
    const autoClose = opts.autoClose === undefined ? true : Boolean(opts.autoClose);
    const emitClose = opts.emitClose === undefined ? true : Boolean(opts.emitClose);
    const highWaterMark = opts.highWaterMark == null ? 64 * 1024 : opts.highWaterMark;
    const start = opts.start;
    const end = opts.end;
    const customFs = opts.fs == null ? null : opts.fs;
    const signal = opts.signal == null ? null : opts.signal;

    if (typeof highWaterMark !== "number" || !Number.isInteger(highWaterMark) || highWaterMark <= 0) {
      throw new RangeError('The value of "options.highWaterMark" is out of range. It must be a positive integer.');
    }
    if (start !== undefined && end !== undefined && end < start) {
      throw Object.assign(new RangeError('The value of "start" is out of range. It must be <= end.'), {
        code: "ERR_OUT_OF_RANGE"
      });
    }
    if (customFs !== null) {
      if (typeof customFs !== "object" || typeof customFs.read !== "function") {
        const err = new TypeError('The "options.fs.read" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (fdOpt === null && typeof customFs.open !== "function") {
        const err = new TypeError('The "options.fs.open" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (autoClose && typeof customFs.close !== "function") {
        const err = new TypeError('The "options.fs.close" property must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
    }

    const { Readable } = require("stream");
    const fs = require("fs");
    const { Buffer } = require("buffer");

    let fileHandle = isFileHandle ? fdOpt : null;
    let releaseHandle;
    let openPromise = null;
    let forceClose = false;
    let closed = false;
    let eof = false;
    let position = start === undefined ? null : start;
    let cursorPos = start === undefined ? 0 : start;
    const rangeEnd = end === undefined ? null : end;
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

    function closeUnderlying(cb) {
      detachAbort();
      if (closed) {
        if (typeof cb === "function") cb(null);
        return;
      }
      closed = true;
      if (fileHandle !== null) {
        const fh = fileHandle;
        fileHandle = null;
        stream.fd = null;
        releaseHandle?.();
        fh.close().then(
          () => { if (typeof cb === "function") cb(null); },
          (e) => { if (typeof cb === "function") cb(e); }
        );
        return;
      }
      if (stream.fd !== null) {
        const toClose = stream.fd;
        stream.fd = null;
        const closeFn = customFs && typeof customFs.close === "function" ? customFs.close : fs.close;
        closeFn(toClose, (e) => {
          if (typeof cb === "function") cb(e || null);
        });
        return;
      }
      if (typeof cb === "function") cb(null);
    }

    const readableOpts = {
      highWaterMark,
      autoDestroy: autoClose,
      emitClose,
      read(n) {
        if (eof || stream.destroyed) return;
        ensureOpen().then(
          () => {
            if (eof || stream.destroyed) return;
            let toRead = n || highWaterMark;
            if (rangeEnd !== null && Number.isFinite(rangeEnd)) {
              const remaining = rangeEnd - cursorPos + 1;
              if (remaining <= 0) {
                eof = true;
                stream.push(null);
                return;
              }
              toRead = Math.min(toRead, remaining);
            }
            const buf = Buffer.allocUnsafe(toRead);
            const onRead = (err, bytesRead) => {
              if (err) {
                stream.destroy(err);
                return;
              }
              if (stream.destroyed) return;
              if (bytesRead === 0) {
                eof = true;
                stream.push(null);
                return;
              }
              stream.bytesRead += bytesRead;
              cursorPos += bytesRead;
              if (position !== null) {
                position += bytesRead;
                stream.pos = position;
              }
              const hitEnd =
                rangeEnd !== null &&
                Number.isFinite(rangeEnd) &&
                cursorPos > rangeEnd;
              if (hitEnd) {
                eof = true;
              }
              // A retained short chunk must not keep a whole highWaterMark
              // allocation (or uninitialized spare capacity) alive.
              stream.push(bytesRead === buf.length ? buf : Buffer.from(buf.subarray(0, bytesRead)));
              if (hitEnd) {
                stream.push(null);
              }
            };
            if (fileHandle !== null) {
              const args = position === null ? [buf, 0, toRead] : [buf, 0, toRead, position];
              fileHandle.read(...args).then(
                (res) => onRead(null, res.bytesRead),
                (err) => onRead(err)
              );
            } else {
              const readFn = customFs ? customFs.read : fs.read;
              readFn(stream.fd, buf, 0, toRead, position, onRead);
            }
          }
        ).catch(err => {
          if (!stream.destroyed) stream.destroy(err);
        });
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
    if (encoding !== null) {
      readableOpts.encoding = encoding;
    }

    const stream = new Readable(readableOpts);
    stream.path = path;
    stream.flags = flags;
    stream.mode = mode;
    stream.start = start;
    stream.end = end;
    stream.pos = position;
    stream.bytesRead = 0;
    stream.autoClose = autoClose;

    if (fdOpt !== null) {
      stream.fd = isFileHandle ? fdOpt.fd : fdOpt;
      openPromise = Promise.resolve();
      queueMicrotask(() => {
        if (!stream.destroyed) stream.emit("ready");
      });
    } else {
      stream.fd = null;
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

    if (fdOpt === null) {
      queueMicrotask(() => {
        if (!stream.destroyed && !(signal && signal.aborted)) {
          ensureOpen().catch((err) => {
            if (!stream.destroyed) stream.destroy(err);
          });
        }
      });
    }

    stream.close = function (cb) {
      forceClose = true;
      if (typeof cb === "function") {
        if (stream.closed) {
          queueMicrotask(() => cb(null));
        } else {
          stream.once("close", () => cb(null));
        }
      }
      if (!stream.destroyed) {
        stream.destroy();
      } else if (!closed) {
        closeUnderlying(() => {
          if (emitClose) stream.emit("close");
        });
      }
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
