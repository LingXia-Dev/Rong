//! Contexts and runtimes on one thread can end in any order.

use rong_test::context_release::scrub_stack;
use rong_test::*;
use std::cell::RefCell;
use std::sync::Arc;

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

fn check_survivor(second: &JSContext) -> JSResult<()> {
    assert_eq!(read(second)?, "second");
    let third = RongJS::runtime().context();
    tag(&third, "third")?;
    second.runtime().run_pending_jobs();
    second.runtime().run_gc();
    second.runtime().run_engine_timers();
    assert_eq!(read(second)?, "second");
    assert_eq!(read(&third)?, "third");
    Ok(())
}

#[test]
fn an_older_runtime_ends_first() -> JSResult<()> {
    let first = RongJS::runtime().context();
    tag(&first, "first")?;
    let second = RongJS::runtime().context();
    tag(&second, "second")?;

    drop(first);
    check_survivor(&second)
}

#[test]
fn values_of_two_runtimes_differ() -> JSResult<()> {
    let first = RongJS::runtime().context();
    tag(&first, "same")?;
    let second = RongJS::runtime().context();
    tag(&second, "same")?;
    // JavaScriptCore compares values of one VM only.
    if cfg!(target_env = "ohos") {
        let ours: JSValue = first.global().get("kept")?;
        let theirs: JSValue = second.global().get("kept")?;
        assert!(ours != theirs);
        assert!(ours == first.global().get::<_, JSValue>("kept")?);
    }
    Ok(())
}

#[test]
fn a_callback_drives_an_older_runtime_before_it_ends() -> JSResult<()> {
    let first = RongJS::runtime().context();
    tag(&first, "first")?;
    let second = RongJS::runtime().context();
    tag(&second, "second")?;

    let older = first.clone();
    second.global().set(
        "readFirst",
        JSFunc::new_once(&second, move || read(&older))?,
    )?;
    let both: String = second.eval(Source::from_bytes("readFirst() + '/' + kept.from"))?;
    assert_eq!(both, "first/second");

    drop(first);
    check_survivor(&second)
}

#[test]
fn a_callback_releases_another_runtimes_last_value() -> JSResult<()> {
    let first = RongJS::runtime().context();
    tag(&first, "first")?;
    let kept = first.global().get::<_, JSObject>("kept")?;
    // The first env owns the only strong reference through a native function.
    let marker = Arc::new(());
    let alive = Arc::downgrade(&marker);
    kept.set(
        "marker",
        JSFunc::new(&first, move || {
            let _ = &marker;
        })?,
    )?;

    let second = RongJS::runtime().context();
    tag(&second, "second")?;
    drop(first);

    let during = alive.clone();
    second.global().set(
        "release",
        JSFunc::new_once(&second, move || {
            drop(kept);
            during.upgrade().is_some()
        })?,
    )?;
    let after: String = second.eval(Source::from_bytes(
        "globalThis.pending = release(); kept.from",
    ))?;
    assert_eq!(after, "second");
    if cfg!(target_env = "ohos") {
        assert!(
            alive.upgrade().is_none(),
            "teardown still pending after eval"
        );
        assert!(
            second.global().get::<_, bool>("pending")?,
            "closed inside the callback"
        );
    }
    check_survivor(&second)
}

#[test]
fn thread_exit_releases_the_last_values_of_two_runtimes() {
    thread_local! {
        static KEPT: RefCell<Vec<JSObject>> = const { RefCell::new(Vec::new()) };
    }

    std::thread::spawn(|| {
        // The engine's thread-locals come first and go first: these values drop last.
        drop(RongJS::runtime().context());
        KEPT.with(|kept| {
            for _ in 0..2 {
                let ctx = RongJS::runtime().context();
                kept.borrow_mut().push(ctx.global());
            }
        });
    })
    .join()
    .unwrap();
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

/// An embedder's own raw scopes: the runtime used before them stays beneath its script.
#[cfg(target_env = "ohos")]
#[test]
fn a_callback_of_a_raw_call_uses_another_runtime() -> JSResult<()> {
    use rong_core::JSContextImpl;
    use rong_jsvm_sys as sys;
    use std::ptr;

    let second = RongJS::runtime().context();
    tag(&second, "second")?;
    let first = RongJS::runtime().context();
    let older = first.clone();
    let own = second.clone();
    second.global().set(
        "readBoth",
        JSFunc::new_once(&second, move || {
            Ok::<_, RongJSError>(format!("{}/{}", read(&older)?, read(&own)?))
        })?,
    )?;
    tag(&first, "first")?;

    unsafe {
        let env: sys::JSVM_Env = *second.as_ref().as_raw();
        let (mut vm, mut vm_scope) = (ptr::null_mut(), ptr::null_mut());
        let (mut env_scope, mut handles) = (ptr::null_mut(), ptr::null_mut());
        sys::OH_JSVM_GetVM(env, &mut vm);
        sys::OH_JSVM_OpenVMScope(vm, &mut vm_scope);
        sys::OH_JSVM_OpenEnvScope(env, &mut env_scope);
        sys::OH_JSVM_OpenHandleScope(env, &mut handles);

        let source = "globalThis.both = readBoth(); globalThis.after = { from: 'second' };";
        let (mut text, mut script, mut result) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut rejected = false;
        sys::OH_JSVM_CreateStringUtf8(env, source.as_ptr().cast(), source.len(), &mut text);
        sys::OH_JSVM_CompileScript(env, text, ptr::null(), 0, true, &mut rejected, &mut script);
        let ran = sys::OH_JSVM_RunScript(env, script, &mut result);

        sys::OH_JSVM_CloseHandleScope(env, handles);
        sys::OH_JSVM_CloseEnvScope(env, env_scope);
        sys::OH_JSVM_CloseVMScope(vm, vm_scope);
        assert_eq!(ran, sys::JSVM_Status_JSVM_OK);
    }
    assert_eq!(second.global().get::<_, String>("both")?, "first/second");

    drop(first);
    check_survivor(&second)
}
