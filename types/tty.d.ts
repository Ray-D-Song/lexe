
declare module "tty" {
  import { Socket } from "net";

  /**
   * The `tty.isatty()` method returns `true` if the given `fd` is associated with
   * a TTY and `false` if it is not, including whenever `fd` is not a non-negative
   * integer.
   * @since v0.5.8
   * @param fd A numeric file descriptor
   */
  function isatty(fd: number): boolean;

  class ReadStream extends Socket {
    constructor(fd: number, options?: object);
    isRaw: boolean;
    isTTY: boolean;
    fd: number;
    setRawMode(mode: boolean): this;
    resume(): this;
    pause(): this;
    ref(): this;
    unref(): this;
  }

  class WriteStream extends Socket {
    constructor(fd: number);
    isTTY: boolean;
    fd: number;
    columns: number;
    rows: number;
    getWindowSize(): [number, number];
    cursorTo(x: number, y?: number, callback?: () => void): boolean;
    moveCursor(dx: number, dy: number, callback?: () => void): boolean;
    clearLine(dir?: -1 | 0 | 1, callback?: () => void): boolean;
    clearScreenDown(callback?: () => void): boolean;
    hasColors(env?: object): boolean;
    hasColors(count: number, env?: object): boolean;
    getColorDepth(env?: object): number;
    ref(): this;
    unref(): this;
  }

  export { isatty, ReadStream, WriteStream };
}

declare module "node:tty" {
  export * from "tty";
}