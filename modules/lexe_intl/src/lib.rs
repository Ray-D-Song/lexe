// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! ECMAScript internationalization. The JS algorithms share the realm's
//! intrinsic objects and delegate Unicode and timezone operations to Rust.

mod calendar;
mod cldr_data;
mod collator;
mod date_time_format;
mod display_names;
mod duration_format;
mod ecma402;
mod list_format;
mod locale;
mod number_format;
mod pattern_formatter;
mod plural_rules;
mod relative_time_format;
mod segmenter;
mod units;

pub use collator::Collator;
pub use date_time_format::{
    format_date_in_timezone, parse_to_locale_string_options, DateTimeFormat, DateTimeFormatOptions,
    ToLocaleStringOptions,
};
pub use display_names::DisplayNames;
pub use duration_format::DurationFormat;
pub use list_format::ListFormat;
pub use locale::Locale;
pub use number_format::NumberFormat;
pub use plural_rules::PluralRules;
pub use relative_time_format::RelativeTimeFormat;
pub use segmenter::Segmenter;

// Native pattern helpers used by Rust embedders.
pub use cldr_data::{get_locale_data, DateFormats, LocaleData, TimeFormats};
pub use pattern_formatter::{combine_datetime, format_with_pattern};

use rquickjs::{Class, Ctx, Object, Result, Value};

/// Keep native helpers private to this realm's Intl implementation.
pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    let native = Object::new(ctx.clone())?;
    // Share private Temporal slots with ECMA-402, including in VM contexts.
    #[cfg(feature = "lexe_temporal")]
    native.set("temporal", lexe_temporal::install(ctx)?)?;
    if ctx
        .userdata::<lexe_utils::env_store::TimeZoneChange>()
        .is_none()
    {
        let _ = ctx.store_userdata(lexe_utils::env_store::TimeZoneChange(
            calendar::change_time_zone,
        ));
    }
    // The default locale is fixed at launch. POSIX locale names can also
    // carry an encoding or modifier that is not part of the language tag.
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
        .unwrap_or_default();
    native.set(
        "defaultLocale",
        locale
            .split(['.', '@'])
            .next()
            .unwrap_or("")
            .replace('_', "-"),
    )?;
    Class::<calendar::DateZone>::define(&native)?;
    Class::<Segmenter>::define(&native)?;
    Class::<Collator>::define(&native)?;
    Class::<DisplayNames>::define(&native)?;
    ecma402::install(ctx, native)
}

/// Parse optional locale argument from JavaScript
pub(crate) fn parse_locale_value(val: Option<Value<'_>>) -> Result<String> {
    if let Some(val) = val {
        if val.is_undefined() || val.is_null() {
            return Ok("en-US".to_string());
        }
        if let Some(s) = val.as_string() {
            return s.to_string();
        }
        if let Some(arr) = val.as_array() {
            if let Ok(first) = arr.get::<Value>(0) {
                if let Some(s) = first.as_string() {
                    return s.to_string();
                }
            }
        }
    }
    Ok("en-US".to_string())
}
