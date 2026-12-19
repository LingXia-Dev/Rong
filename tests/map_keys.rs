//! Map and Set find a key whatever string representation holds its text, and
//! from whichever context of the runtime they are used.

use rong_test::*;

/// Keys past 512 characters are built as ropes; `JSON.parse` and `slice`
/// give flat strings with the same text. Each table has enough records to
/// have many buckets, so a key with another hash would be missed.
const MIXED_STRING_KEYS: &str = r#"
    const big = "x".repeat(600), wide = "中".repeat(600);
    const variants = [
        k => k,
        k => JSON.parse(JSON.stringify(k)),
        k => k.slice(0),
        k => k.slice(0, 300) + k.slice(300),
    ];
    let found = 0, tries = 0;
    for (const tail of [big, wide]) {
        for (const store of variants) {
            for (const look of variants) {
                const m = new Map(), s = new Set();
                for (let i = 0; i < 200; i++) { m.set("other" + i, i); s.add("other" + i); }
                for (let i = 0; i < 20; i++) {
                    const key = "k" + i + "|" + tail;
                    m.set(store(key), i);
                    s.add(store(key));
                }
                for (let i = 0; i < 20; i++) {
                    const key = "k" + i + "|" + tail;
                    tries += 2;
                    if (m.get(look(key)) === i) found++;
                    if (s.has(look(key))) found++;
                }
                if (m.size !== 220 || s.size !== 220) throw new Error("duplicate key");
            }
        }
    }
    found === tries
"#;

#[test]
fn map_and_set_find_a_string_key_however_it_was_built() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    assert!(ctx.eval::<bool>(Source::from_bytes(MIXED_STRING_KEYS))?);
    Ok(())
}

#[test]
fn a_map_finds_its_keys_from_another_context() -> JSResult<()> {
    let rt = RongJS::runtime();
    let a = rt.context();
    let b = rt.context();
    let map: JSObject = a.eval(Source::from_bytes(
        "const m = new Map(); for (let i = 0; i < 100; i++) m.set('k' + i, i); m",
    ))?;
    b.global().set("m", map)?;
    // The method of b's realm on a map made in a.
    let found: i32 = b.eval(Source::from_bytes(
        "let n = 0; for (let i = 0; i < 100; i++) n += Map.prototype.has.call(m, 'k' + i); n",
    ))?;
    assert_eq!(found, 100);
    Ok(())
}

#[test]
fn number_and_object_keys_keep_their_values() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let ok: bool = ctx.eval(Source::from_bytes(
        r#"
        const m = new Map(), objs = [];
        for (let i = 0; i < 5000; i++) { m.set(i, i); m.set(i + 0.5, -i); }
        for (let i = 0; i < 1000; i++) { const o = {}; objs.push(o); m.set(o, i); }
        m.set(-0, "zero"); m.set(NaN, "nan");
        let ok = m.get(0) === "zero" && m.get(NaN) === "nan" && m.size === 11001;
        for (let i = 1; i < 5000; i++) ok = ok && m.get(i) === i && m.get(i + 0.5) === -i;
        objs.forEach((o, i) => { ok = ok && m.get(o) === i; });
        ok
        "#,
    ))?;
    assert!(ok);
    Ok(())
}
