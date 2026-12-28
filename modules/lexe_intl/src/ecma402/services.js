// SPDX-License-Identifier: Apache-2.0
const serviceConstructors = { __proto__: null, Locale };
const matchers = ["lookup", "best fit"];
const widthStyles = ["long", "short", "narrow"];
let available;
function lookup(record, key) {
  while (key) {
    if (hasOwn(record, key)) return record[key];
    const last = key.lastIndexOf("-");
    if (last < 0) break;
    key = key.slice(0, last);
  }
}
function preference(locale, i) {
  const data = table("preferences");
  return (lookup(data, locale) ?? data.en).split(";")[i];
}
function localized(name, locale) {
  const map = table(name);
  const row =
    lookup(map, table("numbers").fallback[locale] ?? locale) ?? map.en;
  return table(name + "/" + row);
}
function matchLocale(tag) {
  if (!available) {
    available = create(null);
    for (const id of table("values").languages) available[id] = id;
  }
  return lookup(available, localeRecord(tag).baseName);
}
let defaultLocale;
function resolve(requested) {
  for (const tag of requested) {
    const base = matchLocale(tag);
    if (base)
      return {
        base,
        extensions: localeRecord(tag).unicode,
        accepted: create(null),
      };
  }
  if (!defaultLocale) {
    try {
      defaultLocale = matchLocale(native.defaultLocale);
    } catch {
      // C, POSIX and invalid locale strings use the default fallback.
    }
    defaultLocale ||= "en-US";
  }
  return { base: defaultLocale, extensions: create(null), accepted: create(null) };
}
function relevant(locale, key, option, allowed, fallback) {
  const extension = locale.extensions[key];
  if (
    extension &&
    allowed.includes(extension) &&
    (option === undefined || option === extension)
  ) {
    locale.accepted[key] = extension;
    return extension;
  }
  return allowed.includes(option) ? option : fallback;
}
function localeName(locale) {
  let result = locale.base,
    prefix = "-u-";
  for (const key of sort(keys(locale.accepted))) {
    const value = locale.accepted[key];
    result += prefix + key + (value === "true" ? "" : "-" + value);
    prefix = "-";
  }
  return result;
}
function numbering(locale, opts) {
  const nu = unicodeOption(opts, "numberingSystem");
  return relevant(
    locale,
    "nu",
    nu,
    table("values").supported.numberingSystem,
    preference(locale.base, 3).split(",")[0]
  );
}
function supportedLocalesOf(locales, opts = undefined) {
  const requested = canonicalLocales(locales);
  option(options(opts, true), "localeMatcher", matchers);
  return requested.filter((tag) => matchLocale(tag) !== undefined);
}
function partString(parts) {
  return join(
    parts.map((part) => part.value),
    ""
  );
}

// Put all observable argument conversions in the JS realm before calling
// native formatters. The options records passed to the backend are private.
function service(name, prepare, operations, boundKey) {
  const chain = name === "NumberFormat" || name === "DateTimeFormat";
  const coerce =
    chain || ["Collator", "PluralRules", "RelativeTimeFormat"].includes(name);
  const ctor = function (locales, opts) {
    if (!new.target) {
      if (!chain && name !== "Collator")
        throw new TypeError("Intl." + name + " requires new");
      const instance = new ctor(locales, opts);
      if (chain && ordinaryInstance(ctor, this)) {
        define(this, legacy, { value: instance });
        return this;
      }
      return instance;
    }
    const requested = canonicalLocales(locales);
    const o = options(opts, coerce);
    const usage =
      name === "Collator"
        ? option(o, "usage", ["sort", "search"], "sort")
        : undefined;
    option(o, "localeMatcher", matchers);
    const info = prepare(resolve(requested), o, usage);
    slots.set(this, { __proto__: null, name, ...info });
  };
  serviceConstructors[name] = ctor;
  register(name, ctor, name === "DisplayNames" ? 2 : 0);
  method(
    ctor,
    "supportedLocalesOf",
    {
      supportedLocalesOf(locales, opts = undefined) {
        return supportedLocalesOf(locales, opts);
      },
    }.supportedLocalesOf
  );
  method(
    ctor.prototype,
    "resolvedOptions",
    {
      resolvedOptions() {
        const result = { ...state(this, name, chain).resolved };
        if (result.pluralCategories)
          result.pluralCategories = slice(result.pluralCategories);
        return result;
      },
    }.resolvedOptions
  );
  for (const key of keys(operations)) {
    const operation = operations[key],
      length = operation.length - 1;
    if (key === boundKey) {
      getter(ctor.prototype, key, (receiver) => {
        const data = state(receiver, name, chain);
        if (!data.bound) {
          const fn = (...args) => operation(data, ...args);
          define(fn, "name", { value: "" });
          define(fn, "length", { value: length });
          data.bound = fn;
        }
        return data.bound;
      });
    } else {
      method(
        ctor.prototype,
        key,
        {
          call(...args) {
            return operation(state(this, name), ...args);
          },
        }.call,
        length
      );
    }
  }
}
