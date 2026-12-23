use rong_test::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const START_FUNCTION: &str = "__rongInterruptTestStarted";
const BUSY_LOOP: &str = "__rongInterruptTestStarted(); while (true) {}";
/// Generous bound: interruption should land within the engine's polling
/// quantum (QuickJS counts instructions, JSC's watchdog fires every 100ms).
const PREEMPT_DEADLINE: Duration = Duration::from_secs(10);

struct RuntimeThread<T> {
    interrupt: InterruptHandle,
    started_rx: mpsc::Receiver<()>,
    result_rx: mpsc::Receiver<T>,
    join: thread::JoinHandle<()>,
}

impl<T> RuntimeThread<T> {
    fn wait_until_js_started(&self) {
        self.started_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .expect("JavaScript must enter the busy-loop fixture");
    }

    fn finish(self) -> T {
        let result = self
            .result_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .expect("runtime thread must finish after interruption");
        self.join.join().expect("runtime thread must not panic");
        result
    }
}

fn install_start_notifier(ctx: &JSContext, started_tx: mpsc::Sender<()>) -> JSResult<()> {
    ctx.global().set(
        START_FUNCTION,
        JSFunc::new(ctx, move || {
            let _ = started_tx.send(());
        })?,
    )?;
    Ok(())
}

/// Run `f` with a fresh runtime on a dedicated thread. The installed host
/// callback signals only after eval's cooperative pre-check has completed and
/// JavaScript is about to enter the busy loop.
fn on_runtime_thread<T: Send + 'static>(
    f: impl FnOnce(&JSContext) -> T + Send + 'static,
) -> RuntimeThread<T> {
    let (interrupt_tx, interrupt_rx) = mpsc::channel();
    let (started_tx, started_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let runtime = RongJS::runtime();
        let ctx = runtime.context();
        install_start_notifier(&ctx, started_tx).expect("start notifier must be installed");
        interrupt_tx
            .send(runtime.interrupt_handle())
            .expect("interrupt receiver must remain alive");
        let _ = result_tx.send(f(&ctx));
    });
    RuntimeThread {
        interrupt: interrupt_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .expect("runtime must publish its interrupt handle"),
        started_rx,
        result_rx,
        join,
    }
}

fn engine_is_preemptive() -> bool {
    let runtime = RongJS::runtime();
    runtime.interrupt_handle().mode().is_preemptive()
}

// `RongJS` is the primary engine, which with several engine features enabled is
// not simply whichever feature is on; these cfgs follow `src/lib.rs`.
#[cfg(any(
    // Primary is QuickJS.
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm")),
    // Primary is JavaScriptCore with native preemption.
    all(
        any(
            feature = "primary-jscore",
            all(
                feature = "jscore",
                not(feature = "primary-quickjs"),
                not(feature = "primary-jsvm")
            )
        ),
        any(
            feature = "jscore-interrupt",
            feature = "jscore-source",
            not(any(target_os = "macos", target_os = "ios"))
        )
    )
))]
#[test]
fn configured_engine_reports_native_preemption() {
    let runtime = RongJS::runtime();
    assert_eq!(
        runtime.interrupt_handle().mode(),
        InterruptMode::Preemptive,
        "this feature configuration promises native preemption"
    );
}

#[test]
fn interrupt_mode_and_scoped_requests_are_explicit() {
    let unbound = InterruptHandle::new();
    assert_eq!(unbound.mode(), InterruptMode::Unbound);

    let runtime = RongJS::runtime();
    assert_ne!(runtime.interrupt_handle().mode(), InterruptMode::Unbound);

    let interrupt = InterruptHandle::new();
    let first = interrupt.interrupt_scoped();
    let second = interrupt.interrupt_scoped();
    assert!(interrupt.is_interrupted());

    drop(first);
    assert!(
        interrupt.is_interrupted(),
        "one owner must not clear another owner's request"
    );

    interrupt.interrupt();
    drop(second);
    assert!(
        interrupt.is_interrupted(),
        "dropping a scoped request must preserve a persistent request"
    );

    interrupt.clear();
    assert!(!interrupt.is_interrupted());
}

#[test]
fn busy_loop_is_preempted() {
    if !engine_is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return;
    }

    let worker = on_runtime_thread(|ctx| {
        ctx.eval::<JSValue>(Source::from_bytes(BUSY_LOOP))
            .expect_err("busy loop must be interrupted")
            .is_interrupted()
    });

    worker.wait_until_js_started();
    worker.interrupt.interrupt();
    let errored = worker.finish();
    assert!(errored, "interrupted busy loop must surface an error");
}

#[test]
fn busy_loop_cannot_catch_the_interruption() {
    if !engine_is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return;
    }

    // The termination error must not be swallowed by JS-level try/catch.
    let worker = on_runtime_thread(|ctx| {
        ctx.eval::<JSValue>(Source::from_bytes(
            "try { __rongInterruptTestStarted(); while (true) {} } catch (e) { 'caught' }",
        ))
        .is_err()
    });

    worker.wait_until_js_started();
    worker.interrupt.interrupt();
    assert!(worker.finish());
}

#[test]
fn interrupted_runtime_rejects_new_evaluations() {
    // Cooperative layer: applies on every engine, preemption or not.
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let interrupt = runtime.interrupt_handle();

    interrupt.interrupt();
    let error = ctx
        .eval::<JSValue>(Source::from_bytes("1 + 1"))
        .expect_err("eval while interrupted must fail");
    assert!(error.is_interrupted(), "unexpected error: {error:?}");
    assert_eq!(error.code(), Some(error::E_INTERRUPTED));
}

#[test]
fn clear_resumes_execution() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let interrupt = runtime.interrupt_handle();

    interrupt.interrupt();
    assert!(ctx.eval::<JSValue>(Source::from_bytes("1 + 1")).is_err());

    interrupt.clear();
    let result: i32 = ctx
        .eval(Source::from_bytes("40 + 2"))
        .expect("eval after clear must succeed");
    assert_eq!(result, 42);
}

#[test]
fn preempted_runtime_recovers_after_clear() {
    if !engine_is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return;
    }

    let (preempted_tx, preempted_rx) = mpsc::channel();
    let worker = on_runtime_thread(move |ctx| {
        // First eval is preempted…
        let preempted = ctx.eval::<JSValue>(Source::from_bytes(BUSY_LOOP)).is_err();
        let _ = preempted_tx.send(preempted);
        // …then, once cleared, the same context keeps working.
        loop {
            match ctx.eval::<i32>(Source::from_bytes("6 * 7")) {
                Ok(value) => return value,
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    });

    worker.wait_until_js_started();
    worker.interrupt.interrupt();
    assert!(
        preempted_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .expect("the first eval must finish after interruption")
    );
    worker.interrupt.clear();

    assert_eq!(worker.finish(), 42);
}

#[test]
fn worker_interrupt_breaks_busy_task_and_recovers() {
    if !engine_is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return;
    }

    let rong = Rong::<RongJS>::builder()
        .shared()
        .workers(1)
        .build()
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let worker = rong.worker(0).unwrap();
        let interrupt = worker.interrupt_handle();

        // Exercise the same worker twice so clear/re-arm behavior is covered.
        for attempt in 1..=2 {
            let (started_tx, started_rx) = mpsc::channel();
            let handle = worker
                .spawn(
                    async move |runtime: JSRuntime, _receiver| -> JSResult<bool> {
                        let ctx = runtime.context();
                        install_start_notifier(&ctx, started_tx)?;
                        Ok(ctx.eval::<JSValue>(Source::from_bytes(BUSY_LOOP)).is_err())
                    },
                )
                .await
                .unwrap();

            if started_rx.recv_timeout(PREEMPT_DEADLINE).is_err() {
                interrupt.interrupt();
                std::mem::forget(rong);
                panic!("worker busy-loop fixture {attempt} did not start");
            }
            interrupt.interrupt();

            let preempted = match tokio::time::timeout(PREEMPT_DEADLINE, handle.join()).await {
                Ok(result) => result.unwrap(),
                Err(_) => {
                    // A broken native hook leaves the worker in non-yielding JS;
                    // leaking the failed pool keeps test teardown from joining it.
                    std::mem::forget(rong);
                    panic!("worker busy task {attempt} survived interruption");
                }
            };
            assert!(preempted);
            interrupt.clear();
        }

        // The worker survives repeated interruption and runs another task.
        let value = worker
            .call(
                async move |runtime: JSRuntime, _receiver| -> JSResult<i32> {
                    let ctx = runtime.context();
                    ctx.eval::<i32>(Source::from_bytes("6 * 7"))
                },
            )
            .await
            .unwrap();
        assert_eq!(value, 42);
    });
}

#[test]
fn worker_timeout_is_typed_scoped_and_recoverable() {
    let rong = Rong::<RongJS>::builder()
        .shared()
        .workers(1)
        .build()
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let worker = rong.worker(0).unwrap();
        assert_eq!(worker.interrupt_mode(), worker.interrupt_handle().mode());

        let error = worker
            .call_with_timeout(
                Duration::from_millis(50),
                async move |_runtime: JSRuntime, _receiver| -> JSResult<()> {
                    std::future::pending::<()>().await;
                    Ok(())
                },
            )
            .await
            .expect_err("pending task must time out");
        assert!(error.is_timeout(), "unexpected error: {error:?}");
        assert_eq!(error.code(), Some(error::E_TIMEOUT));

        let value = tokio::time::timeout(
            PREEMPT_DEADLINE,
            worker.call(
                async move |runtime: JSRuntime, _receiver| -> JSResult<i32> {
                    runtime.context().eval::<i32>(Source::from_bytes("40 + 2"))
                },
            ),
        )
        .await
        .expect("worker must become reusable after timeout")
        .unwrap();
        assert_eq!(value, 42);
        assert!(!worker.interrupt_handle().is_interrupted());
    });
}

#[test]
fn queued_timeout_does_not_interrupt_the_running_task() {
    let rong = Rong::<RongJS>::builder()
        .shared()
        .workers(1)
        .build()
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let worker = rong.worker(0).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let running = worker
            .spawn(
                async move |_runtime: JSRuntime, _receiver| -> JSResult<i32> {
                    let _ = started_tx.send(());
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    Ok(7)
                },
            )
            .await
            .unwrap();
        started_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .expect("first task must be running");

        let queued_ran = Arc::new(AtomicBool::new(false));
        let queued_ran_in_task = queued_ran.clone();
        let error = worker
            .call_with_timeout(
                Duration::from_millis(20),
                async move |_runtime: JSRuntime, _receiver| -> JSResult<()> {
                    queued_ran_in_task.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("queued task must time out");
        assert!(error.is_timeout());

        assert_eq!(running.join().await.unwrap(), 7);
        worker.join().await.unwrap();
        assert!(
            !queued_ran.load(Ordering::SeqCst),
            "a task that timed out in the queue must never start"
        );
    });
}

#[test]
fn pool_timeout_includes_waiting_for_an_idle_worker() {
    let rong = Rong::<RongJS>::builder()
        .shared()
        .workers(1)
        .build()
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let worker = rong.worker(0).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let running = worker
            .spawn(
                async move |_runtime: JSRuntime, _receiver| -> JSResult<()> {
                    let _ = started_tx.send(());
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    Ok(())
                },
            )
            .await
            .unwrap();
        started_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .expect("worker must be occupied");

        let queued_ran = Arc::new(AtomicBool::new(false));
        let queued_ran_in_task = queued_ran.clone();
        let error = rong
            .call_with_timeout(
                Duration::from_millis(20),
                async move |_runtime: JSRuntime, _receiver| -> JSResult<()> {
                    queued_ran_in_task.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("pool dispatch wait must count toward the timeout");
        assert!(error.is_timeout());

        running.join().await.unwrap();
        rong.join().await.unwrap();
        assert!(!queued_ran.load(Ordering::SeqCst));
        assert_eq!(rong.free_workers_count(), 1);
    });
}

#[test]
fn pinned_timeout_is_typed_and_recoverable() {
    let rong = Rong::<RongJS>::builder()
        .pinned::<u64, usize>()
        .workers(1)
        .build()
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let error = rong
            .call_with_timeout(
                Duration::from_millis(50),
                7,
                async move |_runtime: JSRuntime, _key, state, _receiver| {
                    std::future::pending::<()>().await;
                    (Ok::<(), RongJSError>(()), state)
                },
            )
            .await
            .expect_err("pending pinned task must time out");
        assert!(error.is_timeout());

        let value = tokio::time::timeout(
            PREEMPT_DEADLINE,
            rong.call(7, async move |_runtime, _key, state, _receiver| {
                let value = state.unwrap_or_default() + 1;
                (Ok::<usize, RongJSError>(value), Some(value))
            }),
        )
        .await
        .expect("pinned worker must become reusable after timeout")
        .unwrap();
        assert_eq!(value, 1);
    });
}

// Primary is QuickJS.
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn interrupted_runtime_drop_preempts_pending_jobs() {
    let (done_tx, done_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let runtime = RongJS::runtime();
        let ctx = runtime.context();
        ctx.eval::<JSValue>(Source::from_bytes(
            "void Promise.resolve().then(() => { while (true) {} });",
        ))
        .expect("pending busy-loop job must be queued");

        runtime.interrupt_handle().interrupt();
        drop(ctx);
        drop(runtime);
        let _ = done_tx.send(());
    });

    done_rx
        .recv_timeout(PREEMPT_DEADLINE)
        .expect("interrupted runtime teardown must not hang in a pending job");
    join.join().expect("runtime teardown thread must not panic");
}

/// A chain of jobs with no end, after `calls` calls that shift where in it
/// QuickJS's poll lands: once every 10000 calls, so a chain whose calls per job
/// divide that meets every poll at the same place. An abort that lands after a
/// job queued its successor does not end the chain.
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
fn endless_chain(calls: usize) -> String {
    format!(
        "for (let i = 0; i < {calls}; i++) (() => {{}})();
         const next = () => Promise.resolve().then(next);
         next();"
    )
}

#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn an_endless_chain_of_jobs_is_interrupted_wherever_the_poll_lands() {
    for calls in 0..12 {
        let running = on_runtime_thread(move |ctx| {
            let chain: JSFunc = ctx
                .eval(Source::from_bytes(format!(
                    "(() => {{ {} __rongInterruptTestStarted(); }})",
                    endless_chain(calls)
                )))
                .expect("the fixture must compile");
            // The jobs run once the call returns.
            let _ = chain.call::<_, ()>(None, ());

            // Nothing of the chain is left to go on without the request.
            let runtime = ctx.runtime();
            runtime.interrupt_handle().clear();
            runtime.run_pending_jobs();
            ctx.eval::<i32>(Source::from_bytes("40 + 2"))
                .expect("the runtime must be usable again")
        });
        running.wait_until_js_started();
        running.interrupt.interrupt();
        let value = running
            .result_rx
            .recv_timeout(PREEMPT_DEADLINE)
            .unwrap_or_else(|_| panic!("the chain outlived the request after {calls} calls"));
        assert_eq!(value, 42);
        running.join.join().expect("runtime thread must not panic");
    }
}

#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn a_worker_outlives_a_timed_out_endless_chain_of_jobs() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for calls in 0..9 {
        let rong = Rong::<RongJS>::builder()
            .shared()
            .workers(1)
            .build()
            .unwrap();
        rt.block_on(async move {
            let worker = rong.worker(0).unwrap();
            let error = worker
                .call_with_timeout(
                    Duration::from_millis(200),
                    async move |runtime: JSRuntime, _receiver| -> JSResult<()> {
                        let source = format!("{} undefined", endless_chain(calls));
                        runtime.context().eval::<()>(Source::from_bytes(source))?;
                        std::future::pending::<()>().await;
                        Ok(())
                    },
                )
                .await
                .expect_err("the task never ends");
            assert!(error.is_timeout(), "unexpected error: {error:?}");

            // Long enough for the worker's own 50 ms drain to run again.
            let next = worker.call_with_timeout(
                PREEMPT_DEADLINE,
                async move |runtime: JSRuntime, _receiver| -> JSResult<i32> {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    runtime.context().eval::<i32>(Source::from_bytes("40 + 2"))
                },
            );
            match next.await {
                Ok(value) => assert_eq!(value, 42),
                Err(error) => {
                    // The worker's thread is spinning; dropping the pool would join it.
                    std::mem::forget(rong);
                    panic!("the chain held the worker after {calls} calls: {error:?}");
                }
            }
        });
    }
}

/// Installs `__arm()`, which requests an interruption from inside the script.
fn install_arm(ctx: &JSContext, interrupt: InterruptHandle) -> JSResult<()> {
    ctx.global().set(
        "__arm",
        JSFunc::new(ctx, move || {
            interrupt.interrupt();
        })?,
    )?;
    Ok(())
}

#[test]
fn an_error_thrown_as_a_request_arrives_keeps_its_own_message() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    install_arm(&ctx, runtime.interrupt_handle()).unwrap();

    let error = ctx
        .eval::<JSValue>(Source::from_bytes("__arm(); throw new Error('boom')"))
        .expect_err("the script throws");
    assert!(
        !error.is_interrupted(),
        "the script's own error was replaced: {error:?}"
    );
    assert!(
        format!("{error:?}").contains("boom"),
        "unexpected error: {error:?}"
    );

    // The request still holds for the next evaluation.
    let next = ctx
        .eval::<JSValue>(Source::from_bytes("1"))
        .expect_err("eval while interrupted must fail");
    assert!(next.is_interrupted(), "unexpected error: {next:?}");
}

#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn dropping_queued_jobs_is_not_an_abort_of_the_running_script() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    install_arm(&ctx, runtime.interrupt_handle()).unwrap();
    let drained = runtime.clone();
    ctx.global()
        .set(
            "__drain",
            JSFunc::new(&ctx, move || {
                drained.run_pending_jobs();
            })
            .unwrap(),
        )
        .unwrap();

    let error = ctx
        .eval::<JSValue>(Source::from_bytes(
            "Promise.resolve().then(() => {}); __arm(); __drain(); throw new Error('boom')",
        ))
        .expect_err("the script throws");
    assert!(
        format!("{error:?}").contains("boom"),
        "the script's own error was replaced: {error:?}"
    );
}

#[test]
fn a_value_returned_as_a_request_arrives_is_kept() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    install_arm(&ctx, runtime.interrupt_handle()).unwrap();

    let value: i32 = ctx
        .eval(Source::from_bytes("__arm(); 42"))
        .expect("a script that completed keeps its value");
    assert_eq!(value, 42);
}

#[test]
fn an_abort_inside_a_nested_evaluation_interrupts_the_outer_one() {
    if !engine_is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return;
    }

    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let interrupt = runtime.interrupt_handle();
    install_arm(&ctx, interrupt.clone()).unwrap();

    // A host function evaluates a script the engine aborts, swallows the
    // error and releases the request.
    let inner_ctx = ctx.clone();
    ctx.global()
        .set(
            "__nested",
            JSFunc::new(&ctx, move || {
                let inner = inner_ctx
                    .eval::<JSValue>(Source::from_bytes("__arm(); while (true) {}"))
                    .expect_err("the nested busy loop is aborted");
                assert!(inner.is_interrupted(), "unexpected error: {inner:?}");
                interrupt.clear();
            })
            .unwrap(),
        )
        .unwrap();

    let outer = ctx
        .eval::<JSValue>(Source::from_bytes("__nested(); 1"))
        .expect_err("the outer evaluation was aborted too");
    assert!(outer.is_interrupted(), "unexpected error: {outer:?}");

    // The record does not outlive the evaluation it belongs to.
    let next: i32 = ctx.eval(Source::from_bytes("1 + 1")).unwrap();
    assert_eq!(next, 2);
}

#[test]
fn a_request_interrupts_an_evaluation_waiting_on_a_promise() {
    // Nothing runs while it waits, so this holds on every engine.
    async_run!(|ctx: JSContext| async move {
        let interrupt = ctx.runtime().interrupt_handle();

        // A request made and released before the evaluation is none of its.
        interrupt.interrupt();
        interrupt.clear();
        let value: i32 = ctx
            .eval_async(Source::from_bytes("Promise.resolve(7)"))
            .await?;
        assert_eq!(value, 7);

        for release_at_once in [false, true] {
            let waiting = ctx.eval_async::<i32>(Source::from_bytes("new Promise(() => {})"));
            let request = async {
                tokio::task::yield_now().await;
                interrupt.interrupt();
                if release_at_once {
                    // Released before the evaluation is polled again.
                    interrupt.clear();
                }
            };
            let (waited, ()) =
                tokio::join!(tokio::time::timeout(PREEMPT_DEADLINE, waiting), request);
            let error = waited
                .expect("a request must end the wait")
                .expect_err("the promise never settles");
            assert!(error.is_interrupted(), "unexpected error: {error:?}");
            interrupt.clear();
        }
        Ok(())
    });
}

#[test]
fn an_aborted_continuation_ends_the_evaluation_awaiting_it() {
    if !engine_is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return;
    }

    async_run!(|ctx: JSContext| async move {
        let interrupt = ctx.runtime().interrupt_handle();
        install_arm(&ctx, interrupt.clone())?;

        // The engine aborts the continuation, so the promise never settles.
        let waited = tokio::time::timeout(
            PREEMPT_DEADLINE,
            ctx.eval_async::<JSValue>(Source::from_bytes(
                "(async () => { await null; __arm(); while (true) {} })()",
            )),
        )
        .await;
        let error = waited
            .expect("the request must end the wait")
            .expect_err("the continuation was aborted");
        assert!(error.is_interrupted(), "unexpected error: {error:?}");
        interrupt.clear();
        Ok(())
    });
}

/// Awaits `wait`, which must end: a wait nothing ends hangs the test.
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
async fn ends<T>(wait: impl Future<Output = JSResult<T>>) -> JSResult<T> {
    tokio::time::timeout(PREEMPT_DEADLINE, wait)
        .await
        .expect("the wait must end")
}

#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn a_wait_ends_when_the_jobs_it_needs_are_dropped() {
    async_run!(|ctx: JSContext| async move {
        let runtime = ctx.runtime().clone();
        let interrupt = runtime.interrupt_handle();
        install_arm(&ctx, interrupt.clone())?;
        let source = "globalThis.steps = 0;
             (async () => { await null; __arm(); await null; steps++; return 1; })()";

        // Dropped while the wait begins.
        let promise: Promise = ctx.eval(Source::from_bytes(source))?;
        let error = ends(promise.into_future::<i32>()).await.unwrap_err();
        assert!(error.is_interrupted(), "unexpected error: {error:?}");
        interrupt.clear();

        // Dropped before it begins, by a request that is still active.
        let promise: Promise = ctx.eval(Source::from_bytes(source))?;
        runtime.run_pending_jobs();
        runtime.run_pending_jobs();
        let error = ends(promise.into_future::<i32>()).await.unwrap_err();
        assert!(error.is_interrupted(), "unexpected error: {error:?}");
        interrupt.clear();

        // Dropped by the call that returned the promise.
        let func: JSFunc = ctx.eval(Source::from_bytes(
            "(async () => { await null; __arm(); await null; steps++; return 1; })",
        ))?;
        let error = ends(func.call_async::<_, i32>(None, ())).await.unwrap_err();
        assert!(error.is_interrupted(), "unexpected error: {error:?}");
        interrupt.clear();

        // Nothing of the scripts runs later, and new waits are not affected.
        runtime.run_pending_jobs();
        assert_eq!(ctx.eval::<i32>(Source::from_bytes("steps"))?, 0);
        let promise: Promise = ctx.eval(Source::from_bytes(
            "(async () => { await null; return 2; })()",
        ))?;
        assert_eq!(ends(promise.into_future::<i32>()).await?, 2);
        Ok(())
    });
}

#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn every_wait_in_progress_ends_when_jobs_are_dropped() {
    async_run!(|ctx: JSContext| async move {
        let runtime = ctx.runtime().clone();
        let interrupt = runtime.interrupt_handle();
        let waits: Vec<_> = (0..3)
            .map(|_| {
                let promise: Promise = ctx
                    .eval(Source::from_bytes(
                        "new Promise(resolve => { globalThis.go = resolve; }).then(() => 1)",
                    ))
                    .unwrap();
                spawn_local(promise.into_future::<i32>())
            })
            .collect();
        tokio::task::yield_now().await;

        ctx.eval::<()>(Source::from_bytes("go(); undefined"))?;
        interrupt.interrupt();
        runtime.run_pending_jobs();
        interrupt.clear();
        for wait in waits {
            let error = ends(async { wait.await.unwrap() }).await.unwrap_err();
            assert!(error.is_interrupted(), "unexpected error: {error:?}");
        }
        Ok(())
    });
}

#[test]
fn a_request_that_drops_no_jobs_leaves_waits_alone() {
    async_run!(|ctx: JSContext| async move {
        let runtime = ctx.runtime().clone();
        let interrupt = runtime.interrupt_handle();
        let promise: Promise = ctx.eval(Source::from_bytes(
            "new Promise(resolve => { globalThis.go = resolve; })",
        ))?;
        let wait = spawn_local(promise.into_future::<i32>());
        tokio::task::yield_now().await;

        interrupt.interrupt();
        runtime.run_pending_jobs();
        // One that begins during the request.
        let (late, resolve, _) = ctx.promise()?;
        ctx.global().set("goLate", resolve)?;
        let late = spawn_local(late.into_future::<i32>());
        tokio::task::yield_now().await;
        interrupt.clear();

        ctx.eval::<()>(Source::from_bytes("go(7); goLate(8); undefined"))?;
        for (wait, value) in [(wait, 7), (late, 8)] {
            let got = tokio::time::timeout(PREEMPT_DEADLINE, wait)
                .await
                .expect("the wait must end")
                .unwrap();
            assert_eq!(got?, value);
        }
        Ok(())
    });
}
