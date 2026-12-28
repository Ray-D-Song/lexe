// SPDX-License-Identifier: Apache-2.0
//! Calendar conversion and timezone rules. JS handles TimeClip and the
//! observably ordered reads of the ECMA-402 options object.
use icu_calendar::{AnyCalendar, AnyCalendarKind, Date};
use jiff::{tz::TimeZone, Timestamp};
use rquickjs::{function::Opt, Ctx, Exception, Object, Result};

fn timestamp(millis: i64) -> Timestamp {
    // ECMA dates extend far beyond jiff's civil-year bounds. Before
    // recorded history use the earliest offset. Future Gregorian DST
    // rules repeat every 400 years.
    Timestamp::from_millisecond(millis).unwrap_or_else(|_| {
        if millis < 0 {
            Timestamp::MIN
        } else {
            const YEAR_2000: i64 = 946_684_800_000;
            const CYCLE: i64 = 146_097 * 86_400_000;
            Timestamp::from_millisecond(YEAR_2000 + (millis - YEAR_2000) % CYCLE)
                .unwrap_or(Timestamp::MAX)
        }
    })
}

struct DefaultZone(TimeZone);
unsafe impl<'js> rquickjs::JsLifetime<'js> for DefaultZone {
    type Changed<'to> = DefaultZone;
}

pub(super) fn change_time_zone(ctx: &Ctx<'_>, name: Option<&str>) {
    let zone = match name {
        Some(id) => TimeZone::get(id).unwrap_or(TimeZone::UTC),
        None => TimeZone::system(),
    };
    if ctx.store_userdata(DefaultZone(zone)).is_ok() {
        unsafe {
            let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
            rquickjs::qjs::JS_SetTimeZoneOffsetHandler(rt, Some(zone_offset));
        }
    }
}

/// The context is borrowed only for the duration of QuickJS's synchronous
/// Date operation. For a local wall time, use compatible DST disambiguation.
unsafe extern "C" fn zone_offset(
    raw: *mut rquickjs::qjs::JSContext,
    millis: i64,
    local: bool,
) -> i32 {
    let ctx = unsafe { Ctx::from_raw(std::ptr::NonNull::new_unchecked(raw)) };
    let Some(zone) = ctx.userdata::<DefaultZone>() else {
        return 0;
    };
    let instant = timestamp(millis);
    if local {
        let wall = TimeZone::UTC.to_datetime(instant);
        if let Ok(value) = zone.0.to_timestamp(wall) {
            return ((value.as_second() - instant.as_second()) / 60) as i32;
        }
    }
    -zone.0.to_offset(instant).seconds() / 60
}

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub(super) struct DateZone {
    #[qjs(skip_trace)]
    zone: TimeZone,
}

#[rquickjs::methods]
impl DateZone {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'_>, name: Opt<String>) -> Result<Self> {
        let zone = match name.0 {
            Some(name) => TimeZone::get(&name)
                .map_err(|_| Exception::throw_range(&ctx, "Invalid time zone"))?,
            None => ctx
                .userdata::<DefaultZone>()
                .map(|z| z.0.clone())
                .unwrap_or_else(TimeZone::system),
        };
        Ok(Self { zone })
    }

    pub fn name(&self) -> String {
        self.zone.iana_name().unwrap_or("UTC").to_owned()
    }

    pub fn at<'js>(&self, ctx: Ctx<'js>, millis: i64) -> Result<Object<'js>> {
        let instant = timestamp(millis);
        let offset = self.zone.to_offset_info(instant);
        let result = Object::new(ctx)?;
        result.set("offset", offset.offset().seconds())?;
        result.set("abbreviation", offset.abbreviation())?;
        result.set("daylight", offset.dst().is_dst())?;
        Ok(result)
    }
}

pub(super) fn convert<'js>(
    ctx: Ctx<'js>,
    calendar: String,
    year: i32,
    month: u8,
    day: u8,
) -> Result<Object<'js>> {
    let locale = format!("und-u-ca-{calendar}")
        .parse::<icu_locale::Locale>()
        .map_err(|_| Exception::throw_range(&ctx, "Invalid calendar"))?;
    // "islamic" and "islamic-rgsa" are observational. The locale
    // default in ICU4X for an unspecified Hijri algorithm is civil.
    let kind = if calendar == "islamic" {
        AnyCalendarKind::HijriSimulatedMecca
    } else {
        AnyCalendarKind::new(locale.into())
    };
    let calendar = AnyCalendar::new(kind);
    let iso = Date::try_new_iso(year, month, day)
        .map_err(|_| Exception::throw_range(&ctx, "Invalid date"))?;
    macro_rules! parts {
        ($calendar:expr) => {{
            let date = Date::new_from_iso(iso, $calendar);
            (date.year(), date.month(), date.day_of_month().0)
        }};
    }
    #[cfg(feature = "lexe_temporal")]
    let (info, month, day) = {
        use icu_calendar::cal::{east_asian_traditional::EastAsianTraditional, Hijri};
        use lexe_temporal::calendar_rules::{EastAsian, Observational};
        match kind {
            AnyCalendarKind::Chinese => parts!(EastAsianTraditional(EastAsian::Chinese)),
            AnyCalendarKind::Dangi => parts!(EastAsianTraditional(EastAsian::Korean)),
            AnyCalendarKind::HijriSimulatedMecca => parts!(Hijri(Observational)),
            _ => parts!(calendar),
        }
    };
    #[cfg(not(feature = "lexe_temporal"))]
    let (info, month, day) = parts!(calendar);
    let result = Object::new(ctx)?;
    // The Hijri calendars use a signed year with AH. Coptic uses two
    // eras numbered forwards and backwards on either side of year 1.
    let year = match kind {
        AnyCalendarKind::HijriSimulatedMecca
        | AnyCalendarKind::HijriTabularTypeIIFriday
        | AnyCalendarKind::HijriTabularTypeIIThursday
        | AnyCalendarKind::HijriUmmAlQura => info.extended_year(),
        AnyCalendarKind::Coptic if info.extended_year() <= 0 => 1 - info.extended_year(),
        _ => info.era_year_or_related_iso(),
    };
    result.set("year", year)?;
    result.set("extendedYear", info.extended_year())?;
    if let Some(era) = info.era() {
        result.set("era", era.era.as_str())?;
    }
    if let Some(cycle) = info.cyclic() {
        result.set("cycle", cycle.year)?;
    }
    result.set("month", month.month_number())?;
    result.set("leapMonth", month.is_leap())?;
    result.set("day", day)?;
    Ok(result)
}
