import { Performance } from "perf_hooks";

export {};

declare global {
  function structuredClone<T>(value: T, options?: { transfer?: import("worker_threads").TransferList }): T;
  namespace QuickJS {
    type TypedArray =
      | Uint8Array
      | Uint8ClampedArray
      | Uint16Array
      | Uint32Array
      | Int8Array
      | Int16Array
      | Int32Array
      | BigUint64Array
      | BigInt64Array
      | Float32Array
      | Float64Array;
    type ArrayBufferView = TypedArray | DataView;
  }

  namespace NodeJS {
    interface Dict<T> {
      [key: string]: T | undefined;
    }
    type TypedArray = QuickJS.TypedArray;
    type ReadableStream = QuickJS.ReadableStream | import("tty").ReadStream;
    type WritableStream = QuickJS.WritableStream | import("tty").WriteStream;
  }

  type BufferEncoding = import("buffer").BufferEncoding;
  type Buffer = import("buffer").Buffer;
  var Buffer: typeof import("buffer").Buffer;
  var performance: Performance;
}
