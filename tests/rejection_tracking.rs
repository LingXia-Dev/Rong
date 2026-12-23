//! Promise rejections nothing handles reach the embedder's tracker once the
//! job queue has drained; on an engine that cannot report an event, asking for
//! it is refused.

use rong_test::*;
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<String>>>;

fn text(value: &JSValue) -> String {
    value
        .to_string_coerced()
        .unwrap_or_else(|_| "<unprintable>".to_string())
}

fn line(event: &RejectionEvent) -> String {
    match event {
        RejectionEvent::Unhandled { reason, .. } => format!("unhandled: {}", text(reason)),
        RejectionEvent::HandledLater { reason, .. } => format!("handled later: {}", text(reason)),
    }
}

/// Logs every event, or returns `None` when the engine cannot report `events`
/// after checking that asking for them is refused.
fn track(ctx: &JSContext, events: RejectionEvents) -> JSResult<Option<Log>> {
    let supported = ctx.supports_rejection_tracking();
    let log: Log = Rc::default();
    let sink = log.clone();
    let result = ctx.set_rejection_tracker(events, move |_, event| {
        sink.borrow_mut().push(line(&event));
        Ok(())
    });
    let can = (supported.unhandled || !events.unhandled)
        && (supported.handled_later || !events.handled_later);
    if can {
        result?;
        Ok(Some(log))
    } else {
        let err = result.expect_err("an event the engine cannot report must be refused");
        assert!(err.is_code(rong::error::E_NOT_SUPPORTED), "{err}");
        Ok(None)
    }
}

fn eval(ctx: &JSContext, code: &str) -> JSResult<()> {
    ctx.eval::<()>(Source::from_bytes(code))
}

fn logged(log: &Log) -> Vec<String> {
    log.borrow().clone()
}

#[test]
fn an_unhandled_rejection_is_reported_once() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, RejectionEvents::UNHANDLED)? else {
        return Ok(());
    };
    eval(&ctx, "Promise.reject(new Error('lost')); undefined")?;
    eval(
        &ctx,
        "(async () => { throw new TypeError('in async'); })(); undefined",
    )?;
    rt.run_pending_jobs();
    rt.run_pending_jobs();
    assert_eq!(
        logged(&log),
        ["unhandled: Error: lost", "unhandled: TypeError: in async"]
    );
    ctx.clear_rejection_tracker();
    Ok(())
}

#[test]
fn a_rejection_handled_in_the_same_turn_is_not_reported() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, RejectionEvents::UNHANDLED)? else {
        return Ok(());
    };
    eval(
        &ctx,
        r#"
        const p = Promise.reject(1);
        p.catch(() => {});
        Promise.reject(2).then(null, () => {});
        const q = Promise.reject(3);
        Promise.resolve().then(() => q.catch(() => {}));
        undefined
        "#,
    )?;
    rt.run_pending_jobs();
    rt.run_pending_jobs();
    assert_eq!(logged(&log), Vec::<String>::new());
    ctx.clear_rejection_tracker();
    Ok(())
}

#[test]
fn a_rejection_handled_later_is_reported_again() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, RejectionEvents::ALL)? else {
        return Ok(());
    };
    eval(
        &ctx,
        "globalThis.late = Promise.reject(new Error('late')); undefined",
    )?;
    rt.run_pending_jobs();
    assert_eq!(logged(&log), ["unhandled: Error: late"]);

    eval(&ctx, "late.catch(() => {}); undefined")?;
    rt.run_pending_jobs();
    rt.run_pending_jobs();
    assert_eq!(
        logged(&log),
        ["unhandled: Error: late", "handled later: Error: late"]
    );
    ctx.clear_rejection_tracker();
    Ok(())
}

#[test]
fn rejections_with_any_reason_are_reported_in_order() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, RejectionEvents::UNHANDLED)? else {
        return Ok(());
    };
    eval(
        &ctx,
        r#"
        Promise.reject('boom');
        Promise.reject(undefined);
        Promise.reject(null);
        Promise.reject({ tag: 'plain' });
        for (let i = 0; i < 5; i++) Promise.reject(i);
        undefined
        "#,
    )?;
    rt.run_pending_jobs();
    assert_eq!(
        logged(&log),
        [
            "unhandled: boom",
            "unhandled: undefined",
            "unhandled: null",
            "unhandled: [object Object]",
            "unhandled: 0",
            "unhandled: 1",
            "unhandled: 2",
            "unhandled: 3",
            "unhandled: 4",
        ]
    );
    ctx.clear_rejection_tracker();
    Ok(())
}

/// A rejection the tracker causes is reported after the next drain, so a
/// tracker that always rejects again cannot keep one drain going; a tracker
/// that fails does not stop the events after it.
#[test]
fn a_tracker_that_rejects_or_fails() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    if !ctx.supports_rejection_tracking().unhandled {
        assert!(track(&ctx, RejectionEvents::UNHANDLED)?.is_none());
        return Ok(());
    }
    let log: Log = Rc::default();
    let sink = log.clone();
    ctx.set_rejection_tracker(RejectionEvents::UNHANDLED, move |ctx, event| {
        let line = line(&event);
        sink.borrow_mut().push(line.clone());
        ctx.eval::<()>(Source::from_bytes(
            "Promise.reject('from tracker'); undefined",
        ))?;
        if line.ends_with("fails") {
            return Err(HostError::new(rong::error::E_INTERNAL, "tracker failed").into());
        }
        Ok(())
    })?;

    eval(
        &ctx,
        "Promise.reject('fails'); Promise.reject('after'); undefined",
    )?;
    rt.run_pending_jobs();
    assert_eq!(logged(&log), ["unhandled: fails", "unhandled: after"]);

    rt.run_pending_jobs();
    rt.run_pending_jobs();
    assert_eq!(
        logged(&log),
        [
            "unhandled: fails",
            "unhandled: after",
            // Both events of the first drain rejected once each.
            "unhandled: from tracker",
            "unhandled: from tracker",
            // Which rejected once more at the second drain.
            "unhandled: from tracker",
            "unhandled: from tracker",
        ]
    );
    ctx.clear_rejection_tracker();
    Ok(())
}

/// The reason is handed over as it is, even when it was made in another
/// context of the runtime.
#[test]
fn a_reason_from_another_context_keeps_its_identity() -> JSResult<()> {
    let rt = RongJS::runtime();
    let b = rt.context();
    let a = rt.context();
    if !a.supports_rejection_tracking().unhandled {
        assert!(track(&a, RejectionEvents::UNHANDLED)?.is_none());
        return Ok(());
    }
    b.eval::<()>(Source::from_bytes(
        "globalThis.failure = new Error('from b');",
    ))?;
    a.global()
        .set("failure", b.global().get::<_, JSObject>("failure")?)?;
    a.set_rejection_tracker(RejectionEvents::UNHANDLED, |ctx, event| {
        if let RejectionEvent::Unhandled { reason, promise } = event {
            ctx.global().set("seenReason", reason)?;
            ctx.global().set("seenPromise", promise)?;
        }
        Ok(())
    })?;
    eval(
        &a,
        "globalThis.rejected = Promise.reject(failure); undefined",
    )?;
    rt.run_pending_jobs();
    let same: bool = a.eval(Source::from_bytes(
        "seenReason === failure && seenPromise === rejected",
    ))?;
    assert!(same);
    a.clear_rejection_tracker();
    Ok(())
}

#[test]
fn a_cleared_tracker_reports_nothing() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, RejectionEvents::UNHANDLED)? else {
        return Ok(());
    };
    eval(&ctx, "Promise.reject('first'); undefined")?;
    ctx.clear_rejection_tracker();
    rt.run_pending_jobs();
    eval(&ctx, "Promise.reject('second'); undefined")?;
    rt.run_pending_jobs();
    assert_eq!(logged(&log), Vec::<String>::new());
    Ok(())
}

/// Pins what each engine reports, so a backend that silently loses its hook
/// fails here instead of skipping the tests above.
#[test]
fn each_engine_reports_what_it_can() {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let jscore = cfg!(any(
        feature = "primary-jscore",
        all(
            feature = "jscore",
            not(feature = "primary-quickjs"),
            not(feature = "primary-jsvm")
        )
    ));
    let expected = if jscore && cfg!(any(feature = "jscore-source", feature = "jscore-rejection")) {
        RejectionEvents::UNHANDLED
    } else if jscore {
        // Only private API on the system framework, behind `jscore-rejection`.
        RejectionEvents::NONE
    } else {
        RejectionEvents::ALL
    };
    assert_eq!(ctx.supports_rejection_tracking(), expected);
}

const HANDLED_LATER: RejectionEvents = RejectionEvents {
    unhandled: false,
    handled_later: true,
};

#[test]
fn a_tracker_gets_only_the_events_it_asked_for() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, HANDLED_LATER)? else {
        return Ok(());
    };
    eval(
        &ctx,
        r#"
        globalThis.late = Promise.reject(new Error('late'));
        Promise.reject(new Error('in turn')).catch(() => {});
        undefined
        "#,
    )?;
    rt.run_pending_jobs();
    assert!(logged(&log).is_empty(), "{:?}", logged(&log));

    eval(&ctx, "late.catch(() => {}); undefined")?;
    rt.run_pending_jobs();
    assert_eq!(logged(&log), ["handled later: Error: late"]);
    ctx.clear_rejection_tracker();
    Ok(())
}

#[test]
fn a_tracker_for_unhandled_only_is_not_told_of_later_handlers() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let Some(log) = track(&ctx, RejectionEvents::UNHANDLED)? else {
        return Ok(());
    };
    eval(
        &ctx,
        "globalThis.late = Promise.reject(new Error('late')); undefined",
    )?;
    rt.run_pending_jobs();
    eval(&ctx, "late.catch(() => {}); undefined")?;
    rt.run_pending_jobs();
    assert_eq!(logged(&log), ["unhandled: Error: late"]);
    ctx.clear_rejection_tracker();
    Ok(())
}

/// Tracks every event this engine can report, or `None` when it reports none.
fn track_all_it_can(ctx: &JSContext) -> JSResult<Option<(Log, RejectionEvents)>> {
    let events = ctx.supports_rejection_tracking();
    if !events.unhandled {
        return Ok(None);
    }
    Ok(track(ctx, events)?.map(|log| (log, events)))
}

/// Each tracker an embedder may register here: unhandled alone (the usual
/// one) and, where the engine reports it, every event.
fn configurations(ctx: &JSContext) -> Vec<RejectionEvents> {
    let can = ctx.supports_rejection_tracking();
    let mut sets = Vec::new();
    if can.unhandled {
        sets.push(RejectionEvents::UNHANDLED);
        if can.handled_later {
            sets.push(RejectionEvents::ALL);
        }
    }
    sets
}

async fn rejection_of(promise: Promise) -> String {
    let err = promise
        .into_future::<JSValue>()
        .await
        .expect_err("the awaited promise rejects");
    err.to_string()
}

#[test]
fn a_promise_rust_awaits_that_had_already_rejected_is_not_reported() {
    // An async function that throws rejects before evaluation returns: the
    // engine sees it with no handler before Rust awaits it.
    async_run!(|ctx: JSContext| async move {
        for events in configurations(&ctx) {
            let log = track(&ctx, events)?.expect("the engine reports these");
            for (code, message) in [
                ("(async () => { throw new Error('thrown'); })()", "thrown"),
                ("Promise.reject(new TypeError('rejected'))", "rejected"),
            ] {
                let err = ctx
                    .eval_async::<JSValue>(Source::from_bytes(code))
                    .await
                    .expect_err("the awaited promise rejects");
                assert!(err.to_string().contains(message), "{err}");
                let promise = ctx.eval::<Promise>(Source::from_bytes(code))?;
                assert!(rejection_of(promise).await.contains(message));
            }
            ctx.runtime().run_pending_jobs();
            // Nor as handled later, where the engine reports that.
            assert_eq!(logged(&log), Vec::<String>::new());
            // Tracking still reports what nothing awaits.
            eval(&ctx, "Promise.reject(new Error('lost')); undefined")?;
            ctx.runtime().run_pending_jobs();
            assert_eq!(logged(&log), ["unhandled: Error: lost"]);
            ctx.clear_rejection_tracker();
        }
        Ok(())
    });
}

#[test]
fn a_promise_that_rejects_while_rust_awaits_it_is_not_reported() {
    async_run!(|ctx: JSContext| async move {
        let Some((log, _)) = track_all_it_can(&ctx)? else {
            return Ok(());
        };
        let promise = ctx.eval::<Promise>(Source::from_bytes(
            "new Promise((_, reject) => { globalThis.rejectIt = reject; })",
        ))?;
        let mut waiting = Box::pin(promise.into_future::<JSValue>());
        // The first poll attaches the handlers, while the promise is pending.
        std::future::poll_fn(|cx| {
            assert!(waiting.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        eval(&ctx, "rejectIt(new Error('later')); undefined")?;
        let err = waiting.await.expect_err("the awaited promise rejects");
        assert!(err.to_string().contains("later"), "{err}");
        ctx.runtime().run_pending_jobs();
        assert_eq!(logged(&log), Vec::<String>::new());
        ctx.clear_rejection_tracker();
        Ok(())
    });
}

#[test]
fn a_promise_rust_awaits_that_resolves_reports_nothing() {
    async_run!(|ctx: JSContext| async move {
        let Some((log, _)) = track_all_it_can(&ctx)? else {
            return Ok(());
        };
        for code in ["Promise.resolve(3)", "(async () => 3)()"] {
            let value: i32 = ctx.eval_async(Source::from_bytes(code)).await?;
            assert_eq!(value, 3);
        }
        ctx.runtime().run_pending_jobs();
        assert_eq!(logged(&log), Vec::<String>::new());
        ctx.clear_rejection_tracker();
        Ok(())
    });
}

#[test]
fn a_rejection_reported_before_rust_awaits_it_is_reported_once() {
    // The await cannot take back a report already made: an engine that sees
    // late handlers says so, the others say nothing more.
    async_run!(|ctx: JSContext| async move {
        let Some((log, events)) = track_all_it_can(&ctx)? else {
            return Ok(());
        };
        eval(
            &ctx,
            "globalThis.early = Promise.reject(new Error('early')); undefined",
        )?;
        ctx.runtime().run_pending_jobs();
        assert_eq!(logged(&log), ["unhandled: Error: early"]);
        let promise = ctx.eval::<Promise>(Source::from_bytes("early"))?;
        assert!(rejection_of(promise).await.contains("early"));
        ctx.runtime().run_pending_jobs();
        let mut expected = vec!["unhandled: Error: early"];
        if events.handled_later {
            expected.push("handled later: Error: early");
        }
        assert_eq!(logged(&log), expected);
        ctx.clear_rejection_tracker();
        Ok(())
    });
}

#[test]
fn a_function_rust_calls_and_awaits_is_not_reported() {
    // `call_async` and the invoke queue run the call's jobs before Rust holds
    // the promise; its handlers must still come before any report.
    async_run!(|ctx: JSContext| async move {
        for events in configurations(&ctx) {
            let log = track(&ctx, events)?.expect("the engine reports these");
            for (code, message) in [
                ("async () => { throw new Error('at once'); }", "at once"),
                (
                    "async () => { await null; throw new Error('after a turn'); }",
                    "after a turn",
                ),
            ] {
                let f: JSFunc = ctx.eval(Source::from_bytes(format!("({code})")))?;
                let err = f
                    .call_async::<_, JSValue>(None, ())
                    .await
                    .expect_err("the call rejects");
                assert!(err.to_string().contains(message), "{err}");
                for priority in [JsInvokePriority::Normal, JsInvokePriority::Event] {
                    let err = enqueue_js_invoke(&ctx, f.clone(), None, None, priority, None, true)
                        .await
                        .expect_err("the invoke rejects");
                    assert!(err.to_string().contains(message), "{err}");
                }
                // Without a reply the queue awaits it in a task of its own.
                enqueue_js_invoke(
                    &ctx,
                    f.clone(),
                    None,
                    None,
                    JsInvokePriority::Normal,
                    None,
                    false,
                )
                .await?;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            ctx.runtime().run_pending_jobs();
            assert_eq!(
                logged(&log),
                Vec::<String>::new(),
                "handled_later: {}",
                events.handled_later
            );
            ctx.clear_rejection_tracker();
        }
        Ok(())
    });
}

#[test]
fn a_rejected_promise_rust_holds_but_awaits_later_is_reported() {
    // `call` delivers at its checkpoint: a promise awaited only afterwards had
    // no handler when the queue drained.
    async_run!(|ctx: JSContext| async move {
        for events in configurations(&ctx) {
            let log = track(&ctx, events)?.expect("the engine reports these");
            let f: JSFunc = ctx.eval(Source::from_bytes(
                "(async () => { throw new Error('kept'); })",
            ))?;
            let promise: Promise = f.call(None, ())?;
            ctx.runtime().run_pending_jobs();
            assert!(rejection_of(promise).await.contains("kept"));
            ctx.runtime().run_pending_jobs();
            let mut expected = vec!["unhandled: Error: kept"];
            if events.handled_later {
                expected.push("handled later: Error: kept");
            }
            assert_eq!(logged(&log), expected);
            ctx.clear_rejection_tracker();
        }
        Ok(())
    });
}

/// Rejects a promise made in `maker` and awaits it through `awaiter`; the
/// tracker sits on `maker`, where the rejection is recorded.
async fn await_across(maker: &JSContext, awaiter: &JSContext) -> JSResult<()> {
    for events in configurations(maker) {
        let log = track(maker, events)?.expect("the engine reports these");
        eval(
            maker,
            "globalThis.p = (async () => { throw new Error('from the maker'); })(); undefined",
        )?;
        awaiter
            .global()
            .set("p", maker.global().get::<_, JSObject>("p")?)?;
        let promise = awaiter.eval::<Promise>(Source::from_bytes("p"))?;
        // Only that it rejects: the text of an Error from another context is
        // a separate matter.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            promise.into_future::<JSValue>(),
        )
        .await
        .expect("the await through the other context settles")
        .expect_err("the awaited promise rejects");
        awaiter.runtime().run_pending_jobs();
        assert_eq!(logged(&log), Vec::<String>::new());
        maker.clear_rejection_tracker();
    }
    Ok(())
}

#[test]
fn a_promise_awaited_through_a_later_context_is_not_reported() {
    async_run!(|ctx: JSContext| async move {
        let later = ctx.runtime().context();
        await_across(&ctx, &later).await
    });
}

#[test]
fn a_promise_awaited_through_an_earlier_context_is_not_reported() {
    async_run!(|ctx: JSContext| async move {
        let later = ctx.runtime().context();
        await_across(&later, &ctx).await
    });
}

#[test]
fn an_await_withdraws_only_its_own_promise() {
    async_run!(|ctx: JSContext| async move {
        for events in configurations(&ctx) {
            let log = track(&ctx, events)?.expect("the engine reports these");
            eval(&ctx, "Promise.reject(new Error('a')); undefined")?;
            let err = ctx
                .eval_async::<JSValue>(Source::from_bytes(
                    "(async () => { throw new Error('awaited'); })()",
                ))
                .await
                .expect_err("the awaited promise rejects");
            assert!(err.to_string().contains("awaited"), "{err}");
            eval(&ctx, "Promise.reject(new Error('b')); undefined")?;
            ctx.runtime().run_pending_jobs();
            assert_eq!(logged(&log), ["unhandled: Error: a", "unhandled: Error: b"]);
            ctx.clear_rejection_tracker();
        }
        Ok(())
    });
}

#[test]
fn a_call_rust_awaits_still_reports_the_rejections_it_left_behind() {
    // Withdrawing is for the promise the call returned; another it rejected
    // and dropped is reported by the same call, with no later drain needed.
    async_run!(|ctx: JSContext| async move {
        for events in configurations(&ctx) {
            let log = track(&ctx, events)?.expect("the engine reports these");
            let plain: JSFunc = ctx.eval(Source::from_bytes(
                "(() => { Promise.reject(new Error('left by a function')); return 1; })",
            ))?;
            assert_eq!(plain.call_async::<_, i32>(None, ()).await?, 1);
            assert_eq!(logged(&log), ["unhandled: Error: left by a function"]);
            let asynchronous: JSFunc = ctx.eval(Source::from_bytes(
                "(async () => { Promise.reject(new Error('left by an async function')); return 1; })",
            ))?;
            assert_eq!(asynchronous.call_async::<_, i32>(None, ()).await?, 1);
            assert_eq!(
                logged(&log),
                [
                    "unhandled: Error: left by a function",
                    "unhandled: Error: left by an async function"
                ]
            );
            ctx.clear_rejection_tracker();
        }
        Ok(())
    });
}

#[test]
fn a_queued_call_whose_promise_settles_later_still_gets_its_outcome() {
    // The queue attaches before its task first polls; that poll must take
    // over the wake-up, or the reply never comes.
    async_run!(|ctx: JSContext| async move {
        for events in configurations(&ctx) {
            let log = track(&ctx, events)?.expect("the engine reports these");
            let f: JSFunc = ctx.eval(Source::from_bytes(
                "(() => new Promise((_, reject) => { globalThis.rejectLate = reject; }))",
            ))?;
            let later = ctx.clone();
            ctx.spawn_task(async move {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let _ = later.eval::<()>(Source::from_bytes(
                    "rejectLate(new Error('late')); undefined",
                ));
                later.runtime().run_pending_jobs();
            });
            let reply = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                enqueue_js_invoke(&ctx, f, None, None, JsInvokePriority::Normal, None, true),
            )
            .await
            .expect("the reply comes once the promise settles");
            let err = reply.expect_err("the invoke rejects");
            assert!(err.to_string().contains("late"), "{err}");
            ctx.runtime().run_pending_jobs();
            assert_eq!(logged(&log), Vec::<String>::new());
            ctx.clear_rejection_tracker();
        }
        Ok(())
    });
}

/// The handler was still queued when the request dropped the jobs, so nobody
/// can tell that the rejection would have stayed unhandled.
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm"))
))]
#[test]
fn a_rejection_whose_handler_an_interruption_dropped_is_not_reported() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let log = track(&ctx, RejectionEvents::ALL)
        .unwrap()
        .expect("QuickJS reports both events");
    let interrupt = runtime.interrupt_handle();
    let request = interrupt.clone();
    ctx.global()
        .set(
            "__arm",
            JSFunc::new(&ctx, move || request.interrupt()).unwrap(),
        )
        .unwrap();
    ctx.eval::<()>(Source::from_bytes(
        "Promise.resolve().then(() => __arm());
         const late = Promise.reject('late');
         Promise.resolve().then(() => late.catch(() => {}));
         undefined",
    ))
    .unwrap();
    runtime.run_pending_jobs();
    interrupt.clear();
    runtime.run_pending_jobs();
    assert!(log.borrow().is_empty(), "reported: {:?}", log.borrow());

    // Later rejections are still reported.
    ctx.eval::<()>(Source::from_bytes("Promise.reject('next'); undefined"))
        .unwrap();
    runtime.run_pending_jobs();
    assert_eq!(*log.borrow(), ["unhandled: next"]);
}
