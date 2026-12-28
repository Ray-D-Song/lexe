(write, openSnapshot, { invalidType, coded }) => {
  function validate(options) {
    if (options === undefined) return;
    if (!options || typeof options !== "object" || Array.isArray(options))
      throw invalidType("options", "of type object", options);
    for (const name of ["exposeInternals", "exposeNumericValues"]) {
      const value = options[name];
      if (value !== undefined && typeof value !== "boolean")
        throw invalidType("options." + name, "of type boolean", value);
    }
  }

  function writeHeapSnapshot(path, options) {
    if (path !== undefined) {
      if (path instanceof Uint8Array) {
        const bytes = Buffer.from(path);
        path = bytes.toString();
        if (!Buffer.from(path).equals(bytes))
          throw coded(TypeError, "ERR_INVALID_ARG_VALUE", 'The "path" argument must be valid UTF-8.');
      } else if (path instanceof URL) path = require("node:url").fileURLToPath(path);
      if (typeof path !== "string")
        throw invalidType("path", "of type string or an instance of Buffer or URL", path);
      if (path.includes("\0"))
        throw coded(TypeError, "ERR_INVALID_ARG_VALUE", 'The argument "path" must be a string without null bytes.');
    }
    validate(options);
    return path === undefined ? write() : write(path);
  }

  function getHeapSnapshot(options) {
    validate(options);
    const { Readable } = require("node:stream");
    const next = openSnapshot();
    return new Readable({
      read() {
        const chunk = next(false);
        this.push(chunk == null ? null : Buffer.from(chunk));
      },
      destroy(error, callback) {
        next(true);
        callback(error);
      },
    });
  }
  return { writeHeapSnapshot, getHeapSnapshot };
}
