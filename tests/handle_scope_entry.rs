//! A handle scope may hold engine state for its whole length (source-built
//! JavaScriptCore holds the VM's API lock). Whatever it holds must be given
//! back on every way out of the scope, must not stop another thread's
//! interrupt, and must leave promise jobs, collection and native re-entry
//! working as they do outside a scope.

use rong_test::*;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(20);

fn log_line(line: &str) {
    #[cfg(target_env = "ohos")]
    log::info!("[handle_scope_entry] {line}");
    #[cfg(not(target_env = "ohos"))]
    println!("[handle_scope_entry] {line}");
}

fn failure(message: impl Into<String>) -> RongJSError {
    HostError::new(rong::error::E_INTERNAL, message.into()).into()
}

fn check(condition: bool, message: impl Into<String>) -> JSResult<()> {
    if condition {
        Ok(())
    } else {
        Err(failure(message))
    }
}

/// Whether a promise job queued by an outermost `eval` has run by the time it
/// returns. An engine that settles jobs when its outermost entry returns
/// answers differently once an entry is left open, so comparing this before
/// and after a scope shows a scope that did not give its entry back.
fn job_runs_with_outermost_eval(ctx: &JSContext) -> JSResult<bool> {
    ctx.eval::<()>(Source::from_bytes(
        "globalThis.__entryProbe = false; Promise.resolve().then(() => { globalThis.__entryProbe = true; });",
    ))?;
    ctx.global().get("__entryProbe")
}

fn check_entry_returned(ctx: &JSContext, before: bool, what: &str) -> JSResult<()> {
    let after = job_runs_with_outermost_eval(ctx)?;
    check(
        after == before,
        format!("{what}: a job ran with its outermost eval before: {before}, after: {after}"),
    )
}

#[test]
fn nested_scopes_give_the_entry_back_once() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let before = job_runs_with_outermost_eval(&ctx)?;

    let value: i32 = ctx.handle_scope(|| {
        let outer: i32 = ctx.eval(Source::from_bytes("20"))?;
        let inner: i32 = ctx.handle_scope(|| {
            ctx.handle_scope(|| ctx.eval::<i32>(Source::from_bytes("globalThis.kept = 21; 21")))
        })?;
        // Still inside the outer scope after the inner ones closed.
        let kept: i32 = ctx.global().get("kept")?;
        Ok::<_, RongJSError>(outer + inner + kept - 20)
    })?;
    assert_eq!(value, 42);
    check_entry_returned(&ctx, before, "after nested scopes")?;

    // A job queued two scopes deep has run once everything is closed.
    ctx.handle_scope(|| {
        ctx.handle_scope(|| {
            ctx.eval::<()>(Source::from_bytes(
                "globalThis.deep = 0; Promise.resolve().then(() => { globalThis.deep += 1; });",
            ))
        })
    })?;
    rt.run_pending_jobs();
    assert_eq!(ctx.global().get::<_, i32>("deep")?, 1);
    Ok(())
}

#[test]
fn a_scope_spans_other_contexts_and_runtimes() -> JSResult<()> {
    let rt = RongJS::runtime();
    let first = rt.context();
    let second = rt.context();
    let other_rt = RongJS::runtime();
    let other = other_rt.context();
    let before = (
        job_runs_with_outermost_eval(&first)?,
        job_runs_with_outermost_eval(&second)?,
        job_runs_with_outermost_eval(&other)?,
    );

    let sum: i32 = first.handle_scope(|| {
        // Same runtime, another context; then a context of another runtime.
        let a: i32 = second.eval(Source::from_bytes("globalThis.here = 1; 10"))?;
        let b: i32 = other.eval(Source::from_bytes("globalThis.here = 2; 20"))?;
        let c: i32 = second
            .handle_scope(|| first.eval::<i32>(Source::from_bytes("globalThis.here = 3; 12")))?;
        // A scope of the other runtime, used and closed inside this one.
        other.handle_scope(|| other.eval::<()>(Source::from_bytes("globalThis.here += 0;")))?;
        Ok::<_, RongJSError>(a + b + c)
    })?;
    assert_eq!(sum, 42);
    assert_eq!(first.global().get::<_, i32>("here")?, 3);
    assert_eq!(second.global().get::<_, i32>("here")?, 1);
    assert_eq!(other.global().get::<_, i32>("here")?, 2);

    check_entry_returned(&first, before.0, "first context")?;
    check_entry_returned(&second, before.1, "second context of the runtime")?;
    check_entry_returned(&other, before.2, "context of another runtime")?;
    Ok(())
}

/// A scope of one runtime opened inside a scope of another, and the outer
/// runtime used from inside both.
/// Source-built JavaScriptCore once aborted here: the inner scope made its VM
/// the thread's current one, and the outer VM was re-entered through its held
/// lock with that state.
#[test]
fn a_runtime_is_used_under_another_runtimes_scope() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let other_rt = RongJS::runtime();
    let other = other_rt.context();
    let before = (
        job_runs_with_outermost_eval(&ctx)?,
        job_runs_with_outermost_eval(&other)?,
    );
    let value: i32 = ctx.handle_scope(|| {
        other.handle_scope(|| {
            let label: String = ctx.eval(Source::from_bytes("'outer' + 'Runtime'"))?;
            check(label == "outerRuntime", format!("read {label}"))?;
            ctx.eval::<i32>(Source::from_bytes(
                "globalThis.fresh = { answer: 42 }; fresh.answer",
            ))
        })
    })?;
    assert_eq!(value, 42);
    check_entry_returned(&ctx, before.0, "outer runtime")?;
    check_entry_returned(&other, before.1, "inner runtime")
}

/// Two runtimes on two threads are inside a scope at the same moment: what one
/// scope holds belongs to its own runtime.
#[test]
fn scopes_on_two_threads_overlap() {
    let barrier = Arc::new(Barrier::new(2));
    let (done_tx, done_rx) = mpsc::channel();
    let workers: Vec<_> = (0..2)
        .map(|id: i32| {
            let barrier = barrier.clone();
            let done_tx = done_tx.clone();
            thread::spawn(move || {
                let rt = RongJS::runtime();
                let ctx = rt.context();
                let got = ctx.handle_scope(|| -> JSResult<i32> {
                    let seed: i32 = ctx.eval(Source::from_bytes(format!("{id} * 100")))?;
                    // Both threads are in their scope from here on.
                    barrier.wait();
                    let mut sum = seed;
                    for i in 0..200 {
                        sum += ctx.eval::<i32>(Source::from_bytes(format!("{i} % 2")))?;
                    }
                    Ok(sum)
                });
                let _ = done_tx.send((id, got.map_err(|e| e.to_string())));
            })
        })
        .collect();
    for _ in 0..2 {
        let (id, got) = done_rx
            .recv_timeout(DEADLINE)
            .expect("both threads must finish while the other is in a scope");
        assert_eq!(got, Ok(id * 100 + 100));
    }
    for worker in workers {
        worker.join().expect("a scope thread panicked");
    }
}

/// Script inside a scope calls a native function that opens its own scope and
/// calls script again, several levels deep.
#[test]
fn a_native_function_opens_a_scope_and_reenters() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let before = job_runs_with_outermost_eval(&ctx)?;
    ctx.global().set(
        "visit",
        JSFunc::new(
            &ctx,
            |ctx: JSContext, n: i32, callback: JSFunc| -> JSResult<i32> {
                ctx.handle_scope(|| {
                    let label: String = ctx.eval(Source::from_bytes(format!("'level' + {n}")))?;
                    if label != format!("level{n}") {
                        return Err(failure(format!("level {n} read {label}")));
                    }
                    let inner: i32 = ctx.handle_scope(|| callback.call(None, (n,)))?;
                    Ok(inner + 1)
                })
            },
        )?,
    )?;
    const SCRIPT: &str = "(() => { const step = (n) => n === 0 ? 0 : visit(n - 1, step); return visit(16, step); })()";
    let unscoped: i32 = ctx.eval(Source::from_bytes(SCRIPT))?;
    let scoped: i32 = ctx.handle_scope(|| ctx.eval(Source::from_bytes(SCRIPT)))?;
    assert_eq!((unscoped, scoped), (17, 17));
    check_entry_returned(&ctx, before, "after re-entrant native scopes")
}

/// A scope closing inside a native call is not a checkpoint: script is still
/// on the stack, so a job queued before the call runs after the script ends.
#[test]
fn a_scope_closing_in_a_native_call_runs_no_jobs() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    ctx.global().set(
        "scopedWork",
        JSFunc::new(&ctx, |ctx: JSContext| -> JSResult<i32> {
            ctx.handle_scope(|| {
                ctx.eval::<()>(Source::from_bytes(
                    "Promise.resolve().then(() => { globalThis.order.push('inner job'); });",
                ))?;
                ctx.handle_scope(|| ctx.eval::<i32>(Source::from_bytes("1 + 1")))
            })
        })?,
    )?;
    const SCRIPT: &str = r#"
        globalThis.order = [];
        Promise.resolve().then(() => { globalThis.order.push('outer job'); });
        globalThis.order.push('before:' + scopedWork());
        globalThis.order.push('after');
    "#;
    for scoped in [false, true] {
        if scoped {
            ctx.handle_scope(|| ctx.eval::<()>(Source::from_bytes(SCRIPT)))?;
        } else {
            ctx.eval::<()>(Source::from_bytes(SCRIPT))?;
        }
        rt.run_pending_jobs();
        let order: String = ctx.eval(Source::from_bytes("globalThis.order.join(',')"))?;
        check(
            order == "before:2,after,outer job,inner job",
            format!("outer eval in a scope: {scoped}; order was {order}"),
        )?;
    }
    Ok(())
}

#[test]
fn a_panic_in_a_scope_gives_the_entry_back() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let before = job_runs_with_outermost_eval(&ctx)?;

    let unwound = catch_unwind(AssertUnwindSafe(|| {
        ctx.handle_scope(|| {
            ctx.handle_scope(|| {
                let _ = ctx.eval::<i32>(Source::from_bytes("1 + 1"));
                std::panic::resume_unwind(Box::new("out of a nested scope"));
            })
        })
    }));
    assert!(unwound.is_err(), "the scope must unwind");
    check_entry_returned(&ctx, before, "after unwinding two scopes")?;
    assert_eq!(ctx.eval::<i32>(Source::from_bytes("40 + 2"))?, 42);
    Ok(())
}

#[test]
fn an_error_return_from_a_scope_gives_the_entry_back() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let before = job_runs_with_outermost_eval(&ctx)?;

    let thrown = ctx.handle_scope(|| -> JSResult<i32> {
        ctx.handle_scope(|| {
            ctx.eval::<()>(Source::from_bytes("throw new Error('out of the scope')"))
        })?;
        Ok(1)
    });
    let err = thrown.expect_err("the throw must leave both scopes");
    assert_eq!(thrown_error_message(&ctx, &err)?, "out of the scope");

    let host = ctx.handle_scope(|| -> JSResult<i32> { Err(failure("host error")) });
    assert!(host.is_err());
    check_entry_returned(&ctx, before, "after error returns")
}

struct InterruptedRun {
    interrupt: InterruptHandle,
    started: mpsc::Receiver<()>,
    result: mpsc::Receiver<Result<(), String>>,
    join: thread::JoinHandle<()>,
}

/// Runs `busy` on a runtime thread; it must be cut short by the interrupt
/// this sends from the test thread once script has signalled `started()`.
fn interrupt_while_running(
    busy: impl FnOnce(&JSContext) -> JSResult<()> + Send + 'static,
) -> Result<(), String> {
    if !RongJS::runtime().interrupt_handle().mode().is_preemptive() {
        eprintln!("skipping: engine has no preemption support");
        return Ok(());
    }
    let (interrupt_tx, interrupt_rx) = mpsc::channel();
    let (started_tx, started_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let rt = RongJS::runtime();
        let ctx = rt.context();
        let run = || -> JSResult<()> {
            let before = job_runs_with_outermost_eval(&ctx)?;
            ctx.global().set(
                "started",
                JSFunc::new(&ctx, move || {
                    let _ = started_tx.send(());
                })?,
            )?;
            let interrupt = rt.interrupt_handle();
            interrupt_tx
                .send(interrupt.clone())
                .map_err(|_| failure("the test thread is gone"))?;
            let began = Instant::now();
            busy(&ctx)?;
            log_line(&format!("interrupted after {:?}", began.elapsed()));
            // The runtime works again once cleared, with its entry given back.
            interrupt.clear();
            let recover_by = Instant::now() + DEADLINE;
            let mut refused = 0;
            while ctx.eval::<i32>(Source::from_bytes("6 * 7")).ok() != Some(42) {
                refused += 1;
                check(
                    Instant::now() < recover_by,
                    "the runtime never evaluated again after clear",
                )?;
                thread::sleep(Duration::from_millis(10));
            }
            log_line(&format!("evaluations refused after clear: {refused}"));
            check_entry_returned(&ctx, before, "after an interrupted scope")
        };
        let _ = result_tx.send(run().map_err(|e| e.to_string()));
    });
    let run = InterruptedRun {
        interrupt: interrupt_rx
            .recv_timeout(DEADLINE)
            .map_err(|_| "the runtime never published its interrupt handle")?,
        started: started_rx,
        result: result_rx,
        join,
    };
    run.started
        .recv_timeout(DEADLINE)
        .map_err(|_| "script never reached its busy loop")?;
    run.interrupt.interrupt();
    let result = run
        .result
        .recv_timeout(DEADLINE)
        .map_err(|_| "the busy loop was not interrupted while a scope was open")?;
    run.join.join().map_err(|_| "the runtime thread panicked")?;
    result
}

fn expect_interrupted<T>(result: JSResult<T>) -> JSResult<()> {
    match result {
        Ok(_) => Err(failure("the busy loop returned")),
        Err(e) if e.is_interrupted() => Ok(()),
        Err(e) => Err(e),
    }
}

#[test]
fn a_busy_loop_in_a_scope_is_interrupted_from_another_thread() -> Result<(), String> {
    interrupt_while_running(|ctx| {
        ctx.handle_scope(|| {
            ctx.handle_scope(|| {
                expect_interrupted(
                    ctx.eval::<JSValue>(Source::from_bytes("started(); while (true) {}")),
                )
            })
        })
    })
}

/// The loop runs under a native function that holds its own scope.
#[test]
fn a_busy_loop_under_a_scoped_native_call_is_interrupted() -> Result<(), String> {
    interrupt_while_running(|ctx| {
        ctx.global().set(
            "spin",
            JSFunc::new(ctx, |ctx: JSContext, body: JSFunc| -> JSResult<()> {
                ctx.handle_scope(|| body.call::<_, ()>(None, ()))
            })?,
        )?;
        ctx.handle_scope(|| {
            expect_interrupted(ctx.eval::<JSValue>(Source::from_bytes(
                "spin(() => { started(); while (true) {} })",
            )))
        })
    })
}

/// One scope makes far more garbage than the heap should ever hold: the
/// engine collects while the scope is open, and values Rust keeps survive.
#[cfg(not(target_env = "ohos"))]
#[test]
fn garbage_made_in_one_scope_is_collected() -> JSResult<()> {
    const ROUNDS: usize = 3_000;
    const CHUNK: usize = 64 * 1024;
    const HEAP_LIMIT: u64 = 128 * 1024 * 1024;
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let make: JSFunc = ctx.eval(Source::from_bytes(format!(
        "(i) => ({{ i, text: String.fromCharCode(97 + i % 26).repeat({CHUNK}) + i, list: new Array(64).fill(i) }})"
    )))?;
    let baseline = rt.memory_usage().map(|usage| usage.used_bytes);

    let mut kept = Vec::new();
    let mut peak = 0u64;
    ctx.handle_scope(|| -> JSResult<()> {
        for i in 0..ROUNDS {
            let item: JSObject = make.call(None, (i as i32,))?;
            let text: String = item.get("text")?;
            check(text.len() >= CHUNK, format!("round {i} read a short text"))?;
            if i % 100 == 0 {
                kept.push((i as i32, item));
                rt.run_gc();
                if let Some(usage) = rt.memory_usage() {
                    peak = peak.max(usage.used_bytes);
                }
            }
        }
        Ok(())
    })?;
    for (i, item) in &kept {
        assert_eq!(item.get::<_, i32>("i")?, *i);
        let list: JSArray = item.get("list")?;
        assert_eq!(list.len()?, 64);
        let text: String = item.get("text")?;
        assert!(text.ends_with(&i.to_string()));
    }
    log_line(&format!(
        "{} MiB of strings made in one scope: used heap {baseline:?} before, peak {peak} at checks",
        (ROUNDS * CHUNK) >> 20
    ));
    check(
        peak <= HEAP_LIMIT,
        format!("used heap reached {peak} bytes inside one scope"),
    )
}

/// Pumping jobs inside a scope is allowed, and each job still runs exactly
/// once by the time the scope has closed and jobs were pumped.
#[test]
fn jobs_pumped_in_a_scope_run_once() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    ctx.eval::<()>(Source::from_bytes("globalThis.jobs = 0;"))?;
    ctx.handle_scope(|| -> JSResult<()> {
        for _ in 0..10 {
            ctx.eval::<()>(Source::from_bytes(
                "Promise.resolve().then(() => { globalThis.jobs += 1; }).then(() => { globalThis.jobs += 1; });",
            ))?;
            rt.run_pending_jobs();
        }
        let so_far: i32 = ctx.global().get("jobs")?;
        check(
            (0..=20).contains(&so_far),
            format!("{so_far} jobs ran inside the scope"),
        )
    })?;
    rt.run_pending_jobs();
    assert_eq!(ctx.global().get::<_, i32>("jobs")?, 20);
    Ok(())
}

/// Scopes around the async path: a promise made in a scope is awaited outside
/// it, a host future opens a scope after its own await, and a scope is used
/// between two awaits of the same task.
#[test]
fn scopes_work_around_awaits() {
    async_run!(|ctx: JSContext| async move {
        let before = job_runs_with_outermost_eval(&ctx)?;
        let host_ctx = ctx.clone();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let seen_by_host = seen.clone();
        ctx.global().set(
            "later",
            JSFunc::new(&ctx, move |value: i32| {
                let ctx = host_ctx.clone();
                let seen = seen_by_host.clone();
                let future = async move {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    // Driven by the host task: no script on the stack.
                    ctx.handle_scope(|| -> JSResult<i32> {
                        let doubled: i32 = ctx.eval(Source::from_bytes(format!("{value} * 2")))?;
                        seen.borrow_mut().push(doubled);
                        Ok(doubled)
                    })
                    .unwrap()
                };
                Promise::from_future(&host_ctx, None, future).unwrap()
            })?,
        )?;

        let promise: Promise = ctx.handle_scope(|| {
            ctx.eval(Source::from_bytes(
                "(async () => { const a = await later(10); await null; const b = await later(a); return a + b + 2; })()",
            ))
        })?;
        let first: i32 = promise.into_future().await?;
        assert_eq!(first, 62);
        assert_eq!(*seen.borrow(), vec![20, 40]);

        // A scope between two awaits of this task.
        let again: Promise = ctx.handle_scope(|| -> JSResult<Promise> {
            let settled: i32 = ctx.eval(Source::from_bytes("1 + 1"))?;
            ctx.eval(Source::from_bytes(format!("later({settled})")))
        })?;
        tokio::task::yield_now().await;
        assert_eq!(again.into_future::<i32>().await?, 4);

        let resolved = ctx
            .eval_async::<i32>(Source::from_bytes("await later(4)"))
            .await;
        if let Ok(value) = resolved {
            assert_eq!(value, 8);
        }
        check_entry_returned(&ctx, before, "after scopes around awaits")
    });
}

/// Runs `work` on a thread with a stack as large as a host's worker thread.
fn on_a_big_stack(
    work: impl FnOnce() -> JSResult<Duration> + Send + 'static,
) -> Result<Duration, String> {
    thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || work().map_err(|e| e.to_string()))
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "the measured thread panicked".to_string())?
}

fn within(what: &str, elapsed: Duration, limit: Duration) -> Result<(), String> {
    log_line(&format!("{what}: {elapsed:?}"));
    if elapsed > limit {
        return Err(format!("{what} took {elapsed:?}, over {limit:?}"));
    }
    Ok(())
}

/// Rust calling a function and reading its result, many times in one scope on
/// a big stack: one engine entry, not several per call.
#[test]
fn scoped_calls_on_a_big_stack_are_fast() -> Result<(), String> {
    const CALLS: i32 = 10_000;
    let elapsed = on_a_big_stack(|| {
        let rt = RongJS::runtime();
        let ctx = rt.context();
        let func: JSFunc = ctx.eval(Source::from_bytes("(i) => ({ i, label: 'item' + i })"))?;
        let started = Instant::now();
        let sum = ctx.handle_scope(|| -> JSResult<i64> {
            let mut sum = 0i64;
            for i in 0..CALLS {
                let item: JSObject = func.call(None, (i,))?;
                sum += item.get::<_, i32>("i")? as i64;
                let label: String = item.get("label")?;
                check(label.len() > 4, "short label")?;
            }
            Ok(sum)
        })?;
        check(
            sum == (CALLS as i64 - 1) * CALLS as i64 / 2,
            "wrong sum of results",
        )?;
        Ok(started.elapsed())
    })?;
    within(
        &format!("{CALLS} calls with two reads each in one scope"),
        elapsed,
        Duration::from_millis(1500),
    )
}

/// A scope per iteration, the shape `handle_scope` documents for batches,
/// costs one entry per iteration rather than one per engine call in it.
#[test]
fn a_scope_per_iteration_on_a_big_stack_is_bounded() -> Result<(), String> {
    const ITERATIONS: i32 = 500;
    const READS: i32 = 40;
    let run = |scoped: bool| {
        on_a_big_stack(move || {
            let rt = RongJS::runtime();
            let ctx = rt.context();
            let values: JSArray = ctx.eval(Source::from_bytes(format!(
                "Array.from({{length: {READS}}}, (_, i) => i)"
            )))?;
            let read_all = || -> JSResult<i32> {
                let mut sum = 0;
                for index in 0..READS as u32 {
                    sum += values.get_opt::<i32>(index)?.unwrap_or(0);
                }
                Ok(sum)
            };
            let started = Instant::now();
            for _ in 0..ITERATIONS {
                let sum = if scoped {
                    ctx.handle_scope(read_all)?
                } else {
                    read_all()?
                };
                check(sum == READS * (READS - 1) / 2, "wrong sum of values")?;
            }
            Ok(started.elapsed())
        })
    };
    let (unscoped, scoped) = (run(false)?, run(true)?);
    log_line(&format!(
        "{ITERATIONS} iterations of {READS} reads: {unscoped:?} unscoped, {scoped:?} with a scope each"
    ));
    // A scope may cost a little where entries are cheap; it must never be the
    // slower shape by a wide margin.
    if scoped > unscoped * 3 + Duration::from_millis(50) {
        return Err(format!(
            "a scope per iteration took {scoped:?}, unscoped {unscoped:?}"
        ));
    }
    within("a scope per iteration", scoped, Duration::from_millis(1500))
}

/// A native function called from script reads its argument in a scope of its
/// own: each call is bounded however large the thread's stack is.
///
/// Ignored on Windows JavaScriptCore until its artifact is built from WebKit
/// a6331649580b or later ("[Win] VM::updateStackLimits cache committed pages"):
/// JavaScriptCore drops the API lock around every native call, and before that
/// commit each drop and re-acquire on Windows touched the whole stack again.
#[test]
#[cfg_attr(
    all(
        windows,
        any(
            feature = "primary-jscore",
            all(
                feature = "jscore",
                not(feature = "primary-quickjs"),
                not(feature = "primary-jsvm")
            )
        )
    ),
    ignore = "needs the Windows JSC artifact from WebKit a6331649580b or later"
)]
fn scoped_reads_in_native_calls_on_a_big_stack_are_fast() -> Result<(), String> {
    const CALLS: i32 = 2_000;
    let elapsed = on_a_big_stack(|| {
        let rt = RongJS::runtime();
        let ctx = rt.context();
        let total = Rc::new(Cell::new(0i64));
        let seen = total.clone();
        ctx.global().set(
            "consume",
            JSFunc::new(&ctx, move |ctx: JSContext, row: JSArray| -> JSResult<()> {
                ctx.handle_scope(|| {
                    for index in 0..row.len()? {
                        seen.set(seen.get() + row.get_opt::<i32>(index)?.unwrap_or(0) as i64);
                    }
                    Ok(())
                })
            })?,
        )?;
        let started = Instant::now();
        ctx.eval::<()>(Source::from_bytes(format!(
            "(() => {{ const row = Array.from({{length: 16}}, (_, i) => i); for (let i = 0; i < {CALLS}; i++) consume(row); }})()"
        )))?;
        check(total.get() == CALLS as i64 * 120, "wrong total read")?;
        Ok(started.elapsed())
    })?;
    within(
        &format!("{CALLS} native calls reading 16 values in a scope"),
        elapsed,
        Duration::from_millis(1500),
    )
}
