// Worker-local properties cannot mutate the host process or its IPC channel.
(function (proc) {
  const fail = (action) => {
    throw Object.assign(new Error(action + " is not supported in workers"), {
      code: "ERR_WORKER_UNSUPPORTED_OPERATION",
    });
  };
  Object.defineProperty(proc, "title", {
    value: proc.title,
    enumerable: true,
    writable: true,
    configurable: true,
  });
  const readMask = proc.umask;
  proc.umask = function umask(mask) {
    if (mask !== undefined) return fail("Setting process.umask()");
    return readMask();
  };
  const blocked = ["abort", "chdir", "send", "disconnect"];
  if (proc.platform !== "win32") {
    blocked.push("setuid", "seteuid", "setgid", "setegid", "setgroups", "initgroups");
  }
  for (const key of blocked) {
    const method = {
      [key]() {
        fail("process." + key + "()");
      },
    }[key];
    method.disabled = true;
    Object.defineProperty(proc, key, {
      value: method,
      enumerable: true,
      writable: true,
      configurable: true,
    });
  }
  for (const key of ["channel", "connected"]) {
    Object.defineProperty(proc, key, {
      get() {
        fail("process." + key);
      },
      configurable: true,
    });
  }
})(process);
