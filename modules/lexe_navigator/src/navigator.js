((userAgent, hardwareConcurrency, language, platform) => {
  const key = {};
  const languages = Object.freeze([language]);
  class Navigator {
    constructor(token) {
      if (token !== key) {
        const error = new TypeError("Illegal constructor");
        error.code = "ERR_ILLEGAL_CONSTRUCTOR";
        throw error;
      }
    }
  }

  const navigator = new Navigator(key);
  Object.defineProperty(navigator, Symbol.toStringTag, { value: "Navigator", configurable: true });
  for (const [name, value] of Object.entries({ userAgent, hardwareConcurrency, language, languages, platform })) {
    const descriptor = Object.getOwnPropertyDescriptor({
      get [name]() {
        if (this !== navigator) throw new TypeError("Illegal invocation");
        return value;
      },
    }, name);
    Object.defineProperty(Navigator.prototype, name, descriptor);
  }
  Object.defineProperties(globalThis, {
    Navigator: { value: Navigator, writable: true, configurable: true },
    navigator: Object.getOwnPropertyDescriptor({
      get navigator() { return navigator; },
    }, "navigator"),
  });
})
