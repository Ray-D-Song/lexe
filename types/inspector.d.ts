/**
 * In-process memory profiling. No remote Inspector endpoint.
 *
 * Lexe does **not** implement the Node Inspector debugging protocol.
 * HeapProfiler snapshot, GC and sampling commands are supported through Session.
 */
declare module "inspector" {
  import { EventEmitter } from "node:events";
  /**
   * Returns the active inspector URL, or `undefined` if none is listening.
   * Lexe always returns `undefined`.
   */
  function url(): string | undefined;
  class Session extends EventEmitter {
    connect(): void;
    disconnect(): void;
    post(method: string, callback?: (error: Error | null, result?: unknown) => void): void | Promise<unknown>;
    post(method: string, params: Record<string, unknown>, callback?: (error: Error | null, result?: unknown) => void): void | Promise<unknown>;
  }
}
declare module "node:inspector" {
  export * from "inspector";
}
