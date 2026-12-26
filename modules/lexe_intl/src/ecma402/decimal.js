// SPDX-License-Identifier: Apache-2.0
// SetNumberFormatDigitOptions is shared between NumberFormat and PluralRules.
// Property access and numeric conversion are separate observable operations.
const increments = [
  1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
];
const roundingModes = [
  "ceil",
  "floor",
  "expand",
  "trunc",
  "halfCeil",
  "halfFloor",
  "halfExpand",
  "halfTrunc",
  "halfEven",
];
function digitOptions(opts, minDefault, maxDefault, notation) {
  const minimumIntegerDigits = integer(opts.minimumIntegerDigits, 1, 21, 1);
  const minF = opts.minimumFractionDigits,
    maxF = opts.maximumFractionDigits;
  const minS = opts.minimumSignificantDigits,
    maxS = opts.maximumSignificantDigits;
  const roundingIncrement = integer(opts.roundingIncrement, 1, 5000, 1);
  if (!increments.includes(roundingIncrement))
    throw new RangeError("Invalid roundingIncrement");
  const roundingMode = option(
    opts,
    "roundingMode",
    roundingModes,
    "halfExpand"
  );
  let roundingPriority = option(
    opts,
    "roundingPriority",
    ["auto", "morePrecision", "lessPrecision"],
    "auto"
  );
  const trailingZeroDisplay = option(
    opts,
    "trailingZeroDisplay",
    ["auto", "stripIfInteger"],
    "auto"
  );
  const hasSig = minS !== undefined || maxS !== undefined;
  const hasFrac = minF !== undefined || maxF !== undefined;
  const compact =
    notation === "compact" &&
    !hasSig &&
    !hasFrac &&
    roundingPriority === "auto";
  const sig = roundingPriority !== "auto" || hasSig || compact;
  const frac = roundingPriority !== "auto" || !hasSig;
  let minimumSignificantDigits, maximumSignificantDigits;
  if (sig) {
    minimumSignificantDigits = integer(minS, 1, 21, 1);
    maximumSignificantDigits = integer(
      maxS,
      minimumSignificantDigits,
      21,
      compact ? 2 : 21
    );
  }
  let minimumFractionDigits, maximumFractionDigits;
  if (frac) {
    const low = integer(minF, 0, 100),
      high = integer(maxF, 0, 100);
    minimumFractionDigits = low ?? Math.min(minDefault, high ?? minDefault);
    maximumFractionDigits =
      high ?? Math.max(compact ? 0 : maxDefault, minimumFractionDigits);
    if (minimumFractionDigits > maximumFractionDigits)
      throw new RangeError("Invalid fraction digit range");
  }
  if (compact) roundingPriority = "morePrecision";
  if (roundingIncrement !== 1) {
    if (sig)
      throw new TypeError("roundingIncrement requires fraction digit rounding");
    if (minimumFractionDigits !== maximumFractionDigits)
      throw new RangeError("roundingIncrement requires equal fraction digits");
  }
  return {
    digits: {
      minimumIntegerDigits,
      ...(frac ? { minimumFractionDigits, maximumFractionDigits } : {}),
      ...(sig ? { minimumSignificantDigits, maximumSignificantDigits } : {}),
    },
    rounding: {
      roundingIncrement,
      roundingMode,
      roundingPriority,
      trailingZeroDisplay,
    },
  };
}
function numericPrimitive(value) {
  if (!object(value)) return value;
  const exotic = value[Symbol.toPrimitive];
  if (exotic != null) {
    const result = apply(exotic, value, ["number"]);
    if (!object(result)) return result;
  } else {
    for (const name of ["valueOf", "toString"]) {
      const fn = value[name];
      if (typeof fn === "function") {
        const result = apply(fn, value, []);
        if (!object(result)) return result;
      }
    }
  }
  throw new TypeError("Cannot convert object to primitive value");
}

// The mathematical value is sign * digits * 10^exponent. Do not route
// decimal strings or BigInt through binary floating point.
function decimalValue(input) {
  let value = numericPrimitive(input);
  if (typeof value !== "string" && typeof value !== "bigint") value = +value;
  let text = String(value).trim();
  if (!text) text = "0";
  if (/^0(?:x[0-9a-f]+|o[0-7]+|b[01]+)$/i.test(text))
    text = String(BigInt(text));
  const negative = text[0] === "-" || Object.is(value, -0);
  if (text[0] === "+" || text[0] === "-") text = text.slice(1);
  if (text === "Infinity") return { negative, special: "infinity" };
  const match = /^(\d*)(?:\.(\d*))?(?:[Ee]([+-]?\d+))?$/.exec(text);
  if (!match || (!match[1] && !match[2]))
    return { negative: false, special: "nan" };
  const digits = (match[1] + (match[2] || "")).replace(/^0+/, "");
  if (!digits) return { negative, digits: "0", exponent: 0 };
  const exponent = +(match[3] || 0) - (match[2]?.length || 0);
  // A string exponent can be arbitrarily large even for a tiny input.
  if (exponent > 1000000) return { negative, special: "infinity" };
  if (exponent < -1000000) return { negative, digits: "0", exponent: 0 };
  return { negative, digits, exponent };
}
function magnitude(value) {
  return value.digits === "0" ? 0 : value.digits.length + value.exponent - 1;
}
function roundUp(mode, negative, half, odd) {
  switch (mode) {
    case "ceil":
      return !negative;
    case "floor":
      return negative;
    case "expand":
      return true;
    case "trunc":
      return false;
  }
  if (half !== 0) return half > 0;
  switch (mode) {
    case "halfCeil":
      return !negative;
    case "halfFloor":
      return negative;
    case "halfEven":
      return odd;
    case "halfTrunc":
      return false;
    default:
      return true;
  }
}
// Round to a multiple of increment * 10^power. Only the retained part and
// a sticky bit are needed, even for a very long fractional input.
function quantize({ digits, exponent, negative }, power, increment, mode) {
  if (digits === "0") return "0";
  const cut = digits.length + exponent - power;
  let whole = cut <= 0 ? "0" : digits.slice(0, cut).padEnd(cut, "0");
  const first = cut >= 0 && cut < digits.length ? +digits[cut] : 0;
  const tail = cut < 0 || /[1-9]/.test(digits.slice(cut + 1));
  const remainder = increment === 1 ? 0 : Number(whole.slice(-5)) % increment;
  if (remainder || first || tail) {
    const half = 10 * remainder + first - 5 * increment || (tail ? 1 : 0);
    const odd = Math.floor(Number(whole.slice(-5)) / increment) % 2 === 1;
    const delta =
      (roundUp(mode, negative, half, odd) ? increment : 0) - remainder;
    if (delta) whole = String(BigInt(whole) + BigInt(delta));
  }
  return whole;
}
function roundDecimal(value, opts) {
  const sigPower = magnitude(value) - opts.maximumSignificantDigits + 1;
  const fracPower = -opts.maximumFractionDigits;
  let sig = opts.maximumSignificantDigits !== undefined;
  if (opts.roundingPriority === "morePrecision") sig = sigPower <= fracPower;
  if (opts.roundingPriority === "lessPrecision") sig = sigPower > fracPower;
  const power = sig ? sigPower : fracPower;
  const digits = quantize(
    value,
    power,
    opts.roundingIncrement,
    opts.roundingMode
  );
  const zero = digits === "0",
    point = digits.length + power;
  let intPart =
    point <= 0 || zero ? "0" : digits.slice(0, point).padEnd(point, "0");
  let fraction = zero
    ? ""
    : (
        "0".repeat(Math.max(0, -point)) + digits.slice(Math.max(0, point))
      ).replace(/0+$/, "");
  const minimum = sig
    ? opts.minimumSignificantDigits - (zero ? 1 : point)
    : opts.minimumFractionDigits;
  if (fraction || opts.trailingZeroDisplay !== "stripIfInteger")
    fraction = fraction.padEnd(minimum, "0");
  intPart = intPart.padStart(opts.minimumIntegerDigits, "0");
  return { intPart, fraction, zero, magnitude: zero ? 0 : point - 1 };
}
