//! An engine can run a context's deferred FinalizationRegistry cleanup after the context closed:
//! JavaScriptCore schedules it at a collection and runs it from a run-loop timer. A host call
//! that cleanup makes throws, ending the job, instead of aborting the process.
//!
//! Only system JavaScriptCore defers cleanups past a context's close in a way a test can drive;
//! QuickJS runs them while the context lives, so it never reaches the path.
#![cfg(all(
    any(
        feature = "primary-jscore",
        all(
            feature = "jscore",
            not(feature = "primary-quickjs"),
            not(feature = "primary-jsvm")
        )
    ),
    target_vendor = "apple",
    not(feature = "jscore-source")
))]

use rong_macro::js_class;
use rong_test::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Allocates enough that the engine collects while the context is still open,
/// so cleanups for the registered targets are due before it closes.
const CHURN: &str = "(() => { let a = []; for (let i = 0; i < 50000; i++) a.push({ i, s: 'x' + i }); return a.length; })()";

#[js_class]
struct Made {
    _made: bool,
}

impl JSClass<JSEngineValue> for Made {
    const NAME: &'static str = "Made";

    fn data_constructor() -> Constructor<JSEngineValue> {
        Constructor::new(|| Made { _made: true })
    }

    fn class_setup(_class: &ClassSetup<JSEngineValue>) -> JSResult<()> {
        Ok(())
    }
}

#[test]
fn a_cleanup_after_its_context_closed_throws_at_its_first_host_call() -> JSResult<()> {
    let rt = RongJS::runtime();
    let calls = Arc::new(AtomicUsize::new(0));
    let closed = rt.context();
    closed.register_class::<Made>()?;
    let counted = Arc::clone(&calls);
    closed.global().set(
        "note",
        JSFunc::new(&closed, move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })?,
    )?;
    // Each cleanup first constructs a host class (the constructor path), then calls a host
    // function (the call path); after the close, the construction throws and ends the job.
    closed.eval::<()>(Source::from_bytes(
        "globalThis.registry = new FinalizationRegistry(() => { try { new Made(); } catch {} note(); });\
         (() => { for (let i = 0; i < 20000; i++) registry.register({ i }, i); })();",
    ))?;
    for _ in 0..4 {
        closed.eval::<u32>(Source::from_bytes(CHURN))?;
    }
    let before = calls.load(Ordering::SeqCst);
    let reached_before = calls_after_close();
    drop(closed);

    let other = rt.context();
    let deadline = Instant::now() + Duration::from_secs(20);
    while calls_after_close() == reached_before {
        assert!(
            Instant::now() < deadline,
            "no deferred cleanup ran after the context closed"
        );
        other.eval::<u32>(Source::from_bytes(CHURN))?;
        rt.run_gc();
        rt.run_engine_timers();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "a host function ran in a closed context"
    );
    assert_eq!(other.eval::<u32>(Source::from_bytes("1 + 1"))?, 2);
    Ok(())
}
