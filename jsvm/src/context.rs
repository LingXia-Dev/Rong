use crate::runtime::JSVMRuntimeInner;
use crate::scope::VmScope;
use crate::{JSVMRuntime, JSVMValue, jsvm};
use rong_core::{
    HostError, JSClass, JSContextImpl, JSErrorFactory, JSExceptionThrower, JSRuntimeImpl, JSTypeOf,
    JSValueImpl, PromiseHandlerRegistration, RongJSError,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::ptr;
use std::rc::{Rc, Weak};

fn compile_to_bytecode_failed() -> RongJSError {
    HostError::new(
        rong_core::error::E_COMPILE,
        "Failed to compile JS code to bytecode",
    )
    .into()
}

/// A script's name as the C string JSVM takes.
fn resource_name(name: Option<&str>) -> CString {
    let name = name.unwrap_or("eval");
    CString::new(name).unwrap_or_else(|_| {
        CString::new(name.replace('\0', "\u{fffd}"))
            .expect("replacing null bytes must produce a valid C string")
    })
}

thread_local! {
    static CONTEXT_REGISTRY: RefCell<HashMap<usize, Weak<JSVMContextInner>>> =
        RefCell::new(HashMap::new());
}

pub(crate) struct JSVMContextInner {
    raw: jsvm::JSVM_Env,
    runtime: Rc<JSVMRuntimeInner>,
    /// Closes this env's `FinalizationRegistry` cleanups; called before the env goes.
    seal: std::cell::Cell<jsvm::JSVM_Ref>,
    /// Shared ArrayBuffer memory the env views; released after the env is destroyed.
    shared: RefCell<Vec<rong_core::SharedBytes>>,
}

impl JSVMContextInner {
    pub(crate) fn keep_alive(&self, bytes: rong_core::SharedBytes) {
        self.shared.borrow_mut().push(bytes);
    }
}

impl Drop for JSVMContextInner {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }

        let _ = CONTEXT_REGISTRY.try_with(|registry| {
            registry.borrow_mut().remove(&(self.raw as usize));
        });

        // The last value of a context can go inside a finalizer or a call on
        // another env; the env itself goes once the thread leaves the engine.
        let raw = self.raw;
        let runtime = self.runtime.clone();
        let shared = std::mem::take(&mut *self.shared.borrow_mut());
        let seal = self.seal.replace(ptr::null_mut());
        crate::scope::when_idle(move || {
            if !destroy_env(runtime.raw, raw, seal) {
                // A cleanup may still enter this env. Keep it, its memory and its VM.
                crate::hilog::error("[JSVM] an env kept alive: it did not close cleanly");
                std::mem::forget(shared);
                std::mem::forget(runtime);
                return;
            }
            // Shared memory the env viewed, then the VM, outlive the env.
            drop(shared);
            drop(runtime);
        });
    }
}

/// Seals what V8 can run after an env is gone: a `FinalizationRegistry` cleanup and an
/// `Atomics.waitAsync` settlement return at once once the env closes. JSVM frees a host
/// function's callback with its env, so calling one then jumps to freed memory. Returns the
/// function that closes them.
const SEAL_FINALIZERS: &str = r#"(() => {
  const construct = Reflect.construct, apply = Reflect.apply, define = Object.defineProperty;
  let open = true;
  const Base = globalThis.FinalizationRegistry;
  // Each registry keeps its live registrations, so closing can cancel them all: V8 schedules a
  // cleanup by entering the registry's context, which no JS can stop once the env is gone.
  // The bookkeeping rides on the registry under a VM-wide key, so a page that borrows these
  // methods for another page's registry still reaches the owner's.
  const KEY = Symbol.for("rong.FinalizationRegistry.registrations");
  const live = new Set();
  let pruneAt = 64;
  if (typeof Base === "function") {
    const proto = Base.prototype, nativeRegister = proto.register, nativeUnregister = proto.unregister;
    const WeakRefIntrinsic = WeakRef, deref = WeakRef.prototype.deref, TypeErrorIntrinsic = TypeError;
    const SetIntrinsic = Set, WeakMapIntrinsic = WeakMap, max = Math.max, freeze = Object.freeze;
    const setAdd = Set.prototype.add, setDelete = Set.prototype.delete;
    const setSize = Object.getOwnPropertyDescriptor(Set.prototype, "size").get;
    const setValues = Set.prototype.values, iterNext = Object.getPrototypeOf(new Set().values()).next;
    const wmGet = WeakMap.prototype.get, wmSet = WeakMap.prototype.set, wmDelete = WeakMap.prototype.delete;
    const getOwn = Object.getOwnPropertyDescriptor;
    // Walks a Set through its captured iterator, which tolerates deleting the current entry;
    // nothing here passes through an Array page code could have patched.
    const each = (set, fn) => {
      const it = apply(setValues, set, []);
      for (let r = apply(iterNext, it, []); !r.done; r = apply(iterNext, it, [])) fn(r.value);
    };
    const prune = () => {
      each(live, (ref) => { if (apply(deref, ref, []) === undefined) apply(setDelete, live, [ref]); });
      pruneAt = max(64, apply(setSize, live, []) * 2);
    };
    // A registration: its token's cells, so a delivered or cancelled one leaves no trace there.
    const forget = (state, cell) => {
      apply(setDelete, state.cells, [cell]);
      if (cell.peers !== undefined) apply(setDelete, cell.peers, [cell]);
    };
    // The receiver's access, after the engine confirms it is a registry: a Proxy or an object
    // carrying a borrowed access is refused before anything else runs.
    const NEVER = {};
    const own = (registry) => {
      apply(nativeUnregister, registry, [NEVER]);
      const d = getOwn(registry, KEY);
      return d === undefined ? undefined : d.value;
    };
    const cancels = new WeakMapIntrinsic();
    const FinalizationRegistry = function FinalizationRegistry(cleanup) {
      if (new.target === undefined) throw new TypeErrorIntrinsic("Constructor FinalizationRegistry requires 'new'");
      if (typeof cleanup !== "function") return construct(Base, [cleanup], new.target);
      const state = { cells: new SetIntrinsic(), byToken: new WeakMapIntrinsic() };
      const registry = construct(Base, [(cell) => {
        forget(state, cell);
        if (open) cleanup(cell.held);
      }], new.target);
      const access = freeze({
        register(target, heldValue, unregisterToken) {
          // The standard's checks, in its order; WeakRef's own check is CanBeHeldWeakly.
          new WeakRefIntrinsic(target);
          if (target === heldValue) throw new TypeErrorIntrinsic("FinalizationRegistry.prototype.register: target and holdings must not be same");
          if (unregisterToken !== undefined) new WeakRefIntrinsic(unregisterToken);
          // A closed env takes no registration: its cleanup could only come after it is gone.
          if (!open) return;
          const cell = { held: heldValue, peers: undefined };
          apply(nativeRegister, registry, [target, cell, cell]);
          apply(setAdd, state.cells, [cell]);
          if (unregisterToken !== undefined) {
            let peers = apply(wmGet, state.byToken, [unregisterToken]);
            if (peers === undefined) apply(wmSet, state.byToken, [unregisterToken, peers = new SetIntrinsic()]);
            cell.peers = peers;
            apply(setAdd, peers, [cell]);
          }
        },
        unregister(unregisterToken) {
          new WeakRefIntrinsic(unregisterToken);
          const peers = apply(wmGet, state.byToken, [unregisterToken]);
          if (peers === undefined) return false;
          apply(wmDelete, state.byToken, [unregisterToken]);
          let removed = false;
          each(peers, (cell) => {
            if (apply(nativeUnregister, registry, [cell])) removed = true;
            forget(state, cell);
          });
          return removed;
        },
      });
      define(registry, KEY, { value: access, writable: false, enumerable: false, configurable: false });
      apply(wmSet, cancels, [registry, () => {
        each(state.cells, (cell) => {
          apply(nativeUnregister, registry, [cell]);
          forget(state, cell);
        });
      }]);
      if (apply(setSize, live, []) >= pruneAt) prune();
      apply(setAdd, live, [new WeakRefIntrinsic(registry)]);
      return registry;
    };
    const methods = {
      // The checks run here too, so a borrowed method throws its own realm's TypeError.
      register(target, heldValue) {
        const access = own(this);
        if (access === undefined) return apply(nativeRegister, this, arguments);
        const unregisterToken = arguments.length > 2 ? arguments[2] : undefined;
        new WeakRefIntrinsic(target);
        if (target === heldValue) throw new TypeErrorIntrinsic("FinalizationRegistry.prototype.register: target and holdings must not be same");
        if (unregisterToken !== undefined) new WeakRefIntrinsic(unregisterToken);
        return access.register(target, heldValue, unregisterToken);
      },
      unregister(unregisterToken) {
        const access = own(this);
        if (access === undefined) return apply(nativeUnregister, this, arguments);
        new WeakRefIntrinsic(unregisterToken);
        return access.unregister(unregisterToken);
      },
    };
    define(proto, "register", { value: methods.register, writable: true, enumerable: false, configurable: true });
    define(proto, "unregister", { value: methods.unregister, writable: true, enumerable: false, configurable: true });
    define(FinalizationRegistry, "prototype", { value: proto, writable: false, enumerable: false, configurable: false });
    define(proto, "constructor", { value: FinalizationRegistry, writable: true, enumerable: false, configurable: true });
    define(globalThis, "FinalizationRegistry", { value: FinalizationRegistry, writable: true, enumerable: false, configurable: true });
    // Cancels every registration of every registry this env made.
    var cancelAll = () => {
      each(live, (ref) => {
        const registry = apply(deref, ref, []);
        if (registry !== undefined) apply(wmGet, cancels, [registry])();
      });
    };
  }
  const atomics = globalThis.Atomics, waitAsync = atomics && atomics.waitAsync;
  if (typeof waitAsync === "function") {
    const Intrinsic = Promise, then = Promise.prototype.then;
    const Safe = function () {};
    define(Safe, Symbol.species, { value: Intrinsic, writable: false, enumerable: false, configurable: false });
    const gate = (p) => new Intrinsic((resolve, reject) => {
      define(p, "constructor", { value: Safe, writable: false, enumerable: false, configurable: false });
      apply(then, p, [(v) => { if (open) resolve(v); }, (e) => { if (open) reject(e); }]);
    });
    define(atomics, "waitAsync", {
      value: { waitAsync(typedArray, index, value) {
        const result = apply(waitAsync, atomics, arguments);
        return result.async ? { async: true, value: gate(result.value) } : result;
      } }.waitAsync,
      writable: true, enumerable: false, configurable: true,
    });
  }
  return () => {
    open = false;
    if (typeof cancelAll === "function") cancelAll();
  };
})()"#;

impl JSVMContext {
    fn seal_finalizers(&self) {
        let Some(inner) = &self.context_guard else {
            return;
        };
        let closer = self.eval(rong_core::Source::from_bytes(SEAL_FINALIZERS));
        if closer.is_exception() || !closer.is_function() {
            crate::hilog::warn("[JSVM] sealing an env's late callbacks failed");
            return;
        }
        let _scope = crate::scope::OpScope::enter(self.raw);
        let mut seal: jsvm::JSVM_Ref = ptr::null_mut();
        let status = unsafe {
            jsvm::OH_JSVM_CreateReference(self.raw, closer.raw_value_for_api(), 1, &mut seal)
        };
        if status == jsvm::JSVM_Status_JSVM_OK {
            inner.seal.set(seal);
        } else {
            crate::hilog::warn("[JSVM] holding an env's seal failed");
        }
    }
}

// The registry entry is gone. Leave the VM before dropping its last owner.
fn destroy_env(vm: jsvm::JSVM_VM, env: jsvm::JSVM_Env, seal: jsvm::JSVM_Ref) -> bool {
    let Some(_scope) = VmScope::enter(vm) else {
        return false;
    };
    unsafe {
        if !close_env(env, seal) || !drain_engine_tasks(vm) {
            return false;
        }
        crate::class::cleanup_class_cache(env);
        crate::runtime::clear_unhandled_rejections(env);
        jsvm::OH_JSVM_DestroyEnv(env) == jsvm::JSVM_Status_JSVM_OK
    }
}

/// While the env still lives: seals what V8 could run after it and cancels its registrations.
/// Opens its own scopes, as it may run while the thread leaves the engine. Answers whether the
/// env may go: an env left unsealed could still be entered by a cleanup.
unsafe fn close_env(raw: jsvm::JSVM_Env, seal: jsvm::JSVM_Ref) -> bool {
    if crate::scope::exiting() {
        return true;
    }
    if seal.is_null() {
        return false;
    }
    unsafe {
        let mut env_scope: jsvm::JSVM_EnvScope = ptr::null_mut();
        if jsvm::OH_JSVM_OpenEnvScope(raw, &mut env_scope) != jsvm::JSVM_Status_JSVM_OK {
            crate::hilog::warn(
                "[JSVM] an env closed without sealing its late callbacks: no env scope",
            );
            return false;
        }
        let mut handles: jsvm::JSVM_HandleScope = ptr::null_mut();
        if jsvm::OH_JSVM_OpenHandleScope(raw, &mut handles) != jsvm::JSVM_Status_JSVM_OK {
            crate::hilog::warn(
                "[JSVM] an env closed without sealing its late callbacks: no handle scope",
            );
            jsvm::OH_JSVM_DeleteReference(raw, seal);
            jsvm::OH_JSVM_CloseEnvScope(raw, env_scope);
            return false;
        }
        let clear = || {
            let mut is_pending = false;
            jsvm::OH_JSVM_IsExceptionPending(raw, &mut is_pending);
            if is_pending {
                let mut stale: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(raw, &mut stale);
            }
        };
        // A pending exception would stop the call before the closer runs.
        clear();
        let mut closer: jsvm::JSVM_Value = ptr::null_mut();
        let mut receiver: jsvm::JSVM_Value = ptr::null_mut();
        let mut result: jsvm::JSVM_Value = ptr::null_mut();
        let mut closed = false;
        if jsvm::OH_JSVM_GetReferenceValue(raw, seal, &mut closer) == jsvm::JSVM_Status_JSVM_OK
            && !closer.is_null()
            && jsvm::OH_JSVM_GetUndefined(raw, &mut receiver) == jsvm::JSVM_Status_JSVM_OK
        {
            closed = jsvm::OH_JSVM_CallFunction(raw, receiver, closer, 0, ptr::null(), &mut result)
                == jsvm::JSVM_Status_JSVM_OK;
            if !closed {
                crate::hilog::warn("[JSVM] closing an env's late callbacks failed");
            }
            clear();
        } else {
            crate::hilog::warn("[JSVM] an env closed without sealing its late callbacks");
        }
        jsvm::OH_JSVM_DeleteReference(raw, seal);
        jsvm::OH_JSVM_CloseHandleScope(raw, handles);
        jsvm::OH_JSVM_CloseEnvScope(raw, env_scope);
        closed
    }
}

/// Runs the VM's queued tasks while the closing env still lives, after its registrations were
/// cancelled: a FinalizationRegistry cleanup already due enters its context, which V8 cannot do
/// once the env is destroyed. Each task cleans up one registry, and the timer pump runs one task
/// a second. Answers whether the queue ran empty; a thread that is ending runs no JS again.
fn drain_engine_tasks(vm: jsvm::JSVM_VM) -> bool {
    if crate::scope::exiting() {
        return true;
    }
    for _ in 0..MAX_DRAINED_TASKS {
        let mut ran = false;
        let status = unsafe { jsvm::OH_JSVM_PumpMessageLoop(vm, &mut ran) };
        if status != jsvm::JSVM_Status_JSVM_OK {
            crate::hilog::error(&format!(
                "[JSVM] pumping a closing env's tasks failed: {status}"
            ));
            return false;
        }
        if !ran {
            return true;
        }
    }
    false
}

/// Bounds the drain when tasks keep posting more.
const MAX_DRAINED_TASKS: usize = 65536;

/// A live env of `vm`, for VM-wide requests that the JSVM API takes per env.
pub(crate) fn any_env_of_vm(vm: jsvm::JSVM_VM) -> Option<jsvm::JSVM_Env> {
    CONTEXT_REGISTRY.with(|registry| {
        registry
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .find(|inner| inner.runtime.raw == vm)
            .map(|inner| inner.raw)
    })
}

pub(crate) fn context_guard_from_env(env: jsvm::JSVM_Env) -> Option<Rc<JSVMContextInner>> {
    if env.is_null() {
        return None;
    }
    CONTEXT_REGISTRY
        .try_with(|registry| {
            registry
                .borrow()
                .get(&(env as usize))
                .and_then(Weak::upgrade)
        })
        .ok()
        .flatten()
}

pub(crate) fn vm_of_env(env: jsvm::JSVM_Env, guard: Option<&JSVMContextInner>) -> jsvm::JSVM_VM {
    if let Some(inner) = guard {
        return inner.runtime.raw;
    }
    let mut vm = ptr::null_mut();
    if !env.is_null() {
        unsafe {
            jsvm::OH_JSVM_GetVM(env, &mut vm);
        }
    }
    vm
}

pub struct JSVMContext {
    raw: jsvm::JSVM_Env,
    vm: jsvm::JSVM_VM,
    context_guard: Option<Rc<JSVMContextInner>>,
}

impl JSContextImpl for JSVMContext {
    type RawContext = jsvm::JSVM_Env;
    type Runtime = JSVMRuntime;
    type Value = JSVMValue;

    fn new(runtime: &Self::Runtime) -> Self {
        let vm = runtime.to_raw();
        let mut env: jsvm::JSVM_Env = ptr::null_mut();
        {
            let _scope = VmScope::enter(vm).expect("Failed to enter an Ark JS VM");
            let status = unsafe { jsvm::OH_JSVM_CreateEnv(vm, 0, ptr::null(), &mut env) };
            if status != jsvm::JSVM_Status_JSVM_OK {
                panic!("Failed to create Ark JS environment: {:?}", status);
            }
        }

        let inner = Rc::new(JSVMContextInner {
            raw: env,
            runtime: runtime.inner.clone(),
            seal: std::cell::Cell::new(ptr::null_mut()),
            shared: RefCell::new(Vec::new()),
        });
        CONTEXT_REGISTRY.with(|registry| {
            registry
                .borrow_mut()
                .insert(env as usize, Rc::downgrade(&inner));
        });

        let context = Self {
            raw: env,
            vm,
            context_guard: Some(inner),
        };
        context.seal_finalizers();
        context
    }

    fn as_raw(&self) -> &Self::RawContext {
        &self.raw
    }

    // The VM's reject handler is installed when the runtime is made.
    fn rejection_events(&self) -> rong_core::RejectionEvents {
        rong_core::RejectionEvents::ALL
    }

    fn context_id(ctx: &Self::RawContext) -> usize {
        *ctx as *const _ as usize
    }

    fn from_borrowed_raw(ctx: Self::RawContext) -> Self {
        let context_guard = context_guard_from_env(ctx);
        let vm = vm_of_env(ctx, context_guard.as_deref());
        Self {
            raw: ctx,
            vm,
            context_guard,
        }
    }

    fn eval(&self, source: rong_core::Source) -> Self::Value {
        let _scope = crate::scope::OpScope::enter(self.raw);
        let code = source.code();
        let resource_name = resource_name(source.name());

        unsafe {
            // Clear any pending exception so JSVM API calls succeed
            self.take_exception();

            let mut result: jsvm::JSVM_Value = ptr::null_mut();
            let mut script_value: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateStringUtf8(
                self.raw,
                code.as_ptr().cast(),
                code.len(),
                &mut script_value,
            );

            if status != jsvm::JSVM_Status_JSVM_OK {
                let mut exception: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut exception);
                if !exception.is_null() {
                    return JSVMValue::from_owned_raw(self.raw, exception).with_exception();
                }
                return Self::Value::create_undefined(self);
            }

            let mut script: jsvm::JSVM_Script = ptr::null_mut();
            let mut cache_rejected = false;
            let mut origin = jsvm::JSVM_ScriptOrigin {
                sourceMapUrl: ptr::null(),
                resourceName: resource_name.as_ptr(),
                resourceLineOffset: 0,
                resourceColumnOffset: 0,
            };
            let status = jsvm::OH_JSVM_CompileScriptWithOrigin(
                self.raw,
                script_value,
                ptr::null(),
                0,
                true,
                &mut cache_rejected,
                &mut origin,
                &mut script,
            );

            if status != jsvm::JSVM_Status_JSVM_OK {
                let mut exception: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut exception);
                if !exception.is_null() {
                    return JSVMValue::from_owned_raw(self.raw, exception).with_exception();
                }
                return Self::Value::create_undefined(self);
            }

            let status = jsvm::OH_JSVM_RunScript(self.raw, script, &mut result);

            // Drain microtasks (promise callbacks) after script execution
            let _ = jsvm::OH_JSVM_PerformMicrotaskCheckpoint(self.vm);

            if status != jsvm::JSVM_Status_JSVM_OK {
                let mut exception: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut exception);
                if !exception.is_null() {
                    return JSVMValue::from_owned_raw(self.raw, exception).with_exception();
                }
                return Self::Value::create_undefined(self);
            }

            JSVMValue::from_owned_raw(self.raw, result)
        }
    }

    fn global(&self) -> Self::Value {
        let _scope = crate::scope::OpScope::enter(self.raw);
        unsafe {
            let mut global: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_GetGlobal(self.raw, &mut global);

            if status != jsvm::JSVM_Status_JSVM_OK {
                panic!("Failed to get global object: {:?}", status);
            }

            JSVMValue::from_owned_raw(self.raw, global)
        }
    }

    fn register_class<JC>(&self) -> Self::Value
    where
        JC: JSClass<Self::Value>,
    {
        let _scope = crate::scope::OpScope::enter(self.raw);
        crate::class::register_class_internal::<JC>(self, JC::NAME)
    }

    fn call(&self, function: &Self::Value, this: Self::Value, argv: &[Self::Value]) -> Self::Value {
        let _scope = crate::scope::OpScope::enter(self.raw);
        unsafe {
            let mut result: jsvm::JSVM_Value = ptr::null_mut();

            // Clear any pending exception left over from a previous operation
            // (e.g. IntoJSValue for Result::Err calls throw_js_exception which
            // sets a pending exception via OH_JSVM_Throw — if the Rust side catches
            // the error and wants to call reject(), the pending exception would
            // cause OH_JSVM_CallFunction to fail immediately).
            let mut is_pending = false;
            jsvm::OH_JSVM_IsExceptionPending(self.raw, &mut is_pending);
            if is_pending {
                let mut stale: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut stale);
            }

            // Resolve handles from references if needed to get fresh local handles.
            // Protected values may have stale local handles after async boundaries.
            let func_handle = function.resolve_handle();
            let this_handle = this.resolve_handle();
            let args: Vec<jsvm::JSVM_Value> = argv.iter().map(|v| v.resolve_handle()).collect();

            let status = jsvm::OH_JSVM_CallFunction(
                self.raw,
                this_handle,
                func_handle,
                args.len(),
                args.as_ptr(),
                &mut result,
            );

            if status != jsvm::JSVM_Status_JSVM_OK {
                let mut exception: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut exception);
                return JSVMValue::from_owned_raw(self.raw, exception).with_exception();
            }

            JSVMValue::from_owned_raw(self.raw, result)
        }
    }

    fn promise(&self) -> (Self::Value, Self::Value, Self::Value) {
        let _scope = crate::scope::OpScope::enter(self.raw);
        unsafe {
            let mut deferred: jsvm::JSVM_Deferred = ptr::null_mut();
            let mut promise: jsvm::JSVM_Value = ptr::null_mut();

            let status = jsvm::OH_JSVM_CreatePromise(self.raw, &mut deferred, &mut promise);

            if status != jsvm::JSVM_Status_JSVM_OK {
                let undefined = Self::Value::create_undefined(self);
                return (undefined.clone(), undefined.clone(), undefined);
            }

            let resolve_func = create_deferred_function(self, deferred, true);
            let reject_func = create_deferred_function(self, deferred, false);

            (
                JSVMValue::from_owned_raw(self.raw, promise),
                resolve_func,
                reject_func,
            )
        }
    }

    fn register_promise_handlers(
        &self,
        promise: &Self::Value,
        on_fulfilled: &Self::Value,
        on_rejected: &Self::Value,
    ) -> PromiseHandlerRegistration {
        let _scope = crate::scope::OpScope::enter(self.raw);
        unsafe {
            let promise_handle = promise.resolve_handle();

            // JSVM does not fire .then() / PromiseRegisterHandler callbacks
            // for already-settled promises via PerformMicrotaskCheckpoint.
            // Work around: the promise_reject_handler captures rejection values
            // when promises are rejected without handlers.  Check if we have a
            // captured rejection for this promise and deliver it directly.
            if let Some(rejection_value) =
                crate::runtime::take_unhandled_rejection(self.raw, promise_handle)
            {
                // Handled here rather than through JSVM, which therefore never
                // reports the handler to the rejection tracker.
                crate::runtime::report_rejection(
                    self.raw,
                    rong_core::rejection::RejectionHook::HandlerAdded,
                    promise_handle,
                    rejection_value,
                );
                // Directly call the on_rejected callback with the captured value
                let rejected_handle = on_rejected.resolve_handle();
                let this = JSVMValue::create_undefined(self);
                let this_handle = this.resolve_handle();
                let argv = [rejection_value];
                let mut result: jsvm::JSVM_Value = ptr::null_mut();
                let status = jsvm::OH_JSVM_CallFunction(
                    self.raw,
                    this_handle,
                    rejected_handle,
                    1,
                    argv.as_ptr(),
                    &mut result,
                );
                if status == jsvm::JSVM_Status_JSVM_OK {
                    return PromiseHandlerRegistration::NativeOnly;
                }

                let mut stale: jsvm::JSVM_Value = ptr::null_mut();
                let _ = jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut stale);
                return PromiseHandlerRegistration::JavaScriptOnly;
            }

            // For pending promises: register handlers via native API.
            // The callbacks will fire when the promise settles later, but
            // already-settled promises may still need a JS `.then()` backup.
            let fulfilled_handle = on_fulfilled.resolve_handle();
            let rejected_handle = on_rejected.resolve_handle();
            let mut result: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_PromiseRegisterHandler(
                self.raw,
                promise_handle,
                fulfilled_handle,
                rejected_handle,
                &mut result,
            );
            if status != jsvm::JSVM_Status_JSVM_OK {
                let mut stale: jsvm::JSVM_Value = ptr::null_mut();
                let _ = jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut stale);
                return PromiseHandlerRegistration::JavaScriptOnly;
            }
            PromiseHandlerRegistration::NativeWithJavaScriptFallbackIfPending
        }
    }

    fn compile_to_bytecode(&self, source: rong_core::Source) -> Result<Vec<u8>, RongJSError> {
        let _scope = crate::scope::OpScope::enter(self.raw);
        let code = source.code();
        let source_len = u32::try_from(code.len()).map_err(|_| compile_to_bytecode_failed())?;

        unsafe {
            // JSVM compiles nothing while an exception is pending.
            self.take_exception();
            let Some(script) = self.compile_script(code, &[], source.name()) else {
                // Reported by the error returned here, so not left for the next call.
                self.take_exception();
                return Err(compile_to_bytecode_failed());
            };

            // Generate code cache from compiled script
            let mut cache_data: *const u8 = ptr::null();
            let mut cache_len: usize = 0;
            let status =
                jsvm::OH_JSVM_CreateCodeCache(self.raw, script, &mut cache_data, &mut cache_len);
            if status != jsvm::JSVM_Status_JSVM_OK || cache_data.is_null() {
                self.take_exception();
                return Err(compile_to_bytecode_failed());
            }

            // Pack: [source_len: 4 bytes LE][source bytes][cache bytes]
            let mut result = Vec::with_capacity(4 + code.len() + cache_len);
            result.extend_from_slice(&source_len.to_le_bytes());
            result.extend_from_slice(code);
            result.extend_from_slice(std::slice::from_raw_parts(cache_data, cache_len));

            // The cache is the caller's to release.
            let status = jsvm::OH_JSVM_ReleaseCache(
                self.raw,
                cache_data,
                jsvm::JSVM_CacheType_JSVM_CACHE_TYPE_JS,
            );
            if status != jsvm::JSVM_Status_JSVM_OK {
                crate::hilog::warn("[JSVM] releasing a code cache failed");
            }

            Ok(result)
        }
    }

    fn run_bytecode(&self, bytes: &[u8]) -> Self::Value {
        self.run_named_bytecode(bytes, None)
    }

    // V8 names a script by the origin it is loaded with, not the one it was compiled with.
    fn run_named_bytecode(&self, bytes: &[u8], name: Option<&str>) -> Self::Value {
        // Unpack: [source_len: 4 bytes LE][source bytes][cache bytes]
        let Some((code, cache)) = bytes.split_first_chunk().and_then(|(source_len, rest)| {
            rest.split_at_checked(u32::from_le_bytes(*source_len) as usize)
        }) else {
            return self.bytecode_error("Invalid bytecode: it is cut short");
        };
        let _scope = crate::scope::OpScope::enter(self.raw);

        unsafe {
            // JSVM compiles nothing while an exception is pending.
            self.take_exception();
            let Some(script) = self.compile_script(code, cache, name) else {
                return self.thrown_or("Failed to compile bytecode");
            };

            let mut result: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_RunScript(self.raw, script, &mut result);

            let _ = jsvm::OH_JSVM_PerformMicrotaskCheckpoint(self.vm);

            if status != jsvm::JSVM_Status_JSVM_OK {
                return self.thrown_or("Failed to run bytecode");
            }

            JSVMValue::from_owned_raw(self.raw, result)
        }
    }
}

impl JSVMContext {
    /// Takes the pending exception, if there is one.
    ///
    /// # Safety
    /// The env must be entered, with a handle scope open.
    unsafe fn take_exception(&self) -> Option<jsvm::JSVM_Value> {
        unsafe {
            let mut is_pending = false;
            jsvm::OH_JSVM_IsExceptionPending(self.raw, &mut is_pending);
            if !is_pending {
                return None;
            }
            let mut exception: jsvm::JSVM_Value = ptr::null_mut();
            jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut exception);
            (!exception.is_null()).then_some(exception)
        }
    }

    /// Compiles `code` under `name`, from its code cache unless that is empty. An exception it
    /// throws stays pending.
    ///
    /// # Safety
    /// The env must be entered, with a handle scope open that outlives the script.
    unsafe fn compile_script(
        &self,
        code: &[u8],
        cache: &[u8],
        name: Option<&str>,
    ) -> Option<jsvm::JSVM_Script> {
        let resource_name = resource_name(name);
        unsafe {
            let mut source: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateStringUtf8(
                self.raw,
                code.as_ptr().cast(),
                code.len(),
                &mut source,
            );
            if status != jsvm::JSVM_Status_JSVM_OK {
                return None;
            }

            let cache_data = if cache.is_empty() {
                ptr::null()
            } else {
                cache.as_ptr()
            };
            let mut script: jsvm::JSVM_Script = ptr::null_mut();
            let mut cache_rejected = false;
            let mut origin = jsvm::JSVM_ScriptOrigin {
                sourceMapUrl: ptr::null(),
                resourceName: resource_name.as_ptr(),
                resourceLineOffset: 0,
                resourceColumnOffset: 0,
            };
            let status = jsvm::OH_JSVM_CompileScriptWithOrigin(
                self.raw,
                source,
                cache_data,
                cache.len(),
                true,
                &mut cache_rejected,
                &mut origin,
                &mut script,
            );
            (status == jsvm::JSVM_Status_JSVM_OK).then_some(script)
        }
    }

    /// The pending exception as a thrown value, or an error saying `message` without one.
    ///
    /// # Safety
    /// The env must be entered, with a handle scope open.
    unsafe fn thrown_or(&self, message: &str) -> JSVMValue {
        match unsafe { self.take_exception() } {
            Some(exception) => JSVMValue::from_owned_raw(self.raw, exception).with_exception(),
            None => self.bytecode_error(message),
        }
    }

    fn bytecode_error(&self, message: &str) -> JSVMValue {
        self.new_error("Error", message, Some(rong_core::error::E_COMPILE))
            .with_exception()
    }

    pub(crate) fn to_raw(&self) -> jsvm::JSVM_Env {
        self.raw
    }
}

impl Clone for JSVMContext {
    fn clone(&self) -> Self {
        Self {
            raw: self.raw,
            vm: self.vm,
            context_guard: self.context_guard.clone(),
        }
    }
}

impl JSErrorFactory for JSVMContext {
    fn new_error(&self, name: &str, message: impl AsRef<str>, code: Option<&str>) -> Self::Value {
        let _scope = crate::scope::OpScope::enter(self.raw);
        unsafe {
            // Clear any pending exception so JSVM API calls succeed
            // (e.g. consecutive throw_*() calls in tests).
            let mut is_pending = false;
            jsvm::OH_JSVM_IsExceptionPending(self.raw, &mut is_pending);
            if is_pending {
                let mut stale: jsvm::JSVM_Value = ptr::null_mut();
                jsvm::OH_JSVM_GetAndClearLastException(self.raw, &mut stale);
            }

            let mut error: jsvm::JSVM_Value = ptr::null_mut();
            let message_cstr = CString::new(message.as_ref()).unwrap();

            let mut message_value: jsvm::JSVM_Value = ptr::null_mut();
            let _ = jsvm::OH_JSVM_CreateStringUtf8(
                self.raw,
                message_cstr.as_ptr(),
                message.as_ref().len(),
                &mut message_value,
            );

            let status = match name {
                "TypeError" => jsvm::OH_JSVM_CreateTypeError(
                    self.raw,
                    ptr::null_mut(),
                    message_value,
                    &mut error,
                ),
                "RangeError" => jsvm::OH_JSVM_CreateRangeError(
                    self.raw,
                    ptr::null_mut(),
                    message_value,
                    &mut error,
                ),
                "SyntaxError" => jsvm::OH_JSVM_CreateSyntaxError(
                    self.raw,
                    ptr::null_mut(),
                    message_value,
                    &mut error,
                ),
                // JSVM API lacks dedicated constructors for ReferenceError, URIError, etc.
                // Create them via JS eval to get the correct constructor and prototype chain.
                "ReferenceError" | "URIError" | "EvalError" => {
                    // Store message on global temporarily, eval `new <ErrorType>(msg)`, then clean up
                    let mut global: jsvm::JSVM_Value = ptr::null_mut();
                    jsvm::OH_JSVM_GetGlobal(self.raw, &mut global);
                    let _ = jsvm::OH_JSVM_SetNamedProperty(
                        self.raw,
                        global,
                        c"__rong_err_msg__".as_ptr() as _,
                        message_value,
                    );
                    let script = CString::new(format!("new {name}(__rong_err_msg__)")).unwrap();
                    let mut script_value: jsvm::JSVM_Value = ptr::null_mut();
                    jsvm::OH_JSVM_CreateStringUtf8(
                        self.raw,
                        script.as_ptr(),
                        script.as_bytes().len(),
                        &mut script_value,
                    );
                    let mut compiled: jsvm::JSVM_Script = ptr::null_mut();
                    let mut s = jsvm::OH_JSVM_CompileScript(
                        self.raw,
                        script_value,
                        ptr::null(),
                        0,
                        false,
                        ptr::null_mut(),
                        &mut compiled,
                    );
                    if s == jsvm::JSVM_Status_JSVM_OK {
                        let mut result: jsvm::JSVM_Value = ptr::null_mut();
                        s = jsvm::OH_JSVM_RunScript(self.raw, compiled, &mut result);
                        if s == jsvm::JSVM_Status_JSVM_OK {
                            error = result;
                        }
                    }
                    // Clean up temp global
                    let mut undefined: jsvm::JSVM_Value = ptr::null_mut();
                    jsvm::OH_JSVM_GetUndefined(self.raw, &mut undefined);
                    let _ = jsvm::OH_JSVM_SetNamedProperty(
                        self.raw,
                        global,
                        c"__rong_err_msg__".as_ptr() as _,
                        undefined,
                    );
                    s
                }
                _ => {
                    let s = jsvm::OH_JSVM_CreateError(
                        self.raw,
                        ptr::null_mut(),
                        message_value,
                        &mut error,
                    );
                    if s == jsvm::JSVM_Status_JSVM_OK && name != "Error" {
                        let name_cstr = CString::new(name).unwrap();
                        let mut name_value: jsvm::JSVM_Value = ptr::null_mut();
                        let _ = jsvm::OH_JSVM_CreateStringUtf8(
                            self.raw,
                            name_cstr.as_ptr(),
                            name.len(),
                            &mut name_value,
                        );
                        let _ = jsvm::OH_JSVM_SetNamedProperty(
                            self.raw,
                            error,
                            c"name".as_ptr() as _,
                            name_value,
                        );
                    }
                    s
                }
            };

            if status != jsvm::JSVM_Status_JSVM_OK {
                return Self::Value::create_undefined(self);
            }

            if let Some(code) = code {
                let code_cstr = CString::new(code).unwrap();
                let mut code_value: jsvm::JSVM_Value = ptr::null_mut();
                let _ = jsvm::OH_JSVM_CreateStringUtf8(
                    self.raw,
                    code_cstr.as_ptr(),
                    code.len(),
                    &mut code_value,
                );
                let _ = jsvm::OH_JSVM_SetNamedProperty(
                    self.raw,
                    error,
                    c"code".as_ptr() as _,
                    code_value,
                );
            }

            JSVMValue::from_owned_raw(self.raw, error).with_error()
        }
    }
}

impl JSExceptionThrower for JSVMContext {
    fn throw(&self, value: Self::Value) -> Self::Value {
        let _scope = crate::scope::OpScope::enter(self.raw);
        unsafe {
            jsvm::OH_JSVM_Throw(self.raw, value.raw_value_for_api());
        }
        value.with_exception()
    }
}

/// Creates a resolve or reject function wrapping a JSVM_Deferred.
fn create_deferred_function(
    ctx: &JSVMContext,
    deferred: jsvm::JSVM_Deferred,
    is_resolve: bool,
) -> JSVMValue {
    unsafe {
        let mut func: jsvm::JSVM_Value = ptr::null_mut();
        let state = Box::into_raw(Box::new(DeferredCallbackState {
            callback: jsvm::JSVM_CallbackStruct {
                callback: Some(deferred_callback),
                data: ptr::null_mut(),
            },
            deferred,
            is_resolve,
        }));

        let name = if is_resolve { c"resolve" } else { c"reject" };
        let status = jsvm::OH_JSVM_CreateFunction(
            ctx.to_raw(),
            name.as_ptr() as _,
            name.to_bytes().len(),
            &mut (*state).callback as *mut _,
            &mut func,
        );

        if status == jsvm::JSVM_Status_JSVM_OK {
            (*state).callback.data = state as *mut std::ffi::c_void;
            let mut wrapper_obj: jsvm::JSVM_Value = ptr::null_mut();
            if jsvm::OH_JSVM_CreateObject(ctx.to_raw(), &mut wrapper_obj)
                == jsvm::JSVM_Status_JSVM_OK
            {
                let wrapper_data = Box::into_raw(Box::new(DeferredWrapperData { state }));
                let wrap_status = jsvm::OH_JSVM_Wrap(
                    ctx.to_raw(),
                    wrapper_obj,
                    wrapper_data as *mut std::ffi::c_void,
                    Some(deferred_wrapper_finalizer),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if wrap_status == jsvm::JSVM_Status_JSVM_OK {
                    let status = crate::class::define_hidden_value_property(
                        ctx.to_raw(),
                        func,
                        c"__rong_deferred",
                        wrapper_obj,
                    );
                    if status == jsvm::JSVM_Status_JSVM_OK {
                        return JSVMValue::from_owned_raw(ctx.to_raw(), func);
                    }

                    let mut stale: jsvm::JSVM_Value = ptr::null_mut();
                    let _ = jsvm::OH_JSVM_GetAndClearLastException(ctx.to_raw(), &mut stale);
                    return JSVMValue::create_undefined(ctx);
                }
                let _ = Box::from_raw(wrapper_data);
            }
            let _ = Box::from_raw(state);
            JSVMValue::create_undefined(ctx)
        } else {
            let _ = Box::from_raw(state);
            JSVMValue::create_undefined(ctx)
        }
    }
}

struct DeferredCallbackState {
    callback: jsvm::JSVM_CallbackStruct,
    deferred: jsvm::JSVM_Deferred,
    is_resolve: bool,
}

struct DeferredWrapperData {
    state: *mut DeferredCallbackState,
}

unsafe extern "C" fn deferred_wrapper_finalizer(
    _env: jsvm::JSVM_Env,
    finalize_data: *mut std::ffi::c_void,
    _finalize_hint: *mut std::ffi::c_void,
) {
    let _busy = crate::scope::Busy::finalizing();
    if finalize_data.is_null() {
        return;
    }

    let wrapper = unsafe { Box::from_raw(finalize_data as *mut DeferredWrapperData) };
    if !wrapper.state.is_null() {
        let _ = unsafe { Box::from_raw(wrapper.state) };
    }
}

unsafe extern "C" fn deferred_callback(
    env: jsvm::JSVM_Env,
    info: jsvm::JSVM_CallbackInfo,
) -> jsvm::JSVM_Value {
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [jsvm::JSVM_Value; 1] = [ptr::null_mut()];
        let mut this_arg: jsvm::JSVM_Value = ptr::null_mut();
        let mut data: *mut std::ffi::c_void = ptr::null_mut();

        let status = jsvm::OH_JSVM_GetCbInfo(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            &mut this_arg,
            &mut data,
        );

        if status == jsvm::JSVM_Status_JSVM_OK && !data.is_null() {
            let state = &*(data as *mut DeferredCallbackState);
            let value = if argc > 0 { argv[0] } else { ptr::null_mut() };

            if state.is_resolve {
                jsvm::OH_JSVM_ResolveDeferred(env, state.deferred, value);
            } else {
                jsvm::OH_JSVM_RejectDeferred(env, state.deferred, value);
            }
        }

        let mut undefined: jsvm::JSVM_Value = ptr::null_mut();
        jsvm::OH_JSVM_GetUndefined(env, &mut undefined);
        undefined
    }
}
