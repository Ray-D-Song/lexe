(function (http2, serverPrototype) {
  const optionsKey = Symbol("options");
  const config = Symbol.for("lexe.http2.options");
  const fields = [
    ["headerTableSize", 1], ["enablePush", 2], ["maxConcurrentStreams", 3],
    ["initialWindowSize", 4], ["maxFrameSize", 5], ["maxHeaderListSize", 6],
    ["enableConnectProtocol", 8],
  ];
  const names = new Map(fields.map(([name, id]) => [id, name]));

  function fail(Type, code, message) {
    const error = new Type(message);
    error.code = code;
    throw error;
  }

  function invalid(name, expected, value) {
    const description = value == null ? String(value) : typeof value === "object"
      ? "an instance of " + (value.constructor?.name || "Object")
      : "type " + typeof value + " (" + (typeof value === "string" ? "'" + value + "'" : String(value)) + ")";
    fail(TypeError, "ERR_INVALID_ARG_TYPE",
      'The "' + name + '" argument must be ' + expected + ". Received " + description);
  }

  function check(name, value, min = 0, max = 0xffffffff) {
    const boolean = name === "enablePush" || name === "enableConnectProtocol";
    if (name === "maxFrameSize") { min = 16384; max = 0xffffff; }
    if (boolean ? typeof value !== "boolean" : !Number.isInteger(value) || value < min || value > max) {
      fail(boolean ? TypeError : RangeError, "ERR_HTTP2_INVALID_SETTING_VALUE",
        'Invalid value for setting "' + name + '": ' + String(value));
    }
  }

  function pack(settings = {}) {
    if (!settings || typeof settings !== "object") invalid("settings", "of type object", settings);
    const pairs = [];
    if (settings.maxHeaderSize !== undefined) check("maxHeaderSize", settings.maxHeaderSize);
    for (const [key, id] of fields) {
      let value = settings[key];
      if (id === 6 && value === undefined) value = settings.maxHeaderSize;
      if (value === undefined) continue;
      check(key, value);
      pairs.push([id, Number(value)]);
    }
    if (settings.customSettings !== undefined) {
      const custom = Object.entries(settings.customSettings);
      if (custom.length > 10) fail(Error, "ERR_HTTP2_TOO_MANY_CUSTOM_SETTINGS", "Cannot specify more than 10 custom settings");
      for (const [key, value] of custom) {
        check(key, Number(key), 0, 65535);
        check(key, value);
        if (!names.has(Number(key))) pairs.push([Number(key), value]);
      }
    }
    const data = Buffer.allocUnsafe(pairs.length * 6);
    for (let i = 0; i < pairs.length; i++) {
      data.writeUInt16BE(pairs[i][0], i * 6);
      data.writeUInt32BE(pairs[i][1], i * 6 + 2);
    }
    return data;
  }

  function unpack(buf, options = {}) {
    if (!ArrayBuffer.isView(buf) || buf instanceof DataView) {
      invalid("buf", "an instance of Buffer or TypedArray", buf);
    }
    const data = Buffer.isBuffer(buf) ? buf : Buffer.from(buf);
    if (data.length % 6 !== 0) fail(RangeError, "ERR_HTTP2_INVALID_PACKED_SETTINGS_LENGTH",
      "Packed settings length must be a multiple of six");
    const settings = {};
    for (let i = 0; i < data.length; i += 6) {
      const id = data.readUInt16BE(i);
      const raw = data.readUInt32BE(i + 2);
      const name = names.get(id);
      if (name) {
        const value = id === 2 || id === 8 ? Boolean(raw) : raw;
        if (options.validate) check(name, value);
        settings[name] = value;
        if (id === 6) settings.maxHeaderSize = value;
      } else {
        (settings.customSettings ??= {})[id] = raw;
      }
    }
    return settings;
  }

  http2.getPackedSettings = pack;
  http2.getUnpackedSettings = unpack;
  Object.defineProperty(serverPrototype, config, {
    value(options) {
      if (!this[optionsKey]) {
        const settings = options?.settings ?? {};
        pack(settings);
        this[optionsKey] = { ...options, settings: { ...settings } };
      }
      return this[optionsKey];
    },
  });
  serverPrototype.updateSettings = function updateSettings(settings) {
    pack(settings);
    const options = this[config]();
    options.settings = { ...options.settings, ...settings };
  };

  return { pack, unpack, invalid, config, optionsKey, fail };
})
