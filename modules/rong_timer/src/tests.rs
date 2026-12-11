use super::*;
use rong_test::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use tokio::time::{Instant, sleep};

const MS: u64 = 1_000_000;

/// A host with a clock the test moves, recording what the queue tells it.
#[derive(Default)]
struct FakeHost {
    now: Cell<u64>,
    woke: RefCell<Vec<Option<u64>>>,
    owner: Cell<u64>,
    /// Owners whose standard timers run only on whole seconds.
    hidden: RefCell<Vec<u64>>,
    /// A host that leaves HTML's nesting clamp off, as rong's own driver does.
    unclamped: Cell<bool>,
}

impl TimerHost for FakeHost {
    fn now(&self) -> MonotonicTime {
        MonotonicTime::from_nanos(self.now.get())
    }
    fn wake_at(&self, due: Option<MonotonicTime>) {
        self.woke.borrow_mut().push(due.map(|due| due.as_nanos()));
    }
    fn current_owner(&self) -> TimerOwner {
        TimerOwner(self.owner.get())
    }
    fn earliest(&self, owner: TimerOwner, due: MonotonicTime) -> MonotonicTime {
        if self.hidden.borrow().contains(&owner.0) {
            MonotonicTime::from_nanos(due.as_nanos().div_ceil(1000 * MS) * 1000 * MS)
        } else {
            due
        }
    }
    fn nesting_clamp(&self) -> bool {
        !self.unclamped.get()
    }
}

impl FakeHost {
    fn at(&self, ms: u64) {
        self.now.set(ms * MS);
    }
    fn last_wake(&self) -> Option<u64> {
        self.woke
            .borrow()
            .last()
            .copied()
            .flatten()
            .map(|ns| ns / MS)
    }
}

/// Records each task it runs and each error reported.
#[derive(Default)]
struct Tasks {
    ran: RefCell<Vec<TaskOrigin>>,
    reported: RefCell<Vec<(TaskOrigin, String)>>,
}

impl TaskHost<JSEngineContext> for Tasks {
    fn run_task(
        &self,
        ctx: &JSContext,
        origin: TaskOrigin,
        task: &mut dyn FnMut() -> Result<(), RongJSError>,
    ) -> Result<(), RongJSError> {
        self.ran.borrow_mut().push(origin);
        let result = task();
        ctx.runtime().run_pending_jobs();
        result
    }
    fn report(&self, _ctx: &JSContext, origin: TaskOrigin, error: RongJSError) {
        self.reported.borrow_mut().push((origin, error.to_string()));
    }
}

struct Hosted {
    host: Rc<FakeHost>,
    tasks: Rc<Tasks>,
    registry: TimerRegistry,
}

fn hosted(ctx: &JSContext) -> Hosted {
    let host = Rc::new(FakeHost::default());
    let tasks = Rc::new(Tasks::default());
    init_with(
        ctx,
        TimerOptions {
            host: Some(host.clone()),
            tasks: Some(tasks.clone()),
        },
    )
    .unwrap();
    ctx.eval::<()>(Source::from_bytes("globalThis.log = []"))
        .unwrap();
    let registry = TimerRegistry::get(ctx).unwrap();
    Hosted {
        host,
        tasks,
        registry,
    }
}

fn eval<T: FromJSValue<JSEngineValue>>(ctx: &JSContext, code: &str) -> T {
    ctx.eval::<T>(Source::from_bytes(code)).unwrap()
}

fn log(ctx: &JSContext) -> String {
    eval(ctx, "log.join(',')")
}

#[test]
fn timers_run_by_due_time_then_creation_order() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "setTimeout(() => log.push('a'), 10); setTimeout(() => log.push('b'), 0);
             setTimeout(() => log.push('c'), 10); setTimeout(() => log.push('d'), 0);",
        );
        assert_eq!(t.host.last_wake(), Some(0));
        assert_eq!(t.registry.run_due(ctx), 2);
        assert_eq!(log(ctx), "b,d");
        assert_eq!(t.host.last_wake(), Some(10));
        t.host.at(10);
        assert_eq!(t.registry.run_due(ctx), 2);
        assert_eq!(log(ctx), "b,d,a,c");
        assert_eq!(t.host.woke.borrow().last(), Some(&None));
        Ok(())
    });
}

#[test]
fn a_timer_cleared_by_an_earlier_callback_in_the_batch_does_not_run() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "const later = setTimeout(() => log.push('later'), 0);
             setTimeout(() => log.push('first'), 0);
             clearTimeout(setTimeout(() => log.push('never'), 0));
             globalThis.first = setTimeout(() => { log.push('clears'); clearTimeout(second); }, 0);
             globalThis.second = setTimeout(() => log.push('second'), 0);
             clearInterval(later);",
        );
        t.registry.run_due(ctx);
        assert_eq!(log(ctx), "first,clears");
        assert!(t.registry.is_empty());
        Ok(())
    });
}

#[test]
fn a_callback_may_clear_its_own_timer_or_interval() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "const once = setTimeout(() => { log.push('once'); clearTimeout(once); }, 0);
             let n = 0;
             const every = setInterval(() => { log.push('every' + ++n); if (n === 2) clearInterval(every); }, 5);",
        );
        t.registry.run_due(ctx);
        t.host.at(5);
        t.registry.run_due(ctx);
        t.host.at(10);
        t.registry.run_due(ctx);
        t.host.at(100);
        t.registry.run_due(ctx);
        assert_eq!(log(ctx), "once,every1,every2");
        assert!(t.registry.is_empty());
        Ok(())
    });
}

#[test]
fn a_timer_made_by_a_callback_waits_for_the_next_batch_even_when_due() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "setTimeout(function again() { log.push('tick'); setTimeout(again, 0); }, 0);",
        );
        assert_eq!(t.registry.run_due(ctx), 1);
        assert_eq!(t.registry.run_due(ctx), 1);
        assert_eq!(log(ctx), "tick,tick");
        Ok(())
    });
}

#[test]
fn nested_timers_past_five_levels_wait_at_least_four_ms() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "setTimeout(function again() { setTimeout(again, 0); }, 0);",
        );
        let mut waits = Vec::new();
        for _ in 0..7 {
            let now = t.host.now.get() / MS;
            assert_eq!(t.registry.run_due(ctx), 1);
            waits.push(t.registry.next_due().unwrap().as_nanos() / MS - now);
            t.host.at(t.registry.next_due().unwrap().as_nanos() / MS);
        }
        assert_eq!(waits, [0, 0, 0, 0, 0, 4, 4]);

        // An interval nests with each run, and a timer made outside a callback never clamps.
        t.registry.clear_owner(TimerOwner::CONTEXT);
        let id: u32 = eval(ctx, "setInterval(() => {}, 1)");
        let mut periods = Vec::new();
        let key = TimerHandle {
            class: TimerClass::Standard,
            id,
        };
        for _ in 0..7 {
            t.host.at(t.registry.next_due().unwrap().as_nanos() / MS);
            let now = t.host.now.get() / MS;
            t.registry.run_due(ctx);
            periods.push(t.registry.next_due().unwrap().as_nanos() / MS - now);
        }
        t.registry.cancel(key);
        assert_eq!(periods[..5], [1, 1, 1, 1, 1]);
        assert_eq!(periods[5..], [4, 4]);
        Ok(())
    });
}

#[test]
fn without_the_host_clamp_nested_timers_never_wait() {
    run(|ctx| {
        let t = hosted(ctx);
        t.host.unclamped.set(true);
        eval::<()>(
            ctx,
            "setTimeout(function again() { setTimeout(again, 0); }, 0);",
        );
        for _ in 0..8 {
            assert_eq!(t.registry.run_due(ctx), 1);
            assert_eq!(t.registry.next_due().unwrap().as_nanos(), t.host.now.get());
        }
        // An interval still waits 1 ms between runs, so a zero period never spins.
        t.registry.clear_owner(TimerOwner::CONTEXT);
        eval::<()>(ctx, "setInterval(() => {}, 0);");
        assert_eq!(t.registry.run_due(ctx), 1);
        assert_eq!(
            t.registry.next_due().unwrap().as_nanos(),
            t.host.now.get() + MS
        );
        Ok(())
    });
}

#[test]
fn callbacks_take_the_extra_arguments() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(ctx, "setTimeout((a, b) => log.push(a + b), 0, 2, 3);");
        t.registry.run_due(ctx);
        assert_eq!(log(ctx), "5");
        Ok(())
    });
}

#[test]
fn an_interval_that_throws_keeps_running_and_the_error_is_reported() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "setInterval(() => { log.push('run'); throw new Error('boom'); }, 5);",
        );
        for at in [5, 10, 15] {
            t.host.at(at);
            t.registry.run_due(ctx);
        }
        assert_eq!(log(ctx), "run,run,run");
        let reported = t.tasks.reported.borrow();
        assert_eq!(reported.len(), 3);
        assert!(reported[0].1.contains("boom"), "{reported:?}");
        assert_eq!(reported[0].0.kind, TaskKind::Timer);
        Ok(())
    });
}

#[test]
fn delays_convert_as_webidl_long() {
    run(|ctx| {
        let t = hosted(ctx);
        let due = |code: &str| {
            let id: u32 = eval(ctx, code);
            let due = t.registry.next_due().unwrap().as_nanos() / MS;
            t.registry.cancel(TimerHandle {
                class: TimerClass::Standard,
                id,
            });
            due
        };
        assert_eq!(due("setTimeout(() => {}, '7')"), 7);
        assert_eq!(due("setTimeout(() => {}, 7.9)"), 7);
        assert_eq!(due("setTimeout(() => {}, -5)"), 0);
        assert_eq!(due("setTimeout(() => {}, NaN)"), 0);
        assert_eq!(due("setTimeout(() => {}, Infinity)"), 0);
        assert_eq!(due("setTimeout(() => {}, 2 ** 32 + 7)"), 7);
        assert_eq!(due("setTimeout(() => {}, 2 ** 31)"), 0);
        assert_eq!(due("setTimeout(() => {}, { valueOf: () => 3 })"), 3);
        assert_eq!(due("setTimeout(() => {})"), 0);
        Ok(())
    });
}

#[test]
fn ids_are_positive_shared_and_wrap_past_the_largest_long() {
    run(|ctx| {
        let t = hosted(ctx);
        let first: u32 = eval(ctx, "setTimeout(() => {}, 1000)");
        assert_eq!(first, 1);
        // clearInterval clears a timeout: one id space.
        eval::<()>(ctx, &format!("clearInterval({first})"));
        assert!(t.registry.is_empty());
        let second: u32 = eval(ctx, "setTimeout(() => {}, 1000)");
        assert_eq!(second, 2, "ids are not reused at once");
        t.registry.set_next_id(TimerClass::Standard, MAX_ID);
        let last: u32 = eval(ctx, "setInterval(() => {}, 1000)");
        assert_eq!(last, MAX_ID);
        let wrapped: u32 = eval(ctx, "setTimeout(() => {}, 1000)");
        assert_eq!(wrapped, 1);
        // Wrapping again skips every id still live.
        t.registry.set_next_id(TimerClass::Standard, MAX_ID);
        let skipped: u32 = eval(ctx, "setTimeout(() => {}, 1000)");
        assert_eq!(skipped, 3);
        // Ids no timer has, and non-ids, clear nothing.
        eval::<()>(
            ctx,
            "clearTimeout(0); clearTimeout(); clearTimeout(-1); clearTimeout('x');",
        );
        assert_eq!(t.registry.len(), 4);
        Ok(())
    });
}

#[test]
fn a_string_handler_is_a_type_error() {
    run(|ctx| {
        hosted(ctx);
        let name: String = eval(
            ctx,
            "try { setTimeout('log.push(1)', 0); 'none' } catch (e) { e.name }",
        );
        assert_eq!(name, "TypeError");
        Ok(())
    });
}

#[test]
fn owners_are_taken_at_creation_and_cleared_together() {
    run(|ctx| {
        let t = hosted(ctx);
        t.host.owner.set(7);
        eval::<()>(
            ctx,
            "setTimeout(() => log.push('seven'), 0); setInterval(() => {}, 9);",
        );
        t.host.owner.set(8);
        eval::<()>(ctx, "setTimeout(() => log.push('eight'), 0);");
        t.registry.clear_owner(TimerOwner(7));
        assert_eq!(t.registry.len(), 1);
        t.host.owner.set(9);
        t.registry.run_due(ctx);
        assert_eq!(log(ctx), "eight");
        assert_eq!(
            t.tasks.ran.borrow()[0].owner,
            8,
            "the owner at creation, not at run"
        );
        Ok(())
    });
}

#[test]
fn the_host_throttles_an_owner_and_is_asked_again_when_its_policy_changes() {
    run(|ctx| {
        let t = hosted(ctx);
        t.host.owner.set(3);
        eval::<()>(ctx, "setTimeout(() => log.push('hidden'), 10);");
        assert_eq!(t.host.last_wake(), Some(10));
        t.host.hidden.borrow_mut().push(3);
        t.registry.policy_changed();
        assert_eq!(t.host.last_wake(), Some(1000));
        t.host.at(10);
        assert_eq!(t.registry.run_due(ctx), 0, "not before the host allows");
        t.host.hidden.borrow_mut().clear();
        t.registry.policy_changed();
        assert_eq!(t.host.last_wake(), Some(10));
        assert_eq!(t.registry.run_due(ctx), 1);
        Ok(())
    });
}

#[test]
fn an_interval_runs_a_period_after_its_callback_and_never_catches_up() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(ctx, "setInterval(() => log.push('tick'), 10);");
        // Late by a stall: the next run is a period after this one, not on the old schedule.
        t.host.at(55);
        assert_eq!(t.registry.run_due(ctx), 1);
        assert_eq!(t.registry.next_due().unwrap().as_nanos() / MS, 65);
        assert_eq!(t.registry.run_due(ctx), 0, "no catch-up run");
        t.host.at(65);
        assert_eq!(t.registry.run_due(ctx), 1);
        assert_eq!(t.registry.next_due().unwrap().as_nanos() / MS, 75);
        assert_eq!(log(ctx), "tick,tick");
        Ok(())
    });
}

#[test]
fn host_timers_have_their_own_ids_and_are_never_clamped_or_throttled() {
    run(|ctx| {
        let t = hosted(ctx);
        t.host.hidden.borrow_mut().push(4);
        let callback: JSFunc = eval(ctx, "() => log.push('host')");
        let handle = t.registry.schedule(TimerSpec {
            class: TimerClass::Host,
            owner: TimerOwner(4),
            delay: Duration::from_millis(2),
            repeat: false,
            callback: callback.clone(),
            args: Vec::new(),
        });
        assert_eq!(handle.id(), 1);
        // Script cannot reach it by its number.
        eval::<()>(ctx, "clearTimeout(1); clearInterval(1);");
        assert_eq!(
            t.registry.next_due().unwrap().as_nanos() / MS,
            2,
            "not throttled"
        );
        t.host.at(2);
        assert_eq!(t.registry.run_due(ctx), 1);
        assert_eq!(log(ctx), "host");

        // A repeating host timer stays at its period however deep it runs.
        let every = t.registry.schedule(TimerSpec {
            class: TimerClass::Host,
            owner: TimerOwner(4),
            delay: Duration::from_millis(1),
            repeat: true,
            callback,
            args: Vec::new(),
        });
        for _ in 0..8 {
            t.host.at(t.registry.next_due().unwrap().as_nanos() / MS);
            t.registry.run_due(ctx);
        }
        let now = t.host.now.get() / MS;
        assert_eq!(t.registry.next_due().unwrap().as_nanos() / MS - now, 1);
        t.registry.cancel(every);
        assert!(t.registry.is_empty());
        Ok(())
    });
}

#[test]
fn run_due_inside_a_callback_does_nothing() {
    run(|ctx| {
        let t = hosted(ctx);
        let registry = t.registry.clone();
        let inner = Rc::new(Cell::new(usize::MAX));
        let seen = inner.clone();
        ctx.global().set(
            "reenter",
            JSFunc::new(ctx, move |ctx: JSContext| {
                seen.set(registry.run_due(&ctx));
            })?,
        )?;
        eval::<()>(
            ctx,
            "setTimeout(reenter, 0); setTimeout(() => log.push('b'), 0);",
        );
        assert_eq!(t.registry.run_due(ctx), 2);
        assert_eq!(inner.get(), 0);
        assert_eq!(log(ctx), "b");
        Ok(())
    });
}

#[test]
fn queue_microtask_runs_before_the_next_task_and_reports_throws() {
    run(|ctx| {
        let t = hosted(ctx);
        eval::<()>(
            ctx,
            "queueMicrotask(() => log.push('micro'));
             Promise.resolve().then(() => log.push('promise'));
             queueMicrotask(() => { throw new Error('micro boom'); });
             log.push('sync');",
        );
        ctx.runtime().run_pending_jobs();
        assert_eq!(log(ctx), "sync,micro,promise");
        let reported = t.tasks.reported.borrow();
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].0.kind, TaskKind::Microtask);
        assert!(reported[0].1.contains("micro boom"));
        let name: String = eval(
            ctx,
            "try { queueMicrotask(1); 'none' } catch (e) { e.name }",
        );
        assert_eq!(name, "TypeError");
        Ok(())
    });
}

#[test]
fn shutdown_drops_every_timer_and_tells_the_host() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let t = hosted(&ctx);
    eval::<()>(
        &ctx,
        "setInterval(() => {}, 60_000); setTimeout(() => {}, 5);",
    );
    assert_eq!(t.registry.len(), 2);
    drop(ctx);
    assert!(t.registry.is_empty());
    assert_eq!(t.host.woke.borrow().last(), Some(&None));
}

// rong's own driver, on the context's task executor. Each test fails by name rather than hang
// its job.

async fn within<T>(
    name: impl std::fmt::Display,
    limit: Duration,
    test: impl std::future::Future<Output = T>,
) -> T {
    match tokio::time::timeout(limit, test).await {
        Ok(done) => done,
        Err(_) => panic!("{name} hung past {limit:?}"),
    }
}

fn run_unit_suite(unit: &str) {
    let unit = unit.to_string();
    async_run!(
        |ctx: JSContext| within(unit.clone(), Duration::from_secs(300), async move {
            init(&ctx).unwrap();
            rong_console::init(&ctx)?;
            rong_assert::init(&ctx)?;
            let passed = UnitJSRunner::load_script(&ctx, &unit).await?.run().await?;
            assert!(passed);
            Ok(())
        })
    )
}

#[test]
fn test_timer() {
    for unit in ["timer.js", "sleep.js"] {
        run_unit_suite(unit);
    }
}

#[test]
fn test_timer_reliability() {
    run_unit_suite("timer_reliability.js");
}

#[test]
fn test_set_interval_without_cancel() {
    async_run!(|ctx: JSContext| within(
        "test_set_interval_without_cancel",
        Duration::from_secs(20),
        async move {
            init(&ctx).unwrap();
            let counter = Rc::new(AtomicI32::new(0));
            let counter_clone = counter.clone();
            ctx.global().set(
                "increment",
                JSFunc::new(&ctx, move || {
                    counter_clone.fetch_add(1, Ordering::SeqCst);
                })?,
            )?;
            let _id: u32 = ctx.eval(Source::from_bytes("setInterval(increment, 50)"))?;
            let deadline = Instant::now() + Duration::from_millis(750);
            while counter.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
                sleep(Duration::from_millis(25)).await;
            }
            assert!(counter.load(Ordering::SeqCst) >= 3);
            Ok(())
        }
    ))
}

#[test]
fn the_driver_runs_ten_thousand_timers_once_each() {
    async_run!(|ctx: JSContext| within(
        "the_driver_runs_ten_thousand_timers_once_each",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            let registry = TimerRegistry::get(&ctx).unwrap();
            let fired = Rc::new(AtomicI32::new(0));
            let fired_clone = fired.clone();
            ctx.global().set(
                "hit",
                JSFunc::new(&ctx, move || {
                    fired_clone.fetch_add(1, Ordering::SeqCst);
                })?,
            )?;
            const COUNT: i32 = 10_000;
            ctx.eval::<()>(Source::from_bytes(format!(
                "for (let i = 0; i < {COUNT}; i++) setTimeout(hit, i % 2);"
            )))?;
            let deadline = Instant::now() + Duration::from_secs(20);
            while fired.load(Ordering::SeqCst) < COUNT && Instant::now() < deadline {
                sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(fired.load(Ordering::SeqCst), COUNT);
            assert!(registry.is_empty());
            Ok(())
        }
    ));
}

#[test]
fn the_driver_runs_a_zero_delay_chain_without_waiting_on_the_clock() {
    async_run!(|ctx: JSContext| within(
        "the_driver_runs_a_zero_delay_chain_without_waiting_on_the_clock",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            // Each turn paying a clock tick (1 ms, 15 ms on Windows) would take 2 s or more.
            ctx.eval::<()>(Source::from_bytes(
            "globalThis.turns = 0; (async () => { for (; turns < 2000; turns++) await new Promise(r => setTimeout(r, 0)); })();",
        ))?;
            let started = Instant::now();
            let deadline = started + Duration::from_secs(10);
            while ctx.eval::<u32>(Source::from_bytes("turns"))? < 2000 && Instant::now() < deadline
            {
                sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(ctx.eval::<u32>(Source::from_bytes("turns"))?, 2000);
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "2000 zero-delay turns took {:?}",
                started.elapsed()
            );
            Ok(())
        }
    ));
}

#[test]
fn the_drivers_zero_period_interval_runs_at_most_once_a_millisecond() {
    async_run!(|ctx: JSContext| within(
        "the_drivers_zero_period_interval_runs_at_most_once_a_millisecond",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            ctx.eval::<()>(Source::from_bytes(
                "globalThis.runs = 0; globalThis.every = setInterval(() => runs++, 0);",
            ))?;
            let started = Instant::now();
            sleep(Duration::from_millis(100)).await;
            ctx.eval::<()>(Source::from_bytes("clearInterval(every)"))?;
            let runs = ctx.eval::<u32>(Source::from_bytes("runs"))?;
            let most = started.elapsed().as_millis() as u32 + 1;
            assert!(runs >= 1, "it ran");
            assert!(runs <= most, "{runs} runs in {most} ms");
            Ok(())
        }
    ));
}

#[test]
fn the_driver_never_runs_a_timer_cleared_before_its_turn() {
    async_run!(|ctx: JSContext| within(
        "the_driver_never_runs_a_timer_cleared_before_its_turn",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            let fired = Rc::new(AtomicI32::new(0));
            let fired_clone = fired.clone();
            ctx.global().set(
                "hit",
                JSFunc::new(&ctx, move || {
                    fired_clone.fetch_add(1, Ordering::SeqCst);
                })?,
            )?;
            let id: u32 = ctx.eval(Source::from_bytes("setTimeout(hit, 0)"))?;
            // Past its due time, before the driver had a turn.
            std::thread::sleep(Duration::from_millis(20));
            ctx.eval::<()>(Source::from_bytes(format!("clearTimeout({id})")))?;
            sleep(Duration::from_millis(50)).await;
            assert_eq!(fired.load(Ordering::SeqCst), 0);
            Ok(())
        }
    ));
}

#[test]
fn context_drop_cancels_registered_timers() {
    async_run!(|ctx: JSContext| within(
        "context_drop_cancels_registered_timers",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            let registry = TimerRegistry::get(&ctx).unwrap();
            ctx.eval::<u32>(Source::from_bytes("setInterval(() => {}, 60_000)"))?;
            assert_eq!(registry.len(), 1);
            drop(ctx);
            assert!(registry.is_empty());
            Ok(())
        }
    ));
}

#[test]
fn context_task_shutdown_unregisters_pending_sleep() {
    async_run!(|ctx: JSContext| within(
        "context_task_shutdown_unregisters_pending_sleep",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            let registry = TimerRegistry::get(&ctx).unwrap();
            ctx.eval::<JSValue>(Source::from_bytes("Rong.sleep(60_000)"))?;
            tokio::task::yield_now().await;
            assert_eq!(lock_poison(&registry.inner.sleeps).len(), 1);
            ctx.shutdown_tasks().await;
            assert!(lock_poison(&registry.inner.sleeps).is_empty());
            Ok(())
        }
    ));
}

#[test]
fn timer_cancellation_before_wait_is_observed() {
    async_run!(|_ctx: JSContext| async move {
        let (cancel, mut cancel_rx) = TimerCancellation::new();
        cancel.cancel();
        tokio::time::timeout(
            Duration::from_millis(100),
            TimerCancellation::cancelled(&mut cancel_rx),
        )
        .await
        .expect("a cancellation made before the wait is still seen");
        Ok(())
    });
}

#[test]
fn timer_registries_are_isolated_by_context() {
    async_run!(|ctx: JSContext| within(
        "timer_registries_are_isolated_by_context",
        Duration::from_secs(20),
        async move {
            init(&ctx)?;
            let second_ctx = ctx.runtime().context();
            init(&second_ctx)?;
            let first = TimerRegistry::get(&ctx).unwrap();
            let second = TimerRegistry::get(&second_ctx).unwrap();
            assert!(!Rc::ptr_eq(&first.inner, &second.inner));
            Ok(())
        }
    ));
}
