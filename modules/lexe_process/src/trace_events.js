// SPDX-License-Identifier: Apache-2.0
(function (api, { invalidType, coded }, setCategories, categories) {
  const token = Symbol();
  class Tracing {
    #enabled = false;
    #categories;
    constructor(key, names) {
      if (key !== token) throw coded(TypeError, "ERR_ILLEGAL_CONSTRUCTOR", "Illegal constructor");
      this.#categories = names;
    }
    get categories() { return this.#categories.join(","); }
    get enabled() { return this.#enabled; }
    enable() {
      if (this.#enabled) return;
      setCategories(this.#categories, true);
      this.#enabled = true;
    }
    disable() {
      if (!this.#enabled) return;
      setCategories(this.#categories, false);
      this.#enabled = false;
    }
    [Symbol.for("nodejs.util.inspect.custom")](depth, options, inspect) {
      if (depth < 0) return "[Tracing]";
      return "Tracing " + inspect({ enabled: this.enabled, categories: this.categories }, options);
    }
  }
  api.createTracing = function createTracing(options) {
    if (options === null || typeof options !== "object" || Array.isArray(options)) {
      throw invalidType("options", "of type object", options);
    }
    const names = options.categories;
    if (!Array.isArray(names)) throw invalidType("options.categories", "an instance of Array", names);
    if (!names.length) throw coded(TypeError, "ERR_TRACE_EVENTS_CATEGORY_REQUIRED", "At least one category is required");
    const list = [];
    for (let i = 0; i < names.length; i++) {
      const name = names[i];
      if (typeof name !== "string") throw invalidType(`options.categories[${i}]`, "of type string", name);
      list.push(name);
    }
    return new Tracing(token, list);
  };
  api.getEnabledCategories = function getEnabledCategories() { return categories() ?? undefined; };
})
