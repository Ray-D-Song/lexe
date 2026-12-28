/**
 * The `fs` module enables interacting with the file system in a
 * way modeled on standard POSIX functions.
 *
 * To use the promise-based APIs:
 *
 * ```js
 * import * as fs from 'fs/promises';
 * ```
 *
 * To use the sync APIs:
 *
 * ```js
 * import * as fs from 'fs';
 * ```
 *
 * All file system operations have synchronous and promise-based forms.
 */
declare module "fs" {
  import * as promises from "fs/promises";
  import { Buffer, BufferEncoding } from "buffer";
  import { EventEmitter } from "events";
  import { Readable, Writable } from "stream";
  export { promises };

  /**
   * Valid types for path values in "fs".
   */
  export type PathLike = string;
  export type Mode = number;

  /**
   * Path input accepted by {@link realpathSync} / {@link realpath}.
   * Other fs APIs currently only accept string paths.
   */
  export type RealpathPathLike = string | Buffer | import("url").URL;

  export interface RealpathOptions {
    encoding?: BufferEncoding | null;
  }

  export interface RealpathBufferOptions {
    encoding: "buffer";
  }

  export interface StatsBase<T> {
    isFile(): boolean;
    isDirectory(): boolean;
    isBlockDevice(): boolean;
    isCharacterDevice(): boolean;
    isSymbolicLink(): boolean;
    isFIFO(): boolean;
    isSocket(): boolean;
    dev: T;
    ino: T;
    mode: T;
    nlink: T;
    uid: T;
    gid: T;
    rdev: T;
    size: T;
    blksize: T;
    blocks: T;
    atimeMs: T;
    mtimeMs: T;
    ctimeMs: T;
    birthtimeMs: T;
    atime: Date;
    mtime: Date;
    ctime: Date;
    birthtime: Date;
  }
  export interface Stats extends StatsBase<number> {}
  export interface BigIntStats extends StatsBase<bigint> {
    atimeNs: bigint;
    mtimeNs: bigint;
    ctimeNs: bigint;
    birthtimeNs: bigint;
  }
  /**
   * A `fs.Stats` object provides information about a file.
   *
   * `Stat` objects are not to be created directly using the `new` keyword.
   *
   * ```console
   * Stats {
   *   dev: 2114,
   *   ino: 48064969,
   *   mode: 33188,
   *   nlink: 1,
   *   uid: 85,
   *   gid: 100,
   *   rdev: 0,
   *   size: 527,
   *   blksize: 4096,
   *   blocks: 8,
   *   atimeMs: 1318289051000.1,
   *   mtimeMs: 1318289051000.1,
   *   ctimeMs: 1318289051000.1,
   *   birthtimeMs: 1318289051000.1,
   *   atime: Mon, 10 Oct 2011 23:24:11 GMT,
   *   mtime: Mon, 10 Oct 2011 23:24:11 GMT,
   *   ctime: Mon, 10 Oct 2011 23:24:11 GMT,
   *   birthtime: Mon, 10 Oct 2011 23:24:11 GMT }
   * ```
   */
  export class Stats {}

  /**
   * A representation of a directory entry, which can be a file or a subdirectory
   * within the directory. A directory entry is a combination of the file name and file type pairs.
   *
   * Additionally, when {@link promises.readdir} or {@link readdirSync} is called with
   * the `withFileTypes` option set to `true`, the resulting array is filled with `fs.Dirent` objects, rather than strings.
   */
  export class Dirent<Name extends string | Buffer = string, Parent extends string | Uint8Array = string> {
    constructor(name?: Name, type?: number, parentPath?: Parent);
    /**
     * Returns `true` if the `fs.Dirent` object describes a regular file.
     */
    isFile(): boolean;
    /**
     * Returns `true` if the `fs.Dirent` object describes a file system
     * directory.
     */
    isDirectory(): boolean;
    /**
     * Returns `true` if the `fs.Dirent` object describes a block device.
     */
    isBlockDevice(): boolean;
    /**
     * Returns `true` if the `fs.Dirent` object describes a character device.
     */
    isCharacterDevice(): boolean;
    /**
     * Returns `true` if the `fs.Dirent` object describes a symbolic link.
     */
    isSymbolicLink(): boolean;
    /**
     * Returns `true` if the `fs.Dirent` object describes a first-in-first-out
     * (FIFO) pipe.
     */
    isFIFO(): boolean;
    /**
     * Returns `true` if the `fs.Dirent` object describes a socket.
     */
    isSocket(): boolean;
    /**
     * The file name that this `fs.Dirent` object refers to.
     */
    name: Name;
    /**
     * The base path that this `fs.Dirent` object refers to.
     */
    parentPath: Parent;
  }

  export type WatchEventType = "rename" | "change";

  export interface WatchOptions {
    encoding?: BufferEncoding | "buffer" | null | undefined;
    persistent?: boolean | undefined;
    recursive?: boolean | undefined;
  }

  export type WatchListener<T extends string | Buffer = string> = (
    eventType: WatchEventType,
    filename: T | null
  ) => void;

  export interface FSWatcher extends EventEmitter {
    close(): void;
    ref(): this;
    unref(): this;
  }

  export function watch(
    filename: PathLike,
    options?: WatchOptions | BufferEncoding | null,
    listener?: WatchListener
  ): FSWatcher;

  export function watch(filename: PathLike, listener?: WatchListener): FSWatcher;

  export interface StatSyncFn extends Function {
    (path: PathLike, options: { bigint: true; throwIfNoEntry: false }): BigIntStats | undefined;
    (path: PathLike, options: { bigint?: false; throwIfNoEntry: false }): Stats | undefined;
    (path: PathLike, options: { bigint: true; throwIfNoEntry?: true }): BigIntStats;
    (path: PathLike, options?: { bigint?: false; throwIfNoEntry?: true } | null): Stats;
    (path: PathLike, options: StatOptions & { throwIfNoEntry?: boolean }): Stats | BigIntStats | undefined;
  }
  /**
   * Synchronous stat - Get file status.
   * @param path A path to a file.
   */
  export const statSync: StatSyncFn;
  export const lstatSync: StatSyncFn;

  export interface RmDirOptions {
    /**
     * @deprecated Use `fs.rm(path, { recursive: true, force: true })` instead.
     *
     * If `true`, perform a recursive directory removal. In
     * recursive mode, operations are retried on failure.
     * @default false
     */
    recursive?: boolean | undefined;
  }
  /**
   * Synchronous symlink(2) - Create a new symbolic link to an existing file.
   * @param target A path to an existing file. If a URL is provided, it must use the `file:` protocol.
   * @param path A path to the new symlink. If a URL is provided, it must use the `file:` protocol.
   * @param [type='null']
   */
  export function symlinkSync(
    target: PathLike,
    path: PathLike,
    type?: "dir" | "file" | "junction" | null
  ): void;

  /**
   * Synchronous [`rmdir(2)`](http://man7.org/linux/man-pages/man2/rmdir.2.html). Returns `undefined`.
   *
   * Using `fs.rmdirSync()` on a file (not a directory) results in an `ENOENT` error
   * on Windows and an `ENOTDIR` error on POSIX.
   *
   * To get a behavior similar to the `rm -rf` Unix command, use {@link rmSync} with options `{ recursive: true, force: true }`.
   */
  export function rmdirSync(path: PathLike, options?: RmDirOptions): void;

  export interface RmOptions {
    /**
     * When `true`, exceptions will be ignored if `path` does not exist.
     * @default false
     */
    force?: boolean | undefined;
    /**
     * If `true`, perform a recursive directory removal. In
     * recursive mode, operations are retried on failure.
     * @default false
     */
    recursive?: boolean | undefined;
  }

  /**
   * Synchronously removes files and directories (modeled on the standard POSIX `rm` utility). Returns `undefined`.
   */
  export function rmSync(path: PathLike, options?: RmOptions): void;

  export interface MakeDirectoryOptions {
    /**
     * Indicates whether parent folders should be created.
     * If a folder was created, the path to the first created folder will be returned.
     * @default false
     */
    recursive?: boolean | undefined;
    /**
     * A file mode. If not specified
     * @default 0o777
     */
    mode?: Mode | undefined;
  }

  /**
   * Synchronously creates a directory. Returns the `path`.
   *
   * See the POSIX [`mkdir(2)`](http://man7.org/linux/man-pages/man2/mkdir.2.html) documentation for more details.
   */
  export function mkdirSync(
    path: PathLike,
    options?: MakeDirectoryOptions
  ): string;

  /**
   * Returns the created directory path.
   *
   * For detailed information, see the documentation of the asynchronous version of
   * this API: {@link promises.mkdtemp}.
   */
  export function mkdtempSync(prefix: string): string;

  export type DirectoryPath = string | Uint8Array | import("url").URL;
  export type DirectoryParent<P> = P extends Uint8Array ? P : string;
  type DirectoryEncoding = BufferEncoding | "buffer" | null;
  export type ReadDirOptions = DirectoryEncoding | {
    encoding?: DirectoryEncoding;
    withFileTypes?: boolean;
    recursive?: boolean;
  };
  export interface OpenDirOptions {
    encoding?: DirectoryEncoding;
    recursive?: boolean;
    bufferSize?: number;
  }
  type NameFor<E> = E extends "buffer" ? Buffer : string;
  export type DirectoryName<O> = O extends { encoding?: infer E } ? NameFor<E> : NameFor<O>;
  type DirectoryItem<P, O, WithTypes> = WithTypes extends true
    ? Dirent<DirectoryName<O>, DirectoryParent<P>>
    : DirectoryName<O>;
  export type ReadDirEntry<P, O> = O extends { withFileTypes?: infer F }
    ? DirectoryItem<P, O, F>
    : DirectoryName<O>;

  /** A byte path is preserved as the parent even when the names are strings. */
  export function readdirSync<P extends DirectoryPath, const O extends ReadDirOptions | undefined = undefined>(
    path: P, options?: O
  ): ReadDirEntry<P, O>[];
  export function readdir(path: DirectoryPath, callback: (err: NodeJS.ErrnoException | null, names: string[]) => void): void;
  export function readdir<P extends DirectoryPath, const O extends ReadDirOptions | undefined>(
    path: P, options: O, callback: (err: NodeJS.ErrnoException | null, entries: ReadDirEntry<P, O>[]) => void
  ): void;

  export class Dir<Name extends string | Buffer = string, Parent extends string | Uint8Array = string>
    implements AsyncIterable<Dirent<Name, Parent>> {
    private constructor();
    readonly path: Parent;
    read(): Promise<Dirent<Name, Parent> | null>;
    read(callback: (err: NodeJS.ErrnoException | null, entry: Dirent<Name, Parent> | null) => void): void;
    readSync(): Dirent<Name, Parent> | null;
    close(): Promise<void>;
    close(callback: (err?: NodeJS.ErrnoException | null) => void): void;
    closeSync(): void;
    [Symbol.asyncIterator](): AsyncIterableIterator<Dirent<Name, Parent>>;
    [Symbol.dispose](): void;
    [Symbol.asyncDispose](): Promise<void>;
  }
  export function opendirSync<P extends DirectoryPath, const O extends OpenDirOptions | undefined = undefined>(
    path: P, options?: O
  ): Dir<DirectoryName<O>, DirectoryParent<P>>;
  export function opendir<P extends DirectoryPath>(
    path: P, callback: (err: NodeJS.ErrnoException | null, dir: Dir<string, DirectoryParent<P>>) => void
  ): void;
  export function opendir<P extends DirectoryPath, const O extends OpenDirOptions | undefined>(
    path: P, options: O, callback: (err: NodeJS.ErrnoException | null, dir: Dir<DirectoryName<O>, DirectoryParent<P>>) => void
  ): void;

  /**
   * Returns the contents of the `path`.
   *
   * For detailed information, see the documentation of the asynchronous version of
   * this API: {@link promises.readFile}.
   *
   * If the `encoding` option is specified then this function returns a
   * string. Otherwise it returns a buffer.
   *
   * @param path A path to a file.
   */
  export function readFileSync(
    path: PathLike,
    options?: {
      encoding?: null | undefined;
    } | null
  ): Buffer;

  /**
   * Synchronously reads the entire contents of a file.
   * @param path A path to a file.
   * @param options Either the encoding for the result, or an object that contains the encoding.
   */
  export function readFileSync(
    path: PathLike,
    options:
      | {
          encoding: BufferEncoding;
        }
      | BufferEncoding
  ): string;

  /**
   * Returns `undefined`.
   *
   * For detailed information, see the documentation of the asynchronous version of
   * this API: {@link promises.writeFile}.
   * @param file A path to a file.
   */
  export function writeFileSync(
    file: PathLike,
    data:
      | string
      | Buffer
      | QuickJS.ArrayBufferView
      | ArrayBuffer
      | SharedArrayBuffer,
    options?:
      | {
          mode?: Mode | undefined;
        }
      | undefined
  ): void;

  export namespace constants {
    // File Access Constants
    /** Constant for fs.access(). File is visible to the calling process. */
    const F_OK: number;
    /** Constant for fs.access(). File can be read by the calling process. */
    const R_OK: number;
    /** Constant for fs.access(). File can be written by the calling process. */
    const W_OK: number;
    /** Constant for fs.access(). File can be executed by the calling process. */
    const X_OK: number;
  }

  /**
   * Synchronously tests a user's permissions for the file or directory specified
   * by `path`. The `mode` argument is an optional integer that specifies the
   * accessibility checks to be performed. `mode` should be either the value `fs.constants.F_OK` or a mask consisting of the bitwise OR of any of `fs.constants.R_OK`, `fs.constants.W_OK`, and
   * `fs.constants.X_OK` (e.g.`fs.constants.W_OK | fs.constants.R_OK`). Check `File access constants` for
   * possible values of `mode`.
   *
   * If any of the accessibility checks fail, an `Error` will be thrown. Otherwise,
   * the method will return `undefined`.
   *
   * ```js
   * import { accessSync, constants } from 'fs';
   *
   * try {
   *   accessSync('etc/passwd', constants.R_OK | constants.W_OK);
   *   console.log('can read/write');
   * } catch (err) {
   *   console.error('no access!');
   * }
   * ```
   * @param [mode=fs.constants.F_OK]
   */
  export function accessSync(path: PathLike, mode?: Mode): void;

  /**
   * For detailed information, see the documentation of the asynchronous version of
   * this API: {@link chmod}.
   *
   * See the POSIX [`chmod(2)`](http://man7.org/linux/man-pages/man2/chmod.2.html) documentation for more detail.
   */
  export function chmodSync(path: PathLike, mode: Mode): void;

  /**
   * Synchronously renames a file or directory from `oldPath` to `newPath`.
   *
   * For detailed information, see the documentation of the asynchronous version of
   * this API: {@link promises.rename}.
   */
  export function renameSync(oldPath: PathLike, newPath: PathLike): void;

  /**
   * Synchronously computes the canonical pathname by resolving `.`, `..` and
   * symbolic links.
   */
  export function realpathSync(
    path: RealpathPathLike,
    options: "buffer" | RealpathBufferOptions
  ): Buffer;
  export function realpathSync(
    path: RealpathPathLike,
    options?: BufferEncoding | RealpathOptions | null
  ): string;
  export function realpathSync(
    path: RealpathPathLike,
    options?:
      | BufferEncoding
      | "buffer"
      | RealpathOptions
      | RealpathBufferOptions
      | null
  ): string | Buffer;
  export namespace realpathSync {
    function native(
      path: RealpathPathLike,
      options: "buffer" | RealpathBufferOptions
    ): Buffer;
    function native(
      path: RealpathPathLike,
      options?: BufferEncoding | RealpathOptions | null
    ): string;
    function native(
      path: RealpathPathLike,
      options?:
        | BufferEncoding
        | "buffer"
        | RealpathOptions
        | RealpathBufferOptions
        | null
    ): string | Buffer;
  }

  /**
   * Asynchronously computes the canonical pathname by resolving `.`, `..` and
   * symbolic links.
   */
  export function realpath(
    path: RealpathPathLike,
    callback: (err: Error | null, resolvedPath: string) => void
  ): void;
  export function realpath(
    path: RealpathPathLike,
    options: "buffer" | RealpathBufferOptions,
    callback: (err: Error | null, resolvedPath: Buffer) => void
  ): void;
  export function realpath(
    path: RealpathPathLike,
    options: BufferEncoding | RealpathOptions | null | undefined,
    callback: (err: Error | null, resolvedPath: string) => void
  ): void;
  export function realpath(
    path: RealpathPathLike,
    options:
      | BufferEncoding
      | "buffer"
      | RealpathOptions
      | RealpathBufferOptions
      | null
      | undefined,
    callback: (err: Error | null, resolvedPath: string | Buffer) => void
  ): void;
  export namespace realpath {
    function native(
      path: RealpathPathLike,
      callback: (err: Error | null, resolvedPath: string) => void
    ): void;
    function native(
      path: RealpathPathLike,
      options: "buffer" | RealpathBufferOptions,
      callback: (err: Error | null, resolvedPath: Buffer) => void
    ): void;
    function native(
      path: RealpathPathLike,
      options: BufferEncoding | RealpathOptions | null | undefined,
      callback: (err: Error | null, resolvedPath: string) => void
    ): void;
    function native(
      path: RealpathPathLike,
      options:
        | BufferEncoding
        | "buffer"
        | RealpathOptions
        | RealpathBufferOptions
        | null
        | undefined,
      callback: (err: Error | null, resolvedPath: string | Buffer) => void
    ): void;
  }

  /**
   * Asynchronously tests a user's permissions for the file or directory specified by `path`.
   *
   * Overload order matters: TypeScript uses the last signature when inferring
   * through `util.promisify`, so the callback-only form is last.
   */
  export function access(
    path: PathLike,
    mode: Mode,
    callback: (err: Error | null) => void
  ): void;
  export function access(
    path: PathLike,
    callback: (err: Error | null) => void
  ): void;

  export interface StatOptions {
    bigint?: boolean | undefined;
  }

  /**
   * Asynchronous [`stat(2)`](http://man7.org/linux/man-pages/man2/stat.2.html).
   * `{ bigint: true }` returns integer fields as BigInts, including nanosecond timestamps.
   *
   * Callback-only overload is last for `util.promisify` inference.
   */
  export function stat(
    path: PathLike,
    options: { bigint: true },
    callback: (err: Error | null, stats: BigIntStats) => void
  ): void;
  export function stat(
    path: PathLike,
    options: StatOptions | undefined | null,
    callback: (err: Error | null, stats: Stats) => void
  ): void;
  export function stat(
    path: PathLike,
    callback: (err: Error | null, stats: Stats) => void
  ): void;

  /**
   * Asynchronous [`lstat(2)`](http://man7.org/linux/man-pages/man2/lstat.2.html).
   * `{ bigint: true }` returns integer fields as BigInts, including nanosecond timestamps.
   *
   * Callback-only overload is last for `util.promisify` inference.
   */
  export function lstat(
    path: PathLike,
    options: { bigint: true },
    callback: (err: Error | null, stats: BigIntStats) => void
  ): void;
  export function lstat(
    path: PathLike,
    options: StatOptions | undefined | null,
    callback: (err: Error | null, stats: Stats) => void
  ): void;
  export function lstat(
    path: PathLike,
    callback: (err: Error | null, stats: Stats) => void
  ): void;

  /**
   * Returns `true` if the path exists, `false` otherwise.
   * Errors other than existence (including permission errors) also yield `false`.
   */
  export function existsSync(path: PathLike): boolean;

  interface FileStreamOptions {
    autoClose?: boolean;
    emitClose?: boolean;
    flags?: string | number;
    highWaterMark?: number;
    mode?: number | string;
    signal?: AbortSignal;
    /** Inclusive start byte offset. */
    start?: number;
  }
  type FileStreamSource =
    | { fd?: number | null; fs?: object }
    | { fd: promises.FileHandle; fs?: never };
  export type CreateReadStreamOptions = FileStreamOptions & FileStreamSource & {
    encoding?: BufferEncoding | "buffer" | null;
    /** Inclusive end byte offset. */
    end?: number;
  };
  export type CreateWriteStreamOptions = FileStreamOptions & FileStreamSource & {
    encoding?: BufferEncoding | null;
    defaultEncoding?: BufferEncoding;
    flush?: boolean;
  };

  export class ReadStream extends Readable {
    constructor(path: RealpathPathLike, options?: BufferEncoding | CreateReadStreamOptions);
    readonly path: string | Buffer | undefined;
    readonly fd: number | null;
    readonly pending: boolean;
    readonly bytesRead: number;
    readonly closed: boolean;
    autoClose: boolean;
    close(callback?: (error?: NodeJS.ErrnoException | null) => void): void;
  }
  export class WriteStream extends Writable {
    constructor(path: RealpathPathLike, options?: BufferEncoding | CreateWriteStreamOptions);
    readonly path: string | Buffer | undefined;
    readonly fd: number | null;
    readonly pending: boolean;
    readonly bytesWritten: number;
    readonly closed: boolean;
    autoClose: boolean;
    close(callback?: (error?: NodeJS.ErrnoException | null) => void): void;
  }
  export { ReadStream as FileReadStream, WriteStream as FileWriteStream };
  export function createReadStream(path: RealpathPathLike, options?: BufferEncoding | CreateReadStreamOptions): ReadStream;
  export function createReadStream(path: null | undefined, options: CreateReadStreamOptions & { fd: number | promises.FileHandle }): ReadStream;
  export function createWriteStream(path: RealpathPathLike, options?: BufferEncoding | CreateWriteStreamOptions): WriteStream;
  export function createWriteStream(path: null | undefined, options: CreateWriteStreamOptions & { fd: number | promises.FileHandle }): WriteStream;
}

declare module "node:fs" {
  export * from "fs";
  import * as fs from "fs";
  export default fs;
}
