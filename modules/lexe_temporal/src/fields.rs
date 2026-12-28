// SPDX-License-Identifier: Apache-2.0
use crate::{invalid, Handle, JsResult, Slot};
use rquickjs::{Ctx, Exception, Function, Object, Result, Value};
use temporal_rs::{
    fields::{CalendarFields, DateTimeFields, ZonedDateTimeFields},
    options::{Disambiguation, OffsetDisambiguation, Overflow},
    parsed_intermediates::ParsedZonedDateTime,
    partial::{PartialDate, PartialDateTime, PartialTime, PartialZonedDateTime},
    Calendar, Duration, Instant, MonthCode, PlainDate, PlainDateTime, PlainMonthDay, PlainTime,
    PlainYearMonth, TimeZone, UtcOffset, ZonedDateTime,
};

// Inputs are null-prototype records, already evaluated in spec order. Keep
// integers wide until regulation. In particular, wrapping a month into a u8
// could turn invalid input into an entirely different valid date.
pub(super) fn option<T: std::str::FromStr>(o: &Object<'_>, key: &str) -> Result<Option<T>> {
    o.get::<_, Option<String>>(key)?
        .map(|s| s.parse().map_err(|_| invalid(o.ctx())))
        .transpose()
}

pub(super) fn calendar(o: &Object<'_>) -> Result<Calendar> {
    match o.get::<_, Option<String>>("calendar")? {
        None => Ok(Calendar::ISO),
        Some(id) => Calendar::try_from_utf8(id.as_bytes()).js(o.ctx()),
    }
}

pub(super) fn time_zone(o: &Object<'_>) -> Result<TimeZone> {
    let id: String = o.get("timeZone")?;
    TimeZone::try_from_identifier_str(&id).js(o.ctx())
}

// For multi-era calendars, normalize an era pair to an extended year.
// This also handles year zero and negative years across an era boundary.
fn extended_year(f: &Object<'_>) -> Result<Option<i32>> {
    let year = f.get::<_, Option<f64>>("year")?.map(|v| v as i32);
    let era = f.get::<_, Option<String>>("era")?;
    let era_year = f.get::<_, Option<f64>>("eraYear")?;
    let (era, n) = match (era.as_deref(), era_year) {
        (None, None) => return Ok(year),
        (Some(e), Some(n)) => (e, n as i64),
        _ => {
            return Err(Exception::throw_type(
                f.ctx(),
                "era and eraYear must be specified together",
            ))
        },
    };
    let cal: String = f.get("calendar")?;
    let (start, sign) = match (cal.as_str(), era) {
        ("gregory" | "japanese", "gregory" | "ce" | "ad")
        | ("japanese", "japanese")
        | ("coptic", "coptic")
        | ("roc", "roc" | "minguo")
        | ("ethiopic", "ethiopic" | "incar") => (0, 1),
        ("gregory" | "japanese", "gregory-inverse" | "bce" | "bc")
        | ("japanese", "japanese-inverse")
        | ("coptic", "coptic-inverse")
        | ("roc", "roc-inverse" | "before-roc") => (1, -1),
        ("ethiopic", "ethioaa" | "ethiopic-amete-alem" | "mundi") => (-5500, 1),
        ("japanese", "meiji") => (1867, 1),
        ("japanese", "taisho") => (1911, 1),
        ("japanese", "showa") => (1925, 1),
        ("japanese", "heisei") => (1988, 1),
        ("japanese", "reiwa") => (2018, 1),
        _ => return Err(invalid(f.ctx())),
    };
    let extended = i32::try_from(n.saturating_mul(sign).saturating_add(start))
        .map_err(|_| invalid(f.ctx()))?;
    if year.is_some_and(|v| v != extended) {
        return Err(invalid(f.ctx()));
    }
    Ok(Some(extended))
}

pub(super) fn date_fields(f: &Object<'_>) -> Result<CalendarFields> {
    let month_code = f
        .get::<_, Option<String>>("monthCode")?
        .map(|s| MonthCode::try_from_utf8(s.as_bytes()).js(f.ctx()))
        .transpose()?;
    Ok(CalendarFields {
        year: extended_year(f)?,
        month: f.get::<_, Option<f64>>("month")?.map(|v| v as u8),
        month_code,
        day: f.get::<_, Option<f64>>("day")?.map(|v| v as u8),
        era: None,
        era_year: None,
    })
}

fn time_fields(f: &Object<'_>, overflow: Overflow) -> Result<PartialTime> {
    let get = |key: &str, limit: u16| -> Result<Option<u16>> {
        let Some(value) = f.get::<_, Option<f64>>(key)? else {
            return Ok(None);
        };
        if overflow == Overflow::Reject && !(0.0..=f64::from(limit)).contains(&value) {
            return Err(invalid(f.ctx()));
        }
        Ok(Some((value as u16).min(limit)))
    };
    Ok(PartialTime {
        hour: get("hour", 23)?.map(|n| n as u8),
        minute: get("minute", 59)?.map(|n| n as u8),
        second: get("second", 59)?.map(|n| n as u8),
        millisecond: get("millisecond", 999)?,
        microsecond: get("microsecond", 999)?,
        nanosecond: get("nanosecond", 999)?,
    })
}

fn zoned_fields(f: &Object<'_>, overflow: Overflow) -> Result<ZonedDateTimeFields> {
    Ok(ZonedDateTimeFields {
        calendar_fields: date_fields(f)?,
        time: time_fields(f, overflow)?,
        offset: option::<UtcOffset>(f, "offset")?,
    })
}

fn duration(f: &Object<'_>) -> Result<Duration> {
    let number =
        |key: &str| -> Result<f64> { Ok(f.get::<_, Option<f64>>(key)?.unwrap_or_default()) };
    Duration::new(
        number("years")? as i64,
        number("months")? as i64,
        number("weeks")? as i64,
        number("days")? as i64,
        number("hours")? as i64,
        number("minutes")? as i64,
        number("seconds")? as i64,
        number("milliseconds")? as i64,
        number("microseconds")? as i128,
        number("nanoseconds")? as i128,
    )
    .js(f.ctx())
}

fn epoch(f: &Object<'_>) -> Result<i128> {
    f.get::<_, String>("epochNanoseconds")?
        .parse()
        .map_err(|_| invalid(f.ctx()))
}

// Positional constructor arguments are ISO fields even for a non-ISO calendar.
// Property bags, on the other hand, are interpreted by their own calendar.
fn construct(ctx: &Ctx<'_>, kind: &str, f: &Object<'_>) -> Result<Slot> {
    let cal = calendar(f)?;
    let num = |key: &str| f.get::<_, f64>(key);
    Ok(match kind {
        "Instant" => Slot::Instant(Instant::try_new(epoch(f)?).js(ctx)?),
        "ZonedDateTime" => {
            Slot::Zoned(ZonedDateTime::try_new(epoch(f)?, time_zone(f)?, cal).js(ctx)?)
        },
        "PlainDate" => Slot::Date(
            PlainDate::try_new(
                num("year")? as i32,
                num("month")? as u8,
                num("day")? as u8,
                cal,
            )
            .js(ctx)?,
        ),
        "PlainDateTime" => {
            let t = time_fields(f, Overflow::Reject)?;
            Slot::DateTime(
                PlainDateTime::try_new(
                    num("year")? as i32,
                    num("month")? as u8,
                    num("day")? as u8,
                    t.hour.unwrap_or_default(),
                    t.minute.unwrap_or_default(),
                    t.second.unwrap_or_default(),
                    t.millisecond.unwrap_or_default(),
                    t.microsecond.unwrap_or_default(),
                    t.nanosecond.unwrap_or_default(),
                    cal,
                )
                .js(ctx)?,
            )
        },
        "PlainYearMonth" => Slot::YearMonth(
            PlainYearMonth::new_with_overflow(
                num("year")? as i32,
                num("month")? as u8,
                Some(num("day")? as u8),
                cal,
                Overflow::Reject,
            )
            .js(ctx)?,
        ),
        "PlainMonthDay" => Slot::MonthDay(
            PlainMonthDay::new_with_overflow(
                num("month")? as u8,
                num("day")? as u8,
                cal,
                Overflow::Reject,
                Some(num("year")? as i32),
            )
            .js(ctx)?,
        ),
        _ => return Err(invalid(ctx)),
    })
}

pub(super) fn create(
    ctx: Ctx<'_>,
    kind: String,
    f: Object<'_>,
    opts: Object<'_>,
    constructor: bool,
) -> Result<Slot> {
    let overflow = if constructor {
        Overflow::Reject
    } else {
        option(&opts, "overflow")?.unwrap_or_default()
    };
    match kind.as_str() {
        "Duration" => return duration(&f).map(Slot::Duration),
        "PlainTime" => {
            return PlainTime::from_partial(time_fields(&f, overflow)?, Some(overflow))
                .js(&ctx)
                .map(Slot::Time)
        },
        _ if constructor => return construct(&ctx, &kind, &f),
        _ => {},
    }
    let calendar = calendar(&f)?;
    Ok(match kind.as_str() {
        "PlainDate" => Slot::Date(
            PlainDate::from_partial(
                PartialDate {
                    calendar_fields: date_fields(&f)?,
                    calendar,
                },
                Some(overflow),
            )
            .js(&ctx)?,
        ),
        "PlainDateTime" => Slot::DateTime(
            PlainDateTime::from_partial(
                PartialDateTime {
                    fields: DateTimeFields {
                        calendar_fields: date_fields(&f)?,
                        time: time_fields(&f, overflow)?,
                    },
                    calendar,
                },
                Some(overflow),
            )
            .js(&ctx)?,
        ),
        "PlainMonthDay" => Slot::MonthDay(
            calendar
                .month_day_from_fields(date_fields(&f)?, overflow)
                .js(&ctx)?,
        ),
        "PlainYearMonth" => Slot::YearMonth(
            calendar
                .year_month_from_fields(date_fields(&f)?.into(), overflow)
                .js(&ctx)?,
        ),
        "ZonedDateTime" => Slot::Zoned(
            ZonedDateTime::from_partial(
                PartialZonedDateTime {
                    fields: zoned_fields(&f, overflow)?,
                    timezone: Some(time_zone(&f)?),
                    calendar,
                },
                Some(overflow),
                option(&opts, "disambiguation")?,
                option(&opts, "offset")?,
            )
            .js(&ctx)?,
        ),
        _ => return Err(invalid(&ctx)),
    })
}

// Check syntax at the point the JS getter runs. Suitability in a particular
// month or zone depends on fields which have not necessarily been read yet.
pub(super) fn validate_field(ctx: Ctx<'_>, key: String, value: String) -> Result<()> {
    match key.as_str() {
        "monthCode" => MonthCode::try_from_utf8(value.as_bytes())
            .js(&ctx)
            .map(drop),
        "offset" => UtcOffset::from_utf8(value.as_bytes()).js(&ctx).map(drop),
        _ => Err(invalid(&ctx)),
    }
}

pub(super) fn parse<'js>(
    ctx: Ctx<'js>,
    kind: String,
    source: String,
    read_options: Function<'js>,
    options: Value<'js>,
) -> Result<Slot> {
    let s = source.as_bytes();
    // Syntax errors must win over option getters. For a zoned string resolve
    // gaps and overlaps only after parsing and reading the caller's options.
    if kind == "ZonedDateTime" {
        let parsed = ParsedZonedDateTime::from_utf8(s).js(&ctx)?;
        let opts: Object = read_options.call((kind, options))?;
        return ZonedDateTime::from_parsed(
            parsed,
            option(&opts, "disambiguation")?.unwrap_or(Disambiguation::Compatible),
            option(&opts, "offset")?.unwrap_or(OffsetDisambiguation::Reject),
        )
        .js(&ctx)
        .map(Slot::Zoned);
    }
    let result = match kind.as_str() {
        "PlainTime" => Slot::Time(PlainTime::from_utf8(s).js(&ctx)?),
        "PlainDate" => Slot::Date(PlainDate::from_utf8(s).js(&ctx)?),
        "PlainDateTime" => Slot::DateTime(PlainDateTime::from_utf8(s).js(&ctx)?),
        "PlainYearMonth" => Slot::YearMonth(PlainYearMonth::from_utf8(s).js(&ctx)?),
        "PlainMonthDay" => Slot::MonthDay(PlainMonthDay::from_utf8(s).js(&ctx)?),
        "Instant" => Slot::Instant(Instant::from_utf8(s).js(&ctx)?),
        "Duration" => Slot::Duration(Duration::from_utf8(s).js(&ctx)?),
        _ => return Err(Exception::throw_type(&ctx, "Invalid Temporal type")),
    };
    read_options.call::<_, ()>((kind, options))?;
    Ok(result)
}

pub(super) fn with(
    ctx: Ctx<'_>,
    object: Handle<'_>,
    f: Object<'_>,
    opts: Object<'_>,
) -> Result<Slot> {
    let overflow = option(&opts, "overflow")?.unwrap_or_default();
    Ok(match &object.borrow().inner {
        Slot::Date(d) => Slot::Date(d.with(date_fields(&f)?, Some(overflow)).js(&ctx)?),
        Slot::Time(t) => Slot::Time(
            t.with(time_fields(&f, overflow)?, Some(overflow))
                .js(&ctx)?,
        ),
        Slot::DateTime(d) => Slot::DateTime(
            d.with(
                DateTimeFields {
                    calendar_fields: date_fields(&f)?,
                    time: time_fields(&f, overflow)?,
                },
                Some(overflow),
            )
            .js(&ctx)?,
        ),
        Slot::MonthDay(d) => Slot::MonthDay(d.with(date_fields(&f)?, Some(overflow)).js(&ctx)?),
        Slot::YearMonth(d) => {
            Slot::YearMonth(d.with(date_fields(&f)?.into(), Some(overflow)).js(&ctx)?)
        },
        Slot::Zoned(d) => Slot::Zoned(
            d.with(
                zoned_fields(&f, overflow)?,
                option(&opts, "disambiguation")?,
                option(&opts, "offset")?,
                Some(overflow),
            )
            .js(&ctx)?,
        ),
        _ => return Err(invalid(&ctx)),
    })
}
