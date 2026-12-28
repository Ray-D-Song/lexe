import { runInNewContext } from "node:vm";

describe("Temporal and runtime integration", () => {
  it("keeps the full instant range and floors negative milliseconds", () => {
    const max = 8640000000000000000000n;
    for (const ns of [-max, -1n, 1n, max]) {
      const instant = new Temporal.Instant(ns);
      expect(Temporal.Instant.from(instant.toString()).epochNanoseconds).toBe(ns);
      expect(instant.toZonedDateTimeISO("UTC").epochNanoseconds).toBe(ns);
    }
    expect(new Temporal.Instant(-1n).epochMilliseconds).toBe(-1);
    expect(() => new Temporal.Instant(max + 1n)).toThrow(RangeError);
    expect(() => new Temporal.Instant(-max - 1n)).toThrow(RangeError);
    expect(() => new Temporal.Instant(1)).toThrow(TypeError);
    expect(new Date(-1).toTemporalInstant().epochNanoseconds).toBe(-1000000n);
    expect(() => new Date(NaN).toTemporalInstant()).toThrow(RangeError);
  });

  it("uses real slots across realms and ignores spoofed or shadowed fields", () => {
    const foreign = runInNewContext('Temporal.PlainDate.from("2024-02-29")');
    Object.defineProperty(foreign, "year", {
      get() {
        throw new Error("shadowed");
      },
    });
    expect(Temporal.PlainDate.from(foreign).toString()).toBe("2024-02-29");
    const fake = Object.create(Temporal.PlainDate.prototype);
    expect(() => fake.toString()).toThrow(TypeError);
    class LocalDate extends Temporal.PlainDate {}
    const local = new LocalDate(2024, 2, 29);
    expect(local).toBeInstanceOf(LocalDate);
    expect(Object.getPrototypeOf(local.add({ years: 1 }))).toBe(Temporal.PlainDate.prototype);
  });

  it("rejects bad syntax before reading later fields or options", () => {
    const reads = [];
    const bag = {
      get monthCode() {
        reads.push("monthCode");
        return "invalid";
      },
      get year() {
        reads.push("year");
        return 2024;
      },
    };
    const options = {
      get overflow() {
        reads.push("overflow");
        return "constrain";
      },
    };
    expect(() => Temporal.PlainDate.from(bag, options)).toThrow(RangeError);
    expect(() => Temporal.PlainTime.from("invalid", options)).toThrow(RangeError);
    expect(reads).toEqual(["monthCode"]);
    expect(() => Temporal.PlainDateTime.from("2024-02-29T24:00")).toThrow(RangeError);
    expect(() => new Temporal.PlainDateTime(2024, 1, 1, -1)).toThrow(RangeError);
  });

  it("resolves both sides of a fold and totals actual elapsed hours", () => {
    const fold = Temporal.PlainDateTime.from("2024-11-03T01:30");
    const zone = "America/New_York";
    const first = fold.toZonedDateTime(zone, { disambiguation: "earlier" });
    const last = fold.toZonedDateTime(zone, { disambiguation: "later" });
    expect(last.epochNanoseconds - first.epochNanoseconds).toBe(3600000000000n);
    expect(() => fold.toZonedDateTime(zone, { disambiguation: "reject" })).toThrow(RangeError);
    const day = Temporal.Duration.from("P1D");
    expect(day.total({ unit: "hour", relativeTo: "2024-03-10T00:00[America/New_York]" })).toBe(23);
    expect(day.total({ unit: "hour", relativeTo: first.startOfDay() })).toBe(25);
  });

  it("uses the runtime time zone after TZ changes", () => {
    const before = process.env.TZ;
    try {
      for (const id of ["Pacific/Apia", "America/New_York"]) {
        process.env.TZ = id;
        expect(Temporal.Now.timeZoneId()).toBe(id);
        expect(Temporal.Now.zonedDateTimeISO().timeZoneId).toBe(id);
        expect(Intl.DateTimeFormat().resolvedOptions().timeZone).toBe(id);
      }
    } finally {
      if (before === undefined) delete process.env.TZ;
      else process.env.TZ = before;
    }
  });

  it("distinguishes Gregorian weeks and canonical eras from ISO fields", () => {
    const date = Temporal.PlainDate.from("2021-01-01");
    const gregory = date.withCalendar("gregory");
    expect([date.yearOfWeek, date.weekOfYear]).toEqual([2020, 53]);
    expect([gregory.yearOfWeek, gregory.weekOfYear]).toEqual([2021, 1]);
    const bce = Temporal.PlainDate.from({ calendar: "gregory", era: "bce", eraYear: 1, month: 1, day: 1 });
    expect([bce.year, bce.era, bce.eraYear]).toEqual([0, "gregory-inverse", 1]);
    expect(bce.add({ years: 1 }).era).toBe("gregory");
    const leap = Temporal.PlainDate.from({ calendar: "hebrew", year: 5784, monthCode: "M05L", day: 1 });
    expect(leap.withCalendar("iso8601").toString()).toBe("2024-02-10");
    expect(leap.month).toBe(6);
    expect(leap.era).toBeUndefined();
  });

  it("keeps calendar identity through parsing, arithmetic and partial dates", () => {
    for (const id of ["ethioaa", "islamic", "islamic-rgsa", "islamic-civil", "islamic-umalqura"]) {
      const date = Temporal.PlainDate.from("2024-03-26").withCalendar(id);
      expect(Temporal.PlainDate.from(date.toString()).calendarId).toBe(id);
      expect(date.add({ days: 1 }).subtract({ days: 1 }).equals(date)).toBe(true);
      expect(date.toPlainMonthDay().calendarId).toBe(id);
    }
    const leap = Temporal.PlainYearMonth.from({ year: 1651, monthCode: "M01L", calendar: "chinese" });
    expect(leap.monthCode).toBe("M01L");
    expect(leap.toPlainDate({ day: 1 }).withCalendar("iso8601").toString()).toBe("1651-02-20");
    expect(() =>
      Temporal.PlainDate.from({ calendar: "islamic-umalqura", year: -6823, month: 1, day: 1 })
    ).toThrow(RangeError);
  });

  it("preserves leap month codes without a supplied year", () => {
    for (const calendar of ["chinese", "dangi"]) {
      for (const monthCode of ["M01L", "M02L", "M11L", "M12L"]) {
        const md = Temporal.PlainMonthDay.from({ calendar, monthCode, day: 30 });
        expect([md.monthCode, md.day]).toEqual([monthCode, 30]);
        expect(Temporal.PlainMonthDay.from(md.toString()).equals(md)).toBe(true);
        expect(() => md.with({ day: 31 }, { overflow: "reject" })).toThrow(RangeError);
      }
    }
  });

  it("formats plain values in the selected zone without changing Date defaults", () => {
    const fmt = new Intl.DateTimeFormat("en-US", { timeZone: "Pacific/Apia" });
    const date = Temporal.PlainDate.from("2021-08-04");
    const dt = date.toPlainDateTime("00:30");
    expect(fmt.format(date)).toBe("8/4/2021");
    expect(fmt.format(dt)).toBe(
      fmt
        .formatToParts(dt)
        .map((p) => p.value)
        .join("")
    );
    const parts = fmt.formatRangeToParts(dt, dt.add({ hours: 12 }));
    expect(parts.find((p) => p.type === "day")?.source).toBe("shared");
    expect(fmt.format(0)).toBe("12/31/1969");
    expect(() => fmt.formatRange(dt, date)).toThrow(TypeError);
    expect(() => fmt.format(dt.toZonedDateTime("UTC"))).toThrow(TypeError);
    expect(() => date.withCalendar("hebrew").toLocaleString("en-US")).toThrow(RangeError);
  });

  it("reads Duration slots without invoking public getters", () => {
    const duration = Temporal.Duration.from("PT2H30M");
    Object.defineProperty(duration, "hours", {
      get() {
        throw new Error("shadowed");
      },
    });
    const fmt = new Intl.DurationFormat("en-US");
    expect(fmt.format(duration)).toBe(fmt.format("PT2H30M"));
    expect(duration.toLocaleString("en-US")).toBe(fmt.format({ hours: 2, minutes: 30 }));
  });
});
