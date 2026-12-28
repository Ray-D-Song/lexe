// SPDX-License-Identifier: Apache-2.0
const DateIntrinsic = Date,
  now = Date.now,
  dateValue = uncurry(Date.prototype.getTime);
const dateStyles = ["full", "long", "medium", "short"],
  sizes = ["numeric", "2-digit"];
const fields = {
  weekday: widthStyles,
  era: widthStyles,
  year: sizes,
  month: [...sizes, ...widthStyles],
  day: sizes,
  dayPeriod: widthStyles,
  hour: sizes,
  minute: sizes,
  second: sizes,
  fractionalSecondDigits: null,
  timeZoneName: [
    "short",
    "long",
    "shortOffset",
    "longOffset",
    "shortGeneric",
    "longGeneric",
  ],
};
const components = keys(fields);
const namedZones = new Map();
function two(n) {
  return String(n).padStart(2, "0");
}
function timeZone(value) {
  if (value === undefined) {
    const zone = new native.DateZone();
    const id = zone.name();
    return { zone, timeZone: table("zones")[id.toLowerCase()] ?? id };
  }
  const text = string(value);
  const match = /^([+\u2212-])([01]\d|2[0-3])(?::?([0-5]\d))?$/.exec(text);
  if (match) {
    const n = +match[2] * 60 + +(match[3] ?? 0);
    const negative = n && match[1] !== "+";
    return {
      offset: (negative ? -n : n) * 60,
      timeZone: (negative ? "-" : "+") + match[2] + ":" + (match[3] ?? "00"),
    };
  }
  const key = text.toLowerCase(),
    names = table("zones");
  if (!hasOwn(names, key)) throw new RangeError("Invalid time zone: " + text);
  const timeZone = names[key];
  if (timeZone === "UTC") return { timeZone, offset: 0 };
  if (!namedZones.has(timeZone))
    namedZones.set(timeZone, new native.DateZone(timeZone));
  return { timeZone, zone: namedZones.get(timeZone) };
}
function dateOptions(locale, opts, usage, required = "any") {
  const ca = unicodeOption(opts, "calendar");
  const calendar = relevant(
    locale,
    "ca",
    ca && canonicalType("ca", ca.toLowerCase()),
    table("values").supported.calendar,
    preference(locale.base, 0).split(",")[0]
  );
  const numberingSystem = numbering(locale, opts);
  const twelve = booleanOption(opts, "hour12");
  const cycleOption = option(opts, "hourCycle", hourCycles);
  const preferred = preference(locale.base, 2).split(",")[0];
  let hourCycle;
  if (twelve !== undefined) {
    hourCycle = twelve
      ? preferred === "h11"
        ? "h11"
        : "h12"
      : preferred === "h24"
        ? "h24"
        : "h23";
  } else hourCycle = relevant(locale, "hc", cycleOption, hourCycles, preferred);
  const hour12 = hourCycle === "h11" || hourCycle === "h12";
  const zone = timeZone(opts.timeZone);
  const requested = create(null);
  for (const key of components) {
    const v = fields[key]
      ? option(opts, key, fields[key])
      : integer(opts[key], 1, 3);
    if (v !== undefined) requested[key] = v;
  }
  option(opts, "formatMatcher", ["best fit", "basic"]);
  const dateStyle = option(opts, "dateStyle", dateStyles);
  const timeStyle = option(opts, "timeStyle", dateStyles);
  if (dateStyle || timeStyle) {
    if (keys(requested).length)
      throw new TypeError(
        "Cannot combine date or time styles with explicit fields"
      );
    if (
      (dateStyle && required === "time") ||
      (timeStyle && required === "date")
    )
      throw new TypeError("Inconsistent date or time style");
  } else {
    const date =
      requested.weekday || requested.year || requested.month || requested.day;
    const time =
      requested.hour ||
      requested.minute ||
      requested.second ||
      requested.fractionalSecondDigits ||
      requested.dayPeriod;
    if ((required === "time" || !date) && (required === "date" || !time)) {
      if (required !== "time")
        requested.year = requested.month = requested.day = "numeric";
      if (required === "all" || required === "time")
        requested.hour = requested.minute = requested.second = "numeric";
    }
    if (requested.hour && !hour12 && !/^ja(-|$)/.test(locale.base))
      requested.hour = "2-digit";
    if (requested.minute && (requested.hour || requested.second))
      requested.minute = "2-digit";
    if (requested.second)
      requested.second =
        requested.minute || requested.hour ? "2-digit" : "numeric";
    if (requested.hour && !hour12) delete requested.dayPeriod;
  }
  const resolved = {
    locale: localeName(locale),
    calendar,
    numberingSystem,
    timeZone: zone.timeZone,
    ...(requested.hour || timeStyle ? { hourCycle, hour12 } : {}),
  };
  for (const key of components)
    if (requested[key] !== undefined)
      define(resolved, key, { value: requested[key], enumerable: true });
  if (dateStyle) resolved.dateStyle = dateStyle;
  if (timeStyle) resolved.timeStyle = timeStyle;
  return {
    base: locale.base,
    resolved,
    zone,
    requested,
    calendar,
    hourCycle,
    hour12,
    numberingSystem,
    dateStyle,
    timeStyle,
  };
}
function timeClip(value) {
  const n = +value;
  if (!(Math.abs(n) <= 8640000000000000))
    throw new RangeError("Invalid time value");
  return Math.trunc(n);
}
function dateFields(data, ms) {
  const info = data.zone.zone?.at(ms) ?? data.zone;
  let local = ms + info.offset * 1000;
  // A timezone offset may move a valid time past either Date boundary.
  const adjust =
    local > 8640000000000000 ? 400 : local < -8640000000000000 ? -400 : 0;
  if (adjust) local -= (adjust / 400) * 146097 * 86400000;
  const date = new DateIntrinsic(local);
  const year = date.getUTCFullYear() + adjust;
  const month = date.getUTCMonth() + 1,
    day = date.getUTCDate();
  const gregorian = data.calendar === "gregory" || data.calendar === "iso8601";
  const calendar = gregorian
    ? {
        year: year <= 0 ? 1 - year : year,
        month,
        day,
        era: year <= 0 ? "bce" : "ce",
      }
    : convertCalendar(data.calendar, year, month, day);
  return {
    ...calendar,
    isoYear: year,
    weekday: date.getUTCDay(),
    hour: date.getUTCHours(),
    minute: date.getUTCMinutes(),
    second: date.getUTCSeconds(),
    millis: date.getUTCMilliseconds(),
    offset: info.offset,
    abbreviation: info.abbreviation,
    daylight: info.daylight,
    instant: ms,
  };
}
function datePattern(data) {
  const o = data.requested;
  const cldr = localized("dates", data.base);
  let date = "",
    time = "",
    skeleton = "";
  if (data.dateStyle) date = cldr.date[data.dateStyle];
  else {
    const month = o.month ? (sizes.includes(o.month) ? "M" : "MMM") : "";
    skeleton =
      (o.era ? "G" : "") +
      (o.year ? "y" : "") +
      month +
      (o.weekday ? "E" : "") +
      (o.day ? "d" : "");
    if (skeleton) {
      date = cldr.skeletons[skeleton];
      if (!date) {
        const core = (o.year ? "y" : "") + month + (o.day ? "d" : "");
        date =
          cldr.skeletons[core] ||
          (core ? join(core.match(/y|M+|d/g), "/") : "");
        if (o.weekday) date = "E" + (date ? ", " + date : "");
        if (o.era) date += (date ? " " : "") + "G";
      }
      if (data.calendar === "iso8601" && skeleton === "yMd") date = "y-MM-dd";
      if (
        !["gregory", "iso8601", "chinese", "dangi"].includes(data.calendar) &&
        o.year &&
        !o.era
      )
        date += " G";
    }
  }
  if (data.timeStyle) time = cldr.time[data.timeStyle];
  else {
    const hour = o.hour ? (data.hour12 ? "h" : "H") : "";
    const key =
      (o.dayPeriod && hour ? "B" : "") +
      hour +
      (o.minute ? "m" : "") +
      (o.second ? "s" : "");
    time =
      cldr.skeletons[key] ??
      join(
        [hour, o.minute ? "mm" : "", o.second ? "ss" : ""].filter(Boolean),
        ":"
      );
    if (o.dayPeriod && !hour) time += (time ? " " : "") + "B";
    if (o.fractionalSecondDigits) {
      const fraction = "S".repeat(o.fractionalSecondDigits);
      if (o.second) time = time.replace(/s+/, "$&." + fraction);
      else if (o.hour || o.minute) time += ":ss." + fraction;
      else time = fraction;
    }
    if (o.timeZoneName) time += (time ? " " : "") + "z";
  }
  if (time && data.timeStyle) {
    if (!data.hour12)
      time = time
        .replace(/\s*[aB]\s*/, " ")
        .trim()
        .replace(/[hK]+/, "HH");
    else if (!/[aB]/.test(time))
      time = time.replace(/[Hk]+/, "h").replace(/(?:s+|m+)(?!.*[sm])/, "$& a");
  }
  const joinStyle = data.dateStyle ?? (o.month === "long" ? "long" : "short");
  const glue = cldr.atTime[joinStyle] ?? cldr.join[joinStyle];
  const pattern =
    date && time
      ? glue.replace("{1}", date).replace("{0}", time)
      : date || time;
  return { pattern, cldr, skeleton, date, time };
}
function dateNumber(data, value, width) {
  const digits = String(value).padStart(width === "2-digit" ? 2 : 1, "0");
  return mappedDigits(digits, data.numberingSystem);
}
function dateWidth(requested, token) {
  return requested ?? (token.length === 2 ? "2-digit" : "numeric");
}
function dateTextWidth(requested, token) {
  return (
    requested ??
    (token.length === 5 ? "narrow" : token.length === 4 ? "long" : "short")
  );
}
function zoneLabel(data, info, style) {
  const offset = info.offset;
  if (!style.endsWith("Offset")) {
    const id = data.zone.timeZone;
    const names = localized("zoneNames", data.base);
    const periods = table("zonePeriods")[id];
    const width = style.startsWith("long") ? 0 : 1;
    let region;
    if (periods) {
      for (let i = 0; i < periods.length; ++i) {
        const p = periods[i];
        if ((p[1] === null || info.instant >= p[1]) &&
            (p[2] === null || info.instant < p[2])) {
          region = p[0];
          break;
        }
      }
    }
    // Some IANA records use negative winter saving (e.g. Dublin).
    // For GMT regions daylight names describe the positive summer offset.
    const summer = region === "GMT" ? offset > 0 : info.daylight;
    const specific = summer ? "daylight" : "standard";
    const key = style.endsWith("Generic") ? "generic" : specific;
    const name = names[id]?.[width]?.[key] ?? names[region]?.[width]?.[key];
    if (name) return name;
    if (id === "UTC") return names.UTC?.[width]?.standard ?? "UTC";
    if (key === "generic" && id.includes("/"))
      return id.split("/").at(-1).replaceAll("_", " ") + " Time";
  }
  if (!offset) return "GMT";
  const hours = Math.trunc(Math.abs(offset) / 3600),
    minutes = Math.trunc(Math.abs(offset) / 60) % 60;
  return (
    "GMT" +
    (offset < 0 ? "-" : "+") +
    (style.startsWith("long") ? two(hours) : hours) +
    (minutes || style.startsWith("long") ? ":" + two(minutes) : "")
  );
}
function yearName(info, base) {
  const n = info.cycle - 1;
  if (/^zh/.test(base))
    return "甲乙丙丁戊己庚辛壬癸"[n % 10] + "子丑寅卯辰巳午未申酉戌亥"[n % 12];
  return (
    ["jia", "yi", "bing", "ding", "wu", "ji", "geng", "xin", "ren", "gui"][
      n % 10
    ] +
    "-" +
    [
      "zi",
      "chou",
      "yin",
      "mao",
      "chen",
      "si",
      "wu",
      "wei",
      "shen",
      "you",
      "xu",
      "hai",
    ][n % 12]
  );
}
function formatDateTokens(data, info, pattern) {
  const { cldr } = data.patterns,
    o = data.requested,
    out = [];
  const addPart = (type, value) => {
    if (type === "literal" && out.at(-1)?.type === type)
      out.at(-1).value += value;
    else add(out, { type, value });
  };
  for (const token of pattern.match(
    /'(?:[^']|'')*'|([a-zA-Z])\1*|[^a-zA-Z']+/g
  ) ?? []) {
    const c = token[0];
    switch (c) {
      case "G": {
        const style = dateTextWidth(o.era, token);
        const index = style === "long" ? 1 : style === "narrow" ? 2 : 0;
        const era = info.era;
        const custom = {
          be: "BE",
          ah: "AH",
          am: "AM",
          saka: "Saka",
          reiwa: "Reiwa",
          heisei: "Heisei",
          showa: "Shōwa",
        };
        addPart(
          "era",
          custom[era] ?? cldr.era[index][info.isoYear <= 0 ? 0 : 1]
        );
        break;
      }
      case "u":
      case "r":
      case "y": {
        const width = dateWidth(o.year, token);
        const year = width === "2-digit" ? info.year % 100 : info.year;
        if (info.cycle) {
          addPart("relatedYear", dateNumber(data, year, width));
          if (!o.month && !o.day) {
            const zh = /^zh/.test(data.base);
            if (!zh) addPart("literal", "(");
            addPart("yearName", yearName(info, data.base));
            if (!zh) addPart("literal", ")");
          }
        } else addPart("year", dateNumber(data, year, width));
        break;
      }
      case "L":
      case "M": {
        const width =
          o.month ??
          (token.length > 2
            ? dateTextWidth(undefined, token)
            : dateWidth(undefined, token));
        addPart(
          "month",
          sizes.includes(width)
            ? dateNumber(data, info.month, width)
            : (cldr.months[width][info.month - 1] ?? String(info.month))
        );
        break;
      }
      case "d":
        addPart("day", dateNumber(data, info.day, dateWidth(o.day, token)));
        break;
      case "E":
      case "c":
      case "e":
        addPart(
          "weekday",
          cldr.weekdays[dateTextWidth(o.weekday, token)][info.weekday]
        );
        break;
      case "H":
      case "k":
      case "K":
      case "h": {
        let hour = data.hour12 ? info.hour % 12 : info.hour;
        if (!hour && (data.hourCycle === "h12" || data.hourCycle === "h24"))
          hour = data.hour12 ? 12 : 24;
        addPart("hour", dateNumber(data, hour, dateWidth(o.hour, token)));
        break;
      }
      case "m":
        addPart(
          "minute",
          dateNumber(data, info.minute, dateWidth(o.minute, token))
        );
        break;
      case "s":
        addPart(
          "second",
          dateNumber(data, info.second, dateWidth(o.second, token))
        );
        break;
      case "S":
        addPart(
          "fractionalSecond",
          mappedDigits(
            String(info.millis).padStart(3, "0").slice(0, token.length),
            data.numberingSystem
          )
        );
        break;
      case "a":
      case "B":
      case "b": {
        const period = info.hour < 12 ? "am" : "pm",
          names = cldr.periods;
        const flexible =
          info.hour < 6
            ? "night1"
            : info.hour < 12
              ? "morning1"
              : info.hour === 12 && !info.minute
                ? "noon"
                : info.hour < 18
                  ? "afternoon1"
                  : "evening1";
        addPart(
          "dayPeriod",
          (c === "B" && names[flexible]) ||
            names[period] ||
            period.toUpperCase()
        );
        break;
      }
      case "z":
      case "v":
      case "O":
        addPart(
          "timeZoneName",
          zoneLabel(
            data,
            info,
            o.timeZoneName ?? (token.length >= 4 ? "long" : "short")
          )
        );
        break;
      case "'":
        addPart("literal", token.slice(1, -1).replaceAll("''", "'"));
        break;
      default:
        addPart(
          "literal",
          token === "." &&
            o.fractionalSecondDigits &&
            out.at(-1)?.type === "second"
            ? symbolsFor(data.base, data.numberingSystem).decimal
            : token
        );
    }
  }
  return out;
}
function dateParts(data, value) {
  const ms = value === undefined ? now() : timeClip(value);
  data.patterns ??= datePattern(data);
  return formatDateTokens(data, dateFields(data, ms), data.patterns.pattern);
}
function dateRange(data, from, to) {
  if (from === undefined || to === undefined)
    throw new TypeError("Both range endpoints are required");
  const start = +from,
    end = +to;
  const left = dateFields(data, timeClip(start)),
    right = dateFields(data, timeClip(end));
  const { pattern, cldr, skeleton, time } = (data.patterns ??=
    datePattern(data));
  const a = formatDateTokens(data, left, pattern),
    b = formatDateTokens(data, right, pattern);
  if (partString(a) === partString(b)) return sourced(a, "shared");
  const difference =
    left.year !== right.year || left.era !== right.era
      ? "y"
      : left.month !== right.month
        ? "M"
        : "d";
  const range = !time && cldr.ranges[skeleton]?.[difference];
  if (range && data.calendar === "gregory") {
    const first = formatDateTokens(data, left, range);
    const second = formatDateTokens(data, right, range);
    // CLDR interval patterns repeat the fields belonging to both endpoints.
    // Prefixes and suffixes outside the repeated spans are shared.
    const seen = create(null);
    let a0 = first.length,
      a1 = -1,
      b0 = first.length,
      b1 = -1;
    for (let i = 0; i < first.length; i++) {
      const { type } = first[i];
      if (type === "literal") continue;
      if (seen[type] === undefined) seen[type] = i;
      else {
        a0 = Math.min(a0, seen[type]);
        a1 = Math.max(a1, seen[type]);
        b0 = Math.min(b0, i);
        b1 = Math.max(b1, i);
      }
    }
    if (a1 >= 0 && b0 > a1)
      return first.map((part, i) => {
        if (i >= a0 && i <= a1) return { ...part, source: "startRange" };
        if (i >= b0 && i <= b1) return { ...second[i], source: "endRange" };
        return { ...part, source: "shared" };
      });
  }
  const separator = cldr.interval.replace("{0}", "").replace("{1}", "");
  return [
    ...sourced(a, "startRange"),
    { type: "literal", value: separator, source: "shared" },
    ...sourced(b, "endRange"),
  ];
}
function dateString(parts) {
  return partString(parts).replaceAll("\u202f", " ");
}
service(
  "DateTimeFormat",
  dateOptions,
  {
    format(data, value) {
      return dateString(dateParts(data, value));
    },
    formatToParts: dateParts,
    formatRange(data, start, end) {
      return dateString(dateRange(data, start, end));
    },
    formatRangeToParts: dateRange,
  },
  "format"
);
for (const [key, required] of [
  ["toLocaleString", "all"],
  ["toLocaleDateString", "date"],
  ["toLocaleTimeString", "time"],
]) {
  method(
    DateIntrinsic.prototype,
    key,
    {
      format(locales, input) {
        const ms = dateValue(this);
        if (!Number.isFinite(ms)) return "Invalid Date";
        const requested = canonicalLocales(locales),
          opts = options(input, true);
        option(opts, "localeMatcher", matchers);
        const data = dateOptions(resolve(requested), opts, undefined, required);
        return dateString(dateParts(data, ms));
      },
    }.format,
    0
  );
}


// Date(), toTimeString and toString share the engine's local offset.
// Resolve the current zone on each call, even for a previously created Date.
function formatLocalDate(text, ms) {
  const zone = timeZone(undefined);
  const info = zone.zone.at(ms);
  info.instant = ms;
  const label = zoneLabel({ zone, base: "en" }, info, "long");
  return text + " (" + label + ")";
}
