// SPDX-License-Identifier: Apache-2.0
// Generate the compact CLDR tables. Pass the directory containing unpacked
// cldr-core, cldr-bcp47 and cldr-*-full 47.0.0 packages. Runtime builds use
// the checked-in files and do not require Node or a system ICU installation.
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = process.argv[2];
const out = fileURLToPath(new URL("./src/ecma402/data/", import.meta.url));
if (
  !root ||
  process.versions.cldr !== "47.0" ||
  process.versions.icu !== "77.1"
) {
  throw Error("Use Node 24.3.0 and provide a CLDR 47 package directory");
}
const read = (...path) => JSON.parse(readFileSync(join(root, ...path), "utf8"));
const supplemental = (name) =>
  read("cldr-core", "supplemental", name + ".json").supplemental;
function write(name, obj) {
  writeFileSync(join(out, name + ".json"), JSON.stringify(obj) + "\n");
}
const packages = [
  "core",
  "bcp47",
  "numbers-full",
  "misc-full",
  "units-full",
  "dates-full",
  "localenames-full",
];
for (const pkg of packages) {
  if (read("cldr-" + pkg, "package.json").version !== "47.0.0") {
    throw Error("Expected CLDR 47.0.0 for " + pkg);
  }
}

const allLocales = read("cldr-core", "availableLocales.json").availableLocales
  .full;
const identifiers = new Set([
  ...allLocales,
  ...read("cldr-core", "defaultContent.json").defaultContent,
]);
for (const id of allLocales) {
  const { language, region } = new Intl.Locale(id).maximize();
  identifiers.add(language);
  if (region) identifiers.add(language + "-" + region);
}
const languages = Intl.NumberFormat.supportedLocalesOf([...identifiers], {
  localeMatcher: "lookup",
}).sort();
const supported = {};
for (const key of [
  "calendar",
  "collation",
  "currency",
  "numberingSystem",
  "timeZone",
  "unit",
]) {
  supported[key] = Intl.supportedValuesOf(key);
}
const digits = {};
for (const [key, record] of Object.entries(
  supplemental("numberingSystems").numberingSystems
)) {
  if (record._digits) digits[key] = record._digits;
}
// Store per-locale differences to retain regional exceptions without
// repeating the same locale preferences for each territory.
const preferences = {};
for (const tag of languages) {
  const locale = new Intl.Locale(tag);
  const row = [
    locale.getCalendars(),
    locale.getCollations(),
    locale.getHourCycles(),
    locale.getNumberingSystems(),
    locale.getTextInfo().direction,
  ]
    .map((x) => String(x))
    .join(";");
  const parent = tag.split("-").slice(0, -1).join("-");
  if (
    row !==
    (preferences[parent] ?? preferences[locale.language] ?? preferences.en)
  )
    preferences[tag] = row;
}
write("preferences", preferences);
write("values", { supported, languages, digits });

const aliases = {};
for (const [key, records] of Object.entries(
  supplemental("aliases").metadata.alias
)) {
  if (key !== "subdivisionAlias") continue;
  const table = (aliases[key.replace(/Alias$/, "")] = {});
  for (const [from, record] of Object.entries(records)) {
    table[from.toLowerCase()] = record._replacement.toLowerCase();
  }
}
aliases.types = {};
for (const file of readdirSync(join(root, "cldr-bcp47", "bcp47")).sort()) {
  for (const group of Object.values(
    read("cldr-bcp47", "bcp47", file).keyword
  )) {
    for (const [key, entries] of Object.entries(group)) {
      for (const [type, data] of Object.entries(entries)) {
        if (data._preferred) aliases.types[key + "-" + type] = data._preferred;
        if (data._alias && !data._preferred) {
          for (const value of data._alias.toLowerCase().split(" ")) {
            if (/^[a-z0-9]{3,8}(-[a-z0-9]{3,8})*$/.test(value))
              aliases.types[key + "-" + value] = type;
          }
        }
      }
    }
  }
}
write("aliases", aliases);
const { firstDay, weekendStart, weekendEnd, minDays } =
  supplemental("weekData").weekData;
const tz = {};
for (const region of Object.keys(supplemental("territoryInfo").territoryInfo)) {
  const zones = new Intl.Locale("und-" + region).getTimeZones();
  if (zones?.length) tz[region] = zones.sort();
}
const rtl = Object.entries(
  read("cldr-core", "scriptMetadata.json").scriptMetadata
)
  .filter(([, meta]) => meta.rtl === "YES")
  .map(([script]) => script.toLowerCase());
write("regions", { firstDay, weekendStart, weekendEnd, minDays, tz, rtl });

function main(pkg, locale, name) {
  return read("cldr-" + pkg + "-full", "main", locale, name + ".json").main[
    locale
  ][name];
}
function compact(localeIds, create) {
  const map = {},
    data = [],
    index = new Map();
  for (const locale of localeIds) {
    const value = create(locale);
    const key = JSON.stringify(value);
    if (!index.has(key)) {
      index.set(key, data.length);
      data.push(value);
    }
    map[locale] = index.get(key);
  }
  return { map, data };
}
write(
  "lists",
  compact(allLocales, (locale) => {
    const source = main("misc", locale, "listPatterns");
    const patterns = [];
    for (const type of ["standard", "or", "unit"]) {
      for (const style of ["", "-short", "-narrow"]) {
        const form =
          source["listPattern-type-" + type + style] ||
          source["listPattern-type-" + type];
        patterns.push([form["2"], form.start, form.middle, form.end]);
      }
    }
    return patterns;
  })
);

const fallback = {};
for (const tag of languages) {
  const { language, script, region } = new Intl.Locale(tag).maximize();
  fallback[tag] =
    [
      tag,
      [language, script, region].join("-"),
      language + "-" + region,
      language + "-" + script,
      language,
    ].find((id) => allLocales.includes(id)) ?? "en";
}
const fractions = supplemental("currencyData").currencyData.fractions;
const currencyDigits = {};
for (const [code, unit] of Object.entries(fractions)) {
  if (unit._digits !== "2") currencyDigits[code] = +unit._digits;
}
function numeric(locale, ns) {
  const source = main("numbers", locale, "numbers");
  const symbols = source["symbols-numberSystem-" + ns];
  const decimal = source["decimalFormats-numberSystem-" + ns];
  const percent = source["percentFormats-numberSystem-" + ns];
  const money = source["currencyFormats-numberSystem-" + ns];
  const misc = source["miscPatterns-numberSystem-" + ns];
  if (!decimal || !money || !percent || !symbols) return;
  const grouping = decimal.standard.split(".")[0].split(",");
  const primary = grouping.length > 1 ? grouping.at(-1).length : 0;
  return {
    decimal: symbols.decimal,
    group: symbols.group,
    percent: symbols.percentSign,
    plus: symbols.plusSign,
    minus: symbols.minusSign,
    approx: symbols.approximatelySign,
    exponent: symbols.exponential,
    infinity: symbols.infinity,
    nan: symbols.nan,
    range: misc?.range ?? "{0}–{1}",
    primary,
    secondary: grouping.length > 2 ? grouping.at(-2).length : primary,
    grouping: +source.minimumGroupingDigits,
    money: money.standard,
    accounting: money.accounting || money.standard,
    percentPattern: percent.standard,
  };
}
const symbols = compact(allLocales, (locale) => numeric(locale, "latn"));
const otherSymbols = {};
for (const ns of ["arab", "arabext", "deva", "beng"])
  otherSymbols[ns] = numeric("en", ns) ?? numeric("ar", ns);
for (const [key, record] of Object.entries(otherSymbols)) {
  if (!record && key.startsWith("arab"))
    otherSymbols[key] = numeric(key === "arab" ? "ar-EG" : "fa", key);
}
write("numbers", { fallback, currencyDigits, symbols, otherSymbols });

const formatLocales = [
  "en",
  "en-GB",
  "en-IN",
  "de",
  "es",
  "fr",
  "it",
  "ja",
  "zh",
  "zh-Hant",
  "ko",
  "pt",
  "pt-PT",
  "ru",
  "ar",
  "sr",
  "sr-Latn",
  "hi",
  "tr",
  "nl",
  "pl",
  "th",
  "sv",
  "da",
  "nb",
  "fi",
  "cs",
  "el",
  "he",
  "hu",
  "ro",
  "uk",
  "id",
  "vi",
  "fa",
];
write(
  "compact",
  compact(formatLocales, (locale) => {
    const source = main("numbers", locale, "numbers")[
      "decimalFormats-numberSystem-latn"
    ];
    return ["short", "long"].map((form) => {
      const values = {};
      for (const [key, pattern] of Object.entries(
        (source[form] ?? source.short).decimalFormat
      )) {
        if (pattern === "0" || !pattern.includes("0")) continue;
        const [power, count] = key.split("-count-");
        const zeros = pattern.match(/0+/)[0];
        const exp = power.length - zeros.length;
        const row = (values[exp] ??= {});
        row[count] = pattern.replace(zeros, "{0}").replace(/'/g, "");
      }
      return values;
    });
  })
);
// Use the same ICU release and active ISO codes as supportedValuesOf.
// A currency display name is distinct from a symbol and from plural forms.
write(
  "currencyNames",
  compact(formatLocales, (locale) => {
    const names = new Intl.DisplayNames(locale, {
      type: "currency",
      fallback: "none",
    });
    return Object.fromEntries(
      supported.currency.map((code) => [code, names.of(code)])
    );
  })
);
write(
  "currencies",
  compact(formatLocales, (locale) => {
    const values = {};
    const source = read("cldr-numbers-full", "main", locale, "currencies.json")
      .main[locale].numbers.currencies;
    for (const [code, data] of Object.entries(source)) {
      const sym = data.symbol,
        narrow = data["symbol-alt-narrow"];
      if ((sym && sym !== code) || narrow)
        values[code] = [sym || code, narrow || sym || code];
      if (
        [
          "USD",
          "JPY",
          "EUR",
          "GBP",
          "CNY",
          "CAD",
          "INR",
          "KRW",
          "AUD",
          "CHF",
          "TWD",
          "BRL",
        ].includes(code)
      ) {
        const row = (values[code] ??= [code, code]);
        row[2] = data["displayName-count-one"] || data.displayName;
        row[3] = data["displayName-count-other"] || data.displayName;
      }
    }
    return values;
  })
);
const units = new Set([
  ...supported.unit,
  "microsecond",
  "nanosecond",
  "kilometer-per-hour",
  "mile-per-hour",
  "meter-per-second",
]);
write(
  "units",
  compact(formatLocales, (locale) => {
    const source = main("units", locale, "units");
    return ["long", "short", "narrow"].map((width) => {
      const row = {};
      for (const [id, unit] of Object.entries(source[width])) {
        const key = id.slice(id.indexOf("-") + 1);
        if (!units.has(key) || !unit["unitPattern-count-other"]) continue;
        const variants = {};
        for (const [name, pattern] of Object.entries(unit)) {
          if (name.startsWith("unitPattern-count-"))
            variants[name.slice(18)] = pattern;
        }
        row[key] = variants;
      }
      return row;
    });
  })
);

const pluralRanges = {};
for (const [language, rules] of Object.entries(
  supplemental("pluralRanges").plurals
)) {
  const row = {};
  for (const [key, value] of Object.entries(rules)) {
    if (value !== "other")
      row[key.replace("pluralRange-start-", "").replace("-end-", "-")] = value;
  }
  if (Object.keys(row).length) pluralRanges[language] = row;
}
write("pluralRanges", pluralRanges);
const relativeUnits = [
  "second",
  "minute",
  "hour",
  "day",
  "week",
  "month",
  "quarter",
  "year",
];
write(
  "relative",
  compact(formatLocales, (locale) => {
    const source = read("cldr-dates-full", "main", locale, "dateFields.json")
      .main[locale].dates.fields;
    return ["", "-short", "-narrow"].map((width) => {
      const row = {};
      for (const unit of relativeUnits) {
        const fields = source[unit + width] ?? source[unit];
        const data = {};
        for (const [key, value] of Object.entries(fields)) {
          if (key.startsWith("relative-type-")) data[key.slice(14)] = value;
          if (!key.startsWith("relativeTime-type-")) continue;
          const category = (data[key.slice(18)] = {});
          for (const [count, pattern] of Object.entries(value)) {
            category[count.replace("relativeTimePattern-count-", "")] = pattern;
          }
        }
        row[unit] = data;
      }
      return row;
    });
  })
);

// CLDR's plural conditions are disjunctions of conjunctions of integer
// interval tests. Drop sample annotations and deduplicate complete rule sets.
const plurals = {};
for (const [file, type] of [
  ["plurals", "cardinal"],
  ["ordinals", "ordinal"],
]) {
  const source = supplemental(file)["plurals-type-" + type];
  plurals[type] = compact(Object.keys(source), (locale) => {
    const rules = {};
    for (const [category, rule] of Object.entries(source[locale])) {
      const predicate = rule.split("@")[0].trim();
      if (!predicate) continue;
      rules[category.slice("pluralRule-count-".length)] = predicate
        .split(" or ")
        .map((clause) =>
          clause.split(" and ").map((condition) => {
            const [, operand, modulus, op, list] =
              /^([nivwfetc])(?: % (\d+))? (!?=) ([\d.,]+)$/.exec(condition);
            const intervals = list.split(",").flatMap((range) => {
              const [start, end = start] = range.split("..");
              return [+start, +end];
            });
            return [operand, +modulus || 0, op === "!=", intervals];
          })
        );
    }
    return rules;
  });
}
write("plurals", plurals);

const zones = {};
const tzTypes = read("cldr-bcp47", "bcp47", "timezone.json").keyword.u.tz;
const aliasesByZone = Object.values(tzTypes).flatMap(
  (record) => record._alias?.split(" ") ?? []
);
for (const timeZone of [
  ...supported.timeZone,
  ...aliasesByZone,
  "UTC",
  "GMT",
]) {
  try {
    const canonical = new Intl.DateTimeFormat("en", {
      timeZone,
    }).resolvedOptions().timeZone;
    zones[timeZone.toLowerCase()] = canonical;
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
  }
}
write("zones", zones);

// CLDR maps IANA identifiers to metazones over time. Keep the transitions
// separate from localized names so every locale shares the same history.
const zonePeriods = supplemental("metaZones").metaZones.metazoneInfo.timezone;
const byZone = (tree, name) => name.split("/").reduce((o, key) => o?.[key], tree);
const instant = (value) => value && Date.parse(value.replace(" ", "T") + "Z");
const namesByZone = {};
const periodData = {};
for (const aliases of Object.values(tzTypes)) {
  for (const id of aliases._alias?.split(" ") ?? []) {
    const canonical = zones[id.toLowerCase()];
    if (canonical && byZone(zonePeriods, id)) namesByZone[canonical] ??= id;
  }
}
for (const id of new Set(Object.values(zones))) {
  const periods = byZone(zonePeriods, id) ?? byZone(zonePeriods, namesByZone[id] ?? "");
  if (!Array.isArray(periods)) continue;
  periodData[id] = periods.map(({ usesMetazone: value }) => [
    value._mzone, instant(value._from), instant(value._to),
  ]);
}
write("zonePeriods", periodData);
write(
  "zoneNames",
  compact(formatLocales, (locale) => {
    const names = read("cldr-dates-full", "main", locale, "timeZoneNames.json")
      .main[locale].dates.timeZoneNames;
    const entries = {};
    for (const [name, item] of Object.entries(names.metazone)) {
      entries[name] = [item.long, item.short];
    }
    for (const id of new Set(Object.values(zones))) {
      const zone = byZone(names.zone, id === "UTC" ? "Etc/UTC" : id)
        ?? byZone(names.zone, namesByZone[id] ?? "");
      if (zone?.long || zone?.short) entries[id] = [zone.long, zone.short];
    }
    return entries;
  })
);
write(
  "dates",
  compact(formatLocales, (locale) => {
    const source = read("cldr-dates-full", "main", locale, "ca-gregorian.json")
      .main[locale].dates.calendars.gregorian;
    const dt = source.dateTimeFormats;
    const forms = ["full", "long", "medium", "short"];
    const styles = (data) =>
      Object.fromEntries(forms.map((key) => [key, data[key]]));
    const labels = (data, keys) =>
      Object.fromEntries(
        [
          ["long", "wide"],
          ["short", "abbreviated"],
          ["narrow", "narrow"],
        ].map(([style, width]) => [style, keys.map((key) => data[width][key])])
      );
    const skeletons = {};
    for (const [key, value] of Object.entries(dt.availableFormats))
      if (/^[yMdEGhHmsB]+$/.test(key)) skeletons[key] = value;
    const ranges = dt.intervalFormats;
    const dateRanges = {};
    for (const key of [
      "yMd",
      "yMMMd",
      "MMMd",
      "Md",
      "yM",
      "yMMM",
      "y",
      "M",
      "d",
    ]) {
      if (ranges[key]) dateRanges[key] = ranges[key];
    }
    return {
      date: styles(source.dateFormats),
      time: styles(source.timeFormats),
      join: styles(dt),
      atTime: styles(source["dateTimeFormats-atTime"]?.standard || dt),
      months: labels(
        source.months.format,
        Object.keys(source.months.format.wide)
      ),
      weekdays: labels(source.days.format, [
        "sun",
        "mon",
        "tue",
        "wed",
        "thu",
        "fri",
        "sat",
      ]),
      era: [
        source.eras.eraAbbr,
        source.eras.eraNames,
        source.eras.eraNarrow,
      ].map((v) => [v[0], v[1]]),
      periods: source.dayPeriods.format.wide,
      skeletons,
      ranges: dateRanges,
      interval: ranges.intervalFormatFallback,
    };
  })
);
