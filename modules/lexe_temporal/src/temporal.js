// SPDX-License-Identifier: Apache-2.0
// User code runs during field access and coercion. Only pass primitives,
// internal slots and null-prototype records across the native boundary.
(function installTemporal(native) {
  "use strict";
  const { defineProperty, getPrototypeOf, setPrototypeOf, create } = Object;
  const { apply } = Reflect;
  const { isFinite, isInteger } = Number;
  const { trunc, floor } = Math;
  const { String, BigInt, TypeError, RangeError } = globalThis;
  const dateValue = Date.prototype.getTime;
  const primitiveKey = Symbol.toPrimitive;
  const tag = Symbol.toStringTag;
  const includes = Array.prototype.includes;
  const prototypes = create(null);
  const empty = create(null);
  const Temporal = {};

  const dateTypes = ["PlainDate", "PlainDateTime", "PlainYearMonth", "PlainMonthDay", "ZonedDateTime"];
  const dateNames = ["year", "month", "day"];
  const timeNames = ["hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];
  const durationNames = [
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
  const units = dateNames.concat(timeNames);
  units.splice(2, 0, "week");
  const durationKeys = durationNames.slice().sort();
  const sortedTime = timeNames.slice().sort();
  const dateKeys = ["day", "month", "monthCode", "year"];
  const dateTimeKeys = dateKeys.concat(timeNames).sort();
  const zonedKeys = dateTimeKeys.concat("offset", "timeZone").sort();
  const bagKeys = {
    __proto__: null,
    PlainDate: dateKeys,
    PlainDateTime: dateTimeKeys,
    PlainYearMonth: ["month", "monthCode", "year"],
    PlainMonthDay: dateKeys,
    PlainTime: sortedTime,
    ZonedDateTime: zonedKeys,
    Duration: durationKeys,
  };
  const withZonedKeys = zonedKeys.filter((name) => name !== "timeZone");
  const has = (list, key) => apply(includes, list, [key]);
  const object = (value) => value !== null && (typeof value === "object" || typeof value === "function");
  function requireObject(value) {
    if (!object(value)) throw new TypeError("Expected an object");
    return value;
  }
  function options(value) {
    return value === undefined ? empty : requireObject(value);
  }
  function check(receiver, kind) {
    if (native.brand(receiver) !== kind) throw new TypeError("Incompatible receiver for Temporal." + kind);
    return receiver;
  }
  function wrap(result, proto) {
    if (result === null) return null;
    return setPrototypeOf(result, proto === undefined ? prototypes[native.brand(result)] : proto);
  }
  function string(value) {
    if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol to a string");
    return String(value);
  }
  function integer(value) {
    const n = +value;
    if (!isFinite(n)) throw new RangeError("Expected a finite number");
    return trunc(n) || 0;
  }
  function durationNumber(value) {
    const n = +value;
    if (!isInteger(n)) throw new RangeError("Duration fields must be finite integers");
    return n || 0;
  }
  function positive(value) {
    const n = integer(value);
    if (n <= 0) throw new RangeError("Expected a positive integer");
    return n;
  }
  function toPrimitive(value, hint = "number") {
    if (!object(value)) return value;
    const exotic = value[primitiveKey];
    if (exotic != null) {
      const result = apply(exotic, value, [hint]);
      if (!object(result)) return result;
    } else {
      const first = hint === "number" ? value.valueOf : value.toString;
      if (typeof first === "function") {
        const result = apply(first, value, []);
        if (!object(result)) return result;
      }
      const second = hint === "number" ? value.toString : value.valueOf;
      if (typeof second === "function") {
        const result = apply(second, value, []);
        if (!object(result)) return result;
      }
    }
    throw new TypeError("Cannot convert object to primitive value");
  }
  function epoch(value) {
    const input = toPrimitive(value);
    if (typeof input === "number") throw new TypeError("Expected a BigInt timestamp");
    const nanos = BigInt(input);
    if (nanos < -8640000000000000000000n || nanos > 8640000000000000000000n)
      throw new RangeError("Timestamp is outside the supported range");
    // BigInt's native signed-64 conversion would truncate valid instants.
    return String(nanos);
  }
  function calendar(value, identifier = false) {
    if (!identifier && has(dateTypes, native.brand(value))) return native.get(value, "calendarId");
    if (typeof value !== "string") throw new TypeError("Expected a calendar identifier");
    return native.calendar(value, identifier);
  }
  function timeZone(value, identifier = false) {
    if (!identifier && native.brand(value) === "ZonedDateTime") return native.get(value, "timeZoneId");
    if (typeof value !== "string") throw new TypeError("Expected a time zone identifier");
    return native.timezone(value, identifier);
  }
  function choice(value, choices, fallback) {
    if (value === undefined) return fallback;
    const s = string(value);
    if (!has(choices, s)) throw new RangeError("Invalid Temporal option " + s);
    return s;
  }
  const overflow = (o) => choice(o.overflow, ["constrain", "reject"], "constrain");
  const disambiguation = (o) =>
    choice(o.disambiguation, ["compatible", "earlier", "later", "reject"], "compatible");
  function parseOptions(kind, value, updating = false) {
    if (kind === "Instant" || kind === "Duration") return empty;
    const o = options(value);
    const result = create(null);
    if (kind === "ZonedDateTime") {
      result.disambiguation = disambiguation(o);
      result.offset = choice(
        o.offset,
        ["use", "prefer", "ignore", "reject"],
        updating ? "prefer" : "reject"
      );
    }
    result.overflow = overflow(o);
    return result;
  }
  function construct(kind, args, proto) {
    const f = create(null);
    switch (kind) {
      case "Duration":
        for (let i = 0; i < durationNames.length; ++i) {
          f[durationNames[i]] = args[i] === undefined ? 0 : durationNumber(args[i]);
        }
        break;
      case "Instant":
      case "ZonedDateTime":
        f.epochNanoseconds = epoch(args[0]);
        if (kind === "ZonedDateTime") {
          f.timeZone = timeZone(args[1], true);
          if (args[2] !== undefined) f.calendar = calendar(args[2], true);
        }
        break;
      case "PlainYearMonth":
      case "PlainMonthDay": {
        const ym = kind === "PlainYearMonth";
        f[ym ? "year" : "month"] = integer(args[0]);
        f[ym ? "month" : "day"] = integer(args[1]);
        if (args[2] !== undefined) f.calendar = calendar(args[2], true);
        f[ym ? "day" : "year"] = args[3] === undefined ? (ym ? 1 : 1972) : integer(args[3]);
        break;
      }
      default: {
        const hasDate = kind !== "PlainTime";
        if (hasDate) {
          f.year = integer(args[0]);
          f.month = integer(args[1]);
          f.day = integer(args[2]);
        }
        if (kind !== "PlainDate") {
          for (let i = 0; i < timeNames.length; ++i) {
            const n = args[i + (hasDate ? 3 : 0)];
            f[timeNames[i]] = n === undefined ? 0 : integer(n);
          }
        }
        const cal = args[kind === "PlainDate" ? 3 : 9];
        if (hasDate && cal !== undefined) f.calendar = calendar(cal, true);
        break;
      }
    }
    return wrap(native.create(kind, f, empty, true), proto);
  }
  function rejectTemporalLike(item) {
    requireObject(item);
    const brand = native.brand(item);
    if ((brand && brand !== "Duration") || item.calendar !== undefined || item.timeZone !== undefined)
      throw new TypeError("Unexpected calendar, time zone or Temporal object");
  }
  // PrepareCalendarFields visits the keys in lexical order. In particular
  // each field is coerced before the next getter runs.
  function fields(kind, item, current, selected) {
    const result = create(null);
    const date = has(dateTypes, kind);
    if (date) {
      const cal = current ? native.get(current, "calendarId") : item.calendar;
      result.calendar = cal === undefined ? "iso8601" : calendar(cal);
    }
    const keys = selected || (current && kind === "ZonedDateTime" ? withZonedKeys : bagKeys[kind]);
    let any = false;
    function read(key) {
      const value = item[key];
      if (value === undefined) return;
      any = true;
      if (kind === "Duration") result[key] = durationNumber(value);
      else if (key === "day" || key === "month") result[key] = positive(value);
      else if (key === "monthCode" || key === "era" || key === "offset") {
        const s = toPrimitive(value, "string");
        if (typeof s !== "string") throw new TypeError(key + " must be a string");
        if (key !== "era") native.validateField(key, s);
        result[key] = s;
      } else if (key === "timeZone") result.timeZone = timeZone(value);
      else result[key] = integer(value);
    }
    if (
      date &&
      has(["gregory", "japanese", "coptic", "ethiopic", "roc"], result.calendar) &&
      has(keys, "year")
    ) {
      if (has(keys, "day")) read("day");
      read("era");
      read("eraYear");
      for (let i = 0; i < keys.length; ++i) if (keys[i] !== "day") read(keys[i]);
    } else {
      for (let i = 0; i < keys.length; ++i) read(keys[i]);
    }
    if (!any && (current || kind === "PlainTime" || kind === "Duration"))
      throw new TypeError("Missing Temporal fields");
    return result;
  }
  function from(kind, value, opts) {
    const brand = native.brand(value);
    if (brand === kind) {
      parseOptions(kind, opts);
      return wrap(native.copy(value));
    }
    if (kind === "Instant" && brand === "ZonedDateTime") return convert(value, "toInstant");
    if (
      (kind === "PlainDate" && (brand === "PlainDateTime" || brand === "ZonedDateTime")) ||
      (kind === "PlainTime" && (brand === "PlainDateTime" || brand === "ZonedDateTime")) ||
      (kind === "PlainDateTime" && (brand === "PlainDate" || brand === "ZonedDateTime"))
    ) {
      parseOptions(kind, opts);
      return convert(value, "to" + kind);
    }
    if (kind === "Instant" && object(value)) value = string(value);
    if (typeof value === "string") return wrap(native.parse(kind, value, parseOptions, opts));
    const record = fields(kind, requireObject(value));
    if (kind === "ZonedDateTime" && record.timeZone === undefined) throw new TypeError("Missing timeZone");
    return wrap(native.create(kind, record, parseOptions(kind, opts), false));
  }
  function update(kind, self, item, opts) {
    if (kind === "Duration") {
      const record = fields(kind, requireObject(item), self);
      for (let i = 0; i < durationNames.length; ++i) {
        const name = durationNames[i];
        if (record[name] === undefined) record[name] = native.get(self, name);
      }
      return wrap(native.create(kind, record, empty, false));
    }
    rejectTemporalLike(item);
    const record = fields(kind, item, self);
    return wrap(native.with(self, record, parseOptions(kind, opts, true)));
  }

  const modes = [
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
  function unit(input, minimum, maximum, auto = false) {
    if (input === undefined) return undefined;
    const name = string(input);
    if (auto && name === "auto") return name;
    for (let i = minimum; i <= maximum; ++i) {
      if (name === units[i] || name === units[i] + "s") return units[i];
    }
    throw new RangeError("Invalid Temporal unit " + name);
  }
  function relativeTo(item) {
    if (item === undefined || typeof item === "string") return item;
    const brand = native.brand(item);
    if (brand === "PlainDate" || brand === "ZonedDateTime") return item;
    if (brand === "PlainDateTime") return convert(item, "toPlainDate");
    const record = fields("ZonedDateTime", requireObject(item));
    const kind = record.timeZone === undefined ? "PlainDate" : "ZonedDateTime";
    return wrap(native.create(kind, record, parseOptions(kind), false));
  }
  function totalOptions(input) {
    const o = typeof input === "string" ? { __proto__: null, unit: input } : requireObject(input);
    const result = create(null);
    result.relativeTo = relativeTo(o.relativeTo);
    result.unit = unit(o.unit, 0, 9);
    if (result.unit === undefined) throw new RangeError("Missing unit");
    return result;
  }
  function roundingOptions(kind, input, difference) {
    const o = difference
      ? options(input)
      : typeof input === "string"
        ? { __proto__: null, smallestUnit: input }
        : requireObject(input);
    const result = create(null);
    const min = kind === "Instant" || kind === "PlainTime" ? 4 : difference || kind === "Duration" ? 0 : 3;
    const max = kind === "PlainYearMonth" ? 1 : kind === "PlainDate" ? 3 : 9;
    if (difference || kind === "Duration") result.largestUnit = unit(o.largestUnit, min, max, true);
    if (kind === "Duration") result.relativeTo = relativeTo(o.relativeTo);
    const increment = o.roundingIncrement;
    if (increment !== undefined) {
      result.roundingIncrement = positive(increment);
      if (result.roundingIncrement > 1e9) throw new RangeError("Invalid rounding increment");
    }
    result.roundingMode = choice(o.roundingMode, modes);
    result.smallestUnit = unit(o.smallestUnit, min, max);
    if (!difference && result.smallestUnit === undefined && result.largestUnit === undefined)
      throw new RangeError("Missing rounding unit");
    return result;
  }
  function stringOptions(kind, input) {
    const o = options(input);
    const result = create(null);
    if (has(dateTypes, kind)) {
      result.calendarName = choice(o.calendarName, ["auto", "always", "never", "critical"]);
      if (kind === "PlainDate" || kind === "PlainMonthDay" || kind === "PlainYearMonth") return result;
    }
    const digits = o.fractionalSecondDigits;
    if (typeof digits === "number") {
      if (!(digits >= 0 && digits < 10)) throw new RangeError("Invalid fractionalSecondDigits");
      result.fractionalSecondDigits = floor(digits);
    } else if (digits !== undefined && string(digits) !== "auto") {
      throw new RangeError("Invalid fractionalSecondDigits");
    }
    if (kind === "ZonedDateTime") result.offset = choice(o.offset, ["auto", "never"]);
    result.roundingMode = choice(o.roundingMode, modes);
    result.smallestUnit = unit(o.smallestUnit, kind === "Duration" ? 6 : 5, 9);
    if (kind === "Instant") {
      const id = o.timeZone;
      if (id !== undefined) result.timeZone = timeZone(id);
    }
    if (kind === "ZonedDateTime")
      result.timeZoneName = choice(o.timeZoneName, ["auto", "never", "critical"]);
    return result;
  }
  function convert(value, name, args = empty) {
    return wrap(native.convert(value, name, args));
  }
  function convertWithTime(value, arg) {
    const t = arg === undefined ? undefined : from("PlainTime", arg);
    return convert(value, native.brand(value) === "PlainDate" ? "toPlainDateTime" : "withPlainTime", {
      __proto__: null,
      plainTime: t,
    });
  }
  function zoned(kind, self, item, opts) {
    const args = create(null);
    if (kind === "PlainDate" && object(item) && native.brand(item) !== "ZonedDateTime") {
      const tz = item.timeZone;
      args.timeZone = timeZone(tz === undefined ? item : tz);
      const plainTime = item.plainTime;
      if (plainTime !== undefined) args.plainTime = from("PlainTime", plainTime);
    } else {
      args.timeZone = timeZone(item);
    }
    if (kind === "PlainDateTime") args.disambiguation = disambiguation(options(opts));
    return convert(self, kind === "Instant" ? "toZonedDateTimeISO" : "toZonedDateTime", args);
  }
  function transition(self, input) {
    const o = typeof input === "string" ? { __proto__: null, direction: input } : requireObject(input);
    const direction = choice(o.direction, ["next", "previous"]);
    if (!direction) throw new RangeError("Missing direction");
    return convert(self, "getTimeZoneTransition", { __proto__: null, direction });
  }

  function data(target, name, value, writable = true) {
    defineProperty(target, name, { __proto__: null, value, writable, configurable: true });
  }
  function builtin(target, name, length, call) {
    // Concise methods, unlike ordinary function expressions, have no [[Construct]].
    const fn = {
      [name](a, b, c) {
        return call(this, a, b, c);
      },
    }[name];
    data(fn, "length", length, false);
    data(target, name, fn);
  }
  function getter(target, kind, name) {
    const get = {
      [name]() {
        const value = native.get(check(this, kind), name);
        return name === "epochNanoseconds" ? BigInt(value) : value;
      },
    }[name];
    data(get, "name", "get " + name, false);
    defineProperty(target, name, { __proto__: null, get, configurable: true });
  }
  const commonMonth = [
    "calendarId",
    "era",
    "eraYear",
    "year",
    "month",
    "monthCode",
    "daysInMonth",
    "daysInYear",
    "monthsInYear",
    "inLeapYear",
  ];
  const commonDate = commonMonth.concat(
    "day",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "yearOfWeek",
    "daysInWeek"
  );
  const epochNames = ["epochMilliseconds", "epochNanoseconds"];
  function defineType(kind, length, names) {
    const ctor = class {
      constructor(...args) {
        return construct(kind, setPrototypeOf(args, null), getPrototypeOf(this));
      }
    };
    data(ctor, "name", kind, false);
    data(ctor, "length", length, false);
    data(Temporal, kind, ctor);
    const proto = (prototypes[kind] = ctor.prototype);
    data(proto, tag, "Temporal." + kind, false);
    for (let i = 0; i < names.length; ++i) getter(proto, kind, names[i]);
    function method(name, arity, fn) {
      builtin(proto, name, arity, (self, a, b) => fn(check(self, kind), a, b));
    }
    builtin(ctor, "from", 1, (_, value, opts) => from(kind, value, opts));
    if (kind !== "PlainMonthDay") {
      builtin(ctor, "compare", 2, (_, left, right, opts) => {
        const a = from(kind, left);
        const b = from(kind, right);
        const params =
          kind === "Duration"
            ? { __proto__: null, relativeTo: relativeTo(options(opts).relativeTo) }
            : empty;
        return native.compare(a, b, false, params);
      });
    }
    if (kind === "Instant") {
      builtin(ctor, "fromEpochNanoseconds", 1, (_, value) => new ctor(value));
      builtin(ctor, "fromEpochMilliseconds", 1, (_, value) => new ctor(BigInt(+value) * 1000000n));
      method("toZonedDateTimeISO", 1, (self, tz) => zoned(kind, self, tz));
    } else {
      method("with", 1, (self, item, opts) => update(kind, self, item, opts));
    }
    if (kind !== "PlainMonthDay") {
      for (const name of ["add", "subtract"]) {
        method(name, 1, (self, other, opts) => {
          const amount = from("Duration", other);
          const params = has(dateTypes, kind)
            ? { __proto__: null, overflow: overflow(options(opts)) }
            : empty;
          return wrap(native.add(self, amount, name === "subtract", params));
        });
      }
      if (kind !== "Duration") {
        for (const name of ["until", "since"]) {
          method(name, 1, (self, other, opts) =>
            wrap(
              native.difference(
                self,
                from(kind, other),
                name === "since",
                roundingOptions(kind, opts, true)
              )
            )
          );
        }
      }
    }
    if (kind !== "Duration") {
      method("equals", 1, (self, other) => native.compare(self, from(kind, other), true, empty) === 0);
    } else {
      method("total", 1, (self, opts) => native.total(self, totalOptions(opts)));
      method("abs", 0, (self) => convert(self, "abs"));
      method("negated", 0, (self) => convert(self, "negated"));
    }
    if (!has(["PlainYearMonth", "PlainMonthDay", "PlainDate"], kind)) {
      method("round", 1, (self, opts) => wrap(native.round(self, roundingOptions(kind, opts, false))));
    }
    if (kind === "PlainDate" || kind === "PlainDateTime" || kind === "ZonedDateTime") {
      method("withCalendar", 1, (self, cal) =>
        convert(self, "withCalendar", { __proto__: null, calendar: calendar(cal) })
      );
      if (kind !== "ZonedDateTime")
        method("toZonedDateTime", 1, (self, arg, opts) => zoned(kind, self, arg, opts));
      if (kind === "PlainDate") {
        method("toPlainDateTime", 0, convertWithTime);
        method("toPlainMonthDay", 0, (self) => convert(self, "toPlainMonthDay"));
        method("toPlainYearMonth", 0, (self) => convert(self, "toPlainYearMonth"));
      } else {
        method("withPlainTime", 0, convertWithTime);
        method("toPlainDate", 0, (self) => convert(self, "toPlainDate"));
        method("toPlainTime", 0, (self) => convert(self, "toPlainTime"));
      }
    }
    if (kind === "ZonedDateTime") {
      method("startOfDay", 0, (self) => convert(self, "startOfDay"));
      method("getTimeZoneTransition", 1, transition);
      method("toInstant", 0, (self) => convert(self, "toInstant"));
      method("toPlainDateTime", 0, (self) => convert(self, "toPlainDateTime"));
      method("withTimeZone", 1, (self, tz) =>
        convert(self, "withTimeZone", { __proto__: null, timeZone: timeZone(tz) })
      );
    }
    if (kind === "PlainMonthDay" || kind === "PlainYearMonth") {
      const keys = kind === "PlainMonthDay" ? ["year"] : ["day"];
      method("toPlainDate", 1, (self, obj) =>
        convert(self, "toPlainDate", fields(kind, requireObject(obj), self, keys))
      );
    }
    method("toString", 0, (self, opts) => native.format(self, stringOptions(kind, opts)));
    method("toJSON", 0, (self) => native.format(self, empty));
    method("toLocaleString", 0, (self, locales, opts) => localeString(kind, self, locales, opts));
    builtin(proto, "valueOf", 0, () => {
      throw new TypeError("Cannot convert a Temporal object to a primitive value");
    });
    return ctor;
  }

  const Instant = defineType("Instant", 1, epochNames);
  defineType("Duration", 0, durationNames.concat("sign", "blank"));
  defineType("PlainDate", 3, commonDate);
  defineType("PlainDateTime", 3, commonDate.concat(timeNames));
  defineType("PlainMonthDay", 2, ["calendarId", "monthCode", "day"]);
  defineType("PlainTime", 0, timeNames);
  defineType("PlainYearMonth", 2, commonMonth);
  defineType(
    "ZonedDateTime",
    2,
    commonDate.concat(timeNames, epochNames, ["timeZoneId", "offset", "offsetNanoseconds", "hoursInDay"])
  );
  const hooks = {
    __proto__: null,
    brand: native.brand,
    get: native.get,
    epoch: native.epoch,
    systemZone: native.systemZone,
    duration: (input) => from("Duration", input),
  };
  const now = {};
  data(now, tag, "Temporal.Now", false);
  data(Temporal, "Now", now);
  data(Temporal, tag, "Temporal", false);
  builtin(now, "timeZoneId", 0, () => hooks.systemZone());
  builtin(now, "instant", 0, () => wrap(native.now()));
  for (const name of ["plainTimeISO", "plainDateISO", "plainDateTimeISO", "zonedDateTimeISO"]) {
    builtin(now, name, 0, (_, id) => {
      const tz = id === undefined ? hooks.systemZone() : timeZone(id);
      const value = convert(native.now(), "toZonedDateTimeISO", { __proto__: null, timeZone: tz });
      if (name === "zonedDateTimeISO") return value;
      const method =
        name === "plainTimeISO"
          ? "toPlainTime"
          : name === "plainDateISO"
            ? "toPlainDate"
            : "toPlainDateTime";
      return convert(value, method);
    });
  }
  builtin(
    Date.prototype,
    "toTemporalInstant",
    0,
    (self) => new Instant(BigInt(apply(dateValue, self, [])) * 1000000n)
  );
  data(globalThis, "Temporal", Temporal);

  function localeString(kind, self, locales, opts) {
    return hooks.localeString ? hooks.localeString(kind, self, locales, opts) : native.format(self, empty);
  }
  return hooks;
});
