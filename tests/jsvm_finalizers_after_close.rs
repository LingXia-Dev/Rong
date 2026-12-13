//! JSVM frees a host function's callback with its env, so a FinalizationRegistry cleanup the
//! engine runs after the env is gone must not reach one: the env seals its registries first and
//! a late cleanup returns at once.
#![cfg(all(target_env = "ohos", feature = "jsvm"))]

use rong_test::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const CHURN: &str = "(() => { let a = []; for (let i = 0; i < 50000; i++) a.push({ i, s: 'x' + i }); return a.length; })()";

#[test]
fn a_registry_cleans_up_while_its_env_lives() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    ctx.global().set(
        "note",
        JSFunc::new(&ctx, move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })?,
    )?;
    ctx.eval::<()>(Source::from_bytes(
        "globalThis.registry = new FinalizationRegistry(() => note());\
         (() => { for (let i = 0; i < 2000; i++) registry.register({ i }, i); })();",
    ))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while calls.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "no cleanup ran while the env lived"
        );
        ctx.eval::<u32>(Source::from_bytes(CHURN))?;
        rt.run_gc();
        rt.run_engine_timers();
        std::thread::sleep(Duration::from_millis(10));
    }
    let shape: String = ctx.eval(Source::from_bytes(
        "const thrown = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };\
         [registry instanceof FinalizationRegistry,\
          FinalizationRegistry.prototype.constructor === FinalizationRegistry,\
          Object.getPrototypeOf(FinalizationRegistry) === Function.prototype,\
          Object.getPrototypeOf(registry) === FinalizationRegistry.prototype,\
          FinalizationRegistry.name, FinalizationRegistry.length,\
          thrown(() => new FinalizationRegistry(1)), thrown(() => FinalizationRegistry(() => {}))].join()",
    ))?;
    assert_eq!(
        shape, "true,true,true,true,FinalizationRegistry,1,TypeError,TypeError",
        "the sealed registry has the standard's shape and hides the engine's own"
    );
    Ok(())
}

/// Each env's cleanups count into memory the host holds, so a cleanup that runs is seen even
/// when its host call is refused, and even after its env is gone.
fn counting_registry(rt: &JSRuntime, targets: u32) -> JSResult<(JSContext, SharedBytes)> {
    let ctx = rt.context();
    let (buffer, seen) = JSArrayBuffer::new_shared(&ctx, 4)?;
    ctx.global().set("seen", buffer)?;
    ctx.global().set("note", JSFunc::new(&ctx, || {})?)?;
    ctx.eval::<()>(Source::from_bytes(format!(
        "const count = new Uint32Array(seen);\
         globalThis.registry = new FinalizationRegistry(() => {{ count[0]++; note(); }});\
         (() => {{ for (let i = 0; i < {targets}; i++) registry.register({{ i }}, i); }})();"
    )))?;
    Ok((ctx, seen))
}

#[test]
fn a_cleanup_after_its_env_closed_does_not_run() -> JSResult<()> {
    let rt = RongJS::runtime();
    let (closed, late) = counting_registry(&rt, 20000)?;
    // Collected while the registry lives, its cleanups are queued before the env closes.
    for _ in 0..4 {
        closed.eval::<u32>(Source::from_bytes(CHURN))?;
    }
    rt.run_gc();
    let before = late.u32_at(0).load(Ordering::SeqCst);
    drop(closed);

    // A live env's registry under the same pump shows cleanups do come due meanwhile.
    let (live, due) = counting_registry(&rt, 2000)?;
    for _ in 0..200 {
        live.eval::<u32>(Source::from_bytes(CHURN))?;
        rt.run_gc();
        rt.run_engine_timers();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        due.u32_at(0).load(Ordering::SeqCst) > 0,
        "no cleanup came due on the live env"
    );
    assert_eq!(
        late.u32_at(0).load(Ordering::SeqCst),
        before,
        "a closed env's cleanup ran"
    );
    assert_eq!(live.eval::<u32>(Source::from_bytes("1 + 1"))?, 2);
    Ok(())
}
