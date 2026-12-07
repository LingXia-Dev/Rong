use rong_test::*;

// Primary engine configurations where `JSRuntime::memory_usage` is backed by a
// native heap-statistics API:
// - QuickJS (all targets)
// - HarmonyOS JSVM (`target_env = "ohos"`)
// - JavaScriptCore source/JSCOnly builds (`jscore-source`, or `jscore` on
//   non-Apple targets)
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm")),
    all(
        target_env = "ohos",
        any(
            feature = "primary-jsvm",
            all(feature = "jsvm", not(feature = "jscore"))
        )
    ),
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
            feature = "jscore-source",
            not(any(target_os = "macos", target_os = "ios"))
        )
    )
))]
#[test]
fn configured_engine_reports_memory_usage() {
    let runtime = RongJS::runtime();
    let bare = runtime
        .memory_usage()
        .expect("configured engine backend must report memory statistics");
    let bare_allocated = bare
        .allocated_bytes
        .expect("configured engine backend must report allocated_bytes");
    assert!(
        bare_allocated > 0,
        "expected positive allocated_bytes on new runtime: {bare:?}"
    );

    let ctx = runtime.context();
    ctx.eval::<()>(Source::from_bytes(
        "globalThis.__rongInit = Array.from({ length: 256 }, (_, i) => ({ i }));",
    ))
    .expect("context evaluation must succeed");
    let with_ctx = runtime
        .memory_usage()
        .expect("configured engine backend must report memory statistics with context");
    let with_ctx_allocated = with_ctx
        .allocated_bytes
        .expect("configured engine backend must report allocated_bytes with context");
    assert!(
        with_ctx.used_bytes > bare.used_bytes || with_ctx_allocated >= bare_allocated,
        "context memory usage must remain valid: bare={bare:?}, with_ctx={with_ctx:?}"
    );
}

// Apple's system JavaScriptCore.framework exposes no public heap-statistics C
// API, so default system-framework builds return `None` rather than linking
// private SPIs.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    any(
        feature = "primary-jscore",
        all(
            feature = "jscore",
            not(feature = "primary-quickjs"),
            not(feature = "primary-jsvm")
        )
    ),
    not(feature = "jscore-source")
))]
#[test]
fn apple_system_jscore_reports_none_for_memory_usage() {
    let runtime = RongJS::runtime();
    assert_eq!(runtime.memory_usage(), None);
}

#[test]
fn memory_usage_grows_with_live_allocations() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let Some(before) = runtime.memory_usage() else {
        return;
    };

    ctx.eval::<()>(Source::from_bytes(
        r#"
        const items = [];
        for (let i = 0; i < 4000; i++) {
            items.push({ index: i, label: "entry-" + i + "-" + "x".repeat(64) });
        }
        const buf = new ArrayBuffer(1024 * 1024);
        new Uint8Array(buf).fill(0x5a);
        globalThis.__rongMemHold = { items, buf };
        "#,
    ))
    .expect("allocation script must succeed");

    let after = runtime
        .memory_usage()
        .expect("engine that reported before allocation must report after");

    assert!(
        after.used_bytes >= before.used_bytes + 256 * 1024,
        "expected used_bytes to grow substantially after live heap allocations: before={before:?}, after={after:?}"
    );

    if let (Some(before_objs), Some(after_objs)) = (before.object_count, after.object_count) {
        assert!(
            after_objs >= before_objs + 4000,
            "expected object_count to grow by at least 4000: before={before:?}, after={after:?}"
        );
    }
}

// QuickJS and HarmonyOS JSVM perform synchronous full collection in `run_gc()`.
// (JavaScriptCore reports `heapSize` 0 until its first collection, so a peak
// read here would not show the drop: `run_gc_reclaims_a_dropped_context` covers it.)
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm")),
    all(
        target_env = "ohos",
        any(
            feature = "primary-jsvm",
            all(feature = "jsvm", not(feature = "jscore"))
        )
    )
))]
#[test]
fn memory_usage_decreases_after_gc_reclaims_unreachable_heap() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();

    ctx.eval::<()>(Source::from_bytes(
        r#"
        globalThis.__rongMemTransient = [];
        for (let i = 0; i < 8000; i++) {
            globalThis.__rongMemTransient.push({ index: i, payload: "x".repeat(128) });
        }
        "#,
    ))
    .expect("transient allocation must succeed");
    let peak = runtime
        .memory_usage()
        .expect("memory_usage must be available");

    ctx.eval::<()>(Source::from_bytes("delete globalThis.__rongMemTransient;"))
        .expect("releasing global reference must succeed");
    runtime.run_gc();

    let after_gc = runtime
        .memory_usage()
        .expect("memory_usage must remain available after GC");
    assert!(
        after_gc.used_bytes < peak.used_bytes,
        "expected run_gc() to reclaim unreachable objects: peak={peak:?}, after_gc={after_gc:?}"
    );
}

// A retired page's context: its objects are garbage once the context drops,
// and only a collection returns them. Engines whose `run_gc()` collects
// synchronously: QuickJS, HarmonyOS JSVM, source/JSCOnly JavaScriptCore.
#[cfg(any(
    feature = "primary-quickjs",
    all(feature = "quickjs", not(feature = "jscore"), not(feature = "jsvm")),
    all(
        target_env = "ohos",
        any(
            feature = "primary-jsvm",
            all(feature = "jsvm", not(feature = "jscore"))
        )
    ),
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
            feature = "jscore-source",
            not(any(target_os = "macos", target_os = "ios"))
        )
    )
))]
#[test]
fn run_gc_reclaims_a_dropped_context() {
    // A page lives and dies in frames of its own, as in an embedder: JavaScriptCore
    // scans the stack conservatively, and a context dropped in the collecting
    // frame can leave its global object in a stale slot there.
    #[inline(never)]
    fn open_and_close_a_page(runtime: &JSRuntime) {
        let ctx = runtime.context();
        ctx.eval::<()>(Source::from_bytes(
            r#"
            globalThis.__rongPage = [];
            for (let i = 0; i < 20000; i++) {
                globalThis.__rongPage.push({ index: i, payload: "page-" + i + "x".repeat(256) });
            }
            "#,
        ))
        .expect("page allocation must succeed");
    }

    // Its own thread: no stale word of an earlier test can name its global.
    rong_test::context_release::on_clean_stack(|| {
        let runtime = RongJS::runtime();
        let baseline = runtime
            .memory_usage()
            .expect("memory_usage must be available");
        open_and_close_a_page(&runtime);
        let retired = runtime
            .memory_usage()
            .expect("memory_usage must remain available");
        // Stale words the page's frames left below this one would keep it alive.
        rong_test::context_release::scrub_stack();
        runtime.run_gc();
        let collected = runtime
            .memory_usage()
            .expect("memory_usage must remain available after GC");
        let grown = retired.used_bytes.saturating_sub(baseline.used_bytes);
        assert!(
            grown > 1024 * 1024,
            "the page must have grown the heap: baseline={baseline:?}, retired={retired:?}"
        );
        assert!(
            collected.used_bytes < baseline.used_bytes + grown / 2,
            "run_gc() must return most of a dropped context's heap: baseline={baseline:?}, retired={retired:?}, collected={collected:?}"
        );
    });
}

// Source/JSCOnly JavaScriptCore collects and sweeps from timers on WTF's run
// loop: an embedder that drives them gets a dropped context's heap back without
// asking for a collection.
#[cfg(all(
    feature = "jscore-source",
    not(feature = "primary-quickjs"),
    not(feature = "primary-jsvm")
))]
#[test]
fn engine_timers_reclaim_a_dropped_context() {
    #[inline(never)]
    fn open_and_close_a_page(runtime: &JSRuntime) {
        let ctx = runtime.context();
        fill_a_page(&ctx);
    }

    rong_test::context_release::on_clean_stack(|| {
        assert_engine_timers_reclaim(open_and_close_a_page);
    });
}

/// JavaScriptCore's full-collection timer waits in proportion to what the
/// last full collection freed: after one that freed nothing, it would never
/// fire for a context dropped since.
#[cfg(all(
    feature = "jscore-source",
    not(feature = "primary-quickjs"),
    not(feature = "primary-jsvm")
))]
#[test]
fn engine_timers_reclaim_a_context_dropped_after_a_fruitless_collection() {
    #[inline(never)]
    fn open_collect_and_close_a_page(runtime: &JSRuntime) {
        let ctx = runtime.context();
        fill_a_page(&ctx);
        // The second collection finds the page live and nothing else to free.
        runtime.run_gc();
        runtime.run_gc();
    }

    rong_test::context_release::on_clean_stack(|| {
        assert_engine_timers_reclaim(open_collect_and_close_a_page);
    });
}

#[cfg(all(
    feature = "jscore-source",
    not(feature = "primary-quickjs"),
    not(feature = "primary-jsvm")
))]
fn fill_a_page(ctx: &JSContext) {
    ctx.eval::<()>(Source::from_bytes(
        r#"
        globalThis.__rongPage = [];
        for (let i = 0; i < 20000; i++) {
            globalThis.__rongPage.push({ index: i, payload: "page-" + i + "x".repeat(256) });
        }
        "#,
    ))
    .expect("page allocation must succeed");
}

/// Runs `open_and_close` on a fresh runtime, then drives only the engine's
/// timers until most of the heap it grew is back.
#[cfg(all(
    feature = "jscore-source",
    not(feature = "primary-quickjs"),
    not(feature = "primary-jsvm")
))]
fn assert_engine_timers_reclaim(open_and_close: fn(&JSRuntime)) {
    let runtime = RongJS::runtime();
    let baseline = runtime
        .memory_usage()
        .expect("memory_usage must be available");
    open_and_close(&runtime);
    let retired = runtime
        .memory_usage()
        .expect("memory_usage must remain available");
    let grown = retired.used_bytes.saturating_sub(baseline.used_bytes);
    assert!(
        grown > 1024 * 1024,
        "the page must have grown the heap: baseline={baseline:?}, retired={retired:?}"
    );

    // The full-collection timer waits in proportion to the last collection's
    // length: bound the wait generously and poll at least every 50 ms.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut latest = retired;
    let mut rounds = 0u32;
    while std::time::Instant::now() < deadline {
        rounds += 1;
        // Stale words the page's frames left below this one would keep it alive.
        rong_test::context_release::scrub_stack();
        let next = runtime
            .run_engine_timers()
            .expect("source JavaScriptCore has engine timers");
        latest = runtime
            .memory_usage()
            .expect("memory_usage must remain available");
        if latest.used_bytes < baseline.used_bytes + grown / 2 {
            return;
        }
        std::thread::sleep(next.min(std::time::Duration::from_millis(50)));
    }
    panic!(
        "engine timers must return most of a dropped context's heap after {rounds} rounds: baseline={baseline:?}, retired={retired:?}, latest={latest:?}"
    );
}

#[test]
fn shared_and_pinned_worker_pools_report_memory_usage() {
    let shared = Rong::<RongJS>::builder()
        .shared()
        .workers(2)
        .build()
        .expect("shared pool must start");
    let pinned = Rong::<RongJS>::builder()
        .pinned::<u64, usize>()
        .workers(2)
        .build()
        .expect("pinned pool must start");

    let expected_some = RongJS::runtime().memory_usage().is_some();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime must start");

    rt.block_on(async {
        let shared_stats = shared.memory_usage().await;
        assert_eq!(shared_stats.len(), 2);
        for entry in &shared_stats {
            let entry = entry
                .as_ref()
                .expect("shared worker memory_usage must succeed");
            assert_eq!(entry.is_some(), expected_some);
            if let Some(usage) = entry {
                assert!(usage.allocated_bytes.unwrap_or(0) > 0);
            }
        }

        let worker0_shared = shared.worker(0).expect("shared worker 0 must exist");
        let idle_usage = worker0_shared
            .memory_usage()
            .await
            .expect("shared worker idle memory_usage must succeed");
        worker0_shared
            .call(|runtime, _rx| async move {
                let ctx = runtime.context();
                ctx.eval::<i32>(Source::from_bytes("20 + 22"))
            })
            .await
            .expect("shared worker eval must succeed");
        if let (Some(idle), Some(active)) = (
            idle_usage,
            worker0_shared
                .memory_usage()
                .await
                .expect("shared worker memory_usage must succeed"),
        ) {
            assert!(active.allocated_bytes.unwrap_or(0) >= idle.allocated_bytes.unwrap_or(0));
        }

        // Seed state on a pinned key and verify sampling memory usage neither
        // requires a key nor disturbs existing per-key state.
        let count = pinned
            .call(42, |runtime, _key, state, _rx| async move {
                let ctx = runtime.context();
                match ctx.eval::<usize>(Source::from_bytes("3")) {
                    Ok(add) => {
                        let next = state.unwrap_or(0) + add;
                        (Ok::<usize, RongJSError>(next), Some(next))
                    }
                    Err(err) => (Err(err), state),
                }
            })
            .await
            .expect("pinned call must succeed");
        assert_eq!(count, 3);

        let pinned_stats = pinned.memory_usage().await;
        assert_eq!(pinned_stats.len(), 2);
        for entry in &pinned_stats {
            let entry = entry
                .as_ref()
                .expect("pinned worker memory_usage must succeed");
            assert_eq!(entry.is_some(), expected_some);
            if let Some(usage) = entry {
                assert!(usage.allocated_bytes.unwrap_or(0) > 0);
            }
        }

        let key_worker = pinned.worker_for_key(&42);
        if let Some(key_worker_stats) = key_worker
            .memory_usage()
            .await
            .expect("pinned worker memory_usage must succeed")
        {
            assert!(key_worker_stats.allocated_bytes.unwrap_or(0) > 0);
        }

        let count_after = pinned
            .call(42, |_runtime, _key, state, _rx| async move {
                let current = state.unwrap_or(0);
                (Ok(current), Some(current))
            })
            .await
            .expect("pinned state must remain intact after memory_usage");
        assert_eq!(count_after, 3);
    });

    let blocking = shared
        .memory_usage_blocking()
        .expect("sync bridge is allowed outside the executor");
    assert_eq!(blocking.len(), 2);
    assert!(blocking.iter().all(Result::is_ok));
}

#[test]
fn memory_usage_works_reentrantly_inside_host_function_and_while_interrupted() {
    let runtime = RongJS::runtime();
    let ctx = runtime.context();
    let expected_some = runtime.memory_usage().is_some();

    ctx.global()
        .set(
            "__sampleAllocated",
            JSFunc::new(&ctx, |ctx: JSContext| -> JSResult<f64> {
                Ok(ctx
                    .runtime()
                    .memory_usage()
                    .and_then(|u| u.allocated_bytes)
                    .map(|b| b as f64)
                    .unwrap_or(-1.0))
            })
            .expect("host function must build"),
        )
        .expect("global function must install");

    let sampled: f64 = ctx
        .eval(Source::from_bytes("__sampleAllocated()"))
        .expect("re-entrant memory_usage call from JS must succeed");
    if expected_some {
        assert!(
            sampled > 0.0,
            "expected positive allocated_bytes inside host callback, got {sampled}"
        );
    } else {
        assert_eq!(sampled, -1.0);
    }

    // Even while an interruption request is active (rejecting new JS evals),
    // host-side `runtime.memory_usage()` must still succeed cleanly.
    let interrupt = runtime.interrupt_handle();
    interrupt.interrupt();
    assert!(ctx.eval::<i32>(Source::from_bytes("1 + 1")).is_err());
    assert_eq!(runtime.memory_usage().is_some(), expected_some);
    interrupt.clear();
}
