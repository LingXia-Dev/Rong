use crate::{JSCContext, JSCValue, jsc};
#[cfg(jsc_interrupt)]
use rong_core::InterruptSignal;
use rong_core::{JSEngine, JSRuntimeImpl};
#[cfg(any(jsc_interrupt, jsc_source))]
use std::cell::Cell;

/// How often JSC's watchdog consults the callback while JavaScript runs.
#[cfg(jsc_interrupt)]
const WATCHDOG_QUANTUM_SECONDS: f64 = 0.1;

/// Callback context for the execution-time-limit watchdog. Heap-allocated per
/// runtime and freed on drop, after the limit is cleared.
#[cfg(jsc_interrupt)]
struct WatchdogState {
    group: *const jsc::OpaqueJSContextGroup,
    signal: InterruptSignal,
}

#[cfg(jsc_source)]
unsafe fn read_stat_u64(
    ctx: jsc::JSContextRef,
    obj: jsc::JSObjectRef,
    name: &std::ffi::CStr,
) -> Option<u64> {
    unsafe {
        let key = jsc::JSStringCreateWithUTF8CString(name.as_ptr());
        let mut exception: jsc::JSValueRef = std::ptr::null();
        let val = jsc::JSObjectGetProperty(ctx, obj, key, &mut exception);
        jsc::JSStringRelease(key);
        if !exception.is_null() || val.is_null() || !jsc::JSValueIsNumber(ctx, val) {
            return None;
        }
        let num = jsc::JSValueToNumber(ctx, val, &mut exception);
        if !exception.is_null() || !num.is_finite() || num < 0.0 {
            return None;
        }
        Some(num as u64)
    }
}

pub struct JSCRuntime {
    raw: *const jsc::OpaqueJSContextGroup,
    /// The installed watchdog's callback context (`*mut WatchdogState`), or
    /// null when no interrupt flag was installed.
    #[cfg(jsc_interrupt)]
    watchdog_state: Cell<*mut WatchdogState>,
    /// A context created on the first `memory_usage` call and kept until the
    /// runtime drops: JSC's statistics call reaches the VM through a context,
    /// and any context of the group reaches the same VM.
    #[cfg(jsc_source)]
    stats_context: Cell<*mut jsc::OpaqueJSContext>,
}

#[cfg(jsc_source)]
impl JSCRuntime {
    /// The runtime's own context, created on first use instead of tracking the
    /// group's live contexts: that bookkeeping would cost every context retain
    /// and release, a hot path, to serve rare calls.
    fn own_context(&self) -> Option<*mut jsc::OpaqueJSContext> {
        if self.raw.is_null() {
            return None;
        }
        match self.stats_context.get() {
            cached if !cached.is_null() => Some(cached),
            _ => {
                let created =
                    unsafe { jsc::JSGlobalContextCreateInGroup(self.raw, std::ptr::null_mut()) };
                if created.is_null() {
                    return None;
                }
                self.stats_context.set(created);
                Some(created)
            }
        }
    }
}

/// Invoked on the JS thread each time the execution time limit elapses.
/// Returning `true` terminates the script with an uncatchable termination
/// exception, which breaks `while (true) {}`.
///
/// The system framework does NOT re-arm the limit when the callback returns
/// `false` (observed: it fires exactly once per arming), so the callback
/// re-arms itself — `JSContextRefPrivate.h` documents that re-arming from
/// within the callback is safe.
#[cfg(jsc_interrupt)]
unsafe extern "C" fn should_terminate(
    _ctx: jsc::JSContextRef,
    context: *mut std::os::raw::c_void,
) -> bool {
    let state = unsafe { &*(context as *const WatchdogState) };
    if state.signal.should_abort() {
        return true;
    }
    unsafe {
        jsc::JSContextGroupSetExecutionTimeLimit(
            state.group,
            WATCHDOG_QUANTUM_SECONDS,
            Some(should_terminate),
            context,
        );
    }
    false
}

/// Creates a VM, the process's first one alone. JSC sets its heap allocator up as the first VM
/// is made, and that is not thread-safe: two threads making the first VMs at once now and then
/// crash inside `JSContextGroupCreate`. Later VMs are made in parallel.
fn create_context_group() -> *const jsc::OpaqueJSContextGroup {
    static FIRST: std::sync::Once = std::sync::Once::new();
    let mut raw = std::ptr::null();
    FIRST.call_once(|| raw = unsafe { jsc::JSContextGroupCreate() });
    if raw.is_null() {
        raw = unsafe { jsc::JSContextGroupCreate() };
    }
    raw
}

impl JSRuntimeImpl for JSCRuntime {
    type RawRuntime = *const jsc::OpaqueJSContextGroup;
    type Context = JSCContext;

    fn new() -> Self {
        // On the source/JSCOnly backend, force JSC's one-time global init before
        // the first JSC API call. `JSContextGroupCreate` is the earliest VM touch
        // (earlier than `JSCContext::new`), so the guard belongs here. Idempotent
        // and thread-safe; a no-op on the system framework, which runs this from
        // the dylib's static initializers.
        #[cfg(jsc_source)]
        jsc::ensure_initialized();
        Self {
            raw: create_context_group(),
            #[cfg(jsc_interrupt)]
            watchdog_state: Cell::new(std::ptr::null_mut()),
            #[cfg(jsc_source)]
            stats_context: Cell::new(std::ptr::null_mut()),
        }
    }

    fn to_raw(&self) -> Self::RawRuntime {
        self.raw
    }

    /// Source/JSCOnly builds run a synchronous full collection and sweep of
    /// the VM, under rong's API lock: it first drops another runtime's locks
    /// this thread holds, whose thread state JSC's own lock holder would keep.
    /// Apple's system framework has no public synchronous collection; it
    /// collects from the timers `run_engine_timers` services.
    #[cfg(jsc_source)]
    fn run_gc(&self) {
        if !self.raw.is_null() {
            unsafe { jsc::heap::rong_jsc_collect_garbage(self.raw) };
        }
    }

    #[cfg(not(jsc_source))]
    fn run_gc(&self) {}

    /// Source/JSCOnly builds query `JSGetMemoryUsageStatistics` (C ABI from
    /// `JSBasePrivate.h`, compiled inside `libJavaScriptCore` itself so there is
    /// no C++ struct-offset sensitivity across platforms/toolchains). Apple's
    /// system `JavaScriptCore.framework` has no public heap-statistics API
    /// (keeping default iOS/macOS builds free of private SPI symbols) and keeps
    /// the default `None`. Gathers VM-wide statistics: sample, not per call.
    #[cfg(jsc_source)]
    fn memory_usage(&self) -> Option<rong_core::MemoryUsage> {
        let ctx = self.own_context()?;
        unsafe {
            let stats_obj = jsc::JSGetMemoryUsageStatistics(ctx);
            if stats_obj.is_null() {
                return None;
            }
            let used_bytes = read_stat_u64(ctx, stats_obj, c"heapSize")?;
            let mut usage = rong_core::MemoryUsage::new(used_bytes);
            if let Some(cap) = read_stat_u64(ctx, stats_obj, c"heapCapacity") {
                usage = usage.with_allocated_bytes(cap);
            }
            // Already counted in heapSize; reported for breakdown only.
            if let Some(extra) = read_stat_u64(ctx, stats_obj, c"extraMemorySize") {
                usage = usage.with_external_bytes(extra);
            }
            if let Some(objs) = read_stat_u64(ctx, stats_obj, c"objectCount") {
                usage = usage.with_object_count(objs);
            }
            Some(usage)
        }
    }

    /// Apple's system framework runs JSC's collection timers, sweeper and
    /// deferred work on the VM thread's CFRunLoop. Always `Some`: timers get
    /// armed after the first call, so the caller must keep calling.
    #[cfg(all(target_vendor = "apple", not(jsc_source)))]
    fn run_engine_timers(&self) -> Option<std::time::Duration> {
        Some(crate::run_loop::run_due_timers())
    }

    /// Source/JSCOnly builds run them on WTF's run loop of the VM's thread,
    /// through the bridge. Without it, collections only mark: the sweeper that
    /// hands blocks back never runs, and neither do the collections a dropped
    /// context schedules. Timers armed while JavaScript runs show up in the
    /// next call, which rong's workers make after every task.
    #[cfg(jsc_source)]
    fn run_engine_timers(&self) -> Option<std::time::Duration> {
        if self.raw.is_null() || unsafe { jsc::bytecode_bridge::rong_jsc_bytecode_supported() } == 0
        {
            return None;
        }
        let seconds = unsafe { jsc::heap::rong_jsc_run_timers(self.raw) };
        Some(if seconds >= 0.0 {
            std::time::Duration::from_secs_f64(seconds)
        } else {
            std::time::Duration::MAX
        })
    }

    /// Source builds always install preemption. System-framework builds remain
    /// cooperative-only unless `interrupt-spi` is explicitly enabled.
    #[cfg(jsc_interrupt)]
    fn install_interrupt(&self, signal: InterruptSignal) -> bool {
        // The state lives until the runtime drops, so the context pointer
        // outlives the installed watchdog. Arming before any script enters
        // the group satisfies the SPI's "set before executing" contract.
        let state = Box::into_raw(Box::new(WatchdogState {
            group: self.raw,
            signal,
        }));
        self.watchdog_state.set(state);
        unsafe {
            jsc::JSContextGroupSetExecutionTimeLimit(
                self.raw,
                WATCHDOG_QUANTUM_SECONDS,
                Some(should_terminate),
                state as *mut std::os::raw::c_void,
            );
        }
        true
    }
}

impl Drop for JSCRuntime {
    fn drop(&mut self) {
        unsafe {
            // Uninstall the watchdog before freeing its callback context. No
            // JavaScript runs on this VM anymore, so no fire is in flight.
            #[cfg(jsc_interrupt)]
            {
                let state = self.watchdog_state.replace(std::ptr::null_mut());
                if !state.is_null() {
                    jsc::JSContextGroupClearExecutionTimeLimit(self.raw);
                    drop(Box::from_raw(state));
                }
            }
            #[cfg(jsc_source)]
            {
                let stats_ctx = self.stats_context.replace(std::ptr::null_mut());
                if !stats_ctx.is_null() {
                    jsc::JSGlobalContextRelease(stats_ctx);
                }
            }
            jsc::JSContextGroupRelease(self.raw);
        }
    }
}

pub struct JavaScriptCore;

impl JSEngine for JavaScriptCore {
    type Value = JSCValue;
    type Context = JSCContext;
    type Runtime = JSCRuntime;

    fn name() -> &'static str {
        "JavaScriptCore"
    }

    fn version() -> String {
        #[cfg(jsc_source)]
        {
            option_env!("RONG_JSC_WEBKIT_REVISION")
                .map(|revision| format!("source:{revision}"))
                .unwrap_or_else(|| String::from("source"))
        }
        #[cfg(not(jsc_source))]
        {
            String::from("framework")
        }
    }
}
