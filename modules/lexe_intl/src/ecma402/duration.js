// SPDX-License-Identifier: Apache-2.0
const durationFields = [
  "years",
  "months",
  "weeks",
  "days",
  "hours",
  "minutes",
  "seconds",
  "milliseconds",
  "microseconds",
  "nanoseconds",
];
const durationReadOrder = sort(slice(durationFields));
const durationScales = [
  86400000000000n,
  3600000000000n,
  60000000000n,
  1000000000n,
  1000000n,
  1000n,
  1n,
];
function durationOptions(locale, opts) {
  const numberingSystem = numbering(locale, opts);
  const style = option(opts, "style", [...widthStyles, "digital"], "short");
  const resolved = { locale: localeName(locale), numberingSystem, style };
  let numeric = false;
  for (let i = 0; i < durationFields.length; i++) {
    const unit = durationFields[i];
    const valid =
      i < 4
        ? widthStyles
        : i < 7
          ? [...widthStyles, "numeric", "2-digit"]
          : [...widthStyles, "numeric"];
    const explicit = option(opts, unit, valid);
    let format =
      explicit ??
      (style === "digital"
        ? i < 4
          ? "short"
          : "numeric"
        : numeric
          ? "numeric"
          : style);
    const asNumber = format === "numeric" || format === "2-digit";
    const fractional = i >= 7 && asNumber;
    const always = !fractional && (asNumber || explicit !== undefined);
    const display = option(
      opts,
      unit + "Display",
      ["auto", "always"],
      always ? "always" : "auto"
    );
    if (numeric && !asNumber)
      throw new RangeError("Inconsistent numeric duration units");
    if (fractional && display === "always")
      throw new RangeError("Fractional units cannot be displayed separately");
    if (numeric && i < 7) format = "2-digit";
    numeric = asNumber;
    resolved[unit] = format;
    resolved[unit + "Display"] = display;
  }
  const digits = integer(opts.fractionalDigits, 0, 9);
  if (digits !== undefined) resolved.fractionalDigits = digits;
  return { base: locale.base, resolved };
}
function durationRecord(input) {
  if (typeof input === "string") {
    if (!native.temporal) throw new RangeError("Invalid duration");
    input = native.temporal.duration(input);
  }
  if (!object(input)) throw new TypeError("Duration must be an object");
  const values = create(null);
  let empty = true,
    sign = 0,
    mixed = false;
  const duration = native.temporal?.brand(input) === "Duration";
  for (const field of durationReadOrder) {
    const raw = duration ? native.temporal.get(input, field) : input[field];
    if (raw !== undefined) empty = false;
    const n = raw === undefined ? 0 : +raw;
    if (!Number.isInteger(n))
      throw new RangeError("Duration fields must be integers");
    if (n) {
      const s = Math.sign(n);
      if (sign && sign !== s) mixed = true;
      sign = s;
    }
    values[field] = BigInt(Math.abs(n));
  }
  if (empty) throw new TypeError("Duration requires at least one field");
  if (mixed) throw new RangeError("Duration fields must have consistent signs");
  const parts = durationFields.map((field) => values[field]);
  let ns = 0n;
  for (let i = 3; i < parts.length; i++) ns += parts[i] * durationScales[i - 3];
  if (
    ns >= (1n << 53n) * 1000000000n ||
    parts.slice(0, 3).some((n) => n >= 1n << 32n)
  )
    throw new RangeError("Duration is out of range");
  return { negative: sign < 0, parts };
}
function durationParts({ base, resolved: opts }, input) {
  const { negative, parts } = durationRecord(input);
  const groups = [];
  const present = durationFields.map(
    (field, i) => parts[i] !== 0n || opts[field + "Display"] === "always"
  );
  const fractional = durationFields.findIndex(
    (field, i) => i >= 7 && opts[field] === "numeric"
  );
  const last = fractional < 0 ? 9 : fractional - 1;
  let combined = parts[last];
  for (let i = last + 1; i < parts.length; i++)
    combined = combined * 1000n + parts[i];
  if (combined) present[last] = true;
  if (present[4] && present[6] && opts.minutes === "2-digit") present[5] = true;
  let previous = -1;
  for (let i = 0; i <= last; i++) {
    if (!present[i]) continue;
    const field = durationFields[i],
      unit = field.slice(0, -1),
      style = opts[field];
    const numeric = style === "numeric" || style === "2-digit";
    const number = {
      __proto__: null,
      numberingSystem: opts.numberingSystem,
      roundingMode: "trunc",
    };
    if (numeric) {
      number.minimumIntegerDigits = style === "2-digit" ? 2 : 1;
      number.useGrouping = false;
    } else {
      number.style = "unit";
      number.unit = unit;
      number.unitDisplay = style;
    }
    const asFraction = i === last && fractional >= 0;
    if (asFraction) {
      number.minimumFractionDigits = opts.fractionalDigits ?? 0;
      number.maximumFractionDigits = opts.fractionalDigits ?? 9;
    }
    const decimal = {
      negative: negative && groups.length === 0,
      digits: String(asFraction ? combined : parts[i]),
      exponent: asFraction ? -3 * (9 - last) : 0,
    };
    const data = numberOptions(resolve([base]), number);
    const values = numberParts(data, decimal).map((part) => ({
      ...part,
      unit,
    }));
    const append =
      (i === 5 &&
        previous === 4 &&
        numeric &&
        ["numeric", "2-digit"].includes(opts.hours)) ||
      (i === 6 && previous === 5 && numeric);
    if (append) {
      const separator = /^fi(-|$)/.test(base) ? "." : ":";
      groups.at(-1).push(numberPart("literal", separator), ...values);
    } else {
      add(groups, values);
    }
    previous = i;
  }
  return listParts(
    base,
    opts.style === "digital" ? "short" : opts.style,
    "unit",
    groups,
    true
  );
}
service("DurationFormat", durationOptions, {
  format(data, input) {
    return partString(durationParts(data, input));
  },
  formatToParts(data, input) {
    return durationParts(data, input);
  },
});
