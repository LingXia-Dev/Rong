//! Contexts of one runtime end in any order, not only the reverse of their
//! creation: an embedder that makes a context per task drops the older one
//! whenever its last value goes, which can be after a newer one started.

use rong_test::context_release::scrub_stack;
use rong_test::*;

fn tag(ctx: &JSContext, name: &str) -> JSResult<()> {
    ctx.eval(Source::from_bytes(format!(
        "globalThis.kept = {{ from: '{name}' }};"
    )))
}

fn read(ctx: &JSContext) -> JSResult<String> {
    ctx.eval(Source::from_bytes("globalThis.kept.from"))
}

#[test]
fn an_older_context_ends_while_a_newer_one_runs() -> JSResult<()> {
    let rt = RongJS::runtime();
    let first = rt.context();
    tag(&first, "first")?;
    let second = rt.context();
    tag(&second, "second")?;

    drop(first);
    assert_eq!(read(&second)?, "second");

    let third = rt.context();
    tag(&third, "third")?;
    drop(second);
    assert_eq!(read(&third)?, "third");
    Ok(())
}

#[test]
fn a_value_outlives_its_context_past_a_newer_one() -> JSResult<()> {
    let rt = RongJS::runtime();
    let first = rt.context();
    tag(&first, "first")?;
    let kept = first.global().get::<_, JSObject>("kept")?;
    let second = rt.context();
    tag(&second, "second")?;
    assert_eq!(kept.get::<_, String>("from")?, "first");

    // A value is only used while its context is open, but it may be the
    // last thing that releases the context, after a newer one started.
    drop(first);
    drop(kept);
    assert_eq!(read(&second)?, "second");
    second.eval::<()>(Source::from_bytes(
        "for (let i = 0; i < 1000; i++) { globalThis.kept = { from: 'second', i }; }",
    ))?;
    assert_eq!(read(&second)?, "second");
    Ok(())
}

#[test]
fn a_context_can_end_inside_a_collection() -> JSResult<()> {
    let rt = RongJS::runtime();
    let second = rt.context();
    let first = rt.context();
    tag(&first, "first")?;
    let kept = first.global().get::<_, JSObject>("kept")?;
    second.global().set(
        "readFirst",
        JSFunc::new(&second, move || kept.get::<_, String>("from"))?,
    )?;
    assert_eq!(
        second.eval::<String>(Source::from_bytes("readFirst()"))?,
        "first"
    );

    // Now the only hold on the first context is this function of the second;
    // collecting it finalizes its closure, which releases the first context.
    drop(first);
    second.eval::<()>(Source::from_bytes("delete globalThis.readFirst;"))?;
    scrub_stack();
    rt.run_gc();
    second.eval::<()>(Source::from_bytes(
        "for (let i = 0; i < 1000; i++) { globalThis.kept = { from: 'second', i }; }",
    ))?;
    scrub_stack();
    rt.run_gc();
    assert_eq!(read(&second)?, "second");
    Ok(())
}
