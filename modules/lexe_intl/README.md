# lexe_intl

Each realm installs its own ECMA-402 constructors and locale-sensitive built-ins. JavaScript handles observable conversions, options, prototypes and formatting parts. ICU4X supplies collation, case mapping, locale expansion and calendars. Jiff supplies time-zone rules. Segment boundaries use UTF-16 indexes over the original input.

## Data

Normal builds use the checked-in CLDR tables under `src/ecma402/data`. The build script compresses them and separates localized patterns into individual rows for lazy loading. A formatter only materializes the rows it uses. Selected date, unit, currency, relative-time and compact-number patterns cover 35 locale families with parent and English fallback. This is not a complete ICU data distribution. See `generate.mjs` for the exact coverage.

To refresh the data, unpack version 47.0.0 of the cldr-core, cldr-bcp47, cldr-numbers-full, cldr-misc-full, cldr-units-full, cldr-dates-full and cldr-localenames-full npm packages into matching directories under one parent directory. Run `node generate.mjs /path/to/parent` here with Node 24.3.0 and ICU 77.1. Retain the [Unicode license](src/ecma402/data/UNICODE-LICENSE). The generator uses ICU at generation time for matching available identifiers, supported values and preferences. Neither npm packages nor Node are required by Lexe at runtime.

## Examples

### Intl.DateTimeFormat

```javascript
const formatter = new Intl.DateTimeFormat("en-US", {
  timeZone: "America/Denver",
  hour12: false,
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

const date = new Date("2022-03-02T15:45:34Z");
console.log(formatter.format(date)); // "03/02/2022, 08:45:34"
```

### Using with dayjs

```javascript
const dayjs = require("dayjs");
const utc = require("dayjs/plugin/utc");
const timezone = require("dayjs/plugin/timezone");

dayjs.extend(utc);
dayjs.extend(timezone);

const date = dayjs("2022-03-02T15:45:34Z");
console.log(date.tz("America/Denver").format()); // "2022-03-02T08:45:34-07:00"
console.log(date.tz("Asia/Tokyo").format()); // "2022-03-03T00:45:34+09:00"
```
