// A terminal owns a native descriptor, but callers interact with an ordinary
// Socket. Keep the callbacks, buffering and decoder on the JS stream.
(function (tty, NativeRead, NativeWrite) {
  "use strict";

  const isTerminal = tty.isatty;
  tty.isatty = function isatty(fd) {
    return Number.isInteger(fd) && fd >= 0 && fd <= 0x7fffffff && isTerminal(fd);
  };

  // Embedders can load the native TTY module without the Node stream bundle.
  const Socket = globalThis.process?.getBuiltinModule?.("net")?.Socket;
  if (!Socket) {
    tty.ReadStream = NativeRead;
    tty.WriteStream = NativeWrite;
    return;
  }
  for (const stream of [ReadStream, WriteStream]) {
    Object.setPrototypeOf(stream, Socket);
    Object.setPrototypeOf(stream.prototype, Socket.prototype);
  }

  function validateFd(fd) {
    if (!Number.isInteger(fd) || fd < 0 || fd > 0x7fffffff) {
      throw Object.assign(new RangeError(`"fd" must be a positive integer: ${fd}`), { code: "ERR_INVALID_FD" });
    }
  }

  function ReadStream(fd, options) {
    if (!(this instanceof ReadStream)) return new ReadStream(fd, options);
    validateFd(fd);
    const handle = new NativeRead(fd);
    Socket.call(this, { readableHighWaterMark: 0, ...options, fd, handle });
    this.isRaw = false;
    this.isTTY = handle.isTTY;
    handle.on("error", err => this.destroy(err));
    handle.once("end", () => this.push(null));
    // Registering the first data listener starts the native reader. Defer it
    // until _read so constructing stdin cannot keep an idle process alive.
    let started = false;
    handle.pauseReading = () => handle.pause();
    handle.resumeReading = () => {
      if (this.destroyed || this.readableEnded) return;
      if (!started) {
        started = true;
        handle.on("data", chunk => {
          if (!this._onSocketData(chunk)) handle.pause();
        });
      } else {
        handle.resume();
      }
      if (this._unref) handle.unref();
    };
  }

  ReadStream.prototype.setRawMode = function (flag) {
    this._handle.setRawMode(!!flag);
    this.isRaw = this._handle.isRaw;
    return this;
  };

  function WriteStream(fd) {
    if (!(this instanceof WriteStream)) return new WriteStream(fd);
    validateFd(fd);
    const handle = new NativeWrite(fd);
    Socket.call(this, { readable: false, handle });
    this.fd = fd;
    handle.destroy = () => handle.end();
    if (!handle.isTTY) this.isTTY = false;
    this.columns = handle.columns;
    this.rows = handle.rows;
    // Native writes are synchronous, including console handles on Windows.
    // Route an error through Writable exactly once, after the syscall returns.
    let failure;
    handle.on("error", err => { failure = err; });
    this._writeBytes = (chunk, done) => {
      failure = undefined;
      handle.write(chunk);
      done(failure);
    };
    const resize = () => {
      this.columns = handle.columns;
      this.rows = handle.rows;
      this.emit("resize");
    };
    this.on("newListener", name => {
      if (name === "resize" && !this.listenerCount(name)) handle.on("resize", resize);
    });
    this.on("removeListener", name => {
      if (name === "resize" && !this.listenerCount(name)) handle.off("resize", resize);
    });
  }

  const output = WriteStream.prototype;
  output.isTTY = true;
  output.getColorDepth = NativeWrite.prototype.getColorDepth;
  output.hasColors = NativeWrite.prototype.hasColors;
  output._refreshSize = function () {
    this._handle.refreshSize();
    this.columns = this._handle.columns;
    this.rows = this._handle.rows;
  };
  output.getWindowSize = function () {
    return [this.columns, this.rows];
  };
  for (const name of ["cursorTo", "moveCursor", "clearLine", "clearScreenDown"]) {
    output[name] = function (...args) {
      return process.getBuiltinModule("readline")[name](this, ...args);
    };
  }
  tty.ReadStream = ReadStream;
  tty.WriteStream = WriteStream;
});
