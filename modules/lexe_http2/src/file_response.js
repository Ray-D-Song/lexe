(function installFileResponses(proto, retain, validators) {
  "use strict";
  const { invalidType } = validators;

  function error(code, message, Type = Error) {
    return Object.assign(new Type(message), { code });
  }

  function prepare(stream, headers, options) {
    if (stream.destroyed || stream.closed)
      throw error("ERR_HTTP2_INVALID_STREAM", "The stream has been destroyed");
    if (stream.headersSent)
      throw error("ERR_HTTP2_HEADERS_SENT", "Response has already been initiated.");
    for (const [name, type] of [
      ["offset", "number"],
      ["length", "number"],
      ["statCheck", "function"],
    ]) {
      const value = options[name];
      if (value !== undefined && typeof value !== type) {
        const received = require("node:util").inspect(value);
        throw error(
          "ERR_INVALID_ARG_VALUE",
          `The property 'options.${name}' is invalid. Received ${received}`,
          TypeError
        );
      }
    }
    const status = Number(headers?.[":status"] ?? 200);
    if (stream.method === "HEAD" || [204, 205, 304].includes(status)) {
      throw error(
        "ERR_HTTP2_PAYLOAD_FORBIDDEN",
        `Responses with ${status} status must not have a payload`
      );
    }
    return { ...headers, ":status": status };
  }

  // The file reader owns END_STREAM while it is piping. Calling end()
  // immediately after respondWithFD must not truncate the transfer.
  const transferring = new WeakSet();
  const end = proto.end;
  proto.end = function (...args) {
    if (!transferring.has(this)) return end.apply(this, args);
    const callback = args.at(-1);
    if (typeof callback === "function") this.once("finish", callback);
    return this;
  };

  function keepAlive(stream) {
    const release = retain();
    transferring.add(stream);
    function done() {
      transferring.delete(stream);
      stream.off("finish", done);
      stream.off("close", done);
      release();
    }
    stream.once("finish", done);
    stream.once("close", done);
    return done;
  }

  function transfer(stream, fd, ownsFd, headers, options, done) {
    const fs = require("node:fs");
    // The path API transfers ownership to the ReadStream. A caller-supplied
    // descriptor (or FileHandle) must remain usable even after cancellation.
    let owned = ownsFd;
    function release() {
      done();
      if (owned) {
        owned = false;
        fs.close(fd, () => {});
      }
    }
    function fail(err) {
      release();
      if (stream.closed || stream.destroyed) return;
      if (ownsFd && options.onError && !stream.headersSent) options.onError(err);
      else if (!ownsFd && err.code === "EBADF") stream.close(2);
      else stream.destroy(err);
    }
    function send(err, stat) {
      if (err) return fail(err);
      if (stream.closed || stream.destroyed || stream.headersSent) return release();
      const range = { offset: options.offset ?? 0, length: options.length ?? -1 };
      try {
        if (stat && !stat.isFile()) {
          if (stat.isDirectory()) throw error("ERR_HTTP2_SEND_FILE", "Directories cannot be sent");
          if (options.offset !== undefined || options.length !== undefined)
            throw error("ERR_HTTP2_SEND_FILE_NOSEEK", "Offset or length can only be specified for regular files");
          range.offset = -1;
        }
        if (options.statCheck) {
          const args = ownsFd ? [stat, headers] : [stat, headers, range];
          if (
            Reflect.apply(options.statCheck, stream, args) === false ||
            stream.headersSent ||
            stream.closed ||
            stream.destroyed
          )
            return release();
        }
        if (ownsFd && stat.isFile()) {
          const remaining = Math.max(0, stat.size - range.offset);
          range.length = range.length < 0 ? remaining : Math.min(remaining, range.length);
          headers["content-length"] = range.length;
        }
        stream.respond(headers, options);
        if (range.length === 0 || stream.writableEnded) {
          release();
          if (!stream.writableEnded) stream.end();
          return;
        }
        const input = fs.createReadStream(null, {
          fd,
          autoClose: ownsFd,
          start: range.offset >= 0 ? range.offset : undefined,
          end: range.length < 0 ? undefined : range.offset + range.length - 1,
        });
        owned = false;
        const cancel = () => input.destroy();
        stream.once("close", cancel);
        input.once("end", () => {
          transferring.delete(stream);
          stream.off("close", cancel);
        });
        input.once("error", fail);
        input.pipe(stream);
      } catch (error) {
        fail(error);
      }
    }
    if (!ownsFd && !options.statCheck) send();
    else if (typeof fd === "number") fs.fstat(fd, send);
    else fd.stat().then((stat) => send(null, stat), fail);
  }

  proto.respondWithFile = function respondWithFile(path, headers, options = {}) {
    const fields = prepare(this, headers, options);
    const opts = { ...options };
    const done = keepAlive(this);
    try {
      require("node:fs").open(path, "r", (err, fd) => {
        if (!err) return transfer(this, fd, true, fields, opts, done);
        done();
        if (this.closed || this.destroyed) return;
        if (opts.onError) opts.onError(err);
        else this.destroy(err);
      });
    } catch (err) {
      done();
      throw err;
    }
  };

  proto.respondWithFD = function respondWithFD(fd, headers, options = {}) {
    const fields = prepare(this, headers, options);
    if (typeof fd !== "number" && !(typeof fd?.fd === "number" && typeof fd.read === "function")) {
      throw invalidType("fd", "of type number or an instance of FileHandle", fd);
    }
    transfer(this, fd, false, fields, { ...options }, keepAlive(this));
  };
});
