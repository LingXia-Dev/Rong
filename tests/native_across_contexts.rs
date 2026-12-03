//! A native function or class instance made in one context works when script
//! in another context of the same runtime calls it.

use rong_macro::{js_class, js_method};
use rong_test::*;

#[js_class]
struct Counter {
    count: i32,
}

#[js_class]
impl Counter {
    #[js_method(constructor)]
    fn new() -> Self {
        Self { count: 0 }
    }

    #[js_method]
    fn inc(&mut self) -> i32 {
        self.count += 1;
        self.count
    }
}

#[test]
fn a_native_function_runs_when_another_context_calls_it() -> JSResult<()> {
    let rt = RongJS::runtime();
    let a = rt.context();
    let b = rt.context();
    b.global().set(
        "double",
        JSFunc::new(&a, |n: i32| -> JSResult<i32> { Ok(n * 2) })?,
    )?;
    assert_eq!(b.eval::<i32>(Source::from_bytes("double(21)"))?, 42);
    // Called from the context made first, too.
    a.global().set(
        "triple",
        JSFunc::new(&b, |n: i32| -> JSResult<i32> { Ok(n * 3) })?,
    )?;
    assert_eq!(a.eval::<i32>(Source::from_bytes("triple(14)"))?, 42);
    Ok(())
}

#[test]
fn a_native_function_runs_as_a_promise_job_of_another_context() {
    async_run!(|a: JSContext| async move {
        let b = a.runtime().context();
        let seen = std::rc::Rc::new(std::cell::Cell::new(0));
        let record = seen.clone();
        b.global().set(
            "record",
            JSFunc::new(&a, move |n: i32| -> JSResult<()> {
                record.set(n);
                Ok(())
            })?,
        )?;
        eval_in(&b, "Promise.resolve(7).then(record)")?;
        b.runtime().run_pending_jobs();
        assert_eq!(seen.get(), 7);
        Ok(())
    });
}

#[test]
fn a_class_instance_works_in_a_context_that_did_not_register_it() -> JSResult<()> {
    let rt = RongJS::runtime();
    let a = rt.context();
    let b = rt.context();
    a.register_class::<Counter>()?;
    let counter: JSObject = a.eval(Source::from_bytes("new Counter()"))?;
    b.global().set("counter", counter)?;
    assert_eq!(
        b.eval::<i32>(Source::from_bytes("counter.inc(); counter.inc()"))?,
        2
    );
    Ok(())
}

#[test]
fn a_class_instance_from_another_context_is_its_own_class_there_too() -> JSResult<()> {
    let rt = RongJS::runtime();
    let a = rt.context();
    let b = rt.context();
    a.register_class::<Counter>()?;
    b.register_class::<Counter>()?;
    let counter: JSObject = a.eval(Source::from_bytes("new Counter()"))?;
    b.global().set("counter", counter)?;
    assert_eq!(b.eval::<i32>(Source::from_bytes("counter.inc()"))?, 1);
    // B's own prototype method, applied to A's instance.
    assert_eq!(
        b.eval::<i32>(Source::from_bytes("Counter.prototype.inc.call(counter)"))?,
        2
    );
    // Not every object passes: a plain one is still refused.
    let refused = b.eval::<i32>(Source::from_bytes("Counter.prototype.inc.call({})"));
    assert!(refused.is_err());
    Ok(())
}

fn eval_in(ctx: &JSContext, code: &str) -> JSResult<()> {
    ctx.eval::<JSValue>(Source::from_bytes(code)).map(|_| ())
}
