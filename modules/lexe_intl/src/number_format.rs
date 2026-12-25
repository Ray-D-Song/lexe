// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use rquickjs::{
    atom::PredefinedAtom, function::Opt, Array, Coerced, Ctx, Exception, Object, Result, Value,
};

use crate::{locale::resolve_locale_arg, units};

#[derive(Clone)]
struct NumberFormatOptions {
    locale: String,
    style: String,
    unit: Option<String>,
    unit_display: String,
    currency: Option<String>,
    currency_display: String,
    notation: String,
    compact_display: String,
    minimum_integer_digits: usize,
    minimum_fraction_digits: usize,
    maximum_fraction_digits: usize,
    use_grouping: bool,
}

fn currency_symbol(code: &str, display: &str) -> String {
    if display == "code" {
        return code.to_string();
    }
    match code {
        "USD" => "$".to_string(),
        "EUR" => "€".to_string(),
        "GBP" => "£".to_string(),
        "JPY" | "CNY" => "¥".to_string(),
        "KRW" => "₩".to_string(),
        "INR" => "₹".to_string(),
        "CHF" => "CHF".to_string(),
        other => other.to_string(),
    }
}

fn group_integer_digits(int_digits: &str) -> String {
    if int_digits.len() <= 3 {
        return int_digits.to_string();
    }
    let mut out = String::with_capacity(int_digits.len() + int_digits.len() / 3);
    let rem = int_digits.len() % 3;
    let first = if rem == 0 { 3 } else { rem };
    out.push_str(&int_digits[..first]);
    for chunk in int_digits.as_bytes()[first..].chunks(3) {
        out.push(',');
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    out
}

fn format_number_body(
    val: f64,
    min_frac: usize,
    max_frac: usize,
    min_int: usize,
    grouping: bool,
) -> String {
    let formatted = format!("{val:.max_frac$}");
    let (int_part, frac_part) = match formatted.split_once('.') {
        Some((i, f)) => (i, f),
        None => (formatted.as_str(), ""),
    };

    let trimmed_frac = if frac_part.len() > min_frac {
        let mut keep = frac_part.len();
        while keep > min_frac && frac_part.as_bytes()[keep - 1] == b'0' {
            keep -= 1;
        }
        &frac_part[..keep]
    } else {
        frac_part
    };

    let padded_int = if int_part.len() < min_int {
        format!("{}{int_part}", "0".repeat(min_int - int_part.len()))
    } else {
        int_part.to_string()
    };

    let grouped_int = if grouping {
        group_integer_digits(&padded_int)
    } else {
        padded_int
    };

    if trimmed_frac.is_empty() {
        grouped_int
    } else {
        format!("{grouped_int}.{trimmed_frac}")
    }
}

fn compact_scale(abs_val: f64, long: bool) -> (f64, &'static str) {
    if abs_val >= 1e12 {
        (abs_val / 1e12, if long { " trillion" } else { "T" })
    } else if abs_val >= 1e9 {
        (abs_val / 1e9, if long { " billion" } else { "B" })
    } else if abs_val >= 1e6 {
        (abs_val / 1e6, if long { " million" } else { "M" })
    } else if abs_val >= 1e3 {
        (abs_val / 1e3, if long { " thousand" } else { "K" })
    } else {
        (abs_val, "")
    }
}

#[derive(Clone, rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct NumberFormat {
    #[qjs(skip_trace)]
    opts: NumberFormatOptions,
}

#[rquickjs::methods(rename_all = "camelCase")]
impl NumberFormat {
    #[qjs(constructor)]
    pub fn new<'js>(
        ctx: Ctx<'js>,
        locales: Opt<Value<'js>>,
        options: Opt<Object<'js>>,
    ) -> Result<Self> {
        let locale = resolve_locale_arg(&ctx, locales.0)?;
        let mut unit = None;
        let mut unit_display = "short".to_owned();
        let mut style = "decimal".to_string();
        let mut currency: Option<String> = None;
        let mut currency_display = "symbol".to_string();
        let mut notation = "standard".to_string();
        let mut compact_display = "short".to_string();
        let mut min_int = 1usize;
        let mut min_frac: Option<usize> = None;
        let mut max_frac: Option<usize> = None;
        let mut use_grouping = true;

        if let Some(obj) = options.into_inner() {
            let option = |key: &str| -> Result<Option<String>> {
                let value: Value = obj.get(key)?;
                if value.is_undefined() {
                    return Ok(None);
                }
                Ok(Some(value.get::<Coerced<String>>()?.0))
            };
            if let Some(s) = option("style")? {
                if !matches!(s.as_str(), "decimal" | "currency" | "percent" | "unit") {
                    return Err(Exception::throw_range(
                        &ctx,
                        "Invalid style for Intl.NumberFormat",
                    ));
                }
                style = s;
            }
            if let Ok(Some(c)) = obj.get::<_, Option<String>>("currency") {
                currency = Some(c.to_ascii_uppercase());
            }
            if let Ok(Some(cd)) = obj.get::<_, Option<String>>("currencyDisplay") {
                currency_display = cd;
            }
            if let Some(id) = option("unit")? {
                if !units::valid(&id) {
                    return Err(Exception::throw_range(
                        &ctx,
                        "Invalid unit for Intl.NumberFormat",
                    ));
                }
                if style == "unit" {
                    unit = Some(id);
                }
            }
            if let Some(display) = option("unitDisplay")? {
                if !matches!(display.as_str(), "short" | "narrow" | "long") {
                    return Err(Exception::throw_range(&ctx, "Invalid unitDisplay option"));
                }
                unit_display = display;
            }
            if let Ok(Some(n)) = obj.get::<_, Option<String>>("notation") {
                notation = n;
            }
            if let Ok(Some(cd)) = obj.get::<_, Option<String>>("compactDisplay") {
                compact_display = cd;
            }
            // Bound digit counts before allocating padding or formatting.
            let digits = |key: &str, min: u32, max: u32| -> Result<Option<usize>> {
                let value: Value = obj.get(key)?;
                if value.is_undefined() {
                    return Ok(None);
                }
                let n = value.get::<Coerced<f64>>()?.0;
                if !(f64::from(min)..=f64::from(max)).contains(&n) {
                    return Err(Exception::throw_range(
                        &ctx,
                        &format!("Invalid {key} option"),
                    ));
                }
                Ok(Some(n as usize))
            };
            min_int = digits("minimumIntegerDigits", 1, 21)?.unwrap_or(1);
            min_frac = digits("minimumFractionDigits", 0, 100)?;
            max_frac = digits("maximumFractionDigits", 0, 100)?;
            if let Ok(Some(v)) = obj.get::<_, Option<bool>>("useGrouping") {
                use_grouping = v;
            }
        }

        if style == "unit" && unit.is_none() {
            return Err(Exception::throw_type(
                &ctx,
                "Unit is required with unit style",
            ));
        }
        if style == "currency" && currency.is_none() {
            return Err(Exception::throw_type(
                &ctx,
                "Currency code is required with currency style",
            ));
        }

        let (default_min_f, default_max_f) = match (style.as_str(), notation.as_str()) {
            ("currency", _) => (2, 2),
            ("percent", _) => (0, 0),
            (_, "compact") => (0, 0),
            _ => (0, 3),
        };
        let max_f = max_frac.unwrap_or_else(|| {
            let m = min_frac.unwrap_or(default_min_f);
            default_max_f.max(m)
        });
        let min_f = min_frac.unwrap_or_else(|| default_min_f.min(max_f));
        if max_f < min_f {
            return Err(Exception::throw_range(
                &ctx,
                "maximumFractionDigits cannot be less than minimumFractionDigits",
            ));
        }

        Ok(Self {
            opts: NumberFormatOptions {
                locale,
                style,
                unit,
                unit_display,
                currency,
                currency_display,
                notation,
                compact_display,
                minimum_integer_digits: min_int,
                minimum_fraction_digits: min_f,
                maximum_fraction_digits: max_f,
                use_grouping,
            },
        })
    }

    pub fn format(&self, value: Opt<Value<'_>>) -> Result<String> {
        let (mut formatted, suffix) = self.render(value)?;
        formatted.push_str(&suffix);
        Ok(formatted)
    }

    #[qjs(skip)]
    fn render(&self, value: Opt<Value<'_>>) -> Result<(String, String)> {
        let num = match value.0 {
            Some(v) if !v.is_undefined() => {
                if let Some(n) = v.as_number() {
                    n
                } else if let Some(b) = v.as_bool() {
                    if b {
                        1.0
                    } else {
                        0.0
                    }
                } else if let Some(s) = v.as_string() {
                    s.to_string()?.trim().parse::<f64>().unwrap_or(f64::NAN)
                } else {
                    f64::NAN
                }
            },
            _ => f64::NAN,
        };

        let unit_suffix = |singular| {
            self.opts
                .unit
                .as_deref()
                .map(|unit| units::suffix(unit, &self.opts.unit_display, singular))
                .unwrap_or_default()
        };
        if num.is_nan() {
            return Ok(("NaN".to_string(), unit_suffix(false)));
        }
        let sign = if num.is_sign_negative() { "-" } else { "" };
        let mut mag = num.abs();
        if mag.is_infinite() {
            return Ok((format!("{sign}∞"), unit_suffix(false)));
        }

        if self.opts.style == "percent" {
            mag *= 100.0;
        }

        let (scaled, compact_suffix) = if self.opts.notation == "compact" {
            compact_scale(mag, self.opts.compact_display == "long")
        } else {
            (mag, "")
        };

        let body = format_number_body(
            scaled,
            self.opts.minimum_fraction_digits,
            self.opts.maximum_fraction_digits,
            self.opts.minimum_integer_digits,
            self.opts.use_grouping,
        );

        let result = match self.opts.style.as_str() {
            "currency" => {
                let code = self.opts.currency.as_deref().unwrap_or("USD");
                let sym = currency_symbol(code, &self.opts.currency_display);
                if sym.len() > 1 && sym.chars().all(|c| c.is_ascii_alphabetic()) {
                    format!("{sign}{sym}\u{00A0}{body}{compact_suffix}")
                } else {
                    format!("{sign}{sym}{body}{compact_suffix}")
                }
            },
            "percent" => format!("{sign}{body}{compact_suffix}%"),
            _ => format!("{sign}{body}{compact_suffix}"),
        };
        let singular = body.trim_start_matches('0') == "1";
        Ok((result, unit_suffix(singular)))
    }

    #[qjs(rename = "formatToParts")]
    pub fn format_to_parts<'js>(
        &self,
        ctx: Ctx<'js>,
        value: Opt<Value<'js>>,
    ) -> Result<Array<'js>> {
        let (formatted, unit) = self.render(value)?;
        let arr = Array::new(ctx.clone())?;
        let mut index = 0;
        let mut part = |kind: &str, text: &str| -> Result<()> {
            let obj = Object::new(ctx.clone())?;
            obj.set("type", kind)?;
            obj.set("value", text)?;
            arr.set(index, obj)?;
            index += 1;
            Ok(())
        };
        let mut number = formatted.as_str();
        if let Some(rest) = number.strip_prefix('-') {
            part("minusSign", "-")?;
            number = rest;
        }
        if let Some(code) = self
            .opts
            .currency
            .as_deref()
            .filter(|_| self.opts.style == "currency")
        {
            let symbol = currency_symbol(code, &self.opts.currency_display);
            if let Some(rest) = number.strip_prefix(&symbol) {
                part("currency", &symbol)?;
                number = rest;
            }
            if let Some(rest) = number.strip_prefix('\u{a0}') {
                part("literal", "\u{a0}")?;
                number = rest;
            }
        }
        let mut fraction = false;
        while !number.is_empty() {
            let digits = number.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 {
                part(
                    if fraction { "fraction" } else { "integer" },
                    &number[..digits],
                )?;
                number = &number[digits..];
            } else if let Some(rest) = number.strip_prefix(',') {
                part("group", ",")?;
                number = rest;
            } else if let Some(rest) = number.strip_prefix('.') {
                part("decimal", ".")?;
                fraction = true;
                number = rest;
            } else if let Some(rest) = number.strip_prefix(' ') {
                part("literal", " ")?;
                number = rest;
            } else {
                let kind = match number {
                    "NaN" => "nan",
                    "∞" => "infinity",
                    "%" => "percentSign",
                    _ => "compact",
                };
                part(kind, number)?;
                break;
            }
        }
        if !unit.is_empty() {
            if unit.starts_with(' ') {
                part("literal", " ")?;
            }
            part("unit", unit.trim_start())?;
        }
        Ok(arr)
    }

    #[qjs(rename = "resolvedOptions")]
    pub fn resolved_options<'js>(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let obj = Object::new(ctx)?;
        obj.set("locale", self.opts.locale.as_str())?;
        obj.set("numberingSystem", "latn")?;
        obj.set("style", self.opts.style.as_str())?;
        if let Some(unit) = &self.opts.unit {
            obj.set("unit", unit.as_str())?;
            obj.set("unitDisplay", self.opts.unit_display.as_str())?;
        }
        if let Some(ref c) = self.opts.currency {
            obj.set("currency", c.as_str())?;
            obj.set("currencyDisplay", self.opts.currency_display.as_str())?;
        }
        obj.set("minimumIntegerDigits", self.opts.minimum_integer_digits)?;
        obj.set("minimumFractionDigits", self.opts.minimum_fraction_digits)?;
        obj.set("maximumFractionDigits", self.opts.maximum_fraction_digits)?;
        obj.set("useGrouping", self.opts.use_grouping)?;
        obj.set("notation", self.opts.notation.as_str())?;
        Ok(obj)
    }

    #[qjs(get, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag(&self) -> &'static str {
        "Intl.NumberFormat"
    }
}
