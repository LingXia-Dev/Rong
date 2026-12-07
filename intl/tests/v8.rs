//! The V8 fixtures in `tests/v8/`: what V8's Intl answers for a sample of
//! every option, replayed on rong_intl. Exact answers (part types, numeric
//! values, resolved options, each component's style) must match; a text that
//! differs must be listed in `known-differences.json` with its reason, and a
//! listed text that now matches must be taken out. An engine with its own
//! Intl is not checked: the fixtures describe rong_intl.

use rong_test::*;
use std::collections::BTreeMap;
use std::io::Write;

const BLOB: &[u8] = include_bytes!("data/intl-test.postcard");
/// The NFC compositions `normalize` needs, among the word dictionaries.
const SUPPLEMENT: &[u8] = include_bytes!("data/dictionaries.postcard");
const CHECK: &str = include_str!("v8/check.js");
const KNOWN: &str = include_str!("v8/known-differences.json");
const FIXTURES: &[(&str, &str)] = &[
    ("dtf", include_str!("v8/date-time-format.json")),
    ("nf", include_str!("v8/number-format.json")),
    ("pr", include_str!("v8/plural-rules.json")),
    ("rtf", include_str!("v8/relative-time-format.json")),
    ("lf", include_str!("v8/list-format.json")),
    ("toLocale", include_str!("v8/to-locale.json")),
    ("co", include_str!("v8/collator.json")),
];

fn log(line: &str) {
    let _ = writeln!(std::io::stderr(), "[intl_v8] {} | {line}", RongJS::name());
}

#[test]
fn v8_answers_hold_on_rong_intl() -> Result<(), String> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let native: bool = ctx
        .eval(Source::from_bytes("typeof globalThis.Intl !== 'undefined'"))
        .map_err(|e| e.to_string())?;
    if native {
        log("skipped: the engine's own Intl answers, not rong_intl");
        return Ok(());
    }
    // An engine without ICU returns the text unchanged; rong_intl's normalize replaces such a
    // one, and is what the normalize cases replay.
    ctx.eval::<()>(Source::from_bytes(
        "String.prototype.normalize = function normalize() { return String(this); };",
    ))
    .map_err(|e| e.to_string())?;
    let data = rong_intl::IntlData::try_from_static_blob(BLOB)
        .and_then(|data| data.with_supplement(SUPPLEMENT))
        .map_err(|e| e.to_string())?;
    rong_intl::configure(&ctx, data, rong_intl::IntlSettings::default());
    rong_intl::init::<RongJS>(&ctx).map_err(|e| e.to_string())?;

    let check: JSFunc = ctx
        .eval(Source::from_bytes(CHECK))
        .map_err(|e| e.to_string())?;
    let entries: JSFunc = ctx
        .eval(Source::from_bytes("(o) => Object.entries(o)"))
        .map_err(|e| e.to_string())?;
    let known = JSObject::from_json_string(&ctx, KNOWN).map_err(|e| e.to_string())?;
    let known: Vec<Vec<String>> = entries.call(None, (known,)).map_err(|e| e.to_string())?;
    let mut known: BTreeMap<String, String> = known
        .into_iter()
        .map(|e| (e[0].clone(), e[1].clone()))
        .collect();

    let mut new = Vec::new();
    let mut listed = 0;
    let mut held = std::collections::BTreeSet::new();
    for (api, fixture) in FIXTURES {
        let cases = JSObject::from_json_string(&ctx, fixture).map_err(|e| e.to_string())?;
        let differs: Vec<Vec<String>> = check
            .call(None, (api.to_string(), cases))
            .map_err(|e| e.to_string())?;
        let mut by_check: BTreeMap<String, usize> = BTreeMap::new();
        for d in &differs {
            let key = format!("{api} | {} | {}", d[0], d[1]);
            *by_check.entry(d[1].clone()).or_default() += 1;
            // A check can differ in several fields; its key is listed once.
            if known.remove(&key).is_some() || held.contains(&key) {
                listed += 1;
                held.insert(key);
            } else {
                new.push(format!(
                    "{key:?}: {:?}",
                    format!("{} | want {}", d[2], d[3])
                ));
            }
        }
        // One case per line, between the header and the closing line.
        let cases = fixture.lines().count().saturating_sub(2);
        log(&format!(
            "{api}: {cases} cases; differing checks {by_check:?}"
        ));
    }
    log(&format!("{listed} known differences hold"));
    for line in &new {
        log(&format!("NEW {line}"));
    }
    for (key, reason) in &known {
        log(&format!(
            "FIXED {key:?} ({reason}): take it out of known-differences.json"
        ));
    }
    if !new.is_empty() || !known.is_empty() {
        return Err(format!(
            "{} new differences from V8, {} known ones now match",
            new.len(),
            known.len()
        ));
    }
    Ok(())
}
