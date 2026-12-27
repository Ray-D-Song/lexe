// SPDX-License-Identifier: Apache-2.0
(function (validators) {
  const { invalidType, coded } = validators;
  const single = new Set(
    (
      "access-control-allow-credentials access-control-max-age access-control-request-method age " +
      "authorization content-encoding content-language content-length content-location content-md5 " +
      "content-range content-type date dnt etag expires from host if-match if-modified-since " +
      "if-none-match if-range if-unmodified-since last-modified location max-forwards " +
      "proxy-authorization range referer retry-after tk upgrade-insecure-requests user-agent x-content-type-options"
    ).split(" ")
  );
  const pseudo = new Set([":method", ":scheme", ":path", ":authority", ":protocol"]);
  const connection = new Set([
    "connection",
    "upgrade",
    "http2-settings",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
  ]);
  const sensitive = Symbol.for("nodejs.http2.sensitiveHeaders");
  const forbidden = (key, value) => connection.has(key) || (key === "te" && value !== "trailers");

  // Merge case variants without invoking Object.prototype setters. Validate
  // before native request creation, so a bad field cannot reserve a stream ID.
  function normalize(input, mode) {
    if (input === undefined) input = {};
    if (!input || typeof input !== "object") throw invalidType("headers", "of type object", input);
    const out = Object.create(null);
    let order;
    let lastName;
    function add(name, value) {
      if (value === undefined || name === "") return;
      if (typeof name !== "string") throw invalidType("name", "of type string", name);
      const key = name.toLowerCase();
      if (Array.isArray(value) && !value.length) return;
      const isPseudo = key[0] === ":";
      if (isPseudo) {
        const valid = mode === "response" ? key === ":status" : mode === "request" && pseudo.has(key);
        if (!valid)
          throw coded(
            TypeError,
            "ERR_HTTP2_INVALID_PSEUDOHEADER",
            '"' + key + '" is an invalid pseudoheader or is used incorrectly'
          );
      } else if (!/^[!#$%&'*+\-.^_`|~a-z0-9]+$/.test(key)) {
        throw coded(TypeError, "ERR_INVALID_HTTP_TOKEN", 'Header name must be a valid HTTP token ["' + key + '"]');
      }
      if (forbidden(key, value)) {
        throw coded(
          TypeError,
          "ERR_HTTP2_INVALID_CONNECTION_HEADERS",
          'HTTP/1 Connection specific headers are forbidden: "' + key + '"'
        );
      }
      if ((isPseudo || single.has(key)) && (Object.hasOwn(out, key) || (Array.isArray(value) && value.length > 1))) {
        throw coded(
          TypeError,
          "ERR_HTTP2_HEADER_SINGLE_VALUE",
          'Header field "' + key + '" must only have a single value'
        );
      }
      if (Array.isArray(value) && value.length === 1) value = value[0];
      if (!isPseudo) {
        // Never truncate Unicode to the low byte. Invalid regular fields
        // are discarded by the HTTP/2 receiver, including CR, LF and NUL.
        if (Array.isArray(value)) {
          value = value.map(String).filter(validField);
          if (!value.length) return;
        } else if (!validField(String(value))) return;
      }
      if (!isPseudo) {
        if (!order && lastName !== key && Object.hasOwn(out, key)) {
          order = [];
          for (const name of Object.keys(out)) {
            if (name.startsWith(":")) continue;
            const length = Array.isArray(out[name]) ? out[name].length : 1;
            for (let i = 0; i < length; i++) order.push(name);
          }
        }
        if (order) {
          const length = Array.isArray(value) ? value.length : 1;
          for (let i = 0; i < length; i++) order.push(key);
        }
        lastName = key;
      }
      if (Object.hasOwn(out, key)) {
        if (!Array.isArray(out[key])) out[key] = [out[key]];
        if (Array.isArray(value)) out[key].push(...value);
        else out[key].push(value);
      } else out[key] = value;
    }
    if (Array.isArray(input)) {
      for (let i = 0; i < input.length; i += 2) add(input[i], input[i + 1]);
    } else {
      for (const name of Object.keys(input)) add(name, input[name]);
    }
    if (order) out[Symbol.for("lexe.http2.order")] = order;
    if (input[sensitive] != null) out[sensitive] = input[sensitive].map((k) => k.toLowerCase());
    if (mode === "request" && out[":method"] === "CONNECT" && out[":protocol"] === undefined) {
      if (out[":authority"] === undefined)
        throw coded(Error, "ERR_HTTP2_CONNECT_AUTHORITY", ":authority header is required for CONNECT requests");
      for (const key of ["scheme", "path"]) {
        if (out[":" + key] !== undefined)
          throw coded(
            Error,
            "ERR_HTTP2_CONNECT_" + key.toUpperCase(),
            "The :" + key + " header is forbidden for CONNECT requests"
          );
      }
    }
    return out;
  }
  function validField(value) {
    return !/[^\t\x20-\x7e\x80-\xff]/.test(value);
  }
  return { normalize, forbidden, validators };
});
