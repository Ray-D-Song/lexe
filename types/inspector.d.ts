/** In-process profiling and an optional IPv4 loopback inspector endpoint. */
declare module "inspector" {
  import { EventEmitter } from "events";
  function url(): string | undefined;
  function open(port?: number, host?: string, wait?: boolean): Disposable;
  function waitForDebugger(): void;
  function close(): void;
  const console: Record<
    "log" | "info" | "warn" | "error" | "debug" | "dir" | "dirxml" | "table" | "time" | "timeEnd" |
    "timeLog" | "trace" | "group" | "groupCollapsed" | "groupEnd" | "clear" | "assert" | "count" | "countReset",
    (...args: unknown[]) => void
  >;
  const Network: Record<
    "requestWillBeSent" | "responseReceived" | "loadingFinished" | "loadingFailed" | "dataSent" | "dataReceived",
    (params?: Record<string, unknown>) => void
  >;

  class Session extends EventEmitter {
    connect(): void;
    disconnect(): void;
    post(method: string, params?: Record<string, unknown>): Promise<unknown>;
    post(method: string, callback: (error: Error | null, result?: unknown) => void): void;
    post(method: string, params: Record<string, unknown>, callback: (error: Error | null, result?: unknown) => void): void;
  }
}
declare module "node:inspector" {
  export * from "inspector";
}
declare module "inspector/promises" {
  import { EventEmitter } from "events";
  export { url, open, waitForDebugger, close, console, Network } from "inspector";
  export class Session extends EventEmitter {
    connect(): void;
    disconnect(): void;
    post(method: string, params?: Record<string, unknown>): Promise<unknown>;
  }
}
declare module "node:inspector/promises" {
  export * from "inspector/promises";
}
