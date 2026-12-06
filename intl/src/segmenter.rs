//! Intl.Segmenter's boundaries over ICU4X's segmenters.
//!
//! The rules (`SegmenterBreak*V1`) come from the blob. Word breaks in Chinese and Japanese need
//! the `cjdict` dictionary (`SegmenterDictionaryAutoV2`), and in Thai, Lao, Khmer and Burmese the
//! `SegmenterDictionaryExtendedV2` dictionaries. Where the blob has no dictionary for a script,
//! its text splits by grapheme cluster, each a word, as UAX #29's own rules split ideographs:
//! ICU4X alone would make the whole run one segment and log a warning on every call. Ideographs
//! outside the BMP split that way too, since ICU4X sends them to the rules.

use crate::data::IntlData;
use icu::locale::LanguageIdentifier;
use icu::segmenter::options::{SentenceBreakOptions, WordBreakOptions};
use icu::segmenter::provider::{SegmenterDictionaryAutoV2, SegmenterDictionaryExtendedV2};
use icu::segmenter::{GraphemeClusterSegmenter, SentenceSegmenter, WordSegmenter};
use icu_provider::prelude::*;
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The segmenters per context, built on first use; `None` where the blob has no rules for them.
#[derive(Default)]
pub(crate) struct Cache {
    grapheme: OnceCell<Option<GraphemeClusterSegmenter>>,
    words: RefCell<HashMap<String, Option<Rc<Words>>>>,
    sentences: RefCell<HashMap<String, Option<Rc<SentenceSegmenter>>>>,
    /// Granularities whose missing rules were already reported.
    reported: RefCell<Vec<&'static str>>,
}

impl Cache {
    fn report_missing(&self, granularity: &'static str, error: &DataError) {
        let mut reported = self.reported.borrow_mut();
        if !reported.contains(&granularity) {
            reported.push(granularity);
            crate::report(&format!(
                "rong_intl: the data blob has no {granularity} break rules ({error}); \
                 Intl.Segmenter splits {}",
                match granularity {
                    "sentence" => "no sentences",
                    _ => "by code point",
                }
            ));
        }
    }

    fn grapheme(&self, data: &IntlData) -> Option<&GraphemeClusterSegmenter> {
        self.grapheme
            .get_or_init(|| {
                GraphemeClusterSegmenter::try_new_unstable(&data.provider())
                    .inspect_err(|e| self.report_missing("grapheme", e))
                    .ok()
            })
            .as_ref()
    }

    fn word(&self, data: &IntlData, locale: &str) -> Option<Rc<Words>> {
        if let Some(found) = self.words.borrow().get(locale) {
            return found.clone();
        }
        let id = locale.parse::<LanguageIdentifier>().ok();
        let mut options = WordBreakOptions::default();
        options.content_locale = id.as_ref();
        let provider = Optional(data.provider());
        let built = WordSegmenter::try_new_for_non_complex_scripts_unstable(&provider, options)
            .and_then(|mut segmenter| {
                segmenter.load_dictionary_unstable(&provider)?;
                let has = |script: Complex| match script {
                    Complex::ChineseOrJapanese => {
                        has_dictionary::<SegmenterDictionaryAutoV2>(&provider, "cjdict")
                    }
                    Complex::Thai => {
                        has_dictionary::<SegmenterDictionaryExtendedV2>(&provider, "thaidict")
                    }
                    Complex::Lao => {
                        has_dictionary::<SegmenterDictionaryExtendedV2>(&provider, "laodict")
                    }
                    Complex::Khmer => {
                        has_dictionary::<SegmenterDictionaryExtendedV2>(&provider, "khmerdict")
                    }
                    Complex::Myanmar => {
                        has_dictionary::<SegmenterDictionaryExtendedV2>(&provider, "burmesedict")
                    }
                };
                let missing = Complex::ALL.map(|script| !has(script));
                Ok(Rc::new(Words { segmenter, missing }))
            })
            .inspect_err(|e| self.report_missing("word", e))
            .ok();
        self.words
            .borrow_mut()
            .insert(locale.to_string(), built.clone());
        built
    }

    fn sentence(&self, data: &IntlData, locale: &str) -> Option<Rc<SentenceSegmenter>> {
        if let Some(found) = self.sentences.borrow().get(locale) {
            return found.clone();
        }
        let id = locale.parse::<LanguageIdentifier>().ok();
        let mut options = SentenceBreakOptions::default();
        options.content_locale = id.as_ref();
        let built = SentenceSegmenter::try_new_unstable(&Optional(data.provider()), options)
            .map(Rc::new)
            .inspect_err(|e| self.report_missing("sentence", e))
            .ok();
        self.sentences
            .borrow_mut()
            .insert(locale.to_string(), built.clone());
        built
    }
}

/// A word segmenter, and the complex scripts it has no dictionary for.
pub(crate) struct Words {
    segmenter: WordSegmenter,
    /// By [`Complex`] index.
    missing: [bool; 5],
}

impl Words {
    fn segment(
        &self,
        text: &[u16],
        grapheme: Option<&GraphemeClusterSegmenter>,
        push: &mut impl FnMut(usize, bool),
    ) {
        // ICU4X picks its dictionary by code unit, so a supplementary ideograph reaches the rules,
        // which join a run of them: it splits by grapheme cluster with or without a dictionary.
        let by_grapheme = |at: usize| match code_point(text, at) {
            0x20000..=0x3FFFD => true,
            point => u16::try_from(point)
                .ok()
                .and_then(Complex::of)
                .is_some_and(|s| self.missing[s as usize]),
        };
        let by_rule = |from: usize, to: usize, push: &mut dyn FnMut(usize, bool)| {
            let mut breaks = self.segmenter.as_borrowed().segment_utf16(&text[from..to]);
            // The first boundary is the start of the text.
            breaks.next();
            while let Some(end) = breaks.next() {
                push(from + end, breaks.is_word_like());
            }
        };
        if !(0..text.len()).any(&by_grapheme) {
            return by_rule(0, text.len(), push);
        }
        let boundaries: Vec<usize> = match grapheme {
            Some(segmenter) => segmenter.as_borrowed().segment_utf16(text).collect(),
            None => {
                let mut ends = vec![0];
                code_points(text, |end, _| ends.push(end));
                ends
            }
        };
        let mut start = 0;
        let mut k = 0;
        while start < text.len() {
            while boundaries[k] <= start {
                k += 1;
            }
            if by_grapheme(start) {
                push(boundaries[k], true);
                start = boundaries[k];
            } else {
                // Rules up to the next grapheme cluster in a script without its dictionary;
                // ICU4X breaks before a complex run anyway.
                while boundaries[k] < text.len() && !by_grapheme(boundaries[k]) {
                    k += 1;
                }
                by_rule(start, boundaries[k], push);
                start = boundaries[k];
            }
        }
    }
}

/// The scripts ICU4X segments by dictionary (or model), as its own UTF-16 iterator classifies
/// them: by code unit.
#[derive(Clone, Copy)]
enum Complex {
    ChineseOrJapanese,
    Thai,
    Lao,
    Khmer,
    Myanmar,
}

impl Complex {
    const ALL: [Complex; 5] = [
        Complex::ChineseOrJapanese,
        Complex::Thai,
        Complex::Lao,
        Complex::Khmer,
        Complex::Myanmar,
    ];

    fn of(unit: u16) -> Option<Self> {
        Some(match unit {
            0x0E01..=0x0E3A | 0x0E40..=0x0E4E => Complex::Thai,
            0x0E81
            | 0x0E82
            | 0x0E84
            | 0x0E86..=0x0E8A
            | 0x0E8C..=0x0EA2
            | 0x0EA5
            | 0x0EA7..=0x0EBD
            | 0x0EC0..=0x0EC4
            | 0x0EC6
            | 0x0EC8..=0x0ECE
            | 0x0EDC..=0x0EDF => Complex::Lao,
            0x1000..=0x103F
            | 0x1050..=0x108F
            | 0x109A..=0x109F
            | 0xA9E0..=0xA9EF
            | 0xA9FA..=0xA9FE
            | 0xAA60..=0xAA7F => Complex::Myanmar,
            0x1780..=0x17D3 | 0x17D7 | 0x17DC | 0x17DD => Complex::Khmer,
            0x2E80..=0x2E99
            | 0x2E9B..=0x2EF3
            | 0x2F00..=0x2FD5
            | 0x3005
            | 0x3007
            | 0x3021..=0x3029
            | 0x3038..=0x303B
            | 0x3041..=0x3096
            | 0x309D..=0x309F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFA6D
            | 0xFA70..=0xFAD9 => Complex::ChineseOrJapanese,
            _ => return None,
        })
    }
}

/// Whether the blob holds the dictionary `name` (`cjdict`, `thaidict`, ...).
fn has_dictionary<M: DataMarker>(provider: &impl DataProvider<M>, name: &'static str) -> bool {
    let mut metadata = DataRequestMetadata::default();
    metadata.silent = true;
    metadata.attributes_prefix_match = true;
    let Ok(attributes) = DataMarkerAttributes::try_from_str(name) else {
        return false;
    };
    provider
        .load(DataRequest {
            id: DataIdentifierBorrowed::for_marker_attributes(attributes),
            metadata,
        })
        .is_ok()
}

/// The blob with a missing marker read as missing data, so the tailorings and dictionaries a
/// segmenter loads when present are left out instead of failing it.
struct Optional<P>(P);

impl<M: DataMarker, P: DataProvider<M>> DataProvider<M> for Optional<P> {
    fn load(&self, req: DataRequest) -> Result<DataResponse<M>, DataError> {
        self.0.load(req).map_err(|e| {
            if e.kind == DataErrorKind::MarkerNotFound {
                let mut quiet = req;
                quiet.metadata.silent = true;
                DataErrorKind::IdentifierNotFound.with_req(M::INFO, quiet)
            } else {
                e
            }
        })
    }
}

/// The segments of `text` (UTF-16 code units, as the script sees them) by `granularity`: the end
/// of each segment followed by 1 when it is word-like (granularity `word` only), else 0.
pub(crate) fn segment(
    cache: &Cache,
    data: &IntlData,
    locale: &str,
    granularity: &str,
    text: &[u16],
) -> Vec<f64> {
    let mut out = Vec::new();
    let mut push = |end: usize, word_like: bool| {
        out.push(end as f64);
        out.push(if word_like { 1.0 } else { 0.0 });
    };
    match granularity {
        "word" => match cache.word(data, locale) {
            Some(words) => words.segment(text, cache.grapheme(data), &mut push),
            None => code_points(text, |end, unit| {
                push(end, char::from_u32(unit).is_some_and(char::is_alphanumeric))
            }),
        },
        "sentence" => match cache.sentence(data, locale) {
            Some(segmenter) => {
                for end in segmenter.as_borrowed().segment_utf16(text).skip(1) {
                    push(end, false);
                }
            }
            None if text.is_empty() => {}
            None => push(text.len(), false),
        },
        _ => match cache.grapheme(data) {
            Some(segmenter) => {
                for end in segmenter.as_borrowed().segment_utf16(text).skip(1) {
                    push(end, false);
                }
            }
            None => code_points(text, |end, _| push(end, false)),
        },
    }
    out
}

/// The code point starting at `at`; a lone surrogate is its own.
fn code_point(text: &[u16], at: usize) -> u32 {
    match char::decode_utf16(text[at..].iter().copied()).next() {
        Some(Ok(c)) => c as u32,
        _ => u32::from(text[at]),
    }
}

/// Calls `f` with the end of each code point and the code point; a lone surrogate is its own.
fn code_points(text: &[u16], mut f: impl FnMut(usize, u32)) {
    let mut at = 0;
    for unit in char::decode_utf16(text.iter().copied()) {
        let (len, value) = match unit {
            Ok(c) => (c.len_utf16(), c as u32),
            Err(e) => (1, u32::from(e.unpaired_surrogate())),
        };
        at += len;
        f(at, value);
    }
}
