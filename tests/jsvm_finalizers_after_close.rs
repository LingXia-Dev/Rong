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

#[test]
fn registrations_keep_the_standards_semantics() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let seen: String = ctx.eval(Source::from_bytes(
        "const thrown = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };\
         const r = new FinalizationRegistry(() => {});\
         const target = {}, token = {}, other = {};\
         r.register(target, 'a', token); r.register({}, 'b', token); r.register({}, 'c');\
         [r.unregister(token), r.unregister(token), r.unregister(other),\
          thrown(() => r.register(target, target)), thrown(() => r.register(1, 'x')),\
          thrown(() => r.register({}, 'x', 1)), thrown(() => r.unregister(1)),\
          FinalizationRegistry.prototype.register.length, FinalizationRegistry.prototype.unregister.length,\
          (() => { let read = 0; Object.defineProperty(Object.prototype, 2, { get() { read++; return token; }, configurable: true });\
            r.register({}, 'e'); delete Object.prototype[2]; return read + ':' + r.unregister(token); })()].join()",
    ))?;
    assert_eq!(
        seen, "true,false,false,TypeError,TypeError,TypeError,TypeError,2,1,0:false",
        "an omitted token reads nothing inherited"
    );
    Ok(())
}

#[test]
fn a_registry_keeps_one_record_whichever_env_calls_it() -> JSResult<()> {
    let rt = RongJS::runtime();
    let owner = rt.context();
    let other = rt.context();
    let registry: JSObject = owner.eval(Source::from_bytes(
        "globalThis.mine = new FinalizationRegistry(() => {}); mine",
    ))?;
    other.global().set("foreign", registry)?;
    // Registered through one env's methods, unregistered through the other's, both ways.
    other.eval::<()>(Source::from_bytes(
        "globalThis.t1 = {}; FinalizationRegistry.prototype.register.call(foreign, {}, 'a', t1);",
    ))?;
    let t1: JSObject = other.eval(Source::from_bytes("t1"))?;
    owner.global().set("t1", t1)?;
    assert!(owner.eval::<bool>(Source::from_bytes("mine.unregister(t1)"))?);
    owner.eval::<()>(Source::from_bytes(
        "globalThis.t2 = {}; mine.register({}, 'b', t2);",
    ))?;
    let t2: JSObject = owner.eval(Source::from_bytes("t2"))?;
    other.global().set("t2", t2)?;
    let seen: String = other.eval(Source::from_bytes(
        "const { unregister } = FinalizationRegistry.prototype;\
         const thrown = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };\
         [unregister.call(foreign, t2), unregister.call(foreign, t2),\
          thrown(() => unregister.call({}, t2)), thrown(() => unregister.call(new Proxy(foreign, {}), t2))].join()",
    ))?;
    assert_eq!(seen, "true,false,TypeError,TypeError");
    let receivers: String = other.eval(Source::from_bytes(
        "(() => { const { register } = FinalizationRegistry.prototype;\
         let traps = 0;\
         const watched = new Proxy(foreign, { getOwnPropertyDescriptor(t, k) { traps++; return Reflect.getOwnPropertyDescriptor(t, k); } });\
         return [thrown(() => register.call({}, {}, 'x')), thrown(() => register.call(watched, {}, 'x')),\
          thrown(() => FinalizationRegistry.prototype.unregister.call(watched, {})), traps,\
          (() => { try { register.call(foreign, 1, 'x'); } catch (e) { return e instanceof TypeError; } })(),\
          (() => { try { FinalizationRegistry.prototype.unregister.call(foreign, 1); } catch (e) { return e instanceof TypeError; } })()].join(); })()",
    ))?;
    assert_eq!(
        receivers, "TypeError,TypeError,TypeError,0,true,true",
        "a non-registry is refused before any trap runs"
    );
    Ok(())
}

#[test]
fn cancelling_survives_a_patched_array_prototype() -> JSResult<()> {
    let rt = RongJS::runtime();
    let (closed, late) = counting_registry(&rt, 0)?;
    // Page code may patch what a snapshot into an array would go through.
    closed.eval::<()>(Source::from_bytes(
        "Object.defineProperty(Array.prototype, 0, { set() {}, configurable: true });\
         globalThis.kept = new Set(); for (let i = 0; i < 64; i++) { const o = { i }; kept.add(o); registries[i % 16].register(o, i); }",
    ))?;
    // A surviving env keeps the targets and the registries; no Rust handle keeps the owner.
    let other = rt.context();
    let kept: JSObject = closed.eval(Source::from_bytes("kept"))?;
    other.global().set("kept", kept)?;
    let registries: JSObject = closed.eval(Source::from_bytes("registries"))?;
    other.global().set("registries", registries)?;
    drop(closed);
    // The targets die after their env is gone: a registration left behind would schedule a
    // cleanup that enters the dead env.
    other.eval::<()>(Source::from_bytes("kept.clear();"))?;
    for _ in 0..100 {
        other.eval::<u32>(Source::from_bytes(CHURN))?;
        rt.run_gc();
        rt.run_engine_timers();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        late.u32_at(0).load(Ordering::SeqCst),
        0,
        "a closed env's cleanup ran"
    );
    assert_eq!(other.eval::<u32>(Source::from_bytes("1 + 1"))?, 2);
    Ok(())
}

#[test]
fn a_token_reused_after_its_cleanups_unregisters_nothing() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    ctx.eval::<()>(Source::from_bytes(
        "globalThis.done = 0; globalThis.token = {};\
         globalThis.registry = new FinalizationRegistry(() => done++);\
         (() => { for (let i = 0; i < 2000; i++) registry.register({ i }, i, token); })();",
    ))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while ctx.eval::<u32>(Source::from_bytes("done"))? < 2000 {
        assert!(Instant::now() < deadline, "the cleanups did not all run");
        ctx.eval::<u32>(Source::from_bytes(CHURN))?;
        rt.run_gc();
        rt.run_engine_timers();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!ctx.eval::<bool>(Source::from_bytes("registry.unregister(token)"))?);
    Ok(())
}

#[test]
fn a_cleanup_gets_its_held_value() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    ctx.eval::<()>(Source::from_bytes(
        "globalThis.held = [];\
         globalThis.registry = new FinalizationRegistry((h) => held.push(h));\
         (() => { for (let i = 0; i < 2000; i++) registry.register({ i }, 'h' + i); })();",
    ))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let first: String = ctx.eval(Source::from_bytes("held.length ? String(held[0]) : ''"))?;
        if !first.is_empty() {
            assert!(
                first.starts_with('h'),
                "a cleanup got {first}, not its held value"
            );
            return Ok(());
        }
        assert!(
            Instant::now() < deadline,
            "no cleanup ran while the env lived"
        );
        ctx.eval::<u32>(Source::from_bytes(CHURN))?;
        rt.run_gc();
        rt.run_engine_timers();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Each env's cleanups count into memory the host holds, so a cleanup that runs is seen even
/// when its host call is refused, and even after its env is gone. Its registries are many, as
/// each engine task cleans up one.
fn counting_registry(rt: &JSRuntime, targets: u32) -> JSResult<(JSContext, SharedBytes)> {
    let ctx = rt.context();
    let (buffer, seen) = JSArrayBuffer::new_shared(&ctx, 4)?;
    ctx.global().set("seen", buffer)?;
    ctx.global().set("note", JSFunc::new(&ctx, || {})?)?;
    ctx.eval::<()>(Source::from_bytes(format!(
        "const count = new Uint32Array(seen);\
         globalThis.registries = Array.from({{ length: 16 }}, () => new FinalizationRegistry(() => {{ count[0]++; note(); }}));\
         (() => {{ for (let i = 0; i < {targets}; i++) registries[i % 16].register({{ i }}, i); }})();"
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
