// Custom inspect functions receive (depth, options, inspect) and render
// their own class prefix. Keep their public length at two.
(function (symbol) {
  "use strict";

  const quote = (value) =>
    "'" + String(value).replace(/\\/g, "\\\\").replace(/'/g, "\\'") + "'";

  function urlToInspect(depth, options) {
    const url = this;
    const name = url.constructor.name || "URL";
    if (depth < 0) return name + " {}";
    const lines = [
      "href: " + quote(url.href),
      "origin: " + quote(url.origin),
      "protocol: " + quote(url.protocol),
      "username: " + quote(url.username),
      "password: " + quote(url.password),
      "host: " + quote(url.host),
      "hostname: " + quote(url.hostname),
      "port: " + quote(url.port),
      "pathname: " + quote(url.pathname),
      "search: " + quote(url.search),
      // Node inspects the nested URLSearchParams with decremented depth, so a
      // `depth: 0` call renders it as `[Object]`.
      "searchParams: " +
        inspect(
          url.searchParams,
          options && typeof options.depth === "number"
            ? Object.assign({}, options, { depth: options.depth - 1 })
            : options
        ),
      "hash: " + quote(url.hash),
    ];
    if (options?.showHidden) {
      // Component offsets use the serialized URL, including the @ separating
      // credentials from the host. Missing fields use the uint32 sentinel.
      const href = url.href;
      const protocolEnd = url.protocol.length;
      const authority = href.startsWith("//", protocolEnd);
      const usernameEnd =
        protocolEnd + (authority ? 2 : 0) + url.username.length;
      const hostStart =
        usernameEnd + (url.password ? url.password.length + 1 : 0);
      const hostEnd =
        hostStart +
        (url.username || url.password ? 1 : 0) +
        url.hostname.length;
      const pathStart = hostEnd + (url.port ? url.port.length + 1 : 0);
      const hashStart = href.indexOf("#") >>> 0;
      const search = href.indexOf("?");
      const absent = 0xffffffff;
      const context = {
        href: quote(href),
        protocol_end: protocolEnd,
        username_end: usernameEnd,
        host_start: hostStart,
        host_end: hostEnd,
        pathname_start: pathStart,
        search_start: search < 0 || search > hashStart ? absent : search,
        hash_start: hashStart,
        port: url.port ? Number(url.port) : absent,
        scheme_type:
          {
            "http:": 0,
            "https:": 2,
            "ws:": 3,
            "ftp:": 4,
            "wss:": 5,
            "file:": 6,
          }[url.protocol] ?? 1,
      };
      const details = Object.entries(context).map(
        ([name, value]) => name + ": " + value
      );
      for (const key of ["hasPort", "hasSearch", "hasHash"])
        details.push("[" + key + "]: [Getter]");
      lines.push(
        "Symbol(context): URLContext {\n    " +
          details.join(",\n    ") +
          "\n  }"
      );
    }
    return name + " {\n  " + lines.join(",\n  ") + "\n}";
  }

  function urlSearchParamsToInspect(depth, options) {
    if (depth < 0) return "[Object]";
    const parts = [];
    for (const [key, value] of this) {
      parts.push(quote(key) + " => " + quote(value));
    }
    if (!parts.length) return "URLSearchParams {}";
    const text = "URLSearchParams { " + parts.join(", ") + " }";
    if (text.length > (options?.breakLength ?? Infinity))
      return "URLSearchParams {\n  " + parts.join(",\n  ") + " }";
    return text;
  }

  function encodingInspector(ctor, decoderHandle) {
    const proto = ctor.prototype;
    const getter = key => Object.getOwnPropertyDescriptor(proto, key).get;
    const encoding = getter("encoding");
    const decoder = !!decoderHandle;
    const fatal = decoder && getter("fatal");
    const bom = decoder && getter("ignoreBOM");
    return function(depth, options) {
      const fields = { encoding: encoding.call(this) };
      if (depth < 0) return "[" + ctor.name + "]";
      if (decoder) {
        fields.fatal = fatal.call(this);
        fields.ignoreBOM = bom.call(this);
        if (options?.showHidden) {
          fields[Symbol("flags")] = (fields.fatal ? 2 : 0) | (fields.ignoreBOM ? 4 : 0);
          fields[Symbol("handle")] = decoderHandle(this);
        }
      }
      return (decoder ? "TextDecoder " : "") + inspect(fields, options);
    };
  }

  function inspectAbort(name, fields, depth, options) {
    if (depth < 0) return "[" + name + "]";
    const opts = { ...options, depth: options.depth === null ? null : options.depth - 1 };
    return name + " " + inspect(fields, opts);
  }

  // Buffer keeps the dedicated `<Buffer 00 01 ff>` form; exposing it here lets
  // libraries call it directly, as they can in Node.
  function bufferToInspect(depth, options) {
    const buffer = this;
    void depth;
    void options;
    return inspect(buffer);
  }

  let inspect = () => "";

  const install = (proto, fn) => {
    if (!proto) return;
    Object.defineProperty(proto, symbol, {
      value: fn,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  };

  // Returns the installer so the host can hand it a real `inspect`.
  return function installAll(inspectFn, decoderHandle) {
    inspect = inspectFn;
    install(
      Buffer.prototype,
      typeof Buffer.prototype.inspect === "function"
        ? Buffer.prototype.inspect
        : bufferToInspect
    );
    const size = Object.getOwnPropertyDescriptor(URLSearchParams.prototype, "size").get;
    install(URL.prototype, {
      [symbol](depth, options) { return urlToInspect.call(this, depth, options); },
    }[symbol]);
    install(URLSearchParams.prototype, {
      [symbol](depth, options) {
        size.call(this);
        return urlSearchParamsToInspect.call(this, depth, options);
      },
    }[symbol]);
    install(TextEncoder.prototype, encodingInspector(TextEncoder));
    install(TextDecoder.prototype, encodingInspector(TextDecoder, decoderHandle));
    install(AbortSignal.prototype, function(depth, options) {
      return inspectAbort("AbortSignal", { aborted: this.aborted }, depth, options);
    });
    install(AbortController.prototype, function(depth, options) {
      return inspectAbort("AbortController", { signal: this.signal }, depth, options);
    });
  };
});
