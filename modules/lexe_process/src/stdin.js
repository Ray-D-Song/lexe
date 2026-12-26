// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

(function (proc, source) {
  // A named import of stdin can run while QuickJS is linking node:stream.
  // Keep one object for both exports and resolve Readable only on first use.
  const stdin = { fd: source.fd, isTTY: false };
  proc.stdin = stdin;
  const lazy = new Proxy(
    {},
    {
      get(_, key) {
        initialize();
        return Reflect.get(stdin, key);
      },
      has(_, key) {
        initialize();
        return Reflect.has(stdin, key);
      },
      getPrototypeOf() {
        initialize();
        return Object.getPrototypeOf(stdin);
      },
    }
  );
  Object.setPrototypeOf(stdin, lazy);

  function initialize() {
    if (Object.getPrototypeOf(stdin) !== lazy) return;
    const { Readable } = proc.getBuiltinModule("node:stream");
    // Replace the lazy prototype before calling the constructor. Normal stream
    // operations now use Readable directly, with no proxy on the data path.
    Object.setPrototypeOf(stdin, Readable.prototype);
    let started = false;
    let unref = false;
    Readable.call(stdin, {
      read() {
        if (!started) {
          started = true;
          source.once("error", (err) => stdin.destroy(err));
          source.once("end", () => stdin.push(null));
          source.on("data", (chunk) => {
            if (!stdin.push(chunk)) source.pause();
          });
        } else {
          source.resume();
        }
        if (unref) source.unref();
      },
      destroy(err, done) {
        source.destroy();
        done(err);
      },
    });
    // A pending native read holds the process open, even with an empty pipe.
    // Let a same-turn resume win and allow a later read to restart the source.
    stdin.on("pause", () => {
      proc.nextTick(() => {
        if (!started || stdin.destroyed || stdin.readableFlowing) return;
        stdin._readableState.reading = false;
        source.pause();
      });
    });
    stdin.ref = () => {
      unref = false;
      if (started) source.ref();
      return stdin;
    };
    stdin.unref = () => {
      unref = true;
      source.unref();
      return stdin;
    };
  }
});
