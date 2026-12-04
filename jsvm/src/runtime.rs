#![allow(clippy::missing_const_for_thread_local)]

use crate::{JSVMContext, JSVMValue, jsvm};
use rong_core::rejection::{self, RejectionHook};
use rong_core::{JSEngine, JSRuntimeImpl, JSValueImpl};
use std::cell::RefCell;
use std::ffi::CStr;
use std::ptr;
use std::rc::Rc;
use std::sync::Once;

/// Stored info about an unhandled promise rejection.
/// When `Promise.reject(v)` is created without a handler, JSVM fires the
/// reject handler with the promise and its rejection value.  We capture these
/// so `register_promise_handlers` can deliver them directly (bypassing the
/// broken microtask system for already-settled promises).
struct UnhandledRejection {
    env: jsvm::JSVM_Env,
    promise_ref: jsvm::JSVM_Ref,
    value_ref: jsvm::JSVM_Ref,
}

thread_local! {
    static UNHANDLED_REJECTIONS: RefCell<Vec<UnhandledRejection>> = const { RefCell::new(Vec::new()) };
}

/// Store a rejection.  Called from the promise_reject_handler.
fn store_unhandled_rejection(
    env: jsvm::JSVM_Env,
    promise: jsvm::JSVM_Value,
    value: jsvm::JSVM_Value,
) {
    unsafe {
        let mut promise_ref: jsvm::JSVM_Ref = ptr::null_mut();
        let mut value_ref: jsvm::JSVM_Ref = ptr::null_mut();
        // Create strong references so the values survive beyond the callback
        let s1 = jsvm::OH_JSVM_CreateReference(env, promise, 1, &mut promise_ref);
        let s2 = jsvm::OH_JSVM_CreateReference(env, value, 1, &mut value_ref);
        if s1 == jsvm::JSVM_Status_JSVM_OK && s2 == jsvm::JSVM_Status_JSVM_OK {
            UNHANDLED_REJECTIONS.with(|v| {
                v.borrow_mut().push(UnhandledRejection {
                    env,
                    promise_ref,
                    value_ref,
                });
            });
        } else {
            if !promise_ref.is_null() {
                jsvm::OH_JSVM_DeleteReference(env, promise_ref);
            }
            if !value_ref.is_null() {
                jsvm::OH_JSVM_DeleteReference(env, value_ref);
            }
        }
    }
}

fn remove_unhandled_rejection_entry(
    env: jsvm::JSVM_Env,
    promise: jsvm::JSVM_Value,
) -> Option<UnhandledRejection> {
    UNHANDLED_REJECTIONS.with(|v| {
        let mut rejections = v.borrow_mut();
        let mut found_idx = None;
        for (i, entry) in rejections.iter().enumerate() {
            if entry.env != env {
                continue;
            }
            unsafe {
                let mut stored_promise: jsvm::JSVM_Value = ptr::null_mut();
                let status =
                    jsvm::OH_JSVM_GetReferenceValue(env, entry.promise_ref, &mut stored_promise);
                if status == jsvm::JSVM_Status_JSVM_OK && !stored_promise.is_null() {
                    let mut is_equal = false;
                    let status =
                        jsvm::OH_JSVM_StrictEquals(env, promise, stored_promise, &mut is_equal);
                    if status == jsvm::JSVM_Status_JSVM_OK && is_equal {
                        found_idx = Some(i);
                        break;
                    }
                }
            }
        }

        found_idx.map(|idx| rejections.remove(idx))
    })
}

fn delete_unhandled_rejection_entry(
    env: jsvm::JSVM_Env,
    entry: UnhandledRejection,
) -> Option<jsvm::JSVM_Value> {
    unsafe {
        let mut value: jsvm::JSVM_Value = ptr::null_mut();
        let status = jsvm::OH_JSVM_GetReferenceValue(env, entry.value_ref, &mut value);
        jsvm::OH_JSVM_DeleteReference(env, entry.promise_ref);
        jsvm::OH_JSVM_DeleteReference(env, entry.value_ref);
        if status == jsvm::JSVM_Status_JSVM_OK && !value.is_null() {
            Some(value)
        } else {
            None
        }
    }
}

/// Try to find and remove a stored rejection for the given promise.
/// Returns the rejection value if found.
pub(crate) fn take_unhandled_rejection(
    env: jsvm::JSVM_Env,
    promise: jsvm::JSVM_Value,
) -> Option<jsvm::JSVM_Value> {
    remove_unhandled_rejection_entry(env, promise)
        .and_then(|entry| delete_unhandled_rejection_entry(env, entry))
}

/// Passes what the reject handler saw to the embedder's rejection tracker.
pub(crate) fn report_rejection(
    env: jsvm::JSVM_Env,
    hook: RejectionHook,
    promise: jsvm::JSVM_Value,
    reason: jsvm::JSVM_Value,
) {
    if !rejection::tracking_on_this_thread() || promise.is_null() {
        return;
    }
    let Some(ctx) = rong_core::JSContext::<JSVMContext>::try_from_borrowed_raw_ptr(&env) else {
        return;
    };
    let reason = if reason.is_null() {
        JSVMValue::create_undefined(ctx.as_ref())
    } else {
        JSVMValue::from_borrowed_raw(env, reason)
    };
    rejection::record(
        &ctx,
        hook,
        JSVMValue::from_borrowed_raw(env, promise),
        reason,
    );
}

pub(crate) fn clear_unhandled_rejections(env: jsvm::JSVM_Env) {
    let _ = UNHANDLED_REJECTIONS.try_with(|v| {
        let mut rejections = v.borrow_mut();
        let mut idx = 0;
        while idx < rejections.len() {
            if rejections[idx].env != env {
                idx += 1;
                continue;
            }

            let entry = rejections.remove(idx);
            unsafe {
                jsvm::OH_JSVM_DeleteReference(env, entry.promise_ref);
                jsvm::OH_JSVM_DeleteReference(env, entry.value_ref);
            }
        }
    });
}

/// Handler invoked by the VM on fatal errors (e.g. unreachable code).
unsafe extern "C" fn fatal_error_handler(
    location: *const std::os::raw::c_char,
    message: *const std::os::raw::c_char,
) {
    unsafe {
        let loc = if location.is_null() {
            "<unknown>"
        } else {
            CStr::from_ptr(location)
                .to_str()
                .unwrap_or("<invalid utf8>")
        };
        let msg = if message.is_null() {
            "<no message>"
        } else {
            CStr::from_ptr(message).to_str().unwrap_or("<invalid utf8>")
        };
        crate::hilog::fatal(&format!("[JSVM FATAL] {loc}: {msg}"));
    }
}

/// Handler invoked by the VM when an out-of-memory condition occurs.
unsafe extern "C" fn oom_error_handler(
    location: *const std::os::raw::c_char,
    detail: *const std::os::raw::c_char,
    is_heap_oom: bool,
) {
    unsafe {
        let loc = if location.is_null() {
            "<unknown>"
        } else {
            CStr::from_ptr(location)
                .to_str()
                .unwrap_or("<invalid utf8>")
        };
        let det = if detail.is_null() {
            "<no detail>"
        } else {
            CStr::from_ptr(detail).to_str().unwrap_or("<invalid utf8>")
        };
        crate::hilog::error(&format!("[JSVM OOM] {loc}: {det} (heap_oom={is_heap_oom})"));
    }
}

/// Handler invoked when promise rejection bookkeeping changes.
///
/// We capture `REJECT_WITH_NO_HANDLER` values so `register_promise_handlers`
/// can deliver them directly, and we drop the cached entry when JSVM later
/// reports `ADD_HANDLER_AFTER_REJECTED`.
unsafe extern "C" fn promise_reject_handler(
    env: jsvm::JSVM_Env,
    reject_event: jsvm::JSVM_PromiseRejectEvent,
    reject_info: jsvm::JSVM_Value,
) {
    if reject_info.is_null() {
        return;
    }

    unsafe {
        let mut promise: jsvm::JSVM_Value = ptr::null_mut();
        let mut value: jsvm::JSVM_Value = ptr::null_mut();
        jsvm::OH_JSVM_GetNamedProperty(env, reject_info, c"promise".as_ptr() as _, &mut promise);
        jsvm::OH_JSVM_GetNamedProperty(env, reject_info, c"value".as_ptr() as _, &mut value);
        if promise.is_null() {
            return;
        }

        match reject_event {
            jsvm::JSVM_PromiseRejectEvent_JSVM_PROMISE_REJECT_WITH_NO_HANDLER => {
                if !value.is_null() {
                    store_unhandled_rejection(env, promise, value);
                }
                report_rejection(env, RejectionHook::Rejected, promise, value);
            }
            jsvm::JSVM_PromiseRejectEvent_JSVM_PROMISE_ADD_HANDLER_AFTER_REJECTED => {
                // This event carries no value (GetNamedProperty yields undefined, a
                // non-null handle); prefer the reason kept when the promise rejected.
                let kept = take_unhandled_rejection(env, promise);
                let reason = kept.unwrap_or(value);
                report_rejection(env, RejectionHook::HandlerAdded, promise, reason);
            }
            _ => {}
        }
    }
}

static JSVM_INIT: Once = Once::new();

/// Stack for the threads rong runs JSVM on.
const THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;
/// V8's JS stack limit below where a VM is created, in KiB. V8's own default (under 1 MiB)
/// fits Rust's 2 MiB thread, but a debug build polls host futures over a MiB below the VM's
/// creation point, and the first JS call then trips the limit. This keeps 1 MiB of the
/// thread for native frames beneath JS.
const JS_STACK_KIB: usize = THREAD_STACK_BYTES / 1024 - 1024;

fn ensure_jsvm_initialized() {
    JSVM_INIT.call_once(|| {
        // V8 reads flags from argv[1..]; argv[0] stands for the program name.
        let mut flags = [
            std::ffi::CString::new("rong").unwrap(),
            std::ffi::CString::new(format!("--stack-size={JS_STACK_KIB}")).unwrap(),
        ];
        let mut argv: Vec<*mut std::os::raw::c_char> = flags
            .iter_mut()
            .map(|flag| flag.as_ptr() as *mut std::os::raw::c_char)
            .chain(std::iter::once(ptr::null_mut()))
            .collect();
        let mut argc = flags.len() as std::os::raw::c_int;
        let init_options = jsvm::JSVM_InitOptions {
            externalReferences: ptr::null(),
            argc: &mut argc,
            argv: argv.as_mut_ptr(),
            removeFlags: false,
        };

        unsafe {
            let status = jsvm::OH_JSVM_Init(&init_options);
            if status != jsvm::JSVM_Status_JSVM_OK {
                panic!("Failed to initialize Ark JS VM: {:?}", status);
            }
        }
    });
}

pub(crate) struct JSVMRuntimeInner {
    pub(crate) raw: jsvm::JSVM_VM,
    vm_scope: jsvm::JSVM_VMScope,
}

impl Drop for JSVMRuntimeInner {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                if !self.vm_scope.is_null() {
                    jsvm::OH_JSVM_CloseVMScope(self.raw, self.vm_scope);
                }
                jsvm::OH_JSVM_DestroyVM(self.raw);
            }
        }
    }
}

#[derive(Clone)]
pub struct JSVMRuntime {
    pub(crate) inner: Rc<JSVMRuntimeInner>,
}

impl JSRuntimeImpl for JSVMRuntime {
    type RawRuntime = jsvm::JSVM_VM;
    type Context = JSVMContext;

    // The JS stack limit is set to match (see `JS_STACK_KIB`).
    const THREAD_STACK_SIZE: Option<usize> = Some(THREAD_STACK_BYTES);

    fn new() -> Self {
        ensure_jsvm_initialized();

        let mut vm: jsvm::JSVM_VM = ptr::null_mut();
        let mut vm_scope: jsvm::JSVM_VMScope = ptr::null_mut();

        unsafe {
            let create_options = jsvm::JSVM_CreateVMOptions {
                maxOldGenerationSize: 0,
                maxYoungGenerationSize: 0,
                initialOldGenerationSize: 0,
                initialYoungGenerationSize: 0,
                snapshotBlobData: ptr::null(),
                snapshotBlobSize: 0,
                isForSnapshotting: false,
            };

            let status = jsvm::OH_JSVM_CreateVM(&create_options, &mut vm);
            if status != jsvm::JSVM_Status_JSVM_OK {
                panic!("Failed to create Ark JS VM: {:?}", status);
            }

            let status = jsvm::OH_JSVM_OpenVMScope(vm, &mut vm_scope);
            if status != jsvm::JSVM_Status_JSVM_OK {
                jsvm::OH_JSVM_DestroyVM(vm);
                panic!("Failed to open VM scope: {:?}", status);
            }

            // Register error handlers for diagnostics
            jsvm::OH_JSVM_SetHandlerForFatalError(vm, Some(fatal_error_handler));
            jsvm::OH_JSVM_SetHandlerForOOMError(vm, Some(oom_error_handler));
            jsvm::OH_JSVM_SetHandlerForPromiseReject(vm, Some(promise_reject_handler));
        }

        Self {
            inner: Rc::new(JSVMRuntimeInner { raw: vm, vm_scope }),
        }
    }

    fn to_raw(&self) -> Self::RawRuntime {
        self.inner.raw
    }

    fn run_pending_jobs(&self) -> i32 {
        let _busy = crate::scope::Busy::enter();
        unsafe {
            let _ = jsvm::OH_JSVM_PerformMicrotaskCheckpoint(self.inner.raw);
        }
        0
    }

    /// V8 posts part of its heap work to the VM's task queue for the embedder
    /// to run: the memory reducer that shrinks an idle heap, finishing steps of
    /// incremental marking, FinalizationRegistry callbacks. The queue reports
    /// no deadline, so it is polled.
    fn run_engine_timers(&self) -> Option<std::time::Duration> {
        let _busy = crate::scope::Busy::enter();
        let mut ran = false;
        unsafe {
            let _ = jsvm::OH_JSVM_PumpMessageLoop(self.inner.raw, &mut ran);
        }
        Some(std::time::Duration::from_secs(1))
    }

    fn run_gc(&self) {
        // JSVM has no collect call; critical memory pressure runs a full GC.
        if let Some(env) = crate::context::any_env_of_vm(self.inner.raw) {
            let _busy = crate::scope::Busy::enter();
            unsafe {
                let _ = jsvm::OH_JSVM_MemoryPressureNotification(
                    env,
                    jsvm::JSVM_MemoryPressureLevel_JSVM_MEMORY_PRESSURE_LEVEL_CRITICAL,
                );
            }
        }
    }

    fn memory_usage(&self) -> Option<rong_core::MemoryUsage> {
        if self.inner.raw.is_null() {
            return None;
        }
        let mut stats = std::mem::MaybeUninit::<jsvm::JSVM_HeapStatistics>::zeroed();
        let status = unsafe { jsvm::OH_JSVM_GetHeapStatistics(self.inner.raw, stats.as_mut_ptr()) };
        if status != jsvm::JSVM_Status_JSVM_OK {
            return None;
        }
        let stats = unsafe { stats.assume_init() };
        // V8-based JSVM keeps externalMemory outside usedHeapSize.
        let mut usage = rong_core::MemoryUsage::new(stats.usedHeapSize as u64)
            .with_allocated_bytes(stats.totalHeapSize as u64)
            .with_external_bytes(stats.externalMemory as u64);
        if stats.heapSizeLimit > 0 {
            usage = usage.with_limit_bytes(stats.heapSizeLimit as u64);
        }
        Some(usage)
    }

    // Engine preemption is intentionally NOT implemented: the JSVM-API surface
    // bound here (ark_runtime/jsvm.h, OpenHarmony SDK 20) exposes no
    // execution-terminate or interrupt-request primitive (no
    // OH_JSVM_TerminateExecution or equivalent). Keeping the default
    // `install_interrupt` (returns false) leaves only rong's cooperative
    // layer: new evaluations are rejected while interrupted, but a
    // non-yielding loop cannot be broken. Revisit when the SDK exposes a
    // terminate API.
}

pub struct JSVM;

impl JSEngine for JSVM {
    type Value = JSVMValue;
    type Context = JSVMContext;
    type Runtime = JSVMRuntime;

    fn name() -> &'static str {
        "JSVM"
    }

    fn version() -> String {
        String::from("JSVM 1.0.0")
    }
}
