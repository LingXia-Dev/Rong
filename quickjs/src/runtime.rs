use crate::{QJSContext, QJSValue, qjs};
use rong_core::{InterruptSignal, JOBS_DISCARDED, JSEngine, JSRuntimeImpl, MemoryUsage};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

thread_local! {
    static RUNTIME_REGISTRY: RefCell<HashMap<usize, Weak<QJSRuntimeInner>>> =
        RefCell::new(HashMap::new());
}

pub(crate) struct QJSRuntimeInner {
    pub(crate) rt: *mut qjs::JSRuntime,
    /// Keeps the signal the installed interrupt handler polls alive for the
    /// whole runtime lifetime (its address is the handler's opaque pointer).
    interrupt_signal: RefCell<Option<Box<InterruptSignal>>>,
}

/// QuickJS polls this handler inside the interpreter (and regex) loops; a
/// nonzero return aborts execution with an uncatchable `InternalError:
/// interrupted`, which breaks `while (true) {}`.
unsafe extern "C" fn interrupt_handler(
    _ctx: *mut qjs::JSContext,
    opaque: *mut std::os::raw::c_void,
) -> std::os::raw::c_int {
    let signal = unsafe { &*(opaque as *const InterruptSignal) };
    signal.should_abort() as std::os::raw::c_int
}

impl Drop for QJSRuntimeInner {
    fn drop(&mut self) {
        // Remove before freeing to avoid upgrading a dead runtime.
        let key = self.rt as usize;
        // The last value can be dropped by a thread-local destructor after the registry's own.
        let _ = RUNTIME_REGISTRY.try_with(|m| {
            m.borrow_mut().remove(&key);
        });

        unsafe {
            // Best-effort cleanup: drain jobs and run GC before freeing the runtime.
            // Keep the interrupt handler installed while draining: an active
            // interruption request must still be able to abort a non-yielding
            // pending job during teardown.
            let mut ctx = std::ptr::null_mut();
            let mut iterations: usize = 0;
            const MAX_JOB_DRAIN: usize = 10_000;
            while qjs::JS_IsJobPending(self.rt) && iterations < MAX_JOB_DRAIN {
                let rc = qjs::JS_ExecutePendingJob(self.rt, &mut ctx);
                if rc < 0 {
                    break;
                }
                iterations += 1;
            }
            qjs::JS_RunGC(self.rt);
            qjs::JS_RunGC(self.rt);

            // The Box remains alive in `interrupt_signal` through the drain, so
            // its opaque pointer is valid until the handler is uninstalled.
            if self.interrupt_signal.get_mut().is_some() {
                qjs::JS_SetInterruptHandler(self.rt, None, std::ptr::null_mut());
            }
            qjs::JS_FreeRuntime(self.rt);
        }
    }
}

#[derive(Clone)]
pub struct QJSRuntime {
    pub(crate) inner: Rc<QJSRuntimeInner>,
}

impl QJSRuntime {
    fn interrupt_requested(&self) -> bool {
        self.inner
            .interrupt_signal
            .borrow()
            .as_ref()
            .is_some_and(|signal| signal.is_requested())
    }
}

impl JSRuntimeImpl for QJSRuntime {
    type RawRuntime = *mut qjs::JSRuntime;
    type Context = QJSContext;

    // QuickJS sizes its limit from the thread (see `new`), and debug builds
    // poll host futures hundreds of KiB below their JS caller.
    const THREAD_STACK_SIZE: Option<usize> = Some(8 * 1024 * 1024);

    // new QuickJS JS Runtime
    fn new() -> Self {
        let rt = unsafe { qjs::JS_NewRuntime() };
        // QuickJS measures its limit down from here, 1 MiB by default
        // whatever the thread has: too little on a big stack (a debug build's
        // host futures alone can pass it) and too much on a small one. Take
        // half of what the thread has left instead, so the limit sits midway
        // between here and the end of the stack; the rest is for the native
        // and host frames QuickJS cannot see.
        if let Some(limit) = crate::stack::remaining().and_then(crate::stack::limit_for) {
            unsafe { qjs::JS_SetMaxStackSize(rt, limit) };
        }
        let inner = Rc::new(QJSRuntimeInner {
            rt,
            interrupt_signal: RefCell::new(None),
        });
        let key = rt as usize;
        RUNTIME_REGISTRY.with(|m| {
            m.borrow_mut().insert(key, Rc::downgrade(&inner));
        });

        //0x200: dump every object free
        //0x4000: dump leaked objects and strings in JS_FreeRuntime
        //more flags, pls refer to quickjs.c
        #[cfg(debug_assertions)]
        if let Ok(flags) = std::env::var("DUMPFLAGS") {
            let flags = if flags.starts_with("0x") {
                u64::from_str_radix(flags.trim_start_matches("0x"), 16).unwrap_or(0x4000 | 0x200)
            } else {
                0x4000 | 0x200
            };
            println!("Dump flags: 0x{:x}", flags);
            unsafe {
                qjs::JS_SetDumpFlags(rt, flags);
            }
        }
        Self { inner }
    }

    fn to_raw(&self) -> Self::RawRuntime {
        self.inner.rt
    }

    fn run_pending_jobs(&self) -> i32 {
        unsafe {
            let mut ctx = std::ptr::null_mut();
            while qjs::JS_IsJobPending(self.inner.rt) {
                // An aborted job may already have queued its successor, so a
                // chain of jobs outlives the abort: read the request between
                // jobs too. The rest is dropped, or the chain would go on once
                // the request is cleared.
                if self.interrupt_requested() {
                    qjs::QJS_DiscardPendingJobs(self.inner.rt);
                    return JOBS_DISCARDED;
                }
                qjs::JS_ExecutePendingJob(self.inner.rt, &mut ctx);
            }
        }
        0
    }

    fn run_gc(&self) {
        unsafe {
            qjs::JS_RunGC(self.inner.rt);
        }
    }

    /// `JS_ComputeMemoryUsage` walks every object, shape and atom, so the cost
    /// grows with the heap: sample periodically, never per frame or per call.
    fn memory_usage(&self) -> Option<MemoryUsage> {
        if self.inner.rt.is_null() {
            return None;
        }
        let mut raw = std::mem::MaybeUninit::<qjs::JSMemoryUsage>::zeroed();
        unsafe {
            qjs::JS_ComputeMemoryUsage(self.inner.rt, raw.as_mut_ptr());
        }
        let stats = unsafe { raw.assume_init() };
        let mut usage = MemoryUsage::new(stats.memory_used_size.max(0) as u64)
            .with_allocated_bytes(stats.malloc_size.max(0) as u64)
            .with_object_count(stats.obj_count.max(0) as u64);
        if stats.malloc_limit > 0 {
            usage = usage.with_limit_bytes(stats.malloc_limit as u64);
        }
        Some(usage)
    }

    fn install_interrupt(&self, signal: InterruptSignal) -> bool {
        let signal = Box::new(signal);
        let opaque = &*signal as *const InterruptSignal as *mut std::os::raw::c_void;
        // The Box lives in the inner runtime until drop, so the opaque
        // pointer outlives the installed handler.
        *self.inner.interrupt_signal.borrow_mut() = Some(signal);
        unsafe {
            qjs::JS_SetInterruptHandler(self.inner.rt, Some(interrupt_handler), opaque);
        }
        true
    }
}

pub(crate) fn runtime_guard_from_ctx(ctx: *mut qjs::JSContext) -> Option<Rc<QJSRuntimeInner>> {
    if ctx.is_null() {
        return None;
    }
    // SAFETY: `ctx` is expected to be a valid QuickJS context pointer.
    let rt = unsafe { qjs::JS_GetRuntime(ctx) };
    let key = rt as usize;
    RUNTIME_REGISTRY
        .try_with(|m| m.borrow().get(&key).and_then(|w| w.upgrade()))
        .ok()
        .flatten()
}

pub struct QuickJS;

impl JSEngine for QuickJS {
    type Value = QJSValue;
    type Context = QJSContext;
    type Runtime = QJSRuntime;

    fn name() -> &'static str {
        "QuickJS-NG"
    }

    fn version() -> String {
        unsafe {
            let c_str = qjs::JS_GetVersion();
            std::ffi::CStr::from_ptr(c_str)
                .to_str()
                .map(|s| s.to_string())
                .unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rong_core::Source;

    fn live_runtimes() -> usize {
        RUNTIME_REGISTRY.with(|m| m.borrow().len())
    }

    #[test]
    fn a_runtime_with_a_context_is_freed_when_dropped() {
        let before = live_runtimes();
        for _ in 0..3 {
            let runtime = QuickJS::runtime();
            let context = runtime.context();
            context
                .eval::<()>(Source::from_bytes("globalThis.kept = { a: [1, 2, 3] }"))
                .unwrap();
        }
        assert_eq!(live_runtimes(), before, "dropped runtimes were never freed");
    }

    #[test]
    fn a_value_freed_by_a_thread_local_destructor_frees_its_runtime() {
        thread_local! {
            static KEPT: RefCell<Option<rong_core::JSValue<QJSValue>>> = const { RefCell::new(None) };
        }
        std::thread::spawn(|| {
            // Registered before the runtime registry, so it is destroyed after it.
            KEPT.with(|_| {});
            let runtime = QuickJS::runtime();
            let context = runtime.context();
            let value = context
                .eval::<rong_core::JSValue<QJSValue>>(Source::from_bytes("({ a: 1 })"))
                .unwrap();
            KEPT.with(|kept| *kept.borrow_mut() = Some(value));
        })
        .join()
        .expect("thread exit freeing the last runtime value");
    }

    #[test]
    fn memory_usage_tracks_configured_malloc_limit() {
        let runtime = QJSRuntime::new();
        let initial = runtime
            .memory_usage()
            .expect("QuickJS reports memory usage");
        assert!(initial.used_bytes > 0);
        assert!(initial.allocated_bytes.unwrap_or(0) > 0);
        assert_eq!(initial.limit_bytes, None);

        let limit = 64 * 1024 * 1024;
        unsafe {
            qjs::JS_SetMemoryLimit(runtime.to_raw(), limit);
        }
        let bounded = runtime
            .memory_usage()
            .expect("QuickJS reports memory usage");
        assert_eq!(bounded.limit_bytes, Some(limit as u64));

        unsafe {
            qjs::JS_SetMemoryLimit(runtime.to_raw(), 0);
        }
        let unbounded = runtime
            .memory_usage()
            .expect("QuickJS reports memory usage");
        assert_eq!(unbounded.limit_bytes, None);
    }

    #[test]
    fn malloc_size_matches_the_full_memory_report() {
        let runtime = QuickJS::runtime();
        let context = runtime.context();
        let raw = unsafe { qjs::JS_GetRuntime(context.as_ref().ctx) };
        let read = || unsafe { qjs::QJS_GetMallocSize(raw) as u64 };
        let report = || {
            runtime
                .memory_usage()
                .expect("QuickJS reports memory usage")
                .allocated_bytes
        };

        let before = read();
        assert_eq!(Some(before), report());

        context
            .eval::<()>(Source::from_bytes(
                "globalThis.kept = Array.from({ length: 10000 }, (_, i) => ({ i }))",
            ))
            .unwrap();
        let grown = read();
        assert!(grown > before);
        assert_eq!(Some(grown), report());

        context
            .eval::<()>(Source::from_bytes("globalThis.kept = null"))
            .unwrap();
        runtime.run_gc();
        assert!(read() < grown);
        assert_eq!(Some(read()), report());
    }
}
