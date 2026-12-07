//! The conformance suite in `tests/conformance/`: each file runs in a fresh
//! context, on QuickJS with rong_intl and on JavaScriptCore's own
//! Intl as the reference. Every case names the ECMA-402 clause it checks;
//! the log carries a count per file and clause. The checks JavaScript alone
//! cannot make (collection after drop, several contexts) are here.

use rong_test::*;
use std::collections::BTreeMap;
use std::io::Write;

const BLOB: &[u8] = include_bytes!("data/intl-test.postcard");
/// The word dictionaries and the NFC compositions, as a supplement to the blob.
const DICTIONARIES: &[u8] = include_bytes!("data/dictionaries.postcard");
const HARNESS: &str = include_str!("conformance/harness.js");
const FILES: &[(&str, &str)] = &[
    ("intl_object.js", include_str!("conformance/intl_object.js")),
    (
        "plural_rules.js",
        include_str!("conformance/plural_rules.js"),
    ),
    (
        "number_format.js",
        include_str!("conformance/number_format.js"),
    ),
    (
        "date_time_format.js",
        include_str!("conformance/date_time_format.js"),
    ),
    (
        "number_format_styles.js",
        include_str!("conformance/number_format_styles.js"),
    ),
    ("to_locale.js", include_str!("conformance/to_locale.js")),
    (
        "relative_time_list.js",
        include_str!("conformance/relative_time_list.js"),
    ),
    ("robustness.js", include_str!("conformance/robustness.js")),
    ("regressions.js", include_str!("conformance/regressions.js")),
    ("segmenter.js", include_str!("conformance/segmenter.js")),
    ("collator.js", include_str!("conformance/collator.js")),
];

fn log(line: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "[conformance] {} | {line}",
        RongJS::name()
    );
}

/// rong's Intl on an engine without one; whether it was installed.
fn install_intl(ctx: &JSContext, locale: Option<&str>) -> Result<bool, String> {
    let native: bool = ctx
        .eval(Source::from_bytes("typeof globalThis.Intl !== 'undefined'"))
        .map_err(|e| e.to_string())?;
    if native {
        return Ok(false);
    }
    let data = rong_intl::IntlData::try_from_static_blob(BLOB)
        .and_then(|data| data.with_supplement(DICTIONARIES))
        .map_err(|e| e.to_string())?;
    let settings = rong_intl::IntlSettings {
        locale: locale.map(str::to_string),
        ..Default::default()
    };
    rong_intl::configure(ctx, data, settings);
    rong_intl::init::<RongJS>(ctx).map_err(|e| e.to_string())?;
    Ok(true)
}

/// The reference engine's ICU, read from the ICU library the process has
/// loaded: `ulocdata_getCLDRVersion` and `u_getVersion`, unsuffixed (Apple's
/// libicucore, Windows' icu.dll) or with ICU's version suffix.
mod icu {
    use std::ffi::{CString, c_void};

    pub struct Versions {
        pub icu: Option<String>,
        pub cldr: Option<String>,
        pub vendor: &'static str,
    }

    type GetVersion = unsafe extern "C" fn(*mut u8);
    type GetCldrVersion = unsafe extern "C" fn(*mut u8, *mut i32);

    #[cfg(unix)]
    fn symbol(name: &str) -> Option<*mut c_void> {
        unsafe extern "C" {
            fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
        }
        // RTLD_DEFAULT
        let handle = if cfg!(target_os = "macos") {
            -2isize as *mut c_void
        } else {
            std::ptr::null_mut()
        };
        let name = CString::new(name).ok()?;
        let found = unsafe { dlsym(handle, name.as_ptr()) };
        (!found.is_null()).then_some(found)
    }

    #[cfg(windows)]
    fn symbol(name: &str) -> Option<*mut c_void> {
        unsafe extern "system" {
            fn GetModuleHandleA(name: *const std::ffi::c_char) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
        }
        let symbol = CString::new(name).ok()?;
        let mut modules = vec![
            "icu.dll".to_string(),
            "icuin.dll".to_string(),
            "icuuc.dll".to_string(),
        ];
        for n in 50..100 {
            modules.push(format!("icuin{n}.dll"));
            modules.push(format!("icuuc{n}.dll"));
        }
        modules.iter().find_map(|module| {
            let module = CString::new(module.as_str()).ok()?;
            let handle = unsafe { GetModuleHandleA(module.as_ptr()) };
            if handle.is_null() {
                return None;
            }
            let found = unsafe { GetProcAddress(handle, symbol.as_ptr()) };
            (!found.is_null()).then_some(found)
        })
    }

    #[cfg(not(any(unix, windows)))]
    fn symbol(_: &str) -> Option<*mut c_void> {
        None
    }

    /// The symbol and whether it had no version suffix.
    fn find(base: &str) -> Option<(*mut c_void, bool)> {
        if let Some(found) = symbol(base) {
            return Some((found, true));
        }
        (50..100).find_map(|n| symbol(&format!("{base}_{n}")).map(|f| (f, false)))
    }

    fn text(v: [u8; 4]) -> String {
        format!("{}.{}", v[0], v[1])
    }

    pub fn reference() -> Versions {
        let mut versions = Versions {
            icu: None,
            cldr: None,
            vendor: "unicode",
        };
        if let Some((f, plain)) = find("u_getVersion") {
            let mut v = [0u8; 4];
            // SAFETY: ICU's u_getVersion(UVersionInfo) writes four bytes.
            unsafe { std::mem::transmute::<*mut c_void, GetVersion>(f)(v.as_mut_ptr()) };
            versions.icu = Some(text(v));
            if plain && cfg!(target_os = "macos") {
                versions.vendor = "apple";
            } else if plain && cfg!(windows) {
                versions.vendor = "windows";
            }
        }
        if let Some((f, _)) = find("ulocdata_getCLDRVersion") {
            let mut v = [0u8; 4];
            let mut status = 0i32;
            // SAFETY: ulocdata_getCLDRVersion(UVersionInfo, UErrorCode*).
            unsafe {
                std::mem::transmute::<*mut c_void, GetCldrVersion>(f)(v.as_mut_ptr(), &mut status)
            };
            if status <= 0 {
                versions.cldr = Some(text(v));
            }
        }
        versions
    }
}

/// `DATA` for the harness: this crate's data, or the reference engine's ICU.
fn data_global(ours: bool) -> String {
    if ours {
        return String::from(
            "var DATA = { source: 'icu4x', icu4x: '2.4', cldr: 49, vendor: 'icu4x' };",
        );
    }
    let v = icu::reference();
    let cldr = v.cldr.as_deref().unwrap_or("undefined");
    let icu = v
        .icu
        .as_deref()
        .map_or(String::from("undefined"), |i| format!("{i:?}"));
    format!(
        "var DATA = {{ source: 'icu', icu: {icu}, cldr: {cldr}, vendor: {:?} }};",
        v.vendor
    )
}

/// A GitHub Actions error annotation: the failing names in the job summary.
fn annotate(engine: &str, failures: &[String]) {
    let escape = |s: &str| {
        s.replace('%', "%25")
            .replace('\r', "%0D")
            .replace('\n', "%0A")
    };
    let names: Vec<&str> = failures
        .iter()
        .map(|f| f.split(": ").next().unwrap_or(f))
        .collect();
    let mut message = names.join("; ");
    if message.len() > 3000 {
        message.truncate(message.floor_char_boundary(3000));
        message.push_str(" ...");
    }
    println!(
        "::error title=conformance on {} ({engine}): {} failed::{}",
        RongJS::name(),
        failures.len(),
        escape(&message)
    );
    for failure in failures.iter().take(40) {
        println!(
            "::error title=conformance {}::{}",
            RongJS::name(),
            escape(failure)
        );
    }
}

fn eval<T: FromJSValue<JSEngineValue>>(ctx: &JSContext, source: &str) -> Result<T, String> {
    ctx.eval(Source::from_bytes(source))
        .map_err(|e| e.to_string())
}

#[test]
fn every_case_passes_on_this_engine() -> Result<(), String> {
    let mut failures = Vec::new();
    let mut total = 0;
    let mut engine = "rong";
    for (file, source) in FILES {
        let rt = RongJS::runtime();
        let ctx = rt.context();
        let ours = install_intl(&ctx, Some("en-US"))?;
        engine = if ours { "rong" } else { "reference" };
        let data = data_global(ours);
        if file == &FILES[0].0 {
            log(&format!("{engine} data: {data}"));
        }
        eval::<()>(&ctx, &format!("var ENGINE = {engine:?}; {data}"))?;
        eval::<()>(&ctx, HARNESS)?;
        if let Err(e) = eval::<()>(&ctx, source) {
            failures.push(format!("{file}: the file threw: {e}"));
            continue;
        }
        let rows: Vec<Vec<String>> = eval(&ctx, "__results")?;
        // clause -> (passed, run, skipped)
        let mut by_clause: BTreeMap<String, (u32, u32, u32)> = BTreeMap::new();
        for row in &rows {
            let (clause, name, outcome) = (&row[0], &row[1], &row[2]);
            let counts = by_clause.entry(clause.clone()).or_default();
            if outcome == "skip" {
                counts.2 += 1;
                log(&format!("skip | {file} | {clause} | {name}"));
                continue;
            }
            counts.1 += 1;
            if outcome.is_empty() {
                counts.0 += 1;
            } else {
                failures.push(format!("{file} | {clause} | {name}: {outcome}"));
            }
        }
        total += rows.len();
        for (clause, (passed, run, skipped)) in &by_clause {
            log(&format!(
                "{engine} | {file} | {clause} | {passed}/{run} passed, {skipped} skipped"
            ));
        }
    }
    log(&format!("{total} cases, {} failed", failures.len()));
    for failure in &failures {
        log(&format!("FAIL | {failure}"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        annotate(engine, &failures);
        let names: Vec<&str> = failures
            .iter()
            .map(|f| f.split(": ").next().unwrap_or(f))
            .collect();
        Err(format!(
            "{} of {total} cases failed: {}",
            failures.len(),
            names.join("; ")
        ))
    }
}

/// Formatters a script drops are collected: nothing in rong's Intl keeps
/// them alive. QuickJS collects on request; JavaScriptCore collects on its
/// own schedule, so the check runs where collection can be forced.
#[test]
fn dropped_formatters_are_collected() -> Result<(), String> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    if !install_intl(&ctx, None)? {
        log("collection: skipped on the reference, which collects on its own schedule");
        return Ok(());
    }
    eval::<()>(
        &ctx,
        "var refs = [];
         (function () {
           for (let i = 0; i < 2000; i++) {
             const nf = new Intl.NumberFormat(['en', 'fr', 'ar'][i % 3], { minimumFractionDigits: i % 4 });
             nf.format(i);
             const bound = nf.format;
             const pr = new Intl.PluralRules('en', { type: i % 2 ? 'ordinal' : 'cardinal' });
             pr.select(i);
             refs.push(new WeakRef(nf), new WeakRef(bound), new WeakRef(pr));
           }
         })();",
    )?;
    rt.run_pending_jobs();
    rt.run_gc();
    rt.run_gc();
    let alive: u32 = eval(&ctx, "refs.filter((r) => r.deref() !== undefined).length")?;
    log(&format!(
        "collection: {alive} of 6000 formatters alive after collection"
    ));
    if alive != 0 {
        return Err(format!("{alive} dropped formatters were not collected"));
    }
    Ok(())
}

/// Two contexts in one runtime and a second runtime each have their own
/// Intl, settings and caches; a formatter keeps working after another
/// context is dropped.
#[test]
fn contexts_are_independent() -> Result<(), String> {
    let rt = RongJS::runtime();
    let first = rt.context();
    if !install_intl(&first, Some("fr"))? {
        log("contexts: skipped on the reference, whose Intl is the engine's");
        return Ok(());
    }
    let second = rt.context();
    install_intl(&second, Some("de"))?;
    eval::<()>(
        &first,
        "var nf = new Intl.NumberFormat(); var pr = new Intl.PluralRules();",
    )?;
    eval::<()>(&second, "var nf = new Intl.NumberFormat();")?;
    let a: String = eval(
        &first,
        "nf.resolvedOptions().locale + ' ' + nf.format(1234.5)",
    )?;
    let b: String = eval(
        &second,
        "nf.resolvedOptions().locale + ' ' + nf.format(1234.5)",
    )?;
    assert_eq!(a, "fr 1\u{202f}234,5");
    assert_eq!(b, "de 1.234,5");
    let other = RongJS::runtime();
    let third = other.context();
    install_intl(&third, Some("ja"))?;
    let c: String = eval(&third, "new Intl.NumberFormat().resolvedOptions().locale")?;
    assert_eq!(c, "ja");
    drop(second);
    rt.run_gc();
    let again: String = eval(&first, "nf.format(5) + ' ' + pr.select(1)")?;
    assert_eq!(again, "5 one");
    // A formatter's methods called with a receiver from another context.
    let cross = rt.context();
    install_intl(&cross, Some("en-US"))?;
    eval::<()>(&cross, "var nfx = new Intl.NumberFormat('en');")?;
    let foreign: JSObject = eval(&cross, "nfx")?;
    first
        .global()
        .set("foreign", foreign)
        .map_err(|e| e.to_string())?;
    let verdict: String = eval(
        &first,
        "try { Intl.NumberFormat.prototype.formatToParts.call(foreign, 1); 'accepted' } \
         catch (e) { e instanceof TypeError ? 'TypeError' : 'other ' + e }",
    )?;
    log(&format!(
        "contexts: another context's formatter as receiver: {verdict}"
    ));
    assert_eq!(verdict, "TypeError");
    Ok(())
}

/// `toLocaleString()` with no arguments reuses its formatter, and a settings change (locale or
/// time zone) still reaches the next call.
#[test]
fn default_to_locale_follows_settings() -> Result<(), String> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    if !install_intl(&ctx, Some("en-US"))? {
        log("default to-locale: skipped on the reference, whose Intl is the engine's");
        return Ok(());
    }
    let settings = |locale: &str, zone: &str| rong_intl::IntlSettings {
        locale: Some(locale.to_string()),
        time_zone: Some(zone.to_string()),
        hour_cycle: Some(rong_intl::HourCycle::H23),
    };
    let read = "[(1234.5).toLocaleString(), (1234.5).toLocaleString(), \
                new Date(Date.UTC(2026, 0, 5, 13, 4, 5)).toLocaleTimeString(), \
                new Date(Date.UTC(2026, 0, 5, 13, 4, 5)).toLocaleTimeString()].join(' | ')";
    rong_intl::set_settings(&ctx, settings("en-US", "UTC"));
    assert_eq!(
        eval::<String>(&ctx, read)?,
        "1,234.5 | 1,234.5 | 13:04:05 | 13:04:05"
    );
    rong_intl::set_settings(&ctx, settings("de", "Asia/Tokyo"));
    assert_eq!(
        eval::<String>(&ctx, read)?,
        "1.234,5 | 1.234,5 | 22:04:05 | 22:04:05"
    );
    let explicit: String = eval(
        &ctx,
        "(1234.5).toLocaleString('en') + ' ' + new Date(0).toLocaleTimeString('de', { timeZone: 'UTC' })",
    )?;
    assert_eq!(explicit, "1,234.5 00:00:00");
    Ok(())
}

/// `String.prototype.normalize` is replaced only where the engine's is missing or partial, as on
/// HarmonyOS's JSVM (a V8 without ICU), whose normalize returns the text unchanged.
#[test]
fn a_partial_normalize_is_replaced_and_a_full_one_kept() -> Result<(), String> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let native: bool = eval(&ctx, "typeof globalThis.Intl !== 'undefined'")?;
    if native {
        log("normalize: skipped on the reference, whose Intl is the engine's");
        return Ok(());
    }
    eval::<()>(
        &ctx,
        "var full = String.prototype.normalize;
         String.prototype.normalize = function normalize() { return String(this); };",
    )?;
    install_intl(&ctx, None)?;
    let forms: String = eval(
        &ctx,
        "String.prototype.normalize !== full && ['NFC', 'NFD', 'NFKC', 'NFKD']
           .map((f) => escape('\\u1e9b\\u0323'.normalize(f))).join(' ')",
    )?;
    assert_eq!(
        forms, "%u1E9B%u0323 %u017F%u0323%u0307 %u1E69 s%u0323%u0307",
        "the four forms"
    );
    let same: bool = eval(
        &ctx,
        "'\\ud800\\u0301e\\u0301'.normalize() === '\\ud800\\u0301\\u00e9' && 'A\\u030a'.normalize() === '\\u00c5'",
    )?;
    assert!(same, "a lone surrogate stays and splits the text");

    let ctx = rt.context();
    eval::<()>(&ctx, "var full = String.prototype.normalize;")?;
    install_intl(&ctx, None)?;
    let kept: bool = eval(&ctx, "String.prototype.normalize === full")?;
    assert!(kept, "the engine's full normalize is kept");
    Ok(())
}
