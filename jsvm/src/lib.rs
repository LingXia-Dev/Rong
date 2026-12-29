//! The JSVM backend for rong: HarmonyOS's JSVM-API (`libjsvm`, a V8), not
//! ArkTS's own runtime.
//!
//! # Handle scopes
//!
//! An outermost operation enters its VM and context and opens a handle
//! scope. On return it leaves the context, and the VM once another is used or
//! this one ends, so runtimes and contexts can end in any order. Rust values
//! survive the handle scope.
//!
//! Nested operations on the current context share its handles. A native
//! callback can bound each step of a long batch with `JSContext::handle_scope`.
//! Raw JSVM-API calls belong in that scope or a native callback. An embedder
//! with a VM of its own leaves that VM before it uses a runtime, except in a
//! native callback.

#[cfg(target_env = "ohos")]
mod class;
#[cfg(target_env = "ohos")]
mod context;
#[cfg(target_env = "ohos")]
mod hilog;
#[cfg(all(target_env = "ohos", feature = "intl"))]
pub mod intl;
#[cfg(target_env = "ohos")]
mod runtime;
#[cfg(target_env = "ohos")]
mod scope;
#[cfg(target_env = "ohos")]
mod value;

#[cfg(target_env = "ohos")]
mod jsvm {
    // Native low-level bindings for HarmonyOS JSVM
    pub use rong_jsvm_sys::*;
}

#[cfg(target_env = "ohos")]
pub use context::JSVMContext;
#[cfg(target_env = "ohos")]
pub use runtime::{JSVM, JSVMRuntime};
#[cfg(target_env = "ohos")]
pub use value::JSVMValue;

/// Writes one warning through the backend's HiLog reporter, so a device test
/// can confirm the fatal, out-of-memory and refused-reference reports reach it.
#[cfg(target_env = "ohos")]
#[doc(hidden)]
pub fn hilog_probe(message: &str) {
    hilog::warn(message);
}

#[cfg(not(target_env = "ohos"))]
pub struct JSVM;
#[cfg(not(target_env = "ohos"))]
pub struct JSVMRuntime;
#[cfg(not(target_env = "ohos"))]
pub struct JSVMContext;
#[cfg(not(target_env = "ohos"))]
pub struct JSVMValue;
