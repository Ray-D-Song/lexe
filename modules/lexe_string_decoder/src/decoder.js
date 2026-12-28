(function (exports) {
  "use strict";
  const Native = exports.StringDecoder;
  const state = Symbol("decoder");
  // Accept StringDecoder.call(receiver, encoding), including legacy subclasses.
  function StringDecoder(encoding) {
    const decoder = new Native(encoding ? String(encoding) : "utf8");
    this.encoding = decoder.encoding;
    this[state] = decoder;
  }

  function getDecoder(self) {
    if (!self?.[state]) {
      const error = new TypeError('Value of "this" must be of type StringDecoder');
      error.code = "ERR_INVALID_THIS";
      throw error;
    }
    return self[state];
  }

  StringDecoder.prototype.write = function write(buf) {
    const decoder = getDecoder(this);
    if (typeof buf === "string") return buf;
    if (!ArrayBuffer.isView(buf)) {
      const received = buf == null ? String(buf) : typeof buf === "object"
        ? "an instance of " + (buf.constructor?.name || "Object")
        : "type " + typeof buf + " (" + String(buf) + ")";
      const error = new TypeError('The "buf" argument must be an instance of Buffer, TypedArray, or DataView. Received ' + received);
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    return decoder.write(buf);
  };

  StringDecoder.prototype.end = function end(buf) {
    const decoder = getDecoder(this);
    const text = buf === undefined ? "" : this.write(buf);
    return text + decoder.end();
  };

  StringDecoder.prototype.text = function text(buf, offset) {
    getDecoder(this).reset();
    return this.write(buf.subarray(offset));
  };

  Object.defineProperties(StringDecoder.prototype, {
    lastChar: { enumerable: true, configurable: true, get() { return Buffer.from(getDecoder(this).lastChar); } },
    lastNeed: { enumerable: true, configurable: true, get() { return getDecoder(this).lastNeed; } },
    lastTotal: { enumerable: true, configurable: true, get() { return getDecoder(this).lastTotal; } },
  });
  exports.StringDecoder = StringDecoder;
})
