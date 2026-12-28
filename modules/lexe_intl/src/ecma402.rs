// SPDX-License-Identifier: Apache-2.0
//! Shared ECMAScript option handling and JS-visible prototypes. Keep CLDR
//! tables out of the JS heap until an operation actually uses them.
use rquickjs::{prelude::Func, Ctx, Exception, Function, Object, Result, Value};

fn data<'js>(ctx: Ctx<'js>, table: String) -> Result<Value<'js>> {
    let Some((compressed, len)) = locale_data(&table) else {
        return Err(Exception::throw_internal(&ctx, "Unknown locale data table"));
    };
    let bytes = zstd::bulk::decompress(compressed, len)
        .map_err(|_| Exception::throw_internal(&ctx, "Could not decompress locale data"))?;
    ctx.json_parse(bytes)
}

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

fn language_id(ctx: Ctx<'_>, tag: String, maximize: bool) -> Result<String> {
    // UTS 35 also permits reserved five- to eight-letter language subtags,
    // which have no CLDR aliases or likely-subtag data.
    if tag.split('-').next().is_some_and(|part| part.len() > 3) {
        return Ok(tag.to_ascii_lowercase());
    }
    let mut locale = tag
        .parse::<icu_locale::Locale>()
        .map_err(|_| Exception::throw_range(&ctx, "Invalid language identifier"))?;
    if maximize {
        icu_locale::LocaleExpander::new_extended().maximize(&mut locale.id);
    } else {
        icu_locale::LocaleCanonicalizer::new_extended().canonicalize(&mut locale);
    }
    Ok(locale.id.to_string().to_ascii_lowercase())
}

fn change_case(value: String, language: String, upper: bool) -> String {
    let id = language
        .parse::<icu_locale::LanguageIdentifier>()
        .unwrap_or(icu_locale::LanguageIdentifier::UNKNOWN);
    let mapper = icu_casemap::CaseMapper::new();
    if upper {
        mapper.uppercase_to_string(&value, &id).into_owned()
    } else {
        mapper.lowercase_to_string(&value, &id).into_owned()
    }
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, native: Object<'js>) -> Result<()> {
    let install: Function = ctx.eval(concat!(
        "(function(native, loadTable, languageID, changeCase, convertCalendar) { 'use strict';\n",
        include_str!("ecma402/common.js"),
        include_str!("ecma402/locale.js"),
        include_str!("ecma402/services.js"),
        include_str!("ecma402/strings.js"),
        include_str!("ecma402/decimal.js"),
        include_str!("ecma402/numbers.js"),
        include_str!("ecma402/other.js"),
        include_str!("ecma402/duration.js"),
        include_str!("ecma402/dates.js"),
        "define(globalThis, 'Intl', { value: intl, writable: true, configurable: true });",
        "\nreturn [formatLocalDate, serviceConstructors];\n})",
    ))?;
    // The installer and its nested functions implement language intrinsics.
    unsafe { rquickjs::qjs::JS_MarkIntrinsic(ctx.as_raw().as_ptr(), install.as_raw()) };
    let result: rquickjs::Array = install.call((
        native,
        Func::from(data),
        Func::from(language_id),
        Func::from(change_case),
        Func::from(super::calendar::convert),
    ))?;
    let formatter: Function = result.get(0)?;
    let constructors: Object = result.get(1)?;
    // Retain the private formatter in the owning realm. It is called
    // only for valid dates, after the engine has rendered the GMT offset.
    unsafe {
        rquickjs::qjs::JS_SetIntrinsicConstructors(ctx.as_raw().as_ptr(), constructors.as_raw());
        rquickjs::qjs::JS_SetLocalDateFormatter(ctx.as_raw().as_ptr(), formatter.as_raw());
    }
    Ok(())
}
