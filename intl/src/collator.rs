//! `Intl.Collator` over ICU4X's collator, `String.prototype.localeCompare` through it, and
//! `String.prototype.normalize` for an engine whose own is missing or partial.
//!
//! Collation data is the blob's: the root collation, each language's tailoring, and the NFD data
//! the collator decomposes with. A language CLDR tailors is available only when the blob holds its
//! tailoring; any other language the blob knows sorts by the root, which is its order.

use crate::data::IntlData;
use icu::collator::options::{
    AlternateHandling, CaseLevel, CollatorOptions, MaxVariable, Strength,
};
use icu::collator::preferences::CollationCaseFirst;
use icu::collator::provider::CollationMetadataV1;
use icu::collator::{Collator, CollatorPreferences};
use icu::normalizer::{ComposingNormalizer, DecomposingNormalizer};
use std::cell::{OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;

/// The locales CLDR gives a collation of their own (ICU4X 2.4's CollationMetadataV1, CLDR 48),
/// `und-Hans` and `und-Hant` standing for the Chinese scripts. A locale that falls back to none of
/// these sorts by the root collation.
#[rustfmt::skip]
const TAILORED: &[&str] = &[
    "af", "am", "ar", "as", "az", "be", "bg", "blo", "bn", "bo", "br", "bs", "bs-Cyrl", "ceb",
    "chr", "cs", "cy", "da", "dsb", "ee", "el", "en-US-posix", "eo", "es", "et", "fa", "fa-AF",
    "ff-Adlm", "fi", "fil", "fo", "fr-CA", "fy", "gl", "gu", "ha", "haw", "he", "hi", "hr", "hsb",
    "hu", "hy", "ig", "is", "ja", "ka", "kk", "kk-Arab", "kl", "km", "kn", "ko", "kok", "ku", "ky",
    "lkt", "ln", "lo", "lt", "lv", "mk", "ml", "mn", "mr", "mt", "my", "ne", "no", "nso", "om",
    "or", "pa", "pl", "ps", "ro", "ru", "se", "si", "sk", "sl", "smn", "sq", "sr", "sr-Latn", "sv",
    "ta", "te", "th", "tk", "tn", "to", "tr", "ug", "uk", "und-Hans", "und-Hant", "ur", "uz", "vi",
    "wo", "yi", "yo",
];

/// The `co` values ECMA-402 lets a locale take, as ICU4X names its tailorings; `standard` and
/// `search` are not among them.
#[rustfmt::skip]
const TYPES: &[&str] = &[
    "compat", "dict", "emoji", "eor", "phonebk", "phonetic", "pinyin", "searchjl", "stroke",
    "trad", "unihan", "zhuyin",
];

/// A collator's resolved slots, as the script holds them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Options {
    pub data_locale: String,
    /// `""` for the locale's default collation, `search` for `usage: "search"`.
    pub collation: String,
    pub numeric: bool,
    /// `upper`, `lower` or `false`.
    pub case_first: String,
    /// `base`, `accent`, `case` or `variant`.
    pub sensitivity: String,
    pub ignore_punctuation: bool,
}

#[derive(Default)]
pub(crate) struct Cache {
    /// One collator per resolved options, built when an Intl.Collator is: building one loads its
    /// tailoring. A collator's handle is its index. `None` when the blob cannot give one, which
    /// compares by code point.
    collators: RefCell<Vec<Option<Collator>>>,
    handles: RefCell<HashMap<Options, usize>>,
    /// The `co` values by data locale: each resolution asks, once per extension key.
    types: RefCell<HashMap<String, Vec<String>>>,
    /// The locale defaults (`kf`, alternate handling) by data locale and usage.
    defaults: RefCell<HashMap<(String, bool), Option<Defaults>>>,
    normalizers: OnceCell<Option<Normalizers>>,
    reported: OnceCell<()>,
}

#[derive(Clone, Copy)]
struct Defaults {
    case_first: CollationCaseFirst,
    shifted: bool,
}

struct Normalizers {
    nfc: ComposingNormalizer,
    nfkc: ComposingNormalizer,
    nfd: DecomposingNormalizer,
    nfkd: DecomposingNormalizer,
}

/// Collator's [[AvailableLocales]] test: the blob knows the locale, and holds its tailoring
/// when CLDR has one.
pub(crate) fn available(data: &IntlData, locale: &icu::locale::Locale) -> bool {
    let known = data.has_locale::<icu::plurals::provider::PluralsCardinalV1>(locale)
        || data.has_locale::<icu::decimal::provider::DecimalSymbolsV1>(locale);
    if !known {
        return false;
    }
    if !tailored(data, locale) {
        return true;
    }
    data.has_locale::<CollationMetadataV1>(locale)
}

/// Whether CLDR tailors the collation of `locale` or a locale it falls back to.
fn tailored(data: &IntlData, locale: &icu::locale::Locale) -> bool {
    if data
        .fallback_chain(locale)
        .iter()
        .any(|l| TAILORED.binary_search(&l.as_str()).is_ok())
    {
        return true;
    }
    // Chinese is tailored by script: `und-Hans` and `und-Hant`.
    let mut full = locale.clone();
    let _ = data.expander().maximize(&mut full.id);
    full.id.script.is_some_and(|script| {
        TAILORED
            .binary_search(&format!("und-{script}").as_str())
            .is_ok()
    })
}

/// The `co` values the blob holds for `locale`, after `""` for its default.
pub(crate) fn collation_types(cache: &Cache, data: &IntlData, locale: &str) -> Vec<String> {
    if let Some(found) = cache.types.borrow().get(locale) {
        return found.clone();
    }
    let found = find_collation_types(data, locale);
    cache
        .types
        .borrow_mut()
        .insert(locale.to_string(), found.clone());
    found
}

fn find_collation_types(data: &IntlData, locale: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let Ok(locale) = locale.parse::<icu::locale::Locale>() else {
        return out;
    };
    let id = icu_provider::DataLocale::from(&locale);
    for &kind in TYPES {
        let Ok(attributes) = icu_provider::DataMarkerAttributes::try_from_str(kind) else {
            continue;
        };
        let request = icu_provider::DataRequest {
            id: icu_provider::DataIdentifierBorrowed::for_marker_attributes_and_locale(
                attributes, &id,
            ),
            ..Default::default()
        };
        let found: Result<icu_provider::DataResponse<CollationMetadataV1>, _> =
            icu_provider::DataProvider::load(&data.provider(), request);
        if found.is_ok() {
            out.push(kind.to_string());
        }
    }
    out
}

/// The `kf` values for `locale`, its default first.
pub(crate) fn case_first_values(
    cache: &Cache,
    data: &IntlData,
    locale: &str,
    search: bool,
) -> Vec<String> {
    let first = match defaults(cache, data, locale, search).map(|d| d.case_first) {
        Some(CollationCaseFirst::Upper) => "upper",
        Some(CollationCaseFirst::Lower) => "lower",
        _ => "false",
    };
    let mut out = vec![first.to_string()];
    out.extend(
        ["false", "lower", "upper"]
            .into_iter()
            .filter(|v| *v != first)
            .map(String::from),
    );
    out
}

/// Whether `locale` ignores punctuation by default (Thai sorting, not searching).
pub(crate) fn ignores_punctuation(
    cache: &Cache,
    data: &IntlData,
    locale: &str,
    search: bool,
) -> bool {
    defaults(cache, data, locale, search).is_some_and(|d| d.shifted)
}

/// The defaults of the sort collation, or with `search` of the search collation (the sort
/// one's where the blob has no search data).
fn defaults(cache: &Cache, data: &IntlData, locale: &str, search: bool) -> Option<Defaults> {
    let key = (locale.to_string(), search);
    if let Some(found) = cache.defaults.borrow().get(&key) {
        return *found;
    }
    let base = locale.split("-x-").next().unwrap_or_default();
    let tag = if search {
        format!("{base}-u-co-search")
    } else {
        base.to_string()
    };
    let found = tag
        .parse::<icu::locale::Locale>()
        .ok()
        .and_then(|l| {
            Collator::try_new_unstable(
                &data.provider(),
                CollatorPreferences::from(&l),
                CollatorOptions::default(),
            )
            .ok()
        })
        .map(|collator| {
            let resolved = collator.as_borrowed().resolved_options();
            Defaults {
                case_first: resolved.case_first,
                shifted: resolved.alternate_handling == AlternateHandling::Shifted,
            }
        });
    cache.defaults.borrow_mut().insert(key, found);
    found
}

/// The handle of the collator for `options`, built on first use.
pub(crate) fn handle(cache: &Cache, data: &IntlData, options: Options) -> usize {
    if let Some(&found) = cache.handles.borrow().get(&options) {
        return found;
    }
    let made = make(data, &options)
        .inspect_err(|e| {
            if cache.reported.set(()).is_ok() {
                crate::report(&format!(
                    "rong_intl: the data blob has no collation data for {} ({e}); \
                     Intl.Collator and localeCompare compare by code point",
                    options.data_locale
                ));
            }
        })
        .ok();
    let mut collators = cache.collators.borrow_mut();
    collators.push(made);
    let found = collators.len() - 1;
    cache.handles.borrow_mut().insert(options, found);
    found
}

/// CompareStrings: the sign of `x` against `y` under the collator `handle` names.
pub(crate) fn compare(cache: &Cache, handle: usize, x: &str, y: &str) -> i32 {
    let collators = cache.collators.borrow();
    let ordering = match collators.get(handle) {
        Some(Some(collator)) => collator.as_borrowed().compare(x, y),
        // Code point order: UTF-8's byte order.
        _ => x.cmp(y),
    };
    match ordering {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

fn make(data: &IntlData, options: &Options) -> Result<Collator, String> {
    // Private use says nothing about collation, and a `-u-` extension cannot follow it.
    let base = options.data_locale.split("-x-").next().unwrap_or_default();
    let mut tag = format!("{base}-u");
    if !options.collation.is_empty() {
        tag.push_str("-co-");
        tag.push_str(&options.collation);
    }
    tag.push_str("-kf-");
    tag.push_str(&options.case_first);
    tag.push_str(if options.numeric {
        "-kn-true"
    } else {
        "-kn-false"
    });
    let locale: icu::locale::Locale = tag.parse().map_err(|e| format!("{tag}: {e}"))?;
    let mut icu_options = CollatorOptions::default();
    let (strength, case_level) = match options.sensitivity.as_str() {
        "base" => (Strength::Primary, CaseLevel::Off),
        "accent" => (Strength::Secondary, CaseLevel::Off),
        "case" => (Strength::Primary, CaseLevel::On),
        _ => (Strength::Tertiary, CaseLevel::Off),
    };
    icu_options.strength = Some(strength);
    icu_options.case_level = Some(case_level);
    if options.ignore_punctuation {
        icu_options.alternate_handling = Some(AlternateHandling::Shifted);
        icu_options.max_variable = Some(MaxVariable::Punctuation);
    } else {
        icu_options.alternate_handling = Some(AlternateHandling::NonIgnorable);
    }
    Collator::try_new_unstable(
        &data.provider(),
        CollatorPreferences::from(&locale),
        icu_options,
    )
    .map_err(|e| e.to_string())
}

/// `text` in normalization form `form` (`NFC`, `NFD`, `NFKC` or `NFKD`); `None` when the blob
/// lacks the normalizer data.
pub(crate) fn normalize(cache: &Cache, data: &IntlData, form: &str, text: &str) -> Option<String> {
    let normalizers = cache.normalizers.get_or_init(|| {
        let provider = data.provider();
        let made = (|| {
            Ok::<_, icu_provider::DataError>(Normalizers {
                nfc: ComposingNormalizer::try_new_nfc_unstable(&provider)?,
                nfkc: ComposingNormalizer::try_new_nfkc_unstable(&provider)?,
                nfd: DecomposingNormalizer::try_new_nfd_unstable(&provider)?,
                nfkd: DecomposingNormalizer::try_new_nfkd_unstable(&provider)?,
            })
        })();
        made.inspect_err(|e| {
            crate::report(&format!(
                "rong_intl: the data blob has no normalization data ({e}); \
                 String.prototype.normalize stays the engine's"
            ))
        })
        .ok()
    });
    let n = normalizers.as_ref()?;
    Some(
        match form {
            "NFC" => n.nfc.as_borrowed().normalize(text),
            "NFKC" => n.nfkc.as_borrowed().normalize(text),
            "NFD" => n.nfd.as_borrowed().normalize(text),
            _ => n.nfkd.as_borrowed().normalize(text),
        }
        .into_owned(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_tailored_list_is_sorted_for_binary_search() {
        assert!(super::TAILORED.windows(2).all(|w| w[0] < w[1]));
    }
}
