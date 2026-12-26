// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use icu_collator::{
    options::{AlternateHandling, CaseLevel, CollatorOptions, Strength},
    preferences::{CollationCaseFirst, CollationNumericOrdering},
    CollatorBorrowed, CollatorPreferences,
};
use rquickjs::{Ctx, Exception, Object, Result};

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct Collator {
    #[qjs(skip_trace)]
    inner: CollatorBorrowed<'static>,
}

#[rquickjs::methods]
impl Collator {
    /// Only receives validated values from the ECMA-402 constructor.
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'_>, locale: String, options: Object<'_>) -> Result<Self> {
        let locale = locale
            .parse::<icu_locale::Locale>()
            .map_err(|_| Exception::throw_range(&ctx, "Invalid collation locale"))?;
        let mut prefs = CollatorPreferences::from(locale);
        prefs.numeric_ordering = Some(if options.get::<_, bool>("numeric")? {
            CollationNumericOrdering::True
        } else {
            CollationNumericOrdering::False
        });
        prefs.case_first = Some(match options.get::<_, String>("caseFirst")?.as_str() {
            "upper" => CollationCaseFirst::Upper,
            "lower" => CollationCaseFirst::Lower,
            _ => CollationCaseFirst::False,
        });
        let mut config = CollatorOptions::default();
        config.strength = Some(match options.get::<_, String>("sensitivity")?.as_str() {
            "base" => Strength::Primary,
            "case" => {
                config.case_level = Some(CaseLevel::On);
                Strength::Primary
            },
            "accent" => Strength::Secondary,
            _ => Strength::Tertiary,
        });
        config.alternate_handling = Some(if options.get::<_, bool>("ignorePunctuation")? {
            AlternateHandling::Shifted
        } else {
            AlternateHandling::NonIgnorable
        });
        let inner = CollatorBorrowed::try_new(prefs, config)
            .map_err(|_| Exception::throw_range(&ctx, "Invalid collation options"))?;
        Ok(Self { inner })
    }

    pub fn compare(&self, a: String, b: String) -> i32 {
        self.inner.compare(&a, &b) as i32
    }
}
