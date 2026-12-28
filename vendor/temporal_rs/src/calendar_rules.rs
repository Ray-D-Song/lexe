// SPDX-License-Identifier: Apache-2.0
//! Rules for calendar variants present in the 2025 ECMA-402 baseline.
//! The same ICU4X rules are used for construction, arithmetic and formatting.
use calendrical_calculations::{
    chinese_based::{
        self, Chinese, ChineseBased, Dangi, YearBounds, WELL_BEHAVED_ASTRONOMICAL_RANGE,
    },
    gregorian::fixed_from_gregorian,
    islamic::{
        fixed_from_observational_islamic, fixed_from_saudi_islamic,
        observational_islamic_from_fixed, CAIRO,
    },
};
use icu_calendar::{
    cal::{
        east_asian_traditional::{self as east, EastAsianTraditionalYearData},
        hijri::{self, HijriYearData},
        scaffold::UnstableSealed,
        ChineseTraditional, Hijri, KoreanTraditional,
    },
    error::EcmaReferenceYearError,
};

// A single operation can ask for the same year's data dozens of times.
// Bound the memory per runtime thread, independently of the input range.
macro_rules! cached_year {
    ($key:expr, $value:ty, $build:expr) => {{
        #[cfg(feature="std")]
        {
            use core::cell::Cell;
            std::thread_local! {
                static YEARS: [Cell<Option<(i32, $value)>>; 8] = const { [const { Cell::new(None) }; 8] };
            }
            YEARS.with(|years| {
                let index = $key as usize % years.len();
                if let Some((key, value)) = years[index].get() {
                    if key == $key {
                        return value;
                    }
                }
                let value = $build;
                years[index].set(Some(($key, value)));
                value
            })
        }
        #[cfg(not(feature="std"))]
        { $build }
    }};
}

/// Astronomical rules used before the modern Chinese and Korean tables.
#[derive(Clone, Copy, Debug)]
pub enum EastAsian {
    /// Traditional Chinese calendar.
    Chinese,
    /// Dangi calendar.
    Korean,
}

impl UnstableSealed for EastAsian {}

// A PlainMonthDay has no year. For each leap month M01L..M12L the columns
// store the latest related ISO year with days 1-29 and with day 30 respectively,
// before the 1972-12-31 cutoff. Generate with the same visibility rules as the
// date above, since ICU's historical tables can select a different leap month.
// Some matches are millennia apart. Never do that search on the JS thread.
const CHINESE_LEAP_YEARS: [[i32; 2]; 12] = [
    [1651, 1461],
    [1947, 1765],
    [1966, 1955],
    [1963, 1944],
    [1971, 1952],
    [1960, 1941],
    [1968, 1938],
    [1957, 1718],
    [1832, -5738],
    [1870, -4098],
    [1642, -2173],
    [1403, -180],
];
const KOREAN_LEAP_YEARS: [[i32; 2]; 12] = [
    [1651, 1461],
    [1947, 1765],
    [1966, 1955],
    [1963, 1944],
    [1971, 1952],
    [1960, 1941],
    [1968, 1938],
    [1957, 1718],
    [1832, -5738],
    [1870, -3946],
    [1851, -2173],
    [1889, -1182],
];

fn astronomical_year<C: ChineseBased>(year: i32) -> EastAsianTraditionalYearData {
    let bounds = YearBounds::compute::<C>(fixed_from_gregorian(year, 7, 1));
    let (lengths, leap) =
        chinese_based::month_structure_for_year::<C>(bounds.new_year, bounds.next_new_year);
    EastAsianTraditionalYearData::new(year, bounds.new_year, lengths, leap)
}

impl east::Rules for EastAsian {
    fn year_data(&self, year: i32) -> EastAsianTraditionalYearData {
        // Use ICU's tables for the modern calendar and its arithmetic fallback
        // outside the interval in which the astronomical model is reliable.
        if year >= 1912
            || !WELL_BEHAVED_ASTRONOMICAL_RANGE.contains(&fixed_from_gregorian(year, 7, 1))
        {
            return match self {
                Self::Chinese => ChineseTraditional::new().0.year_data(year),
                Self::Korean => KoreanTraditional::new().0.year_data(year),
            };
        }
        match self {
            Self::Chinese => cached_year!(
                year,
                EastAsianTraditionalYearData,
                astronomical_year::<Chinese>(year)
            ),
            Self::Korean => cached_year!(
                year,
                EastAsianTraditionalYearData,
                astronomical_year::<Dangi>(year)
            ),
        }
    }

    fn ecma_reference_year(
        &self,
        month: (u8, bool),
        day: u8,
    ) -> Result<i32, EcmaReferenceYearError> {
        if let (number @ 1..=12, true) = month {
            let table = match self {
                Self::Chinese => CHINESE_LEAP_YEARS,
                Self::Korean => KOREAN_LEAP_YEARS,
            };
            return Ok(table[usize::from(number - 1)][usize::from(day > 29)]);
        }
        match self {
            Self::Chinese => ChineseTraditional::new().0.ecma_reference_year(month, day),
            Self::Korean => KoreanTraditional::new().0.ecma_reference_year(month, day),
        }
    }
}

/// The observational calendar uses Cairo, as in Calendrical Calculations.
/// The separately named Umm al-Qura calendar still uses its Saudi tables.
#[derive(Clone, Copy, Debug)]
pub struct Observational;

impl UnstableSealed for Observational {}

fn observed_year(year: i32) -> Option<HijriYearData> {
    let start = fixed_from_observational_islamic(year, 1, 1, CAIRO);
    let mut previous = start;
    let mut lengths = [false; 12];
    for (i, long) in lengths.iter_mut().enumerate() {
        let next = fixed_from_observational_islamic(year, i as u8 + 2, 1, CAIRO);
        *long = match next - previous {
            29 => false,
            30 => true,
            _ => return None,
        };
        previous = next;
    }
    HijriYearData::try_new(year, start, lengths)
}

impl hijri::Rules for Observational {
    fn year_data(&self, year: i32) -> HijriYearData {
        cached_year!(year, HijriYearData, {
            if WELL_BEHAVED_ASTRONOMICAL_RANGE.contains(&fixed_from_gregorian(
                year.saturating_add(622),
                1,
                1,
            )) {
                observed_year(year)
                    .unwrap_or_else(|| Hijri::new_simulated_mecca().0.year_data(year))
            } else {
                Hijri::new_tabular(
                    hijri::TabularAlgorithmLeapYears::TypeII,
                    hijri::TabularAlgorithmEpoch::Friday,
                )
                .0
                .year_data(year)
            }
        })
    }

    fn ecma_reference_year(
        &self,
        month: (u8, bool),
        day: u8,
    ) -> Result<i32, EcmaReferenceYearError> {
        let (1..=12, false) = month else {
            return Err(EcmaReferenceYearError::MonthCodeNotInCalendar);
        };
        // Latest occurrence of the requested month/day on or before the
        // ISO reference date, searching at most a full lunar cycle.
        let last = fixed_from_gregorian(1972, 12, 31);
        let (year, _, _) = observational_islamic_from_fixed(last, CAIRO);
        let target = day.clamp(1, 30);
        for year in (year - 29..=year).rev() {
            let start = fixed_from_observational_islamic(year, month.0, 1, CAIRO);
            let next = fixed_from_observational_islamic(year, month.0 + 1, 1, CAIRO);
            if start + i64::from(target - 1) <= last && next - start >= i64::from(target) {
                return Ok(year);
            }
        }
        Err(EcmaReferenceYearError::MonthCodeNotInCalendar)
    }
}

/// Outside the published KACST tables an invalid lunar month must not
/// silently roll into the next month. Use consecutive new moons directly:
/// the convenience month-length routine asserts on impossible lengths.
pub(crate) fn valid_saudi_month(year: i32, month: u8) -> bool {
    if (1300..=1600).contains(&year)
        || !(1..=12).contains(&month)
        || !WELL_BEHAVED_ASTRONOMICAL_RANGE.contains(&fixed_from_gregorian(
            year.saturating_add(622),
            1,
            1,
        ))
    {
        return true;
    }
    let start = fixed_from_saudi_islamic(year, month, 1);
    let end = fixed_from_saudi_islamic(year, month + 1, 1);
    matches!(end - start, 29 | 30)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chinese_based::month_structure_for_year;

    fn table<C: ChineseBased>() -> [[i32; 2]; 12] {
        let cutoff = fixed_from_gregorian(1972, 12, 31);
        let mut years = [[None; 2]; 12];
        let mut year = 1972;
        while years.iter().flatten().any(Option::is_none) {
            let july = fixed_from_gregorian(year, 7, 1);
            assert!(WELL_BEHAVED_ASTRONOMICAL_RANGE.contains(&july));
            let bounds = YearBounds::compute::<C>(july);
            if bounds.is_leap() {
                let (lengths, leap) =
                    month_structure_for_year::<C>(bounds.new_year, bounds.next_new_year);
                if let Some(ordinal) = leap {
                    let index = usize::from(ordinal) - 1;
                    let start = bounds.new_year
                        + lengths[..index]
                            .iter()
                            .map(|&long| if long { 30i64 } else { 29 })
                            .sum::<i64>();
                    for extra in 0..=usize::from(lengths[index]) {
                        if start + 28 + extra as i64 <= cutoff {
                            years[index - 1][extra].get_or_insert(year);
                        }
                    }
                }
            }
            year -= 1;
        }
        years.map(|pair| pair.map(Option::unwrap))
    }

    #[test]
    fn leap_month_references_match_the_astronomical_cycle() {
        assert_eq!(table::<Chinese>(), CHINESE_LEAP_YEARS);
        assert_eq!(table::<Dangi>(), KOREAN_LEAP_YEARS);
    }
}
