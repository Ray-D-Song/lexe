// SPDX-License-Identifier: Apache-2.0
use crate::{fields::option, Handle, JsResult, Slot};
use rquickjs::{Ctx, Object, Result};
use temporal_rs::{options::ToStringRoundingOptions, parsers::Precision, TimeZone};

pub(super) fn format(ctx: Ctx<'_>, object: Handle<'_>, opts: Object<'_>) -> Result<String> {
    let rounding = ToStringRoundingOptions {
        precision: opts
            .get::<_, Option<u8>>("fractionalSecondDigits")?
            .map(Precision::Digit)
            .unwrap_or_default(),
        smallest_unit: option(&opts, "smallestUnit")?,
        rounding_mode: option(&opts, "roundingMode")?,
    };
    let calendar = option(&opts, "calendarName")?.unwrap_or_default();
    match &object.borrow().inner {
        Slot::Date(d) => Ok(d.to_ixdtf_string(calendar)),
        Slot::YearMonth(d) => Ok(d.to_ixdtf_string(calendar)),
        Slot::MonthDay(d) => Ok(d.to_ixdtf_string(calendar)),
        Slot::Time(t) => t.to_ixdtf_string(rounding).js(&ctx),
        Slot::DateTime(d) => d.to_ixdtf_string(rounding, calendar).js(&ctx),
        Slot::Duration(d) => d.as_temporal_string(rounding).js(&ctx),
        Slot::Instant(i) => {
            let tz = opts
                .get::<_, Option<String>>("timeZone")?
                .map(|s| TimeZone::try_from_identifier_str(&s).js(&ctx))
                .transpose()?;
            i.to_ixdtf_string(tz, rounding).js(&ctx)
        },
        Slot::Zoned(z) => z
            .to_ixdtf_string(
                option(&opts, "offset")?.unwrap_or_default(),
                option(&opts, "timeZoneName")?.unwrap_or_default(),
                calendar,
                rounding,
            )
            .js(&ctx),
    }
}
