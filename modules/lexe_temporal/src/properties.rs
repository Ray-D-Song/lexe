// SPDX-License-Identifier: Apache-2.0
use rquickjs::{Ctx, IntoJs, Result, Value};
use temporal_rs::Temporal;

use crate::{invalid, Handle, JsResult, Slot};

pub(super) fn system_zone(ctx: Ctx<'_>) -> Result<String> {
    // Match the runtime's TZ override before asking the platform for the zone.
    if let Ok(name) = std::env::var("TZ") {
        if let Ok(zone) =
            temporal_rs::TimeZone::try_from_identifier_str(name.trim_start_matches(':'))
        {
            return zone.identifier().js(&ctx);
        }
    }
    Temporal::local_now()
        .time_zone()
        .js(&ctx)?
        .identifier()
        .js(&ctx)
}

pub(super) fn now(ctx: Ctx<'_>) -> Result<Slot> {
    Ok(Slot::Instant(Temporal::local_now().instant().js(&ctx)?))
}

fn era<'a>(
    cal: &str,
    year: i32,
    code: Option<&'a str>,
    number: Option<i32>,
) -> Option<(&'a str, i32)> {
    let (name, inverse) = match cal {
        "gregory" => ("gregory", "gregory-inverse"),
        "roc" => ("roc", "roc-inverse"),
        "coptic" => ("coptic", "coptic-inverse"),
        "ethiopic" => return Some((if year > 0 { "ethiopic" } else { "ethioaa" }, number?)),
        "japanese" if !matches!(code, Some("ce" | "bce")) => return Some((code?, number?)),
        "japanese" => ("japanese", "japanese-inverse"),
        _ => return None,
    };
    Some(if year > 0 {
        (name, year)
    } else {
        (inverse, 1 - year)
    })
}

// Gregorian weeks start on Monday and week one contains January 1.
// ISO weeks instead use the year's first Thursday.
fn gregorian_week(year: i32, ordinal: i32, weekday: i32, days: i32) -> (i32, i32) {
    let monday = ordinal - weekday + 1;
    if monday + 6 > days {
        (year + 1, 1)
    } else {
        (year, (monday + 5) / 7 + 1)
    }
}

pub(super) fn get<'js>(ctx: Ctx<'js>, object: Handle<'js>, field: String) -> Result<Value<'js>> {
    let key = field.as_str();
    macro_rules! month_fields {
        ($date:expr) => {
            match key {
                "calendarId" => $date.calendar().identifier().into_js(&ctx),
                "year" => $date.year().into_js(&ctx),
                "month" => $date.month().into_js(&ctx),
                "monthCode" => $date.month_code().as_str().into_js(&ctx),
                "era" | "eraYear" => {
                    let code = $date.era();
                    let value = era(
                        $date.calendar().identifier(),
                        $date.year(),
                        code.as_ref().map(|s| s.as_str()),
                        $date.era_year(),
                    );
                    if key == "era" {
                        value.map(|p| p.0).into_js(&ctx)
                    } else {
                        value.map(|p| p.1).into_js(&ctx)
                    }
                },
                "daysInYear" => $date.days_in_year().into_js(&ctx),
                "daysInMonth" => $date.days_in_month().into_js(&ctx),
                "monthsInYear" => $date.months_in_year().into_js(&ctx),
                "inLeapYear" => $date.in_leap_year().into_js(&ctx),
                _ => Err(invalid(&ctx)),
            }
        };
    }
    macro_rules! date_fields {
        ($date:expr) => {
            match key {
                "day" => $date.day().into_js(&ctx),
                "dayOfYear" => $date.day_of_year().into_js(&ctx),
                "dayOfWeek" => $date.day_of_week().into_js(&ctx),
                "weekOfYear" | "yearOfWeek" if $date.calendar().identifier() == "gregory" => {
                    let (y, w) = gregorian_week(
                        $date.year(),
                        i32::from($date.day_of_year()),
                        i32::from($date.day_of_week()),
                        i32::from($date.days_in_year()),
                    );
                    (if key == "weekOfYear" { w } else { y }).into_js(&ctx)
                },
                "weekOfYear" => $date.week_of_year().into_js(&ctx),
                "yearOfWeek" => $date.year_of_week().into_js(&ctx),
                "daysInWeek" => $date.days_in_week().into_js(&ctx),
                _ => month_fields!($date),
            }
        };
    }
    macro_rules! time_fields {
        ($time:expr, $other:expr) => {
            match key {
                "hour" => $time.hour().into_js(&ctx),
                "minute" => $time.minute().into_js(&ctx),
                "second" => $time.second().into_js(&ctx),
                "millisecond" => $time.millisecond().into_js(&ctx),
                "microsecond" => $time.microsecond().into_js(&ctx),
                "nanosecond" => $time.nanosecond().into_js(&ctx),
                _ => $other,
            }
        };
    }
    match &object.borrow().inner {
        Slot::Date(d) => date_fields!(d),
        Slot::YearMonth(y) => month_fields!(y),
        Slot::MonthDay(d) => match key {
            "calendarId" => d.calendar().identifier().into_js(&ctx),
            "monthCode" => d.month_code().as_str().into_js(&ctx),
            "day" => d.day().into_js(&ctx),
            _ => Err(invalid(&ctx)),
        },
        Slot::Time(t) => time_fields!(t, Err(invalid(&ctx))),
        Slot::DateTime(dt) => time_fields!(dt, date_fields!(dt)),
        Slot::Duration(d) => match key {
            "years" => d.years().into_js(&ctx),
            "months" => d.months().into_js(&ctx),
            "weeks" => d.weeks().into_js(&ctx),
            "days" => d.days().into_js(&ctx),
            "hours" => d.hours().into_js(&ctx),
            "minutes" => d.minutes().into_js(&ctx),
            "seconds" => d.seconds().into_js(&ctx),
            "milliseconds" => d.milliseconds().into_js(&ctx),
            "microseconds" => (d.microseconds() as f64).into_js(&ctx),
            "nanoseconds" => (d.nanoseconds() as f64).into_js(&ctx),
            "sign" => (d.sign() as i8).into_js(&ctx),
            "blank" => d.is_zero().into_js(&ctx),
            _ => Err(invalid(&ctx)),
        },
        Slot::Instant(i) => match key {
            "epochNanoseconds" => i.epoch_nanoseconds().as_i128().to_string().into_js(&ctx),
            "epochMilliseconds" => i.epoch_milliseconds().into_js(&ctx),
            _ => Err(invalid(&ctx)),
        },
        Slot::Zoned(z) => match key {
            "epochNanoseconds" => z.epoch_nanoseconds().as_i128().to_string().into_js(&ctx),
            "epochMilliseconds" => z.epoch_milliseconds().into_js(&ctx),
            "timeZoneId" => z.time_zone().identifier().js(&ctx)?.into_js(&ctx),
            "offsetNanoseconds" => z.offset_nanoseconds().into_js(&ctx),
            "offset" => z.offset().into_js(&ctx),
            "hoursInDay" => z.hours_in_day().js(&ctx)?.into_js(&ctx),
            _ => time_fields!(z, date_fields!(z)),
        },
    }
}
