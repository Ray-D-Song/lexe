// SPDX-License-Identifier: Apache-2.0
use crate::{
    fields::{calendar, date_fields, option, time_zone},
    invalid, Handle, JsResult, Slot,
};
use rquickjs::{Ctx, IntoJs, Object, Result, Value};
use temporal_rs::{
    options::{DifferenceSettings, RelativeTo, RoundingIncrement, RoundingOptions},
    PlainTime, TimeZone,
};

/// ECMA-402 anchors partial dates at noon, and times on 1970-01-01.
/// Plain values are interpreted in the formatter's zone, not the host zone.
pub(super) fn epoch(ctx: Ctx<'_>, object: Handle<'_>, id: String) -> Result<i64> {
    use temporal_rs::{options::Disambiguation, PlainDate};
    let zone = || TimeZone::try_from_identifier_str(&id).js(&ctx);
    let local = match &object.borrow().inner {
        Slot::Duration(_) => return Err(invalid(&ctx)),
        Slot::Instant(i) => return Ok(i.epoch_milliseconds()),
        Slot::Zoned(z) => return Ok(z.epoch_milliseconds()),
        Slot::MonthDay(d) => {
            return Ok(d
                .epoch_ns_for(zone()?)
                .js(&ctx)?
                .as_i128()
                .div_euclid(1_000_000) as i64)
        },
        Slot::YearMonth(d) => {
            return Ok(d
                .epoch_ns_for(zone()?)
                .js(&ctx)?
                .as_i128()
                .div_euclid(1_000_000) as i64)
        },
        Slot::DateTime(d) => d.clone(),
        Slot::Date(d) => d
            .to_plain_date_time(Some(PlainTime::try_new(12, 0, 0, 0, 0, 0).js(&ctx)?))
            .js(&ctx)?,
        Slot::Time(t) => PlainDate::try_new_iso(1970, 1, 1)
            .js(&ctx)?
            .to_plain_date_time(Some(*t))
            .js(&ctx)?,
    };
    Ok(local
        .to_zoned_date_time(zone()?, Disambiguation::Compatible)
        .js(&ctx)?
        .epoch_milliseconds())
}

fn relative_to(o: &Object<'_>) -> Result<Option<RelativeTo>> {
    let value: Value = o.get("relativeTo")?;
    if value.is_undefined() {
        return Ok(None);
    }
    if let Some(string) = value.as_string() {
        return RelativeTo::try_from_str(&string.to_string()?)
            .js(o.ctx())
            .map(Some);
    }
    let handle = Handle::from_value(&value)?;
    let relative = match &handle.borrow().inner {
        Slot::Date(date) => date.clone().into(),
        Slot::Zoned(zdt) => zdt.clone().into(),
        _ => return Err(invalid(o.ctx())),
    };
    Ok(Some(relative))
}

fn time(o: &Object<'_>) -> Result<Option<PlainTime>> {
    let Some(value) = o.get::<_, Option<Handle>>("plainTime")? else {
        return Ok(None);
    };
    let Slot::Time(time) = value.borrow().inner else {
        return Err(invalid(o.ctx()));
    };
    Ok(Some(time))
}

pub(super) fn convert<'js>(
    ctx: Ctx<'js>,
    object: Handle<'js>,
    method: String,
    args: Object<'js>,
) -> Result<Value<'js>> {
    use Slot::*;
    let value = match (&object.borrow().inner, method.as_str()) {
        (Duration(d), "negated") => Duration(d.negated()),
        (Duration(d), "abs") => Duration(d.abs()),
        (Instant(i), "toZonedDateTimeISO") => {
            Zoned(i.to_zoned_date_time_iso(time_zone(&args)?).js(&ctx)?)
        },
        (Date(d), "toPlainDateTime") => DateTime(d.to_plain_date_time(time(&args)?).js(&ctx)?),
        (Date(d), "toPlainYearMonth") => YearMonth(d.to_plain_year_month().js(&ctx)?),
        (Date(d), "toPlainMonthDay") => MonthDay(d.to_plain_month_day().js(&ctx)?),
        (Date(d), "toZonedDateTime") => Zoned(
            d.to_zoned_date_time(time_zone(&args)?, time(&args)?)
                .js(&ctx)?,
        ),
        (Date(d), "withCalendar") => Date(d.with_calendar(calendar(&args)?)),
        (MonthDay(d), "toPlainDate") => Date(d.to_plain_date(Some(date_fields(&args)?)).js(&ctx)?),
        (YearMonth(d), "toPlainDate") => Date(d.to_plain_date(Some(date_fields(&args)?)).js(&ctx)?),
        (DateTime(d), "toPlainDate") => Date(d.to_plain_date()),
        (DateTime(d), "toPlainTime") => Time(d.to_plain_time()),
        (DateTime(d), "withPlainTime") => DateTime(d.with_time(time(&args)?).js(&ctx)?),
        (DateTime(d), "withCalendar") => DateTime(d.with_calendar(calendar(&args)?)),
        (DateTime(d), "toZonedDateTime") => Zoned(
            d.to_zoned_date_time(
                time_zone(&args)?,
                option(&args, "disambiguation")?.unwrap_or_default(),
            )
            .js(&ctx)?,
        ),
        (Zoned(d), "toPlainDate") => Date(d.to_plain_date()),
        (Zoned(d), "toPlainTime") => Time(d.to_plain_time()),
        (Zoned(d), "toPlainDateTime") => DateTime(d.to_plain_date_time()),
        (Zoned(d), "toInstant") => Instant(d.to_instant()),
        (Zoned(d), "withPlainTime") => Zoned(d.with_plain_time(time(&args)?).js(&ctx)?),
        (Zoned(d), "withCalendar") => Zoned(d.with_calendar(calendar(&args)?)),
        (Zoned(d), "withTimeZone") => Zoned(d.with_timezone(time_zone(&args)?).js(&ctx)?),
        (Zoned(d), "startOfDay") => Zoned(d.start_of_day().js(&ctx)?),
        (Zoned(d), "getTimeZoneTransition") => {
            let direction = option(&args, "direction")?.ok_or_else(|| invalid(&ctx))?;
            match d.get_time_zone_transition(direction).js(&ctx)? {
                Some(zdt) => Zoned(zdt),
                None => return Ok(Value::new_null(ctx)),
            }
        },
        _ => return Err(invalid(&ctx)),
    };
    value.into_js(&ctx)
}

pub(super) fn compare(
    ctx: Ctx<'_>,
    left: Handle<'_>,
    right: Handle<'_>,
    equal: bool,
    opts: Object<'_>,
) -> Result<i32> {
    use Slot::*;
    let a = left.borrow();
    let b = right.borrow();
    if equal {
        let same = match (&a.inner, &b.inner) {
            (Date(a), Date(b)) => a == b,
            (DateTime(a), DateTime(b)) => a == b,
            (Time(a), Time(b)) => a == b,
            (MonthDay(a), MonthDay(b)) => a == b,
            (YearMonth(a), YearMonth(b)) => a == b,
            (Instant(a), Instant(b)) => a == b,
            (Zoned(a), Zoned(b)) => a.equals(b).js(&ctx)?,
            _ => return Err(invalid(&ctx)),
        };
        return Ok(i32::from(!same));
    }
    let order = match (&a.inner, &b.inner) {
        (Date(a), Date(b)) => a.compare_iso(b),
        (DateTime(a), DateTime(b)) => a.compare_iso(b),
        (Time(a), Time(b)) => a.cmp(b),
        (YearMonth(a), YearMonth(b)) => a.compare_iso(b),
        (Instant(a), Instant(b)) => a.cmp(b),
        (Zoned(a), Zoned(b)) => a.compare_instant(b),
        (Duration(a), Duration(b)) => a.compare(b, relative_to(&opts)?).js(&ctx)?,
        _ => return Err(invalid(&ctx)),
    };
    Ok(order as i32)
}

pub(super) fn add(
    ctx: Ctx<'_>,
    object: Handle<'_>,
    duration: Handle<'_>,
    subtract: bool,
    opts: Object<'_>,
) -> Result<Slot> {
    use Slot::*;
    let duration = duration.borrow();
    let Duration(amount) = &duration.inner else {
        return Err(invalid(&ctx));
    };
    let negated;
    let amount = if subtract {
        negated = amount.negated();
        &negated
    } else {
        amount
    };
    let overflow = option(&opts, "overflow")?;
    Ok(match &object.borrow().inner {
        Date(d) => Date(d.add(amount, overflow).js(&ctx)?),
        DateTime(d) => DateTime(d.add(amount, overflow).js(&ctx)?),
        Time(t) => Time(t.add(amount).js(&ctx)?),
        YearMonth(y) => {
            // The pinned Temporal revision balances days and time into a date.
            // Negative durations count from the end of the calendar month.
            let day = if amount.sign() == temporal_rs::Sign::Negative {
                y.days_in_month()
            } else {
                1
            };
            let fields = temporal_rs::fields::CalendarFields::new().with_day(day as u8);
            let base = y.to_plain_date(Some(fields)).js(&ctx)?;
            YearMonth(
                base.add(amount, overflow)
                    .js(&ctx)?
                    .to_plain_year_month()
                    .js(&ctx)?,
            )
        },
        Instant(i) => Instant(i.add(amount).js(&ctx)?),
        Zoned(z) => Zoned(z.add(amount, overflow).js(&ctx)?),
        Duration(d) => Duration(d.add(amount).js(&ctx)?),
        _ => return Err(invalid(&ctx)),
    })
}

fn increment(o: &Object<'_>) -> Result<Option<RoundingIncrement>> {
    o.get::<_, Option<u32>>("roundingIncrement")?
        .map(|n| RoundingIncrement::try_new(n).js(o.ctx()))
        .transpose()
}

pub(super) fn difference(
    ctx: Ctx<'_>,
    object: Handle<'_>,
    other: Handle<'_>,
    since: bool,
    opts: Object<'_>,
) -> Result<Slot> {
    use Slot::*;
    let mut settings = DifferenceSettings::default();
    settings.largest_unit = option(&opts, "largestUnit")?;
    settings.smallest_unit = option(&opts, "smallestUnit")?;
    settings.rounding_mode = option(&opts, "roundingMode")?;
    settings.increment = increment(&opts)?;
    macro_rules! difference {
        ($a:expr,$b:expr) => {
            if since {
                $a.since($b, settings)
            } else {
                $a.until($b, settings)
            }
        };
    }
    let duration = match (&object.borrow().inner, &other.borrow().inner) {
        (Date(a), Date(b)) => difference!(a, b),
        (DateTime(a), DateTime(b)) => difference!(a, b),
        (Time(a), Time(b)) => difference!(a, b),
        (YearMonth(a), YearMonth(b)) => difference!(a, b),
        (Instant(a), Instant(b)) => difference!(a, b),
        (Zoned(a), Zoned(b)) => difference!(a, b),
        _ => return Err(invalid(&ctx)),
    };
    duration.js(&ctx).map(Duration)
}

pub(super) fn round(ctx: Ctx<'_>, object: Handle<'_>, opts: Object<'_>) -> Result<Slot> {
    use Slot::*;
    let mut settings = RoundingOptions::default();
    settings.largest_unit = option(&opts, "largestUnit")?;
    settings.smallest_unit = option(&opts, "smallestUnit")?;
    settings.rounding_mode = option(&opts, "roundingMode")?;
    settings.increment = increment(&opts)?;
    Ok(match &object.borrow().inner {
        Time(t) => Time(t.round(settings).js(&ctx)?),
        DateTime(d) => DateTime(d.round(settings).js(&ctx)?),
        Instant(i) => Instant(i.round(settings).js(&ctx)?),
        Zoned(z) => Zoned(z.round(settings).js(&ctx)?),
        Duration(d) => Duration(d.round(settings, relative_to(&opts)?).js(&ctx)?),
        _ => return Err(invalid(&ctx)),
    })
}

pub(super) fn total(ctx: Ctx<'_>, object: Handle<'_>, opts: Object<'_>) -> Result<f64> {
    let obj = object.borrow();
    let Slot::Duration(d) = &obj.inner else {
        return Err(invalid(&ctx));
    };
    let unit = option(&opts, "unit")?.ok_or_else(|| invalid(&ctx))?;
    Ok(d.total(unit, relative_to(&opts)?).js(&ctx)?.as_inner())
}
