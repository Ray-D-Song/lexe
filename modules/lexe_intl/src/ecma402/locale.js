// SPDX-License-Identifier: Apache-2.0
// Unicode locale identifiers. Intermediate subtags are lower-case. Casing
// only at serialization lets both t and u extensions share the same parser.
const languagePattern = /^(?:[a-z]{2,3}|[a-z]{5,8})$/;
const scriptPattern = /^[a-z]{4}$/;
const regionPattern = /^(?:[a-z]{2}|\d{3})$/;
const variantPattern = /^(?:\d[a-z0-9]{3}|[a-z0-9]{5,8})$/;
const weekdays = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const hourCycles = ["h11", "h12", "h23", "h24"];
const caseFirstValues = ["upper", "lower", "false"];
function invalidLocale() {
  throw new RangeError("Incorrect locale information provided");
}
function parseBase(parts, pos) {
  const language = parts[pos++];
  if (!languagePattern.test(language)) invalidLocale();
  let script, region;
  if (pos < parts.length && scriptPattern.test(parts[pos]))
    script = parts[pos++];
  if (pos < parts.length && regionPattern.test(parts[pos]))
    region = parts[pos++];
  const variants = [];
  while (pos < parts.length && variantPattern.test(parts[pos])) {
    if (variants.includes(parts[pos])) invalidLocale();
    add(variants, parts[pos++]);
  }
  return { language, script, region, variants, pos };
}
function likelySubtags(language, script, region) {
  const tag = languageID(baseString({ language, script, region }), true);
  return parseBase(tag.split("-"), 0);
}
function canonicalBase(base) {
  const tag = languageID(baseString(base), false);
  return parseBase(tag.split("-"), 0);
}
function baseString({ language, script, region, variants }) {
  return (
    language +
    (script ? "-" + script[0].toUpperCase() + script.slice(1) : "") +
    (region ? "-" + region.toUpperCase() : "") +
    (variants?.length ? "-" + join(variants, "-") : "")
  );
}
function canonicalType(key, value) {
  const { subdivision, types } = table("aliases");
  if (key === "rg" || key === "sd")
    return (subdivision[value] ?? value).split(" ")[0];
  return types[key + "-" + value] ?? value;
}
function parseUnicode(parts, data) {
  let pos = 0;
  while (pos < parts.length && parts[pos].length >= 3) {
    const attr = parts[pos++];
    if (!data.attributes.includes(attr)) add(data.attributes, attr);
  }
  sort(data.attributes);
  while (pos < parts.length) {
    const key = parts[pos++];
    if (!/^[a-z0-9][a-z]$/.test(key)) invalidLocale();
    const start = pos;
    while (pos < parts.length && parts[pos].length >= 3) pos++;
    const value = join(slice(parts, start, pos), "-") || "true";
    data.unicode[key] ??= canonicalType(key, value);
  }
}
function transform(parts) {
  let pos = 0,
    prefix = "";
  if (!/^[a-z]\d$/.test(parts[0])) {
    const base = parseBase(parts, 0);
    prefix = baseString(canonicalBase(base)).toLowerCase();
    pos = base.pos;
  }
  const fields = [];
  while (pos < parts.length) {
    const key = parts[pos++];
    if (!/^[a-z]\d$/.test(key)) invalidLocale();
    const start = pos;
    while (pos < parts.length && parts[pos].length >= 3) pos++;
    if (pos === start) invalidLocale();
    add(
      fields,
      key + "-" + canonicalType(key, join(slice(parts, start, pos), "-"))
    );
  }
  return (
    prefix + (fields.length && prefix ? "-" : "") + join(sort(fields), "-")
  );
}
function serialize(data) {
  const extensions = data.extensions;
  let unicode = join(data.attributes, "-");
  for (const key of sort(keys(data.unicode))) {
    const value = data.unicode[key];
    unicode +=
      (unicode ? "-" : "") + key + (value === "true" ? "" : "-" + value);
  }
  if (unicode) extensions.u = unicode;
  const baseName = baseString(data.base);
  let tag = baseName;
  for (const key of sort(keys(extensions)))
    tag += "-" + key + "-" + extensions[key];
  if (data.privateUse) tag += "-x-" + data.privateUse;
  data.baseName = baseName;
  data.tag = tag;
  return data;
}
function parseTag(tag) {
  if (!/^[a-zA-Z0-9]{2,8}(?:-[a-zA-Z0-9]{1,8})*$/.test(tag)) invalidLocale();
  const parts = tag.toLowerCase().split("-");
  const base = parseBase(parts, 0);
  const data = {
    name: "Locale",
    base: canonicalBase(base),
    privateUse: undefined,
    attributes: [],
    extensions: create(null),
    unicode: create(null),
  };
  let pos = base.pos;
  while (pos < parts.length) {
    const key = parts[pos++];
    if (
      key.length !== 1 ||
      hasOwn(data.extensions, key) ||
      pos === parts.length
    )
      invalidLocale();
    if (key === "x") {
      data.privateUse = join(slice(parts, pos), "-");
      break;
    }
    const start = pos;
    while (pos < parts.length && parts[pos].length !== 1) pos++;
    if (pos === start) invalidLocale();
    const ext = slice(parts, start, pos);
    if (key === "u") parseUnicode(ext, data);
    data.extensions[key] = key === "t" ? transform(ext) : join(ext, "-");
  }
  return serialize(data);
}
const recentLocales = new Map();
function localeRecord(value) {
  if (!object(value) && typeof value !== "string")
    throw new TypeError("Invalid locale");
  const data = slots.get(value);
  if (data?.name === "Locale") return data;
  const tag = string(value);
  if (recentLocales.has(tag)) return recentLocales.get(tag);
  const result = parseTag(tag);
  if (tag.length <= 96) {
    if (recentLocales.size >= 256) recentLocales.clear();
    recentLocales.set(tag, result);
  }
  return result;
}
function canonicalLocales(locales) {
  if (locales === undefined) return [];
  if (locales === null) throw new TypeError("Invalid locale list");
  if (typeof locales === "string" || slots.get(locales)?.name === "Locale")
    return [localeRecord(locales).tag];
  const obj = Object(locales);
  const length = Math.min(Math.trunc(+obj.length), Number.MAX_SAFE_INTEGER);
  const result = [],
    seen = new Set();
  for (let i = 0; i < length; i++) {
    if (!(i in obj)) continue;
    const tag = localeRecord(obj[i]).tag;
    if (!seen.has(tag)) {
      seen.add(tag);
      add(result, tag);
    }
  }
  return result;
}
method(
  intl,
  "getCanonicalLocales",
  {
    getCanonicalLocales(locales) {
      return canonicalLocales(locales);
    },
  }.getCanonicalLocales
);
method(
  intl,
  "supportedValuesOf",
  {
    supportedValuesOf(key) {
      const name = string(key);
      const { supported } = table("values");
      if (!hasOwn(supported, name))
        throw new RangeError("Invalid key: " + name);
      return slice(supported[name]);
    },
  }.supportedValuesOf
);

function localeOption(opts, key, pattern, fallback) {
  const value = option(opts, key);
  if (value === undefined) return fallback;
  if (!/^[a-zA-Z0-9]+$/.test(value) || !pattern.test(value.toLowerCase()))
    invalidLocale();
  return value.toLowerCase();
}
function localeIdentifier(value, opts) {
  const initial = localeRecord(value);
  opts = options(opts, true);
  // Canonicalize before AND after overriding the language identifier.
  const data = parseTag(initial.tag);
  const base = data.base;
  base.language = localeOption(
    opts,
    "language",
    languagePattern,
    base.language
  );
  base.script = localeOption(opts, "script", scriptPattern, base.script);
  base.region = localeOption(opts, "region", regionPattern, base.region);
  data.base = canonicalBase(base);
  const calendar = unicodeOption(opts, "calendar");
  const collation = unicodeOption(opts, "collation");
  let first = option(opts, "firstDayOfWeek");
  if (first !== undefined) {
    if (/^[0-7]$/.test(first)) first = weekdays[(+first + 6) % 7];
    if (!/^[a-zA-Z0-9]{3,8}(-[a-zA-Z0-9]{3,8})*$/.test(first)) invalidLocale();
  }
  const hourCycle = option(opts, "hourCycle", hourCycles);
  const caseFirst = option(opts, "caseFirst", caseFirstValues);
  const numeric = booleanOption(opts, "numeric");
  const numberingSystem = unicodeOption(opts, "numberingSystem");
  const override = {
    ca: calendar,
    co: collation,
    fw: first,
    hc: hourCycle,
    kf: caseFirst,
    kn: numeric,
    nu: numberingSystem,
  };
  for (const key of keys(override)) {
    if (override[key] !== undefined)
      data.unicode[key] = canonicalType(
        key,
        String(override[key]).toLowerCase()
      );
  }
  return serialize(data);
}
function adjustLocale(receiver, minimize) {
  const data = state(receiver, "Locale");
  const full = likelySubtags(
    data.base.language,
    data.base.script,
    data.base.region
  );
  const { language, script, region } = full;
  let result = full;
  if (minimize) {
    for (const candidate of [
      { language },
      { language, region },
      { language, script },
    ]) {
      const test = likelySubtags(
        candidate.language,
        candidate.script,
        candidate.region
      );
      if (
        test.language === language &&
        test.script === script &&
        test.region === region
      ) {
        result = candidate;
        break;
      }
    }
  }
  return new Locale(
    baseString({ ...result, variants: data.base.variants }) +
      data.tag.slice(data.baseName.length)
  );
}
function weekInfo(data) {
  const { firstDay, weekendStart, weekendEnd, minDays } = table("regions");
  const territory = likelySubtags(
    data.base.language,
    data.base.script,
    data.base.region
  ).region?.toUpperCase();
  const day = (week, name) =>
    indexOf(weekdays, name || week[territory] || week["001"]) + 1;
  const first = day(
    firstDay,
    weekdays.includes(data.unicode.fw) ? data.unicode.fw : undefined
  );
  const start = day(weekendStart),
    end = day(weekendEnd);
  const weekend = [];
  for (let i = 1; i <= 7; i++)
    if (start <= end ? i >= start && i <= end : i >= start || i <= end)
      add(weekend, i);
  return {
    firstDay: first,
    weekend,
    minimalDays: +(minDays[territory] || minDays["001"]),
  };
}
class Locale {
  constructor(tag, opts = undefined) {
    slots.set(this, localeIdentifier(tag, opts));
  }
  toString() {
    return state(this, "Locale").tag;
  }
  maximize() {
    return adjustLocale(this, false);
  }
  minimize() {
    return adjustLocale(this, true);
  }
  get baseName() {
    return state(this, "Locale").baseName;
  }
  get language() {
    return state(this, "Locale").base.language;
  }
  get script() {
    const s = state(this, "Locale").base.script;
    return s && s[0].toUpperCase() + s.slice(1);
  }
  get region() {
    return state(this, "Locale").base.region?.toUpperCase();
  }
  get calendar() {
    return state(this, "Locale").unicode.ca;
  }
  get collation() {
    return state(this, "Locale").unicode.co;
  }
  get firstDayOfWeek() {
    return state(this, "Locale").unicode.fw;
  }
  get hourCycle() {
    return state(this, "Locale").unicode.hc;
  }
  get caseFirst() {
    const v = state(this, "Locale").unicode.kf;
    return v === "true" ? "" : v;
  }
  get numeric() {
    return state(this, "Locale").unicode.kn === "true";
  }
  get numberingSystem() {
    return state(this, "Locale").unicode.nu;
  }
  getWeekInfo() {
    return weekInfo(state(this, "Locale"));
  }
  getTimeZones() {
    const region = state(this, "Locale").base.region;
    return region === undefined
      ? undefined
      : slice(table("regions").tz[region.toUpperCase()] || []);
  }
}
register("Locale", Locale, 1);
for (const key of [
  "Calendars",
  "Collations",
  "HourCycles",
  "NumberingSystems",
  "TextInfo",
  "TimeZones",
  "WeekInfo",
]) {
  const name = "get" + key;
  const proto = Locale.prototype;
  if (!hasOwn(proto, name)) {
    const index = [
      "Calendars",
      "Collations",
      "HourCycles",
      "NumberingSystems",
      "TextInfo",
    ].indexOf(key);
    const extension = ["ca", "co", "hc", "nu"][index];
    method(
      proto,
      name,
      {
        info() {
          const data = state(this, "Locale");
          const pref = preference(data.baseName, index);
          if (key === "TextInfo") {
            const script = data.base.script;
            return {
              direction:
                script === undefined
                  ? pref
                  : table("regions").rtl.includes(script)
                    ? "rtl"
                    : "ltr",
            };
          }
          const override = data.unicode[extension];
          if (override !== undefined)
            return [override === "true" ? "yes" : override];
          return pref ? pref.split(",") : [];
        },
      }.info
    );
  }
  const info = uncurry(proto[name]);
  getter(proto, key[0].toLowerCase() + key.slice(1), info);
}
