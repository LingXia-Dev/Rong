pub use rong::*;
// Re-export commonly used types for tests
pub use rong::function::{Constructor, Optional, Rest, This, ThisMut};

#[cfg(feature = "http")]
pub mod http {
    pub use axum;

    pub async fn spawn_axum(app: axum::Router) -> std::io::Result<std::net::SocketAddr> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, app).await {
                eprintln!("axum test server exited with error: {}", err);
            }
        });

        Ok(addr)
    }
}

pub fn thrown_js_value(ctx: &JSContext, err: &RongJSError) -> JSResult<JSValue> {
    err.thrown_value(ctx)
        .ok_or_else(|| HostError::new(rong::error::E_INTERNAL, "Expected thrown JS value").into())
}

pub fn thrown_object(ctx: &JSContext, err: &RongJSError) -> JSResult<JSObject> {
    let thrown = thrown_js_value(ctx, err)?;
    thrown.into_object().ok_or_else(|| {
        HostError::new(
            rong::error::E_INTERNAL,
            "Expected thrown value to be an object",
        )
        .into()
    })
}

pub fn thrown_object_prop<T>(ctx: &JSContext, err: &RongJSError, key: &str) -> JSResult<T>
where
    T: FromJSValue<JSEngineValue>,
{
    thrown_object(ctx, err)?.get(key)
}

pub fn thrown_error_message(ctx: &JSContext, err: &RongJSError) -> JSResult<String> {
    thrown_object_prop(ctx, err, "message")
}

pub fn thrown_error_stack(ctx: &JSContext, err: &RongJSError) -> JSResult<String> {
    thrown_object_prop(ctx, err, "stack")
}

// Helper function to run tests with JS context
#[allow(dead_code)]
pub fn run<F: FnOnce(&JSContext) -> JSResult<()>>(f: F) {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    f(&ctx).unwrap();
}

#[macro_export]
macro_rules! async_run {
    ($user_fn:expr) => {{
        let rong = Rong::<RongJS>::builder().shared().build().unwrap();

        let call_closure = |runtime: JSRuntime, _receiver| {
            let ctx = runtime.context();
            $user_fn(ctx)
        };

        rong.call_blocking::<_, _, ()>(call_closure).unwrap();
    }};
}

pub struct UnitJSRunner<'a> {
    ctx: &'a JSContext,
}

const TEST_RUNTIME_JS: &str = include_str!("../../../packages/test/src/runtime.js");

impl<'a> UnitJSRunner<'a> {
    async fn load_runtime(ctx: &JSContext) -> JSResult<()> {
        // `test.gc()` runs a full collection now, including QuickJS's cycle
        // pass, so a value marked by the wrong owners surfaces while the test
        // still holds it; after the test, reference counting frees it without
        // the cycle pass ever seeing it. A no-op on engines without a GC hook.
        let host = JSObject::new(ctx);
        host.set(
            "gc",
            JSFunc::new(ctx, |ctx: JSContext| ctx.runtime().run_gc())?,
        )?;
        ctx.global().set("__RONG_TEST_HOST__", host)?;
        ctx.eval_async::<()>(Source::from_bytes(TEST_RUNTIME_JS))
            .await
    }

    /// Load the shared test runtime and evaluate JavaScript test source.
    pub async fn load_source(ctx: &'a JSContext, source: &str) -> JSResult<Self> {
        Self::load_runtime(ctx).await?;
        ctx.eval_async::<()>(Source::from_bytes(source)).await?;
        Ok(Self { ctx })
    }

    /// Load the shared test runtime and a script from `tests/unit`.
    pub async fn load_script(ctx: &'a JSContext, unit: &str) -> JSResult<Self> {
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let base_path = manifest_dir.join("../../tests/unit");

        let test_base_dir = match std::fs::canonicalize(&base_path) {
            Ok(path) => path,
            Err(e) => {
                return Err(HostError::new(
                    rong::error::E_INTERNAL,
                    format!(
                        "Failed to canonicalize test base path '{}': {}",
                        base_path.display(),
                        e
                    ),
                )
                .into());
            }
        };

        Self::load_runtime(ctx).await?;
        let test_path = test_base_dir.join(unit);
        let source = Source::from_path(ctx, test_path).await?;
        ctx.eval_async::<()>(source).await?;

        Ok(Self { ctx })
    }

    /// Run all tests and return true if all tests passed
    pub async fn run(&self) -> JSResult<bool> {
        let result: bool = self
            .ctx
            .eval_async(Source::from_bytes(
                r#"(async () => {
                    const report = await globalThis.__RONG_TEST__.run();
                    globalThis.__RONG_TEST_REPORT__ = report;
                    return report.failed === 0;
                })()"#,
            ))
            .await?;

        if !result {
            let details: String = self
                .ctx
                .eval_async(Source::from_bytes(
                    "JSON.stringify(globalThis.__RONG_TEST_REPORT__)",
                ))
                .await
                .unwrap_or_else(|_| "<failed to serialize test report>".to_string());
            eprintln!("JS unit tests failed: {}", details);
        }

        Ok(result)
    }
}

/// Checks that a context is released once nothing outside the engine holds it.
///
/// A probe object on the global reports when it is finalized, which happens
/// only when the global itself is collected: a host object that keeps a JS
/// value of its own context alive from Rust pins the global, and the probe
/// never goes.
pub mod context_release {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Generous: Apple's system JavaScriptCore collects only from its timers.
    const DEADLINE: Duration = Duration::from_secs(30);
    const POLL: Duration = Duration::from_millis(20);

    #[js_class]
    struct ReleaseProbe {
        released: Arc<AtomicBool>,
    }

    impl Drop for ReleaseProbe {
        fn drop(&mut self) {
            self.released.store(true, Ordering::SeqCst);
        }
    }

    impl JSClass<JSEngineValue> for ReleaseProbe {
        const NAME: &'static str = "ReleaseProbe";

        fn data_constructor() -> Constructor<JSEngineValue> {
            Constructor::new(|| -> JSResult<ReleaseProbe> {
                Err(HostError::new(rong::error::E_INTERNAL, "ReleaseProbe is host-made").into())
            })
        }

        fn class_setup(_class: &ClassSetup<JSEngineValue>) -> JSResult<()> {
            Ok(())
        }
    }

    /// Opens a context, runs `setup` (typically module `init`s) and `script`
    /// in it, drops it, then collects until its global is gone.
    ///
    /// Panics with `label` when the global outlives the deadline. `script`
    /// should keep what it tests reachable from the global, as module-scope
    /// code does.
    ///
    /// JavaScriptCore scans the stack conservatively, from the collecting
    /// frame up. The check runs [on a clean stack](on_clean_stack), every frame
    /// that touches the context lies below this one and is gone before the
    /// first collection, and the stack below is zeroed before each collection,
    /// so no stale word keeps the context. Rounds are still needed where the
    /// engine collects only from its timers or the context's tasks take time
    /// to end.
    pub fn assert_released<S>(label: &str, setup: S, script: &str)
    where
        S: FnOnce(&JSContext) -> JSResult<()> + Send,
    {
        on_clean_stack(|| check_released(label, setup, script));
    }

    #[inline(never)]
    fn check_released<S>(label: &str, setup: S, script: &str)
    where
        S: FnOnce(&JSContext) -> JSResult<()>,
    {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime starts");
        // Module code spawns tasks on the thread's local set, as on Rong's workers.
        let local = tokio::task::LocalSet::new();
        let runtime = RongJS::runtime();
        let released = Arc::new(AtomicBool::new(false));
        open_and_drop(&executor, &local, &runtime, released.clone(), setup, script);

        let started = Instant::now();
        let mut rounds = 0u32;
        while !released.load(Ordering::SeqCst) {
            assert!(
                started.elapsed() < DEADLINE,
                "{label}: the context was never released ({rounds} collections)"
            );
            rounds += 1;
            // Tasks the context started run meanwhile: one that keeps a value
            // of the context alive keeps the context too.
            run_tasks_for(&executor, &local, POLL);
            // Apple's system JavaScriptCore keeps the global it ran last
            // until another one runs.
            run_in_a_passing_context(&runtime);
            collect(&runtime);
        }
    }

    #[inline(never)]
    fn run_tasks_for(
        executor: &tokio::runtime::Runtime,
        local: &tokio::task::LocalSet,
        time: Duration,
    ) {
        // The sleep registers its timer when made, so make it inside the runtime.
        local.block_on(executor, async move { tokio::time::sleep(time).await });
    }

    #[inline(never)]
    fn run_in_a_passing_context(runtime: &JSRuntime) {
        let ctx = runtime.context();
        let _ = ctx.eval::<()>(Source::from_bytes("void 0"));
    }

    /// Stack zeroed below the caller before a collection: deeper than the
    /// collection's own call chain, whose uninitialised slots the scan reads.
    const SCRUB_BYTES: usize = 512 * 1024;

    /// Zeroes the stack below the caller, so the collection that follows
    /// finds no stale copy of a value a returned frame held.
    #[inline(never)]
    pub fn scrub_stack() {
        zero_below::<SCRUB_BYTES>();
    }

    /// The stack size of [`on_clean_stack`]'s thread: one no other thread asks
    /// for, so the C library, which reuses the stacks of ended threads, hands
    /// it only a stack this function used before.
    const CLEAN_STACK_BYTES: usize = 32 * 1024 * 1024;

    /// Stack zeroed below the entry frame of [`on_clean_stack`]'s thread.
    const CLEAN_BYTES: usize = 4 * 1024 * 1024;

    /// Runs `f` on a thread of its own, below a zeroed stack.
    ///
    /// A test thread's frames hold whatever an ended thread left on a reused
    /// stack, and JavaScriptCore reuses the heap blocks of an ended runtime: a
    /// stale pointer to a global of an earlier test can name a global of this
    /// one, and pin it for the whole test.
    pub fn on_clean_stack<R: Send>(f: impl FnOnce() -> R + Send) -> R {
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new()
                .stack_size(CLEAN_STACK_BYTES)
                .spawn_scoped(scope, || {
                    zero_below::<CLEAN_BYTES>();
                    run_below(f)
                })
                .expect("the clean-stack thread starts");
            thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    /// `f` in frames that start below the caller's, in the zeroed area.
    #[inline(never)]
    fn run_below<R>(f: impl FnOnce() -> R) -> R {
        f()
    }

    #[inline(never)]
    fn zero_below<const BYTES: usize>() {
        let mut area = [0u8; BYTES];
        std::hint::black_box(&mut area);
    }

    /// Room left between the caller and the frames of `f`.
    const GAP_BYTES: usize = 64 * 1024;

    /// Runs `f` at least `GAP_BYTES` below the caller, so a sibling call made
    /// later from the same depth, such as a task polled after `f`'s task, stays
    /// above every frame `f` used and a [`scrub_stack`] from it clears them.
    #[inline(never)]
    pub fn in_deep_frames<R>(f: impl FnOnce() -> R) -> R {
        let gap = [0u8; GAP_BYTES];
        std::hint::black_box(&gap);
        let result = f();
        std::hint::black_box(&gap);
        result
    }

    /// Zeroes the stack below the caller, then runs a full collection and the
    /// engine's timers. Inlined, so the zeroing starts at the caller's frame
    /// and no frame of this function sits between it and the collection.
    #[inline(always)]
    pub fn collect(runtime: &JSRuntime) {
        scrub_stack();
        collect_now(runtime);
    }

    #[inline(never)]
    fn collect_now(runtime: &JSRuntime) {
        runtime.run_gc();
        let _ = runtime.run_engine_timers();
    }

    /// Module code spawns tasks on the thread's local set, as on Rong's workers.
    fn on_local_set<F: std::future::Future<Output = ()>>(future: F) {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime starts");
        tokio::task::LocalSet::new().block_on(&executor, future);
    }

    /// Runs `script` `rounds` times in one context, then checks the heap stays
    /// within `bound_bytes` of what one round leaves. Skipped where the engine
    /// has no heap statistics.
    pub fn assert_bounded<S>(label: &str, setup: S, script: &str, rounds: usize, bound_bytes: u64)
    where
        S: FnOnce(&JSContext) -> JSResult<()>,
    {
        on_local_set(async {
            let runtime = RongJS::runtime();
            let ctx = runtime.context();
            setup(&ctx).expect("setup must succeed");
            run_rounds(&ctx, script, 1);
            collect(&runtime);
            let Some(first) = runtime.memory_usage() else {
                return;
            };
            run_rounds(&ctx, script, rounds);
            collect(&runtime);
            let after = runtime
                .memory_usage()
                .expect("memory_usage stays available");
            assert!(
                after.used_bytes <= first.used_bytes + bound_bytes,
                "{label}: {rounds} rounds kept {} bytes past one round (bound {bound_bytes})",
                after.used_bytes.saturating_sub(first.used_bytes)
            );
        });
    }

    #[inline(never)]
    fn run_rounds(ctx: &JSContext, script: &str, rounds: usize) {
        for _ in 0..rounds {
            ctx.eval::<()>(Source::from_bytes(script))
                .expect("script must succeed");
        }
    }

    /// Opens the context and runs the script below the caller, in frames
    /// that are gone when it returns. A script's promise is awaited, so it can
    /// hold what it made asynchronously.
    #[inline(never)]
    fn open_and_drop<S>(
        executor: &tokio::runtime::Runtime,
        local: &tokio::task::LocalSet,
        runtime: &JSRuntime,
        released: Arc<AtomicBool>,
        setup: S,
        script: &str,
    ) where
        S: FnOnce(&JSContext) -> JSResult<()>,
    {
        local.block_on(executor, run_script(runtime, released, setup, script));
    }

    async fn run_script<S>(runtime: &JSRuntime, released: Arc<AtomicBool>, setup: S, script: &str)
    where
        S: FnOnce(&JSContext) -> JSResult<()>,
    {
        let ctx = runtime.context();
        ctx.register_class::<ReleaseProbe>()
            .expect("probe class registers");
        setup(&ctx).expect("setup must succeed");
        let probe = Class::lookup::<ReleaseProbe>(&ctx)
            .expect("probe class is registered")
            .instance(ReleaseProbe { released });
        ctx.global()
            .set("__releaseProbe", probe)
            .expect("probe installs");
        // Scripts may await; what they keep goes on `globalThis`.
        let script = format!(
            "(async () => {{
{script}
}})()"
        );
        ctx.eval_async::<()>(Source::from_bytes(script))
            .await
            .expect("script must succeed");
    }
}
