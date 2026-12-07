//! `Held` keeps a value exactly as long as its owner, and never keeps the
//! owner, or the owner's context, alive itself.

use rong_macro::js_class;
use rong_test::*;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(30);

/// Counts its drops; holds one value, `Held` by its own object.
#[js_class]
struct Holder {
    drops: Rc<AtomicUsize>,
    held: Option<Held<JSValue>>,
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl JSClass<JSEngineValue> for Holder {
    const NAME: &'static str = "Holder";

    fn data_constructor() -> Constructor<JSEngineValue> {
        Constructor::new(|| -> JSResult<Holder> {
            Err(HostError::new(rong::error::E_INTERNAL, "Holder is host-made").into())
        })
    }

    fn class_setup(class: &ClassSetup<JSEngineValue>) -> JSResult<()> {
        class.method(
            "hold",
            |this: This<JSObject>, value: JSValue| -> JSResult<()> {
                let held = Held::new(&this, value)?;
                this.borrow_mut::<Holder>()?.held = Some(held);
                Ok(())
            },
        )?;
        class.method(
            "get",
            |ctx: JSContext, this: This<JSObject>| -> JSResult<JSValue> {
                let held = this.borrow::<Holder>()?.held.clone();
                Ok(match held {
                    Some(held) => held.get(&ctx)?.unwrap_or_else(|| JSValue::undefined(&ctx)),
                    None => JSValue::undefined(&ctx),
                })
            },
        )?;
        Ok(())
    }
}

fn collect(runtime: &JSRuntime) {
    runtime.run_gc();
    let _ = runtime.run_engine_timers();
}

fn collect_until(runtime: &JSRuntime, what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < DEADLINE, "{what} never happened");
        collect(runtime);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[inline(never)]
fn make_holder(ctx: &JSContext, drops: &Rc<AtomicUsize>) -> JSObject {
    Class::lookup::<Holder>(ctx)
        .expect("Holder is registered")
        .instance(Holder {
            drops: drops.clone(),
            held: None,
        })
}

/// An owner that holds a closure over itself is collected: the cycle runs
/// through the store's `WeakMap`, which the engine traces.
#[test]
fn an_owner_holding_a_value_that_refers_back_is_collected() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    ctx.register_class::<Holder>().unwrap();
    let drops = Rc::new(AtomicUsize::new(0));

    #[inline(never)]
    fn churn(ctx: &JSContext, drops: &Rc<AtomicUsize>) {
        for _ in 0..50 {
            let holder = make_holder(ctx, drops);
            ctx.global().set("__holder", holder).unwrap();
            ctx.eval::<()>(Source::from_bytes(
                "(h => h.hold(() => [h, new Array(1000).fill(1)]))(__holder); \
                 __holder = undefined;",
            ))
            .unwrap();
        }
    }
    churn(&ctx, &drops);
    collect_until(&runtime, "collecting self-referring holders", || {
        drops.load(Ordering::SeqCst) >= 40
    });
}

/// `get` returns the value while the owner lives, from any context of the
/// runtime, and `set` replaces it.
#[test]
fn get_and_set_follow_the_owner_across_contexts() {
    let runtime = RongJS::runtime();
    let owner_ctx = runtime.context();
    let other_ctx = runtime.context();
    owner_ctx.register_class::<Holder>().unwrap();
    let drops = Rc::new(AtomicUsize::new(0));
    let owner = make_holder(&owner_ctx, &drops);

    let value: JSObject = other_ctx
        .eval(Source::from_bytes("({ from: 'other' })"))
        .unwrap();
    let held = Held::new(&owner, value.clone()).unwrap();
    let got = held.get(&other_ctx).unwrap().expect("owner is alive");
    assert_eq!(got.get::<_, String>("from").unwrap(), "other");

    let primitive: Held<JSValue> = Held::new(&owner, JSValue::from_rust(&owner_ctx, 7)).unwrap();
    assert_eq!(
        primitive
            .get(&owner_ctx)
            .unwrap()
            .unwrap()
            .to_rust::<i32>()
            .unwrap(),
        7
    );
    primitive
        .set(&owner_ctx, JSValue::from_rust(&owner_ctx, "eight"))
        .unwrap();
    assert_eq!(
        primitive
            .get(&owner_ctx)
            .unwrap()
            .unwrap()
            .to_rust::<String>()
            .unwrap(),
        "eight"
    );
}

/// A value made before its owner is held from Rust until adopted, then by the
/// owner alone.
#[test]
fn an_unowned_value_is_held_until_adopted() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    ctx.register_class::<Holder>().unwrap();
    let drops = Rc::new(AtomicUsize::new(0));

    let value: JSObject = ctx.eval(Source::from_bytes("({ n: 1 })")).unwrap();
    let held = Held::unowned(&ctx, value);
    collect(&runtime);
    assert!(held.get(&ctx).unwrap().is_some(), "unowned values stay");

    let owner = make_holder(&ctx, &drops);
    held.adopt(&owner).unwrap();
    held.adopt(&owner).unwrap();
    let got = held.get(&ctx).unwrap().expect("adopted by a live owner");
    assert_eq!(got.get::<_, i32>("n").unwrap(), 1);
}

/// Values given up while their owner lives are freed, not kept until the
/// owner goes: a long-lived target with listener churn stays bounded.
#[test]
fn dropped_handles_free_their_slots() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    ctx.register_class::<Holder>().unwrap();
    let drops = Rc::new(AtomicUsize::new(0));
    let owner = make_holder(&ctx, &drops);
    ctx.global().set("owner", owner.clone()).unwrap();

    #[inline(never)]
    fn churn(ctx: &JSContext, owner: &JSObject, rounds: usize) {
        for _ in 0..rounds {
            let value: JSObject = ctx
                .eval(Source::from_bytes("({ payload: new Array(1000).fill(1) })"))
                .unwrap();
            drop(Held::new(owner, value).unwrap());
        }
        // The last drop is freed on the store's next call.
        let _ = Held::new(owner, JSValue::undefined(ctx)).unwrap();
    }

    churn(&ctx, &owner, 100);
    collect(&runtime);
    let Some(first) = runtime.memory_usage() else {
        return;
    };
    churn(&ctx, &owner, 2000);
    collect(&runtime);
    let after = runtime.memory_usage().unwrap();
    let grown = after.used_bytes.saturating_sub(first.used_bytes);
    assert!(
        grown < 4 * 1024 * 1024,
        "2000 dropped handles kept {grown} bytes"
    );
}

/// A context whose global owns held values is released when dropped.
#[test]
fn held_values_do_not_keep_their_context() {
    rong_test::context_release::assert_released(
        "Held value referring to its owner and global",
        |ctx| {
            ctx.register_class::<Holder>()?;
            let holder = make_holder(ctx, &Rc::new(AtomicUsize::new(0)));
            ctx.global().set("holder", holder)?;
            Ok(())
        },
        "holder.hold({ global: globalThis, me: holder });",
    );
}

static PLAIN_RUNTIME_SHUTDOWNS: AtomicUsize = AtomicUsize::new(0);
static HELD_RUNTIME_SHUTDOWNS: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
struct PlainRuntimeProbe;

impl JSRuntimeService for PlainRuntimeProbe {
    fn on_shutdown(&self) {
        PLAIN_RUNTIME_SHUTDOWNS.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct HeldRuntimeProbe;

impl JSRuntimeService for HeldRuntimeProbe {
    fn on_shutdown(&self) {
        HELD_RUNTIME_SHUTDOWNS.fetch_add(1, Ordering::SeqCst);
    }
}

/// Control for the test below: a runtime that never held a value shuts down
/// when its last handle goes.
#[test]
fn a_runtime_without_held_values_shuts_down() {
    {
        let runtime = RongJS::runtime();
        let ctx = runtime.context();
        ctx.register_class::<Holder>().unwrap();
        let _ = runtime.get_or_init_service::<PlainRuntimeProbe>();
        let _owner = make_holder(&ctx, &Rc::new(AtomicUsize::new(0)));
    }
    assert_eq!(PLAIN_RUNTIME_SHUTDOWNS.load(Ordering::SeqCst), 1);
}

/// The store has a context of its own; that context must not keep the runtime
/// alive once the embedder has dropped every handle to it.
#[test]
fn a_runtime_that_held_values_shuts_down() {
    {
        let runtime = RongJS::runtime();
        let ctx = runtime.context();
        ctx.register_class::<Holder>().unwrap();
        let _ = runtime.get_or_init_service::<HeldRuntimeProbe>();
        let owner = make_holder(&ctx, &Rc::new(AtomicUsize::new(0)));
        let held = Held::new(&owner, JSValue::from_rust(&ctx, 1)).unwrap();
        assert!(held.get(&ctx).unwrap().is_some());
    }
    assert_eq!(
        HELD_RUNTIME_SHUTDOWNS.load(Ordering::SeqCst),
        1,
        "the runtime never shut down: the Held store keeps it alive"
    );
}

/// What of a held value keeps a dropped context: each case narrows
/// `held_values_do_not_keep_their_context` down.
mod released {
    use super::*;

    fn case(label: &str, script: &str) {
        rong_test::context_release::assert_released(
            label,
            |ctx| {
                ctx.register_class::<Holder>()?;
                let holder = make_holder(ctx, &Rc::new(AtomicUsize::new(0)));
                ctx.global().set("holder", holder)?;
                Ok(())
            },
            script,
        );
    }

    /// No host object but the harness's own probe.
    #[test]
    fn nothing_at_all() {
        rong_test::context_release::assert_released("nothing at all", |_| Ok(()), "");
    }

    #[test]
    fn a_holder_that_holds_nothing() {
        case("holder, nothing held", "");
    }

    #[test]
    fn a_held_primitive() {
        case("held primitive", "holder.hold(1);");
    }

    #[test]
    fn a_held_plain_object() {
        case("held plain object", "holder.hold({ n: 1 });");
    }

    #[test]
    fn a_held_value_referring_to_its_owner() {
        case("held value -> owner", "holder.hold({ me: holder });");
    }

    #[test]
    fn a_held_value_referring_to_its_global() {
        case(
            "held value -> global",
            "holder.hold({ global: globalThis });",
        );
    }

    /// No `Held` at all: the same shape in the script's own WeakMap.
    #[test]
    fn a_script_weak_map_value_referring_to_its_global() {
        case(
            "script WeakMap value -> global",
            "const map = new WeakMap(); map.set(holder, { global: globalThis }); \
             globalThis.map = map; globalThis.ref = new WeakRef(holder);",
        );
    }
}
