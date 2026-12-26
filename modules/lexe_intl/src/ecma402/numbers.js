// SPDX-License-Identifier: Apache-2.0
function validUnit(unit) {
  const known = table("values").supported.unit,
    ids = unit.split("-per-");
  return ids.length <= 2 && ids.every((id) => known.includes(id));
}
function numberOptions(locale, opts) {
  const numberingSystem = numbering(locale, opts);
  const style = option(
    opts,
    "style",
    ["decimal", "percent", "currency", "unit"],
    "decimal"
  );
  let currency = option(opts, "currency");
  if (currency === undefined && style === "currency")
    throw new TypeError("Currency code is required");
  if (currency !== undefined) {
    if (!/^[a-zA-Z]{3}$/.test(currency))
      throw new RangeError("Invalid currency code");
    currency = currency.toUpperCase();
  }
  const currencyDisplay = option(
    opts,
    "currencyDisplay",
    ["code", "symbol", "narrowSymbol", "name"],
    "symbol"
  );
  const currencySign = option(
    opts,
    "currencySign",
    ["standard", "accounting"],
    "standard"
  );
  const unit = option(opts, "unit");
  if (unit === undefined && style === "unit")
    throw new TypeError("Unit is required");
  if (unit !== undefined && !validUnit(unit))
    throw new RangeError("Invalid unit");
  const unitDisplay = option(opts, "unitDisplay", widthStyles, "short");
  const notation = option(
    opts,
    "notation",
    ["standard", "scientific", "engineering", "compact"],
    "standard"
  );
  const money = style === "currency" && notation === "standard";
  const min = money ? (table("numbers").currencyDigits[currency] ?? 2) : 0;
  const max = money ? min : style === "percent" ? 0 : 3;
  const { digits, rounding } = digitOptions(opts, min, max, notation);
  const compactDisplay = option(
    opts,
    "compactDisplay",
    ["short", "long"],
    "short"
  );
  const grouping = opts.useGrouping,
    fallback = notation === "compact" ? "min2" : "auto";
  let useGrouping;
  if (grouping === undefined) useGrouping = fallback;
  else if (grouping === true) useGrouping = "always";
  else if (!grouping) useGrouping = false;
  else {
    useGrouping = string(grouping);
    if (useGrouping === "true" || useGrouping === "false")
      useGrouping = fallback;
    if (!["auto", "always", "min2"].includes(useGrouping))
      throw new RangeError("Invalid grouping");
  }
  const signDisplay = option(
    opts,
    "signDisplay",
    ["auto", "always", "never", "exceptZero", "negative"],
    "auto"
  );
  const resolved = {
    locale: localeName(locale),
    numberingSystem,
    style,
    ...(style === "currency"
      ? { currency, currencyDisplay, currencySign }
      : {}),
    ...(style === "unit" ? { unit, unitDisplay } : {}),
    ...digits,
    useGrouping,
    notation,
    ...(notation === "compact" ? { compactDisplay } : {}),
    signDisplay,
    ...rounding,
  };
  return { resolved, base: locale.base };
}
function symbolsFor(locale, ns) {
  const { symbols, otherSymbols, fallback } = table("numbers");
  return (
    otherSymbols[ns] ??
    symbols.data[symbols.map[fallback[locale] ?? locale] ?? symbols.map.en]
  );
}
function mappedDigits(text, ns) {
  if (ns === "latn") return text;
  const digits = table("values").digits[ns];
  if (!digits) return text;
  const chars = [...digits];
  return text.replace(/[0-9]/g, (d) => chars[+d]);
}
function numberPart(type, value) {
  return { type, value };
}
function integerParts(out, intPart, symbols, grouping, ns) {
  let first = intPart.length;
  if (
    grouping &&
    symbols.primary &&
    first >=
      symbols.primary +
        (grouping === "always" ? 1 : grouping === "min2" ? 2 : symbols.grouping)
  ) {
    first -= symbols.primary;
    first = ((first - 1) % symbols.secondary) + 1;
  }
  let start = 0,
    width = first;
  while (start < intPart.length) {
    if (start) add(out, numberPart("group", symbols.group));
    add(
      out,
      numberPart(
        "integer",
        mappedDigits(intPart.slice(start, start + width), ns)
      )
    );
    start += width;
    width =
      intPart.length - start === symbols.primary
        ? symbols.primary
        : symbols.secondary;
  }
}
function scaleFor(opts, m, patterns) {
  if (opts.notation === "scientific") return m;
  if (opts.notation === "engineering") return 3 * Math.floor(m / 3);
  if (patterns && m >= 0) {
    for (let i = Math.min(m, 15); i > 0; i--) if (patterns[i]) return i;
  }
  return 0;
}
function partitionDecimal(value, opts, symbols, base) {
  const ns = opts.numberingSystem;
  if (value.special)
    return {
      parts: [numberPart(value.special, symbols[value.special])],
      zero: value.special === "nan",
    };
  const input = {
    ...value,
    exponent: value.exponent + (opts.style === "percent" ? 2 : 0),
  };
  const compact =
    opts.notation === "compact" &&
    localized("compact", base)[opts.compactDisplay === "long" ? 1 : 0];
  const m = magnitude(input);
  let scale = scaleFor(opts, m, compact);
  let rounded = roundDecimal(
    { ...input, exponent: input.exponent - scale },
    opts
  );
  if (!rounded.zero && rounded.magnitude + scale > m) {
    scale = scaleFor(opts, m + 1, compact);
    rounded = roundDecimal(
      { ...input, exponent: input.exponent - scale },
      opts
    );
  }
  const parts = [];
  integerParts(parts, rounded.intPart, symbols, opts.useGrouping, ns);
  if (rounded.fraction) {
    add(parts, numberPart("decimal", symbols.decimal));
    add(parts, numberPart("fraction", mappedDigits(rounded.fraction, ns)));
  }
  if (opts.notation === "engineering" || opts.notation === "scientific") {
    add(parts, numberPart("exponentSeparator", symbols.exponent));
    if (scale < 0) add(parts, numberPart("exponentMinusSign", symbols.minus));
    add(
      parts,
      numberPart("exponentInteger", mappedDigits(String(Math.abs(scale)), ns))
    );
  }
  const one = +rounded.intPart === 1 && !rounded.fraction;
  if (scale && compact) {
    const row = compact[scale],
      pattern = (one && row.one) || row.other;
    return {
      parts: wrapLabel(pattern, parts, "compact"),
      one,
      zero: rounded.zero,
    };
  }
  return { parts, one, zero: rounded.zero, rounded };
}
function wrapLabel(pattern, parts, type, unit) {
  const [left, right] = pattern.split("{0}");
  const output = [];
  function label(text) {
    if (!text) return;
    const middle = text.trim(),
      start = text.indexOf(middle);
    if (start) add(output, numberPart("literal", text.slice(0, start)));
    if (middle)
      add(
        output,
        unit ? { type, value: middle, unit } : numberPart(type, middle)
      );
    if (start + middle.length < text.length)
      add(output, numberPart("literal", text.slice(start + middle.length)));
  }
  label(left);
  if (right !== undefined) for (const part of parts) add(output, part);
  label(right);
  return output;
}
function unitPattern(locale, width, unit, category) {
  const row = localized("units", locale)[indexOf(widthStyles, width)];
  const entry = row[unit];
  if (entry) return entry[category] ?? entry.other;
  const [numerator, denominator] = unit.split("-per-");
  const upper =
    row[numerator]?.[category] ?? row[numerator]?.other ?? "{0} " + numerator;
  if (!denominator) return upper;
  const lower = (
    row[denominator]?.one ??
    row[denominator]?.other ??
    denominator
  )
    .replace("{0}", "")
    .trim();
  return upper + (width === "long" ? " per " : "/") + lower;
}
function signFor(opts, value, zero) {
  const mode = opts.signDisplay;
  if (
    mode === "never" ||
    (zero && (mode === "exceptZero" || mode === "negative"))
  )
    return "";
  return value.negative
    ? "minusSign"
    : mode === "always" || mode === "exceptZero"
      ? "plusSign"
      : "";
}
function signParts(sign, symbols) {
  if (!sign) return [];
  const marker = sign === "minusSign" ? symbols.minus : symbols.plus;
  return wrapLabel(marker + "{0}", [], sign);
}
function currencyParts(data, inner, sign, one, symbols) {
  const { currency, currencyDisplay, currencySign } = data.resolved;
  const row = localized("currencies", data.base)[currency];
  if (currencyDisplay === "name") {
    const label = row?.[one ? 2 : 3] ?? currency;
    return [
      ...signParts(sign, symbols),
      ...inner,
      numberPart("literal", " "),
      numberPart("currency", label),
    ];
  }
  const symbol =
    currencyDisplay === "code"
      ? currency
      : (row?.[currencyDisplay === "symbol" ? 0 : 1] ?? currency);
  const [positive, negative] = (
    currencySign === "accounting" ? symbols.accounting : symbols.money
  ).split(";");
  let pattern = positive;
  if (sign === "minusSign" && negative) pattern = negative;
  else if (sign) pattern = (sign === "minusSign" ? "-" : "+") + pattern;
  pattern = pattern.replace(/[#0,.]+/, "#");
  if (/\p{Letter}$/u.test(symbol)) pattern = pattern.replace("¤#", "¤\u00a0#");
  if (/^\p{Letter}/u.test(symbol)) pattern = pattern.replace("#¤", "#\u00a0¤");
  const output = [];
  for (const token of pattern.split(/([#¤+-])/)) {
    if (token === "#") output.push(...inner);
    else if (token === "¤") add(output, numberPart("currency", symbol));
    else if (token === "+" || token === "-")
      output.push(
        ...signParts(token === "-" ? "minusSign" : "plusSign", symbols)
      );
    else if (token) add(output, numberPart("literal", token));
  }
  return output;
}
function numberParts(data, value) {
  const opts = data.resolved;
  const symbols = symbolsFor(data.base, opts.numberingSystem);
  const { parts, one, zero, rounded } = partitionDecimal(
    value,
    opts,
    symbols,
    data.base
  );
  const sign = signFor(opts, value, zero);
  if (opts.style === "currency")
    return currencyParts(data, parts, sign, one, symbols);
  let signed = [...signParts(sign, symbols), ...parts];
  if (opts.style === "unit") {
    const plural = rounded
      ? category(pluralRules(data.base), rounded)
      : one
        ? "one"
        : "other";
    const pattern = unitPattern(data.base, opts.unitDisplay, opts.unit, plural);
    return wrapLabel(pattern, signed, "unit");
  }
  if (opts.style === "percent") {
    const pattern = symbols.percentPattern
      .replace(/[#0,.]+/, "{0}")
      .replace("%", symbols.percent);
    return wrapLabel(pattern, signed, "percentSign");
  }
  return signed;
}
function sourced(parts, source) {
  return parts.map(({ type, value }) => ({ type, value, source }));
}
function numberRange(data, from, to) {
  if (from === undefined || to === undefined)
    throw new TypeError("Both range endpoints are required");
  const x = decimalValue(from),
    y = decimalValue(to);
  if (x.special === "nan" || y.special === "nan")
    throw new RangeError("Invalid range endpoint");
  let a = numberParts(data, x),
    b = numberParts(data, y);
  const symbols = symbolsFor(data.base, data.resolved.numberingSystem);
  if (partString(a) === partString(b)) {
    return sourced(
      [numberPart("approximatelySign", symbols.approx || "~"), ...a],
      "shared"
    );
  }
  let separator = symbols.range.replace("{0}", "").replace("{1}", "");
  const prefix = [],
    suffix = [];
  const equal = (left, right) =>
    left?.type === right?.type && left?.value === right?.value;
  const shareable = (p) =>
    [
      "currency",
      "unit",
      "literal",
      "compact",
      "minusSign",
      "plusSign",
    ].includes(p?.type);
  if (a[0]?.type !== "currency" || a[0].value.length > 1) {
    while (shareable(a[0]) && equal(a[0], b[0])) {
      prefix.push(a.shift());
      b.shift();
    }
  }
  while (shareable(a.at(-1)) && equal(a.at(-1), b.at(-1))) {
    suffix.unshift(a.pop());
    b.pop();
  }
  if ((shareable(a[0]) || shareable(b[0])) && !/\s/.test(separator))
    separator = " " + separator + " ";
  return [
    ...sourced(prefix, "shared"),
    ...sourced(a, "startRange"),
    { type: "literal", value: separator, source: "shared" },
    ...sourced(b, "endRange"),
    ...sourced(suffix, "shared"),
  ];
}
service(
  "NumberFormat",
  numberOptions,
  {
    format(data, value) {
      return partString(numberParts(data, decimalValue(value)));
    },
    formatToParts(data, value) {
      return numberParts(data, decimalValue(value));
    },
    formatRange(data, from, to) {
      return partString(numberRange(data, from, to));
    },
    formatRangeToParts: numberRange,
  },
  "format"
);

for (const proto of [Number.prototype, BigInt.prototype]) {
  const valueOf = uncurry(proto.valueOf);
  method(
    proto,
    "toLocaleString",
    {
      toLocaleString(locales, opts) {
        const number = valueOf(this);
        return new serviceConstructors.NumberFormat(locales, opts).format(
          number
        );
      },
    }.toLocaleString,
    0
  );
}
