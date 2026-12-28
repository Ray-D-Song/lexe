// Error constructors for the JS front ends of native modules. The expected
// type is a phrase so each overload can describe its accepted union.
(function () {
  "use strict";
  function coded(Type, code, message) {
    const error = Object.assign(new Type(message), { code });
    return Object.defineProperty(error, "toString", {
      configurable: true,
      writable: true,
      value() {
        return this.name + " [" + this.code + "]: " + this.message;
      },
    });
  }
  function received(x) {
    if (x == null) return String(x);
    if (typeof x === "function") return "function " + x.name;
    if (typeof x === "object") {
      const name = x.constructor?.name;
      return name ? "an instance of " + name : "[Object: null prototype]";
    }
    let text = typeof require === "function" ? require("node:util").inspect(x) : String(x);
    if (text.length > 28) text = text.slice(0, 25) + "...";
    return `type ${typeof x} (${text})`;
  }
  function invalidType(name, expected, x) {
    const kind = name.includes(".") ? "property" : "argument";
    return coded(
      TypeError,
      "ERR_INVALID_ARG_TYPE",
      `The "${name}" ${kind} must be ${expected}. Received ${received(x)}`
    );
  }
  function outOfRange(name, requirement, x) {
    return coded(
      RangeError,
      "ERR_OUT_OF_RANGE",
      `The value of "${name}" is out of range. It must be ${requirement}. Received ${String(x)}`
    );
  }
  function validateFunction(value, name = "callback") {
    if (typeof value !== "function") throw invalidType(name, "of type function", value);
  }
  function validateNumber(x, name, min, max) {
    if (typeof x !== "number") throw invalidType(name, "of type number", x);
    if (!(x >= min && x <= max)) {
      throw outOfRange(name, max === Infinity ? `>= ${min}` : `>= ${min} and <= ${max}`, x);
    }
    return x;
  }
  function validateInt32(x, name, min = -2147483648, max = 2147483647) {
    if (typeof x !== "number") throw invalidType(name, "of type number", x);
    if (!Number.isInteger(x)) throw outOfRange(name, "an integer", x);
    if (x < min || x > max) throw outOfRange(name, `>= ${min} && <= ${max}`, x);
    return x;
  }
  function earlyHints(hints) {
    if (!hints || typeof hints !== "object" || Array.isArray(hints))
      throw invalidType("hints", "of type object", hints);
    if (hints.link === undefined) return;
    const links = [].concat(hints.link);
    for (const link of links) {
      if (typeof link !== "string" || !/^<[^<>]*>(?:\s*;\s*[^;=\s]+(?:=(?:"[^"]*"|[^\s;]+))?)*$/.test(link))
        throw coded(
          TypeError,
          "ERR_INVALID_ARG_VALUE",
          "The argument 'hints' contains an invalid link. Received " + link
        );
    }
    if (!links.length) return;
    return links;
  }
  return { earlyHints, coded, received, invalidType, outOfRange, validateFunction, validateNumber, validateInt32 };
})();
