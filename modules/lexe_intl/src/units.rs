// English CLDR display patterns, checked against the Node 24.3 ICU data.
// Each pair contains the singular and plural suffix, including any space.
// The same list drives supportedValuesOf("unit") and identifier validation.
#[rustfmt::skip]
pub(super) const UNITS: &[(&str, [&str; 6])] = &[
    ("acre", [" acre", " acres", " ac", " ac", "ac", "ac"]),
    ("bit", [" bit", " bits", " bit", " bit", "bit", "bit"]),
    ("byte", [" byte", " bytes", " byte", " byte", "B", "B"]),
    ("celsius", [" degree Celsius", " degrees Celsius", "°C", "°C", "°C", "°C"]),
    ("centimeter", [" centimeter", " centimeters", " cm", " cm", "cm", "cm"]),
    ("day", [" day", " days", " day", " days", "d", "d"]),
    ("degree", [" degree", " degrees", " deg", " deg", "°", "°"]),
    ("fahrenheit", [" degree Fahrenheit", " degrees Fahrenheit", "°F", "°F", "°", "°"]),
    ("fluid-ounce", [" fluid ounce", " fluid ounces", " fl oz", " fl oz", "fl oz", "fl oz"]),
    ("foot", [" foot", " feet", " ft", " ft", "′", "′"]),
    ("gallon", [" gallon", " gallons", " gal", " gal", "gal", "gal"]),
    ("gigabit", [" gigabit", " gigabits", " Gb", " Gb", "Gb", "Gb"]),
    ("gigabyte", [" gigabyte", " gigabytes", " GB", " GB", "GB", "GB"]),
    ("gram", [" gram", " grams", " g", " g", "g", "g"]),
    ("hectare", [" hectare", " hectares", " ha", " ha", "ha", "ha"]),
    ("hour", [" hour", " hours", " hr", " hr", "h", "h"]),
    ("inch", [" inch", " inches", " in", " in", "″", "″"]),
    ("kilobit", [" kilobit", " kilobits", " kb", " kb", "kb", "kb"]),
    ("kilobyte", [" kilobyte", " kilobytes", " kB", " kB", "kB", "kB"]),
    ("kilogram", [" kilogram", " kilograms", " kg", " kg", "kg", "kg"]),
    ("kilometer", [" kilometer", " kilometers", " km", " km", "km", "km"]),
    ("liter", [" liter", " liters", " L", " L", "L", "L"]),
    ("megabit", [" megabit", " megabits", " Mb", " Mb", "Mb", "Mb"]),
    ("megabyte", [" megabyte", " megabytes", " MB", " MB", "MB", "MB"]),
    ("meter", [" meter", " meters", " m", " m", "m", "m"]),
    ("microsecond", [" microsecond", " microseconds", " μs", " μs", "μs", "μs"]),
    ("mile", [" mile", " miles", " mi", " mi", "mi", "mi"]),
    ("mile-scandinavian", [" mile-scandinavian", " miles-scandinavian", " smi", " smi", "smi", "smi"]),
    ("milliliter", [" milliliter", " milliliters", " mL", " mL", "mL", "mL"]),
    ("millimeter", [" millimeter", " millimeters", " mm", " mm", "mm", "mm"]),
    ("millisecond", [" millisecond", " milliseconds", " ms", " ms", "ms", "ms"]),
    ("minute", [" minute", " minutes", " min", " min", "m", "m"]),
    ("month", [" month", " months", " mth", " mths", "m", "m"]),
    ("nanosecond", [" nanosecond", " nanoseconds", " ns", " ns", "ns", "ns"]),
    ("ounce", [" ounce", " ounces", " oz", " oz", "oz", "oz"]),
    ("percent", [" percent", " percent", "%", "%", "%", "%"]),
    ("petabyte", [" petabyte", " petabytes", " PB", " PB", "PB", "PB"]),
    ("pound", [" pound", " pounds", " lb", " lb", "#", "#"]),
    ("second", [" second", " seconds", " sec", " sec", "s", "s"]),
    ("stone", [" stone", " stones", " st", " st", "st", "st"]),
    ("terabit", [" terabit", " terabits", " Tb", " Tb", "Tb", "Tb"]),
    ("terabyte", [" terabyte", " terabytes", " TB", " TB", "TB", "TB"]),
    ("week", [" week", " weeks", " wk", " wks", "w", "w"]),
    ("yard", [" yard", " yards", " yd", " yd", "yd", "yd"]),
    ("year", [" year", " years", " yr", " yrs", "y", "y"]),
];

fn simple(unit: &str) -> Option<&'static [&'static str; 6]> {
    UNITS
        .binary_search_by_key(&unit, |(name, _)| *name)
        .ok()
        .map(|i| &UNITS[i].1)
}

pub(super) fn valid(unit: &str) -> bool {
    match unit.split_once("-per-") {
        Some((num, den)) => simple(num).is_some() && simple(den).is_some(),
        None => simple(unit).is_some(),
    }
}

pub(super) fn suffix(unit: &str, display: &str, singular: bool) -> String {
    let width = match display {
        "long" => 0,
        "narrow" => 4,
        _ => 2,
    };
    let index = width + usize::from(!singular);
    let Some((num, den)) = unit.split_once("-per-") else {
        return simple(unit).expect("validated unit")[index].to_owned();
    };
    let numerator = simple(num).expect("validated numerator")[index];
    let denominator = simple(den).expect("validated denominator");
    if width == 0 {
        return format!("{numerator} per{}", denominator[0]);
    }
    if unit == "mile-per-hour" {
        return if width == 4 { "mph" } else { " mph" }.to_owned();
    }
    let per = match den {
        "hour" => "h",
        "second" => "s",
        _ => denominator[width].trim_start(),
    };
    format!("{numerator}/{per}")
}
