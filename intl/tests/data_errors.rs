//! A data blob without what a constructor or the host locale needs: the
//! answer stays a locale the blob supports, and the gap is reported once
//! through the reporter, never answered silently. Own test binary: the
//! reporter is process-wide and set once.

use rong_test::*;
use std::sync::{Mutex, OnceLock};

/// Locale services only: no plural data at all.
const NO_PLURALS: &[u8] = include_bytes!("data/locale-services.postcard");
/// Number and date data for `en` and `haw`, no collation data.
const NO_COLLATION: &[u8] = include_bytes!("data/likely-common.postcard");
/// 46 locales; no `sw`.
const TEST_BLOB: &[u8] = include_bytes!("data/intl-test.postcard");

fn reported() -> &'static Mutex<Vec<String>> {
    static LINES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    LINES.get_or_init(|| {
        rong_intl::set_reporter(|line| reported().lock().unwrap().push(line.to_string()));
        Mutex::new(Vec::new())
    })
}

fn lines_with(text: &str) -> Vec<String> {
    reported()
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.contains(text))
        .cloned()
        .collect()
}

/// A context with rong_intl, or `None` on an engine with its own Intl.
fn context(
    rt: &JSRuntime,
    data: rong_intl::IntlData,
    locale: &str,
) -> Result<Option<JSContext>, String> {
    let ctx = rt.context();
    let native: bool = ctx
        .eval(Source::from_bytes("typeof globalThis.Intl !== 'undefined'"))
        .map_err(|e| e.to_string())?;
    if native {
        return Ok(None);
    }
    reported();
    let settings = rong_intl::IntlSettings {
        locale: Some(locale.to_string()),
        ..Default::default()
    };
    rong_intl::configure(&ctx, data, settings);
    rong_intl::init::<RongJS>(&ctx).map_err(|e| e.to_string())?;
    Ok(Some(ctx))
}

fn eval(ctx: &JSContext, source: &str) -> Result<String, String> {
    ctx.eval(Source::from_bytes(source))
        .map_err(|e| e.to_string())
}

#[test]
fn missing_plural_data_is_reported_once() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data = rong_intl::IntlData::try_from_static_blob(NO_PLURALS).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "en-US")? else {
        return Ok(());
    };
    let got = eval(
        &ctx,
        "const pr = new Intl.PluralRules('en'); \
         [pr.resolvedOptions().locale, pr.select(1), pr.select(2)].join()",
    )?;
    // No plural data for any locale: the root answers, and says so.
    assert_eq!(got, "und,other,other");
    let lines = lines_with("no cardinal plural rules");
    assert_eq!(lines.len(), 1, "{lines:?}");
    Ok(())
}

#[test]
fn a_host_locale_missing_from_the_blob_defaults_to_one_it_holds() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data = rong_intl::IntlData::try_from_static_blob(TEST_BLOB).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "sw-KE")? else {
        return Ok(());
    };
    let locale = eval(&ctx, "new Intl.PluralRules().resolvedOptions().locale")?;
    assert_ne!(locale, "sw-KE");
    assert_ne!(locale, "und");
    let supported = eval(
        &ctx,
        &format!("Intl.PluralRules.supportedLocalesOf('{locale}').join()"),
    )?;
    assert_eq!(supported, locale);
    // Unsupported requests resolve to the same default; reported once.
    let again = eval(&ctx, "new Intl.PluralRules('xx').resolvedOptions().locale")?;
    assert_eq!(again, locale);
    let lines = lines_with("host locale sw-KE");
    assert_eq!(lines.len(), 1, "{lines:?}");

    // The blob's declared fallback wins over its first locale.
    let data = rong_intl::IntlData::try_from_static_blob(TEST_BLOB)
        .and_then(|d| d.with_fallback_locale("fr"))
        .map_err(|e| e.to_string())?;
    let ctx = context(&rt, data, "sw-KE")?.ok_or("engine changed")?;
    let locale = eval(&ctx, "new Intl.PluralRules().resolvedOptions().locale")?;
    assert_eq!(locale, "fr");

    // A host locale the blob holds through fallback is used as such.
    let data = rong_intl::IntlData::try_from_static_blob(TEST_BLOB).map_err(|e| e.to_string())?;
    let ctx = context(&rt, data, "fr-CA")?.ok_or("engine changed")?;
    let locale = eval(&ctx, "new Intl.PluralRules().resolvedOptions().locale")?;
    assert_eq!(locale, "fr-CA");
    Ok(())
}

#[test]
fn constructors_given_no_locale_agree_when_the_blob_holds_the_host_locale() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data = rong_intl::IntlData::try_from_static_blob(TEST_BLOB).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "de-AT")? else {
        return Ok(());
    };
    let got = eval(
        &ctx,
        "[new Intl.PluralRules().resolvedOptions().locale, \
          new Intl.NumberFormat().resolvedOptions().locale].join()",
    )?;
    assert_eq!(got, "de-AT,de-AT");
    Ok(())
}

/// A blob without number symbols: NumberFormat constructs (the options are
/// all script-side), and every format throws a catchable error that says
/// what is missing, through the reporter too.
#[test]
fn missing_number_data_throws_and_is_reported() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data = rong_intl::IntlData::try_from_static_blob(NO_PLURALS).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "en-US")? else {
        return Ok(());
    };
    let got = eval(
        &ctx,
        "const nf = new Intl.NumberFormat('en', { style: 'percent' }); \
         const tries = []; \
         for (let i = 0; i < 3; i++) { \
           try { nf.format(1); tries.push('returned'); } \
           catch (e) { tries.push(e instanceof Error && /number symbols/.test(e.message) ? 'threw' : 'other ' + e); } \
         } \
         try { nf.formatToParts(1); tries.push('returned'); } catch (e) { tries.push('threw'); } \
         [nf.resolvedOptions().style, tries.join(' ')].join()",
    )?;
    assert_eq!(got, "percent,threw threw threw threw");
    assert!(!lines_with("number symbols").is_empty());
    // The context stays usable.
    let after = eval(&ctx, "Intl.getCanonicalLocales('EN-us')[0]")?;
    assert_eq!(after, "en-US");
    Ok(())
}

/// Without the dictionaries, Han, hiragana and Thai split by grapheme cluster, each a word, as
/// UAX #29's rules split ideographs; katakana joins by rule. Constructing never throws.
#[test]
fn words_without_the_dictionary_break_by_rule() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data = rong_intl::IntlData::try_from_static_blob(TEST_BLOB).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "zh")? else {
        return Ok(());
    };
    let got = eval(
        &ctx,
        "const words = (t) => [...new Intl.Segmenter('zh', { granularity: 'word' }).segment(t)] \
           .map((d) => d.segment + (d.isWordLike ? '*' : '')).join('|'); \
         [words('我们今天去北京。'), words('abc中文 x'), words('こんにちは世界カタカナ'), \
          words('ภาษาไทย ok'), words('漢\\u0301字')].join(' / ')",
    )?;
    assert_eq!(
        got,
        "我*|们*|今*|天*|去*|北*|京*|。 / abc*|中*|文*| |x* / こ*|ん*|に*|ち*|は*|世*|界*|カタカナ* \
         / ภ*|า*|ษ*|า*|ไ*|ท*|ย*| |ok* / 漢\u{301}*|字*"
    );
    Ok(())
}

/// A blob with no break rules at all: graphemes and words split by code point, sentences not at
/// all, reported once per granularity; nothing throws.
#[test]
fn missing_break_rules_fall_back_and_are_reported_once() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data = rong_intl::IntlData::try_from_static_blob(NO_PLURALS).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "en-US")? else {
        return Ok(());
    };
    let got = eval(
        &ctx,
        "const split = (g, t) => [...new Intl.Segmenter('en', { granularity: g }).segment(t)] \
           .map((d) => d.segment + (d.isWordLike ? '*' : '')).join('|'); \
         [split('grapheme', 'a😀b'), split('grapheme', 'e\\u0301'), split('word', 'a b'), \
          split('sentence', 'A. B.'), split('word', 'c'), split('sentence', '')].join(' / ')",
    )?;
    assert_eq!(got, "a|😀|b / e|\u{301} / a*| |b* / A. B. / c* / ");
    assert_eq!(lines_with("no grapheme break rules").len(), 1);
    assert_eq!(lines_with("no word break rules").len(), 1);
    assert_eq!(lines_with("no sentence break rules").len(), 1);
    Ok(())
}

/// A blob without collation data: a language CLDR tailors (`haw`) is not available, so it
/// resolves to a locale that is; one whose order is the root's (`en`) still is, and compares by
/// code point, reported once.
#[test]
fn missing_collation_data_resolves_honestly_and_is_reported() -> Result<(), String> {
    let rt = RongJS::runtime();
    let data =
        rong_intl::IntlData::try_from_static_blob(NO_COLLATION).map_err(|e| e.to_string())?;
    let Some(ctx) = context(&rt, data, "en-US")? else {
        return Ok(());
    };
    let got = eval(
        &ctx,
        "[new Intl.Collator('haw').resolvedOptions().locale, \
          Intl.Collator.supportedLocalesOf(['haw', 'en']).join('+'), \
          new Intl.Collator('en').compare('b', 'a'), 'a'.localeCompare('B', 'en'), \
          'a'.localeCompare('b')].join()",
    )?;
    assert_eq!(got, "en-US,en,1,1,-1");
    let lines = lines_with("no collation data");
    assert_eq!(lines.len(), 1, "{lines:?}");
    Ok(())
}
