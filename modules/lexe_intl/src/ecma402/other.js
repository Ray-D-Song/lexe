// SPDX-License-Identifier: Apache-2.0
function pluralRules(locale, type = "cardinal") {
  const { map, data } = table("plurals")[type];
  return data[lookup(map, locale)] ?? {};
}
function pluralOperand(text) {
  // All CLDR moduli divide 10^6. Retain a high digit for large integers
  // so equality and interval predicates cannot confuse them with small ones.
  return text.length <= 15 ? +text : 1e14 + Number(text.slice(-12));
}
function category(rules, { intPart, fraction }) {
  const significant = fraction.replace(/0+$/, "");
  const i = pluralOperand(intPart.replace(/^0+/, ""));
  const operands = {
    i,
    n: significant ? NaN : i,
    v: fraction.length,
    w: significant.length,
    f: pluralOperand(fraction),
    t: pluralOperand(significant),
    c: 0,
    e: 0,
  };
  function matches([key, mod, negate, ranges]) {
    const value = mod ? operands[key] % mod : operands[key];
    for (let j = 0; j < ranges.length; j += 2)
      if (value >= ranges[j] && value <= ranges[j + 1]) return !negate;
    return negate;
  }
  for (const key of keys(rules)) {
    if (rules[key].some((conditions) => conditions.every(matches))) return key;
  }
  return "other";
}
function selectPlural(data, value) {
  const n = +value;
  if (!Number.isFinite(n)) return "other";
  return category(data.rules, roundDecimal(decimalValue(n), data.resolved));
}
service(
  "PluralRules",
  (locale, opts) => {
    const type = option(opts, "type", ["cardinal", "ordinal"], "cardinal");
    const { digits, rounding } = digitOptions(opts, 0, 3);
    const rules = pluralRules(locale.base, type);
    const included = [...keys(rules), "other"];
    const pluralCategories = [
      "zero",
      "one",
      "two",
      "few",
      "many",
      "other",
    ].filter((key) => included.includes(key));
    return {
      rules,
      resolved: {
        locale: locale.base,
        type,
        ...digits,
        pluralCategories,
        ...rounding,
      },
    };
  },
  {
    select: selectPlural,
    selectRange(data, from, to) {
      if (from === undefined || to === undefined)
        throw new TypeError("Both range endpoints are required");
      const x = +from,
        y = +to;
      if (Number.isNaN(x) || Number.isNaN(y))
        throw new RangeError("Invalid range endpoints");
      const key = selectPlural(data, x) + "-" + selectPlural(data, y);
      return (
        lookup(table("pluralRanges"), data.resolved.locale)?.[key] ?? "other"
      );
    },
  }
);

function relativeParts(data, amount, unit) {
  const n = +amount;
  unit = string(unit);
  if (!Number.isFinite(n)) throw new RangeError("Invalid relative time");
  if (unit.endsWith("s")) unit = unit.slice(0, -1);
  if (
    ![
      "second",
      "minute",
      "hour",
      "day",
      "week",
      "month",
      "quarter",
      "year",
    ].includes(unit)
  )
    throw new RangeError("Invalid unit");
  const opts = data.resolved;
  const patterns = localized("relative", data.base)[
    indexOf(widthStyles, opts.style)
  ][unit];
  if (opts.numeric === "auto" && hasOwn(patterns, n))
    return [numberPart("literal", patterns[n])];
  const tense = n < 0 || Object.is(n, -0) ? patterns.past : patterns.future;
  data.rules ??= pluralRules(data.base);
  data.number ??= numberOptions(resolve([data.base]), {
    __proto__: null,
    numberingSystem: opts.numberingSystem,
  });
  const value = decimalValue(Math.abs(n));
  const key = category(data.rules, roundDecimal(value, data.number.resolved));
  const pattern = tense[key] ?? tense.other;
  const [left, right] = pattern.split("{0}");
  const result = [];
  if (left) add(result, numberPart("literal", left));
  if (right !== undefined) {
    for (const part of numberParts(data.number, value))
      add(result, { ...part, unit });
  }
  if (right) add(result, numberPart("literal", right));
  return result;
}
service(
  "RelativeTimeFormat",
  (locale, opts) => {
    const numberingSystem = numbering(locale, opts);
    const style = option(opts, "style", widthStyles, "long");
    const numeric = option(opts, "numeric", ["always", "auto"], "always");
    return {
      base: locale.base,
      resolved: { locale: localeName(locale), style, numeric, numberingSystem },
    };
  },
  {
    format(data, amount, unit) {
      return partString(relativeParts(data, amount, unit));
    },
    formatToParts: relativeParts,
  }
);

const uppercase = uncurry(String.prototype.toUpperCase);
service(
  "DisplayNames",
  (locale, opts) => {
    const style = option(opts, "style", widthStyles, "long");
    const type = option(opts, "type", [
      "language",
      "region",
      "script",
      "currency",
      "calendar",
      "dateTimeField",
    ]);
    if (type === undefined) throw new TypeError("DisplayNames requires a type");
    const fallback = option(opts, "fallback", ["code", "none"], "code");
    const languageDisplay = option(
      opts,
      "languageDisplay",
      ["dialect", "standard"],
      "dialect"
    );
    const resolved = {
      locale: locale.base,
      style,
      type,
      fallback,
      ...(type === "language" ? { languageDisplay } : {}),
    };
    return { resolved };
  },
  {
    of(data, value) {
      let code = string(value);
      const opts = data.resolved;
      if (opts.type === "currency") {
        if (!/^[a-zA-Z]{3}$/.test(code))
          throw new RangeError("Invalid currency code: " + code);
        code = uppercase(code);
        const names = localized("currencyNames", opts.locale);
        if (hasOwn(names, code)) return names[code];
        return opts.fallback === "code" ? code : undefined;
      }
      if (opts.type === "language") {
        const tag = parseTag(code);
        if (tag.tag !== tag.baseName) invalidLocale();
        code = tag.tag;
      }
      data.native ??= new native.DisplayNames(opts.locale, opts);
      return data.native.of(code);
    },
  }
);

function stringValue(receiver) {
  if (receiver == null)
    throw new TypeError("String method called on null or undefined");
  return string(receiver);
}
const Collator = serviceConstructors.Collator;
method(
  String.prototype,
  "localeCompare",
  {
    localeCompare(that, locales, options) {
      const left = stringValue(this),
        right = string(that);
      return new Collator(locales, options).compare(left, right);
    },
  }.localeCompare,
  1
);
for (const upper of [false, true]) {
  const name = upper ? "toLocaleUpperCase" : "toLocaleLowerCase";
  method(
    String.prototype,
    name,
    {
      map(locales) {
        const input = stringValue(this);
        const locale = canonicalLocales(locales)[0] ?? "en-US";
        const language = locale.split("-")[0];
        if (input.isWellFormed()) return changeCase(input, language, upper);
        // Keep lone UTF-16 surrogates as boundaries between scalar spans.
        return input.replace(/[^\uD800-\uDFFF]+/gu, (part) =>
          changeCase(part, language, upper)
        );
      },
    }.map,
    0
  );
}
