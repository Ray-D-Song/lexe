// SPDX-License-Identifier: Apache-2.0
//! JavaScript observes field reads, coercion and option order. Keep those
//! steps in the realm. Pass only normalized records to the calendar engine.
pub use temporal_rs::calendar_rules;
mod fields;
mod format;
mod operations;
mod properties;

use rquickjs::{
    class::Trace, function::Func, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Object,
    Result, Value,
};
use temporal_rs::{
    error::ErrorKind, Calendar, Duration, Instant, PlainDate, PlainDateTime, PlainMonthDay,
    PlainTime, PlainYearMonth, TemporalResult, TimeZone, ZonedDateTime,
};

// A single opaque class keeps brand checks independent of the prototype,
// constructor, realm and any user-defined Symbol.toStringTag.
#[derive(Clone, Trace, JsLifetime)]
#[rquickjs::class]
struct TemporalObject {
    #[qjs(skip_trace)]
    inner: Slot,
}

#[derive(Clone)]
enum Slot {
    Duration(Duration),
    Instant(Instant),
    Date(PlainDate),
    DateTime(PlainDateTime),
    MonthDay(PlainMonthDay),
    Time(PlainTime),
    YearMonth(PlainYearMonth),
    Zoned(ZonedDateTime),
}

type Handle<'js> = Class<'js, TemporalObject>;

impl Slot {
    fn kind(&self) -> &'static str {
        match self {
            Self::Duration(_) => "Duration",
            Self::Instant(_) => "Instant",
            Self::Date(_) => "PlainDate",
            Self::DateTime(_) => "PlainDateTime",
            Self::MonthDay(_) => "PlainMonthDay",
            Self::Time(_) => "PlainTime",
            Self::YearMonth(_) => "PlainYearMonth",
            Self::Zoned(_) => "ZonedDateTime",
        }
    }
}

impl<'js> IntoJs<'js> for Slot {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Class::instance(ctx.clone(), TemporalObject { inner: self })?.into_value())
    }
}

fn brand(value: Value<'_>) -> Option<&'static str> {
    let object = Handle::from_object(value.as_object()?)?;
    let kind = object.borrow().inner.kind();
    Some(kind)
}

fn copy(object: Handle<'_>) -> Slot {
    object.borrow().inner.clone()
}

trait JsResult<T> {
    fn js(self, ctx: &Ctx<'_>) -> Result<T>;
}

impl<T> JsResult<T> for TemporalResult<T> {
    fn js(self, ctx: &Ctx<'_>) -> Result<T> {
        self.map_err(|error| match error.kind() {
            ErrorKind::Type => Exception::throw_type(ctx, error.into_message()),
            _ => Exception::throw_range(ctx, error.into_message()),
        })
    }
}

fn invalid(ctx: &Ctx<'_>) -> rquickjs::Error {
    Exception::throw_range(ctx, "Invalid Temporal value")
}

fn calendar(ctx: Ctx<'_>, name: String, identifier: bool) -> Result<&'static str> {
    let cal = if identifier {
        Calendar::try_from_utf8(name.as_bytes())
    } else {
        name.parse()
    };
    Ok(cal.js(&ctx)?.identifier())
}

fn timezone(ctx: Ctx<'_>, name: String, identifier: bool) -> Result<String> {
    let zone = if identifier {
        TimeZone::try_from_identifier_str(&name)
    } else {
        TimeZone::try_from_str(&name)
    };
    zone.js(&ctx)?.identifier().js(&ctx)
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    install(ctx).map(drop)
}

/// The return value is a private bridge for the Intl intrinsic algorithms.
/// Do not expose it on the global object or on either namespace.
pub fn install<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let native = Object::new(ctx.clone())?;
    native.set("brand", Func::from(brand))?;
    native.set("copy", Func::from(copy))?;
    native.set("calendar", Func::from(calendar))?;
    native.set("timezone", Func::from(timezone))?;
    native.set("epoch", Func::from(operations::epoch))?;
    native.set("get", Func::from(properties::get))?;
    native.set("now", Func::from(properties::now))?;
    native.set("systemZone", Func::from(properties::system_zone))?;
    native.set("create", Func::from(fields::create))?;
    native.set("parse", Func::from(fields::parse))?;
    native.set("validateField", Func::from(fields::validate_field))?;
    native.set("with", Func::from(fields::with))?;
    native.set("convert", Func::from(operations::convert))?;
    native.set("compare", Func::from(operations::compare))?;
    native.set("add", Func::from(operations::add))?;
    native.set("difference", Func::from(operations::difference))?;
    native.set("round", Func::from(operations::round))?;
    native.set("total", Func::from(operations::total))?;
    native.set("format", Func::from(format::format))?;
    let install: Function = ctx.eval(include_str!("temporal.js"))?;
    // The installer and its nested functions implement language intrinsics.
    unsafe { rquickjs::qjs::JS_MarkIntrinsic(ctx.as_raw().as_ptr(), install.as_raw()) };
    install.call((native,))
}
