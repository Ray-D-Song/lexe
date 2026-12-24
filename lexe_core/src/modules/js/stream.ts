// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
import { EventEmitter as EE } from "node:events";
// @ts-ignore
import { Readable } from "readable-stream/lib/_stream_readable.js";
// @ts-ignore
import { Writable } from "readable-stream/lib/_stream_writable.js";
// @ts-ignore
import { Duplex } from "readable-stream/lib/_stream_duplex.js";
// @ts-ignore
import { Transform } from "readable-stream/lib/_stream_transform.js";
// @ts-ignore
import { PassThrough } from "readable-stream/lib/_stream_passthrough.js";
// @ts-ignore
import finished from "readable-stream/lib/internal/streams/end-of-stream.js";
// @ts-ignore
import { addAbortSignal as attachAbortSignal } from "readable-stream/lib/internal/streams/add-abort-signal.js";
// @ts-ignore
import { pipeline as runPipeline } from "readable-stream/lib/internal/streams/pipeline.js";

import { inherits } from "node:util";
// @ts-ignore
import streamPromises from "readable-stream/lib/stream/promises.js";

// readable-stream calls back when the pipeline has *requested* destruction.
// An asynchronous _destroy may still own a file or socket at that point.
function afterDestroy(streams: any[], done: () => void) {
  const parts = Array.isArray(streams[0]) ? streams[0] : streams;
  let waiting = 0;
  for (const stream of parts) {
    if (!stream?.destroyed || stream.closed !== false) continue;
    const state = stream._writableState ?? stream._readableState;
    if (!state?.emitClose || state.closeEmitted) continue;
    waiting++;
    stream.once("close", () => {
      if (--waiting === 0) done();
    });
  }
  if (waiting === 0) done();
}

function validateDestinations(args: any[]) {
  const streams = Array.isArray(args[0]) ? args[0] : args;
  for (const dest of streams.slice(1)) {
    if (dest?._writableState && (dest.closed || dest.destroyed)) {
      const error = Object.assign(new Error("Cannot pipe to a closed or destroyed stream"), {
        code: "ERR_STREAM_UNABLE_TO_PIPE",
        toString() { return `${this.name} [${this.code}]: ${this.message}`; },
      });
      throw error;
    }
  }
}

function pipeline(...args: any[]) {
  const callback = args[args.length - 1];
  if (typeof callback !== "function") return runPipeline(...args);
  args.pop();
  validateDestinations(args);
  return runPipeline(...args, (error: any, value: any) => {
    if (error) afterDestroy(args, () => callback(error, value));
    else callback(error, value);
  });
}

const promises = {
  finished: streamPromises.finished,
  async pipeline(...args: any[]) {
    validateDestinations(args);
    return streamPromises.pipeline(...args).catch((error: any) =>
      new Promise((_, reject) => afterDestroy(args, () => reject(error)))
    );
  },
};
const customPromisify = Symbol.for("nodejs.util.promisify.custom");
Object.defineProperty(pipeline, customPromisify, { value: promises.pipeline });

const BufferCtor = (globalThis as any).Buffer;
const _isArrayBufferView = ArrayBuffer.isView;
const _isUint8Array = (value: unknown): value is Uint8Array => value instanceof Uint8Array;
const _uint8ArrayToBuffer = (chunk: Uint8Array) =>
  BufferCtor && BufferCtor.isBuffer(chunk)
    ? chunk
    : BufferCtor.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);

inherits(Stream, EE);
Stream.Readable = Readable;
Stream.Writable = Writable;
Stream.Duplex = Duplex;
Stream.Transform = Transform;
Stream.PassThrough = PassThrough;
Stream.finished = finished;
Stream.pipeline = pipeline;
Stream.promises = promises;
Stream._isArrayBufferView = _isArrayBufferView;
Stream._isUint8Array = _isUint8Array;
Stream._uint8ArrayToBuffer = _uint8ArrayToBuffer;
Stream.Stream = Stream;

// Lexe's native once() registers directly without going through Readable.on().
// Start a non-consuming read or notify for data that is already buffered.
const readableOnce = Readable.prototype.once;
Readable.prototype.once = function (event: string | symbol, listener: Function) {
  const result = readableOnce.call(this, event, listener);
  if (event === "readable" && this.listenerCount(event) === 1) {
    process.nextTick(() => {
      const state = this._readableState;
      if (this.destroyed || state.endEmitted || !this.listenerCount(event)) return;
      if (state.length || state.ended) {
        if (!state.emittedReadable) this.emit(event);
      } else {
        this.read(0);
      }
    });
  }
  return result;
};

// Web stream adapters — bridge bundled Node.js streams to native web streams
const enc = new TextEncoder();

Readable.toWeb = function (readable: any) {
  const iterator = readable[Symbol.asyncIterator]();
  return new ReadableStream({
    async pull(controller: any) {
      const { value, done } = await iterator.next();
      if (done) {
        controller.close();
      } else {
        controller.enqueue(
          typeof value === "string" ? enc.encode(value) : value
        );
      }
    },
    cancel(reason: any) {
      readable.destroy(reason);
    },
  });
};

Readable.fromWeb = function (readableStream: any, options?: any) {
  const reader = readableStream.getReader();
  return new Readable({
    ...options,
    async read() {
      const { value, done } = await reader.read();
      this.push(done ? null : value);
    },
  });
};

Writable.toWeb = function (writable: any) {
  return new WritableStream({
    write(chunk: any) {
      return new Promise<void>((resolve) => {
        if (!writable.write(chunk)) {
          writable.once("drain", resolve);
        } else {
          resolve();
        }
      });
    },
    close() {
      return new Promise<void>((resolve) => {
        writable.end(resolve);
      });
    },
    abort(reason: any) {
      writable.destroy(reason);
    },
  });
};

Writable.fromWeb = function (writableStream: any, options?: any) {
  const writer = writableStream.getWriter();
  return new Writable({
    ...options,
    async write(chunk: any, _encoding: any, callback: any) {
      try {
        await writer.write(chunk);
        callback();
      } catch (e) {
        callback(e);
      }
    },
    final(callback: any) {
      writer.close().then(callback, callback);
    },
  });
};

Duplex.toWeb = function (duplex: any) {
  return {
    readable: Readable.toWeb(duplex),
    writable: Writable.toWeb(duplex),
  };
};

Duplex.fromWeb = function (pair: any, options?: any) {
  const reader = pair.readable.getReader();
  const writer = pair.writable.getWriter();
  return new Duplex({
    ...options,
    async read() {
      const { value, done } = await reader.read();
      this.push(done ? null : value);
    },
    async write(chunk: any, _encoding: any, callback: any) {
      try {
        await writer.write(chunk);
        callback();
      } catch (e) {
        callback(e);
      }
    },
    final(callback: any) {
      writer.close().then(callback, callback);
    },
  });
};

function Stream(this: any) {
  EE.call(this);
}

Stream.prototype.pipe = function (dest: any, options: any) {
  var source = this;

  function ondata(chunk: any) {
    if (dest.writable) {
      if (false === dest.write(chunk) && source.pause) {
        source.pause();
      }
    }
  }

  source.on("data", ondata);

  function ondrain() {
    if (source.readable && source.resume) {
      source.resume();
    }
  }

  dest.on("drain", ondrain);

  // If the 'end' option is not supplied, dest.end() will be called when
  // source gets the 'end' or 'close' events.  Only dest.end() once.
  if (!dest._isStdio && (!options || options.end !== false)) {
    source.on("end", onend);
    source.on("close", onclose);
  }

  var didOnEnd = false;
  function onend() {
    if (didOnEnd) return;
    didOnEnd = true;

    dest.end();
  }

  function onclose() {
    if (didOnEnd) return;
    didOnEnd = true;

    if (typeof dest.destroy === "function") dest.destroy();
  }

  // don't leave dangling pipes when there are errors.
  function onerror(er: any) {
    cleanup();
    if (source.listenerCount("error") === 0) {
      throw er; // Unhandled stream error in pipe.
    }
  }

  source.on("error", onerror);
  dest.on("error", onerror);

  // remove all the event listeners that were added.
  function cleanup() {
    source.removeListener("data", ondata);
    dest.removeListener("drain", ondrain);

    source.removeListener("end", onend);
    source.removeListener("close", onclose);

    source.removeListener("error", onerror);
    dest.removeListener("error", onerror);

    source.removeListener("end", cleanup);
    source.removeListener("close", cleanup);

    dest.removeListener("close", cleanup);
  }

  source.on("end", cleanup);
  source.on("close", cleanup);

  dest.on("close", cleanup);

  dest.emit("pipe", source);

  // Allow for unix-like usage: A.pipe(B).pipe(C)
  return dest;
};

// ---------------------------------------------------------------------------
// Stream state predicates and composition helpers.
//
// Semantics follow `refs/node/lib/internal/streams/utils.js`: each predicate
// returns `null` (not `false`) when the argument is not a Node stream, because
// callers use that to distinguish "not applicable" from "known false".
// ---------------------------------------------------------------------------

function isNodeStream(obj: any): boolean {
  return !!(
    obj &&
    (obj._readableState ||
      obj._writableState ||
      (typeof obj.write === "function" && typeof obj.on === "function") ||
      (typeof obj.pipe === "function" && typeof obj.on === "function"))
  );
}

function isReadableNodeStream(obj: any, strict = false): boolean {
  return !!(
    obj &&
    typeof obj.pipe === "function" &&
    typeof obj.on === "function" &&
    (!strict ||
      (typeof obj.pause === "function" && typeof obj.resume === "function")) &&
    (!obj._writableState || obj._readableState?.readable !== false) &&
    (!obj._writableState || obj._readableState)
  );
}

function isWritableNodeStream(obj: any): boolean {
  return !!(
    obj &&
    typeof obj.write === "function" &&
    typeof obj.on === "function" &&
    (!obj._readableState || obj._writableState?.writable !== false)
  );
}

function isReadableStream(obj: any): boolean {
  return !!(
    obj &&
    !isNodeStream(obj) &&
    typeof obj.pipeThrough === "function" &&
    typeof obj.getReader === "function" &&
    typeof obj.cancel === "function"
  );
}

function isWritableStream(obj: any): boolean {
  return !!(
    obj &&
    !isNodeStream(obj) &&
    typeof obj.getWriter === "function" &&
    typeof obj.abort === "function"
  );
}

function isDestroyed(stream: any): boolean | null {
  if (!isNodeStream(stream)) return null;
  const wState = stream._writableState;
  const rState = stream._readableState;
  const state = wState || rState;
  return !!(stream.destroyed || state?.destroyed);
}

function isDisturbed(stream: any): boolean {
  return !!(
    stream &&
    (stream.readableDidRead ||
      stream.readableAborted ||
      stream._readableState?.dataEmitted ||
      stream._readableState?.emittedReadable ||
      stream._readableState?.endEmitted ||
      stream._writableState?.ended)
  );
}

function isErrored(stream: any): boolean {
  return !!(
    stream &&
    (stream.errored ||
      stream._readableState?.errored ||
      stream._writableState?.errored)
  );
}

function isReadable(stream: any): boolean | null {
  if (stream && typeof stream.readable === "boolean") {
    if (!isReadableNodeStream(stream)) return stream.readable;
  }
  if (typeof stream?.readable !== "boolean") return null;
  if (isDestroyed(stream)) return false;
  return isReadableNodeStream(stream) && stream.readable && !isReadableFinished(stream);
}

function isWritable(stream: any): boolean | null {
  if (typeof stream?.writable !== "boolean") return null;
  if (isDestroyed(stream)) return false;
  return (
    isWritableNodeStream(stream) && stream.writable && !isWritableEnded(stream)
  );
}

function isReadableFinished(stream: any, strict?: boolean): boolean | null {
  if (!isReadableNodeStream(stream)) return null;
  const rState = stream._readableState;
  if (rState?.errored) return false;
  if (typeof rState?.endEmitted !== "boolean") return null;
  return !!(
    rState.endEmitted ||
    (strict === false && rState.ended === true && rState.length === 0)
  );
}

function isWritableEnded(stream: any): boolean | null {
  if (!isWritableNodeStream(stream)) return null;
  if (stream.writableEnded === true) return true;
  const wState = stream._writableState;
  if (wState?.errored) return false;
  if (typeof wState?.ended !== "boolean") return null;
  return wState.ended;
}

function destroy(stream: any, error?: any): any {
  if (isNodeStream(stream)) {
    if (typeof stream.destroy === "function") {
      stream.destroy(error);
    }
    return stream;
  }
  if (isReadableStream(stream)) {
    stream.cancel(error);
    return stream;
  }
  return stream;
}

const kHighWaterMark = Symbol.for("lexe.stream.defaultHighWaterMark");
let defaultHighWaterMark: any = undefined;

function getDefaultHighWaterMark(objectMode: boolean = false) {
  if (defaultHighWaterMark === undefined) {
    return objectMode ? 16 : 16 * 1024;
  }
  return objectMode ? defaultHighWaterMark.object : defaultHighWaterMark.bytes;
}

function setDefaultHighWaterMark(objectMode: boolean, value: number) {
  if (typeof value !== "number" || value !== value || value < 0) {
    throw new TypeError(
      'The "value" argument must be of type number. Received ' + value
    );
  }
  if (defaultHighWaterMark === undefined) {
    defaultHighWaterMark = { object: 16, bytes: 16 * 1024 };
  }
  if (objectMode) {
    defaultHighWaterMark.object = value;
  } else {
    defaultHighWaterMark.bytes = value;
  }
  return value;
}

/** Abort every stream in `streams` when `signal` aborts. */
function addAbortSignal(signal: AbortSignal, stream: any): any {
  if (Array.isArray(stream)) {
    for (const child of stream) addAbortSignal(signal, child);
    return stream;
  }
  if (isNodeStream(stream)) return attachAbortSignal(signal, stream);
  const onAbort = () => {
    const err = new Error("The operation was aborted", { cause: signal.reason });
    err.name = "AbortError";
    (err as any).code = "ABORT_ERR";
    destroy(stream, err);
  };
  if (signal.aborted) onAbort();
  else signal.addEventListener("abort", onAbort, { once: true });
  return stream;
}

/**
 * Chain streams so the last one receives everything the first emits.
 *
 * Node distinguishes pipelines (async iterators / functions / web streams) from
 * plain Node streams; here both paths collapse to the same duplex wiring.
 */
function compose(...streams: any[]): any {
  if (streams.length === 0) {
    throw new TypeError("The 'streams' argument must be specified");
  }
  if (streams.length === 1) {
    return streams[0];
  }

  // A leading function is a pipeline source (Node allows `compose(fn, ...)`).
  let source = streams[0];
  let startIndex = 1;
  if (typeof source === "function" && !isNodeStream(source)) {
    const factory = source;
    const iterableSource = factory({ signal: undefined });
    source = Readable.from(iterableSource as any);
  }

  for (let i = startIndex; i < streams.length; i++) {
    const next = streams[i];
    if (next == null) continue;
    source = source.pipe(next);
  }
  return source;
}

/** Two Duplex objects wired to each other (Node's `duplexPair()`). */
function duplexPair(options?: any): [Duplex, Duplex] {
  let a: Duplex;
  let b: Duplex;
  const pending = new WeakMap<Duplex, () => void>();

  const make = () =>
    new Duplex({
      ...options,
      write(chunk: any, _enc: string, cb: () => void) {
        const other = this === a ? b : a;
        if (chunk.length === 0) return process.nextTick(cb);
        // The write completes when the opposite reader asks for more.
        // Writable "drain" on that side would refer to the reverse direction.
        other.push(chunk);
        pending.set(other, cb);
      },
      final(cb: () => void) {
        const other = this === a ? b : a;
        other.once("end", cb);
        other.push(null);
      },
      read() {
        const resume = pending.get(this);
        if (resume) {
          pending.delete(this);
          resume();
        }
      },
    });

  a = make();
  b = make();
  return [a, b];
}

// Attach the helpers to the default export too: `stream.isReadable(s)` and
// `stream.compose(a, b)` are how most code reaches them.
Object.assign(Stream, {
  isReadable,
  isWritable,
  isDestroyed,
  isDisturbed,
  isErrored,
  isNodeStream,
  isReadableStream,
  isWritableStream,
  compose,
  duplexPair,
  addAbortSignal,
  getDefaultHighWaterMark,
  setDefaultHighWaterMark,
  destroy,
});

export default Stream;
export {
  Readable,
  Writable,
  Duplex,
  Transform,
  PassThrough,
  finished,
  pipeline,
  Stream,
  isReadable,
  isWritable,
  isDestroyed,
  isDisturbed,
  isErrored,
  isNodeStream,
  isReadableStream,
  isWritableStream,
  compose,
  duplexPair,
  addAbortSignal,
  getDefaultHighWaterMark,
  setDefaultHighWaterMark,
  destroy,
  promises,
  _isArrayBufferView,
  _isUint8Array,
  _uint8ArrayToBuffer,
};
