//! Cranelift baseline JIT compiler for QuickJS-NG.
//!
//! This crate is internal to `rong_quickjs`. Public consumers should enable the
//! `quickjs-jit` feature on `rong` and use `rong::quickjs::jit`.

mod compiler;
mod decoder;
mod memory;

use rong_quickjs_sys as sys;
use std::ffi::c_void;

/// Configuration for the QuickJS baseline JIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitConfig {
    /// Hotness a bytecode function must reach before it is compiled to native code.
    ///
    /// Each call adds one, and so does every 16 backward jumps (loop iterations) the
    /// interpreter runs in it, so a function that loops a lot compiles after few calls; the
    /// compile happens on its next call. A threshold of `1` compiles on the first call; the
    /// default is `1000`. Compiling costs
    /// on the order of 100k CPU instructions per bytecode instruction, while compiled code saves
    /// a few instructions per bytecode instruction run, so a function pays for its compile
    /// only after thousands of calls, or fewer if it loops. Lower thresholds make code that runs
    /// only a few dozen times, such as a UI's first render, slower.
    pub hot_threshold: u32,
    /// Maximum bytecode length (in bytes) eligible for JIT compilation.
    ///
    /// Larger functions stay in the QuickJS interpreter to bound compile time.
    pub max_bytecode_bytes: usize,
    /// Queue a function that reaches `hot_threshold` instead of compiling it on that call; the
    /// host compiles the queue with [`compile_pending_raw`] when it has time, so a compile never
    /// lands inside work the user waits for (a UI frame). Off by default.
    pub deferred: bool,
}

impl Default for JitConfig {
    fn default() -> Self {
        Self {
            hot_threshold: 1000,
            max_bytecode_bytes: 16 * 1024,
            deferred: false,
        }
    }
}

/// Runtime statistics for a JIT-enabled QuickJS runtime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitStats {
    /// Whether the JIT backend is supported on this CPU/OS target.
    pub supported: bool,
    /// Number of JS functions successfully compiled to native code.
    pub compiled_functions: u64,
    /// Number of JS functions skipped/rejected (run in QuickJS interpreter).
    pub rejected_functions: u64,
    /// Number of invocations executed in JIT-compiled native code.
    pub jit_calls: u64,
    /// Number of invocations that fell back to the QuickJS interpreter.
    pub interpreter_fallbacks: u64,
}

/// What compiling has cost a runtime and how its functions were lowered: the numbers a
/// benchmark needs to tell time spent compiling from time saved running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct JitCompileStats {
    /// Functions compiled with their values in registers (the fast lowering).
    pub ssa_functions: u64,
    /// Bytecode bytes of those functions.
    pub ssa_bytecode_bytes: u64,
    /// Functions compiled onto a frame in memory, as the interpreter keeps one: they capture
    /// locals, catch exceptions or use an opcode that needs the frame. Their code does the
    /// interpreter's work without its dispatch, so it gains much less.
    pub frame_functions: u64,
    /// Bytecode bytes of those functions.
    pub frame_bytecode_bytes: u64,
    /// Functions that reached the threshold and could not be compiled.
    pub rejected_functions: u64,
    /// Bytecode bytes of those functions.
    pub rejected_bytecode_bytes: u64,
    /// Bytes of machine code emitted.
    pub code_bytes: u64,
    /// Time spent compiling, failed attempts included.
    pub compile_time: std::time::Duration,
}

/// How many times each QuickJS opcode has been compiled to native code in this process, indexed
/// by opcode number. Counted when a function compiles, never on a call: a coverage test reads it
/// to check that every opcode the JIT claims is really compiled by some test.
pub fn compiled_opcode_counts() -> Vec<u32> {
    COMPILED_OPCODES
        .iter()
        .map(|count| count.load(std::sync::atomic::Ordering::Relaxed))
        .collect()
}

static COMPILED_OPCODES: [std::sync::atomic::AtomicU32; 256] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 256];

/// Returns `true` if the Cranelift JIT backend is supported on this target.
pub const fn is_supported() -> bool {
    cfg!(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        not(target_os = "ios")
    ))
}

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(target_os = "ios")
))]
mod engine {
    use super::*;
    use crate::compiler::{CompiledFn, CraneliftBackend};
    use crate::decoder::{Op, decode_bytecode};
    use std::io::Write;

    /// Sentinel stored in `JSFunctionBytecode::jit_data` for functions that
    /// cannot be compiled so we do not retry compilation on subsequent calls.
    const JIT_REJECTED: *mut c_void = std::ptr::dangling_mut::<c_void>();

    /// Sentinel in `jit_data` for a function queued for [`compile_pending_raw`].
    static PENDING_MARK: u8 = 0;
    fn jit_pending() -> *mut c_void {
        &PENDING_MARK as *const u8 as *mut c_void
    }

    struct CompiledEntry {
        func: CompiledFn,
        realm: *mut sys::JSContext,
    }

    pub(crate) struct JitEngine {
        config: JitConfig,
        backend: CraneliftBackend,
        stats: JitStats,
        compile_stats: JitCompileStats,
        /// `/tmp/perf-<pid>.map`, the symbol map Linux `perf` and other samplers read, when
        /// `RONG_JIT_PERF_MAP` is set: one `start size name` line per compiled function.
        perf_map: Option<std::fs::File>,
        enabled: bool,
        /// Bytecode queued by a deferred config, oldest first.
        pending: std::collections::VecDeque<*mut c_void>,
    }

    impl JitEngine {
        fn new(rt: *mut sys::JSRuntime, config: JitConfig) -> Result<Self, String> {
            let val_size = unsafe { sys::QJS_JitValueSize() };
            let layout_ok = unsafe { sys::QJS_JitCheckValueLayout() };
            if val_size != 16 || layout_ok == 0 {
                return Err(format!(
                    "unsupported QuickJS JSValue layout (size={val_size}, layout_ok={layout_ok})"
                ));
            }
            let mut layout = std::mem::MaybeUninit::<sys::QJSJitLayout>::zeroed();
            unsafe { sys::QJS_JitGetLayout(layout.as_mut_ptr()) };
            let layout = unsafe { layout.assume_init() };
            let stack_limit_ptr = unsafe { sys::QJS_JitStackLimitPtr(rt) } as usize;
            let backend = CraneliftBackend::new(stack_limit_ptr, layout)?;
            Ok(Self {
                config,
                backend,
                stats: JitStats {
                    supported: true,
                    ..JitStats::default()
                },
                compile_stats: JitCompileStats::default(),
                perf_map: std::env::var_os("RONG_JIT_PERF_MAP").and_then(|_| {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(format!("/tmp/perf-{}.map", std::process::id()))
                        .ok()
                }),
                enabled: true,
                pending: std::collections::VecDeque::new(),
            })
        }

        /// Decodes and compiles `bc`, recording the outcome on it; the entry, or `None` when
        /// it stays interpreted.
        fn compile(
            &mut self,
            ctx: *mut sys::JSContext,
            bc: *mut c_void,
        ) -> Option<*const CompiledEntry> {
            let started = std::time::Instant::now();
            let entry = self.compile_untimed(ctx, bc);
            self.compile_stats.compile_time += started.elapsed();
            entry
        }

        fn reject(&mut self, bc: *mut c_void, bytecode_len: u32) {
            unsafe { sys::QJS_JitSetBytecodeData(bc, JIT_REJECTED) };
            self.stats.rejected_functions += 1;
            self.compile_stats.rejected_functions += 1;
            self.compile_stats.rejected_bytecode_bytes += u64::from(bytecode_len);
        }

        fn compile_untimed(
            &mut self,
            ctx: *mut sys::JSContext,
            bc: *mut c_void,
        ) -> Option<*const CompiledEntry> {
            let mut info = std::mem::MaybeUninit::<sys::QJSJitBytecodeInfo>::zeroed();
            unsafe { sys::QJS_JitGetBytecodeInfo(bc, info.as_mut_ptr()) };
            let info = unsafe { info.assume_init() };

            let decoded = match decode_bytecode(&info, self.config.max_bytecode_bytes) {
                Ok(d) => d,
                Err(_) => {
                    self.reject(bc, info.len);
                    return None;
                }
            };

            let cache_sites = decoded
                .insns
                .iter()
                .filter(|insn| {
                    matches!(
                        insn.op,
                        Op::GetField(_)
                            | Op::GetField2(_)
                            | Op::GetLength
                            | Op::PutField(_)
                            | Op::GetVar(_)
                            | Op::GetVarUndef(_)
                    )
                })
                .count() as u32;
            let caches = if cache_sites > 0 {
                unsafe { sys::QJS_JitAllocCaches(ctx, bc, cache_sites) }
            } else {
                std::ptr::null_mut()
            };
            let self_calls = compiler::self_call_sites(&decoded, |op| {
                let (kind, value) = match *op {
                    Op::GetVar(atom) | Op::GetVarUndef(atom) => (0, atom),
                    Op::GetVarRef(idx) => (1, idx as u32),
                    Op::GetLoc(idx) | Op::GetLocCheck(idx) => (2, idx as u32),
                    _ => return false,
                };
                unsafe { sys::QJS_JitNamesSelf(bc.cast(), kind, value) != 0 }
            });
            match self.backend.compile(&decoded, &info, caches, &self_calls) {
                Ok(compiled) => {
                    let func = compiled.entry;
                    let code = unsafe { std::slice::from_raw_parts(info.buf, info.len as usize) };
                    for insn in &decoded.insns {
                        COMPILED_OPCODES[code[insn.pc] as usize]
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    let entry = Box::into_raw(Box::new(CompiledEntry {
                        func,
                        realm: info.realm,
                    }));
                    unsafe {
                        sys::QJS_JitSetBytecodeData(bc, entry as *mut c_void);
                        sys::QJS_JitSetBytecodeEntry(bc, Some(func));
                    }
                    self.stats.compiled_functions += 1;
                    let stats = &mut self.compile_stats;
                    stats.code_bytes += compiled.code_len as u64;
                    if compiled.frame_mode {
                        stats.frame_functions += 1;
                        stats.frame_bytecode_bytes += u64::from(info.len);
                    } else {
                        stats.ssa_functions += 1;
                        stats.ssa_bytecode_bytes += u64::from(info.len);
                    }
                    if let Some(map) = self.perf_map.as_mut() {
                        let mut name = [0u8; 192];
                        let len = unsafe {
                            sys::QJS_JitDescribeBytecode(
                                ctx,
                                bc,
                                name.as_mut_ptr().cast(),
                                name.len() as u32,
                            )
                        } as usize;
                        let mode = if compiled.frame_mode { "frame" } else { "ssa" };
                        let _ = writeln!(
                            map,
                            "{:x} {:x} js:{mode}:{} {}",
                            func as usize,
                            compiled.code_len,
                            info.len,
                            String::from_utf8_lossy(&name[..len.min(name.len())]),
                        );
                    }
                    Some(entry as *const CompiledEntry)
                }
                Err(_) => {
                    self.reject(bc, info.len);
                    None
                }
            }
        }
    }

    unsafe extern "C" fn jit_call_hook(
        caller_ctx: *mut sys::JSContext,
        opaque: *mut c_void,
        bc: *mut c_void,
        func_obj: *const sys::JSValue,
        this_obj: *const sys::JSValue,
        new_target: *const sys::JSValue,
        argc: std::ffi::c_int,
        argv: *const sys::JSValue,
        _flags: std::ffi::c_int,
        ret_out: *mut sys::JSValue,
    ) -> std::ffi::c_int {
        if opaque.is_null() {
            return 0;
        }

        // Scope the mutable borrow of `JitEngine` strictly to lookup/compilation
        // before invoking native code. `QJS_JitInvoke` can re-enter `jit_call_hook`
        // (or host callbacks calling `stats_raw` / `set_enabled_raw` / `init_raw`),
        // so no `&JitEngine` or `&mut JitEngine` reference may remain live across it.
        let (func, exec_ctx) = {
            let engine = unsafe { &mut *(opaque as *mut JitEngine) };
            if !engine.enabled {
                engine.stats.interpreter_fallbacks += 1;
                return 0;
            }

            let data = unsafe { sys::QJS_JitGetBytecodeData(bc) };
            if data == JIT_REJECTED || data == jit_pending() {
                engine.stats.interpreter_fallbacks += 1;
                return 0;
            }

            let entry_ptr = if !data.is_null() {
                data as *const CompiledEntry
            } else {
                let count = unsafe { sys::QJS_JitIncCallCount(bc) };
                if count < engine.config.hot_threshold.max(1) {
                    engine.stats.interpreter_fallbacks += 1;
                    return 0;
                }
                if engine.config.deferred {
                    unsafe { sys::QJS_JitSetBytecodeData(bc, jit_pending()) };
                    engine.pending.push_back(bc);
                    engine.stats.interpreter_fallbacks += 1;
                    return 0;
                }
                match engine.compile(caller_ctx, bc) {
                    Some(entry) => entry,
                    None => {
                        engine.stats.interpreter_fallbacks += 1;
                        return 0;
                    }
                }
            };

            let entry = unsafe { &*entry_ptr };
            let exec_ctx = if entry.realm.is_null() {
                caller_ctx
            } else {
                entry.realm
            };
            engine.stats.jit_calls += 1;
            (entry.func, exec_ctx)
        };

        let rc = unsafe {
            sys::QJS_JitInvoke(
                exec_ctx,
                Some(func),
                bc,
                func_obj,
                this_obj,
                new_target,
                argc,
                argv,
                ret_out,
            )
        };
        if rc == 0 {
            1 // handled by JIT
        } else {
            let engine = unsafe { &mut *(opaque as *mut JitEngine) };
            engine.stats.interpreter_fallbacks += 1;
            0 // bailed out -> fall back to interpreter
        }
    }

    unsafe extern "C" fn jit_free_bytecode_hook(
        opaque: *mut c_void,
        bc: *mut c_void,
        jit_data: *mut c_void,
    ) {
        if jit_data == jit_pending() {
            if !opaque.is_null() {
                let engine = unsafe { &mut *(opaque as *mut JitEngine) };
                engine.pending.retain(|&queued| queued != bc);
            }
            return;
        }
        if !jit_data.is_null() && jit_data != JIT_REJECTED {
            unsafe {
                drop(Box::from_raw(jit_data as *mut CompiledEntry));
            }
        }
    }

    unsafe extern "C" fn jit_free_runtime_hook(opaque: *mut c_void) {
        if !opaque.is_null() {
            unsafe {
                drop(Box::from_raw(opaque as *mut JitEngine));
            }
        }
    }

    /// Installs and enables the Cranelift baseline JIT on `rt`.
    ///
    /// If the JIT was already installed on `rt`, updates its config and
    /// re-enables it.
    ///
    /// # Safety
    /// `rt` must be a valid, live `*mut JSRuntime` pointer.
    pub unsafe fn init_raw(rt: *mut sys::JSRuntime, config: JitConfig) -> Result<bool, String> {
        let existing = unsafe { sys::QJS_GetJitOpaque(rt) };
        if !existing.is_null() {
            let engine = unsafe { &mut *(existing as *mut JitEngine) };
            engine.config = config;
            engine.enabled = true;
            unsafe { sys::QJS_SetJitEnabled(rt, 1) };
            return Ok(true);
        }

        let engine = Box::new(JitEngine::new(rt, config)?);
        let opaque = Box::into_raw(engine) as *mut c_void;
        unsafe {
            sys::QJS_SetJitHooks(
                rt,
                opaque,
                Some(jit_call_hook),
                Some(jit_free_bytecode_hook),
                Some(jit_free_runtime_hook),
            );
        }
        Ok(true)
    }

    /// Disables JIT execution on `rt` (existing compiled functions are retained
    /// until the runtime is freed, and all calls fall back to the interpreter).
    ///
    /// # Safety
    /// `rt` must be a valid, live `*mut JSRuntime` pointer.
    pub unsafe fn set_enabled_raw(rt: *mut sys::JSRuntime, enabled: bool) -> bool {
        let existing = unsafe { sys::QJS_GetJitOpaque(rt) };
        if existing.is_null() {
            return false;
        }
        let engine = unsafe { &mut *(existing as *mut JitEngine) };
        engine.enabled = enabled;
        unsafe { sys::QJS_SetJitEnabled(rt, enabled as std::ffi::c_int) };
        true
    }

    /// Compiles functions queued by a deferred config, oldest first, until `budget` has passed
    /// (at least one when any is queued). Returns how many it took off the queue.
    ///
    /// # Safety
    /// `rt` must be a valid, live `*mut JSRuntime` and `ctx` one of its contexts; no script may
    /// be running on it.
    pub unsafe fn compile_pending_raw(
        rt: *mut sys::JSRuntime,
        ctx: *mut sys::JSContext,
        budget: std::time::Duration,
    ) -> usize {
        let existing = unsafe { sys::QJS_GetJitOpaque(rt) };
        if existing.is_null() {
            return 0;
        }
        let engine = unsafe { &mut *(existing as *mut JitEngine) };
        if !engine.enabled {
            return 0;
        }
        let started = std::time::Instant::now();
        let mut taken = 0;
        while let Some(bc) = engine.pending.pop_front() {
            taken += 1;
            unsafe { sys::QJS_JitSetBytecodeData(bc, std::ptr::null_mut()) };
            let _ = engine.compile(ctx, bc);
            if started.elapsed() >= budget {
                break;
            }
        }
        taken
    }

    /// Returns what compiling has cost `rt` so far, if the JIT is initialized on it.
    ///
    /// # Safety
    /// `rt` must be a valid, live `*mut JSRuntime` pointer.
    pub unsafe fn compile_stats_raw(rt: *mut sys::JSRuntime) -> Option<JitCompileStats> {
        let existing = unsafe { sys::QJS_GetJitOpaque(rt) };
        if existing.is_null() {
            return None;
        }
        Some(unsafe { &*(existing as *const JitEngine) }.compile_stats)
    }

    /// Returns a snapshot of JIT statistics for `rt`, if initialized.
    ///
    /// # Safety
    /// `rt` must be a valid, live `*mut JSRuntime` pointer.
    pub unsafe fn stats_raw(rt: *mut sys::JSRuntime) -> Option<JitStats> {
        let existing = unsafe { sys::QJS_GetJitOpaque(rt) };
        if existing.is_null() {
            return None;
        }
        let engine = unsafe { &*(existing as *const JitEngine) };
        let mut stats = engine.stats;
        stats.jit_calls += unsafe { sys::QJS_JitGetDirectCalls(rt) };
        Some(stats)
    }
}

#[cfg(not(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(target_os = "ios")
)))]
mod engine {
    use super::*;

    pub unsafe fn init_raw(_rt: *mut sys::JSRuntime, _config: JitConfig) -> Result<bool, String> {
        Ok(false)
    }

    pub unsafe fn set_enabled_raw(_rt: *mut sys::JSRuntime, _enabled: bool) -> bool {
        false
    }

    pub unsafe fn stats_raw(_rt: *mut sys::JSRuntime) -> Option<JitStats> {
        Some(JitStats {
            supported: false,
            ..JitStats::default()
        })
    }

    pub unsafe fn compile_pending_raw(
        _rt: *mut sys::JSRuntime,
        _ctx: *mut sys::JSContext,
        _budget: std::time::Duration,
    ) -> usize {
        0
    }

    pub unsafe fn compile_stats_raw(_rt: *mut sys::JSRuntime) -> Option<JitCompileStats> {
        None
    }
}

pub use engine::{compile_pending_raw, compile_stats_raw, init_raw, set_enabled_raw, stats_raw};
