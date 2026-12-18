//! Cranelift IR compiler for decoded QuickJS-NG bytecode functions.
//!
//! Compiled only on `x86_64` and `aarch64` (excluding iOS, where W^X JIT
//! allocations are disallowed without special entitlements).

#![cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(target_os = "ios")
))]
// C enum `QJSJitOp` is `i32` on Windows MSVC and `u32` on Unix clang, so
// explicit `as i32` casts are required for cross-platform compilation.
#![allow(clippy::unnecessary_cast)]

use crate::decoder::{DecodedFunction, DecodedInsn, Op};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, FuncRef, InstBuilder, MemFlagsData, StackSlot, StackSlotData,
    StackSlotKind, TrapCode, Value, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module};
use rong_quickjs_sys as sys;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::ManuallyDrop;

/// Signature of every JIT-compiled JS function.
///
/// Uses only pointers and `i32` so the ABI is identical across Windows x64,
/// System V x64, and AAPCS64 (avoiding 16-byte `JSValue` struct return ABI
/// differences).
///
/// Returns `0` when execution completed (either normal return or JS exception
/// written to `*ret_out`), or `1` if the function bailed out to the interpreter.
/// Generated code never returns `1`: the inline self-recursion call depends on it and
/// traps (`SELF_CALL_BAILOUT_TRAP`) if a future lowering adds a bail-out.
pub type CompiledFn = unsafe extern "C" fn(
    ctx: *mut sys::JSContext,
    func_obj: *const sys::JSValue,
    this_obj: *const sys::JSValue,
    argc: i32,
    argv: *const sys::JSValue,
    ret_out: *mut sys::JSValue,
) -> i32;

/// A compiled function and what the engine records about it.
pub struct Compiled {
    pub entry: CompiledFn,
    /// Bytes of machine code.
    pub code_len: usize,
    /// Lowered onto a frame in memory rather than with its values in registers.
    pub frame_mode: bool,
}

/// User trap code for a compiled self-call that bailed out; see [`CompiledFn`].
const SELF_CALL_BAILOUT_TRAP: u8 = 1;

// QuickJS 64-bit non-NaN-boxed JSValue layout:
//   offset 0: u   (8 bytes: int32 / f64 / ptr)
//   offset 8: tag (8 bytes: i64; negative => refcounted)
const JSVAL_SIZE: u32 = 16;
const TAG_OBJECT: i64 = sys::JS_TAG_OBJECT as i64;
const TAG_INT: i64 = sys::JS_TAG_INT as i64;
const TAG_BOOL: i64 = sys::JS_TAG_BOOL as i64;
const TAG_NULL: i64 = sys::JS_TAG_NULL as i64;
const TAG_UNDEFINED: i64 = sys::JS_TAG_UNDEFINED as i64;
const TAG_UNINITIALIZED: i64 = sys::JS_TAG_UNINITIALIZED as i64;
const TAG_EXCEPTION: i64 = sys::JS_TAG_EXCEPTION as i64;
const TAG_FLOAT64: i64 = sys::JS_TAG_FLOAT64 as i64;
const TAG_SYMBOL: i64 = sys::JS_TAG_SYMBOL as i64;
const TAG_STRING: i64 = sys::JS_TAG_STRING as i64;
const TAG_CATCH_OFFSET: i64 = sys::JS_TAG_CATCH_OFFSET as i64;

// Inline cache `QJSJitPropCache::kind` discriminants (must match `extra.c`).
const JIT_CACHE_OWN: i64 = 1;
const JIT_CACHE_PROTO: i64 = 2;
const JIT_CACHE_GLOBAL_VAR: i64 = 3;
const JIT_CACHE_GLOBAL_OBJ: i64 = 4;

/// Static tag lattice tracked across SSA values, locals, and CFG joins so
/// numeric and primitive values skip refcount branches and redundant tag tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnownTag {
    Unknown,
    /// Exact non-refcounted immediate tag (`tag >= 0`).
    Imm(i64),
    /// Guaranteed `TAG_INT` or `TAG_FLOAT64` (non-refcounted number).
    Numeric,
}

impl KnownTag {
    #[inline]
    fn from_tag(tag: i64) -> Self {
        if tag >= 0 {
            KnownTag::Imm(tag)
        } else {
            KnownTag::Unknown
        }
    }

    #[inline]
    fn is_non_ref(self) -> bool {
        !matches!(self, KnownTag::Unknown)
    }

    #[inline]
    fn is_int(self) -> bool {
        self == KnownTag::Imm(TAG_INT)
    }

    /// Statically something other than a `TAG_INT`, so never an array index the inline
    /// element paths take. `Numeric` is not: a loop counter is one until it overflows.
    #[inline]
    fn is_never_int(self) -> bool {
        matches!(self, KnownTag::Imm(tag) if tag != TAG_INT)
    }

    #[inline]
    fn is_f64(self) -> bool {
        self == KnownTag::Imm(TAG_FLOAT64)
    }

    #[inline]
    fn is_bool(self) -> bool {
        self == KnownTag::Imm(TAG_BOOL)
    }

    #[inline]
    fn is_numeric(self) -> bool {
        matches!(
            self,
            KnownTag::Imm(TAG_INT) | KnownTag::Imm(TAG_FLOAT64) | KnownTag::Numeric
        )
    }

    #[inline]
    fn join(self, other: Self) -> Self {
        if self == other {
            self
        } else if self.is_numeric() && other.is_numeric() {
            KnownTag::Numeric
        } else {
            KnownTag::Unknown
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct StackVal {
    u: Value,
    tag: Value,
    known: KnownTag,
    /// True when borrowed within a single basic block from a live SSA `loc_vars[v]` or
    /// read-only `p_argv[a]` (`!decoded.mutates_args`) without incrementing `ref_count`.
    borrowed: bool,
}

impl StackVal {
    #[inline]
    fn unknown(u: Value, tag: Value) -> Self {
        Self {
            u,
            tag,
            known: KnownTag::Unknown,
            borrowed: false,
        }
    }

    #[inline]
    fn with_known(u: Value, tag: Value, known: KnownTag) -> Self {
        Self {
            u,
            tag,
            known,
            borrowed: false,
        }
    }

    #[inline]
    fn as_borrowed(mut self, borrowed: bool) -> Self {
        self.borrowed = borrowed;
        self
    }

    #[inline]
    fn unborrowed(mut self) -> Self {
        self.borrowed = false;
        self
    }
}

struct SsaTypeInfo {
    state_before: Vec<Option<(Vec<KnownTag>, Vec<KnownTag>)>>,
    loc_always_non_ref: Vec<bool>,
}

#[inline]
fn unary_inc_dec_tag(k: KnownTag) -> KnownTag {
    if k.is_f64() {
        KnownTag::Imm(TAG_FLOAT64)
    } else if k.is_numeric() {
        KnownTag::Numeric
    } else {
        KnownTag::Unknown
    }
}

#[inline]
fn binary_result_tag(op: Op, lhs: KnownTag, rhs: KnownTag) -> KnownTag {
    match op {
        Op::Lt
        | Op::Lte
        | Op::Gt
        | Op::Gte
        | Op::Eq
        | Op::Neq
        | Op::StrictEq
        | Op::StrictNeq
        | Op::In => KnownTag::Imm(TAG_BOOL),
        // In ECMA-262, `>>>` throws TypeError on BigInt, so any non-throwing completion is Number.
        Op::Shr => KnownTag::Numeric,
        Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar => {
            if lhs.is_numeric() || rhs.is_numeric() {
                KnownTag::Imm(TAG_INT)
            } else {
                KnownTag::Unknown
            }
        }
        Op::Add => {
            if lhs.is_numeric() && rhs.is_numeric() {
                if lhs.is_f64() || rhs.is_f64() {
                    KnownTag::Imm(TAG_FLOAT64)
                } else {
                    KnownTag::Numeric
                }
            } else {
                KnownTag::Unknown
            }
        }
        Op::Sub | Op::Mul => {
            if lhs.is_numeric() && rhs.is_numeric() {
                if lhs.is_f64() || rhs.is_f64() {
                    KnownTag::Imm(TAG_FLOAT64)
                } else {
                    KnownTag::Numeric
                }
            } else if lhs.is_numeric() || rhs.is_numeric() {
                KnownTag::Numeric
            } else {
                KnownTag::Unknown
            }
        }
        Op::Div | Op::Mod | Op::Pow => {
            if lhs.is_numeric() || rhs.is_numeric() {
                KnownTag::Numeric
            } else {
                KnownTag::Unknown
            }
        }
        _ => KnownTag::Unknown,
    }
}

/// Forward dataflow over the decoded bytecode CFG to infer static `KnownTag`s for
/// SSA locals and virtual operand stack slots, plus `loc_always_non_ref` so function
/// exit skips refcount cleanup on purely numeric/boolean/undefined locals.
fn analyze_known_tags(decoded: &DecodedFunction, cpool_consts: &[(u64, i64)]) -> SsaTypeInfo {
    let n = decoded.insns.len();
    let var_count = decoded.var_count as usize;
    let mut pc_to_idx = HashMap::with_capacity(n);
    for (i, insn) in decoded.insns.iter().enumerate() {
        pc_to_idx.insert(insn.pc, i);
    }

    let mut state_before: Vec<Option<(Vec<KnownTag>, Vec<KnownTag>)>> = vec![None; n];
    let mut loc_always_non_ref = vec![true; var_count];
    if n == 0 {
        return SsaTypeInfo {
            state_before,
            loc_always_non_ref,
        };
    }

    state_before[0] = Some((vec![KnownTag::Imm(TAG_UNDEFINED); var_count], Vec::new()));
    let mut queue = VecDeque::new();
    queue.push_back(0usize);

    let merge_into = |target_idx: usize,
                      locs: &[KnownTag],
                      stack: &[KnownTag],
                      states: &mut [Option<(Vec<KnownTag>, Vec<KnownTag>)>],
                      q: &mut VecDeque<usize>| {
        match &mut states[target_idx] {
            None => {
                states[target_idx] = Some((locs.to_vec(), stack.to_vec()));
                q.push_back(target_idx);
            }
            Some((cur_locs, cur_stack)) => {
                debug_assert_eq!(cur_stack.len(), stack.len());
                let mut changed = false;
                for (dst, &src) in cur_locs.iter_mut().zip(locs.iter()) {
                    let joined = dst.join(src);
                    if joined != *dst {
                        *dst = joined;
                        changed = true;
                    }
                }
                for (dst, &src) in cur_stack.iter_mut().zip(stack.iter()) {
                    let joined = dst.join(src);
                    if joined != *dst {
                        *dst = joined;
                        changed = true;
                    }
                }
                if changed {
                    q.push_back(target_idx);
                }
            }
        }
    };

    while let Some(idx) = queue.pop_front() {
        let (mut locs, mut stack) = state_before[idx].clone().unwrap();
        let insn = &decoded.insns[idx];
        let mut fallthrough = true;
        let mut jump_target: Option<usize> = None;

        match insn.op {
            Op::Nop => {}
            Op::PushI32(_) => stack.push(KnownTag::Imm(TAG_INT)),
            Op::PushUndefined => stack.push(KnownTag::Imm(TAG_UNDEFINED)),
            Op::PushNull => stack.push(KnownTag::Imm(TAG_NULL)),
            Op::PushBool(_) => stack.push(KnownTag::Imm(TAG_BOOL)),
            Op::PushThis => stack.push(KnownTag::Unknown),
            Op::PushConst(cidx) => {
                let tag = cpool_consts
                    .get(cidx as usize)
                    .map(|&(_, t)| KnownTag::from_tag(t))
                    .unwrap_or(KnownTag::Unknown);
                stack.push(tag);
            }
            Op::Drop => {
                stack.pop();
            }
            Op::Nip => {
                let top = stack.pop().unwrap();
                stack.pop();
                stack.push(top);
            }
            Op::Dup => {
                let top = *stack.last().unwrap();
                stack.push(top);
            }
            Op::Dup1 => {
                let len = stack.len();
                let a = stack[len - 2];
                let b = stack[len - 1];
                stack[len - 1] = a;
                stack.push(b);
            }
            Op::Swap => {
                let len = stack.len();
                stack.swap(len - 2, len - 1);
            }
            Op::Shuffle(sh) => {
                let (win, out) = sh.spec();
                let base = stack.len() - win as usize;
                let orig: Vec<KnownTag> = stack.drain(base..).collect();
                for &src in out {
                    stack.push(orig[src as usize]);
                }
            }
            Op::GetLoc(i) => stack.push(locs[i as usize]),
            Op::GetLocCheck(i) => {
                let cur = locs[i as usize];
                let after = if cur == KnownTag::Imm(TAG_UNINITIALIZED) {
                    KnownTag::Unknown
                } else {
                    cur
                };
                stack.push(after);
            }
            Op::GetLoc0Loc1 => {
                stack.push(locs[0]);
                stack.push(locs[1]);
            }
            Op::PutLoc(i) | Op::PutLocCheck(i) => {
                let v = stack.pop().unwrap();
                locs[i as usize] = v;
            }
            Op::SetLoc(i) => {
                let v = *stack.last().unwrap();
                locs[i as usize] = v;
            }
            Op::SetLocUninitialized(i) => {
                locs[i as usize] = KnownTag::Imm(TAG_UNINITIALIZED);
            }
            Op::GetArg(_) => stack.push(KnownTag::Unknown),
            Op::PutArg(_) => {
                stack.pop();
            }
            Op::SetArg(_) => {}
            Op::GetVarRef(_) => stack.push(KnownTag::Unknown),
            Op::PutVarRef(_) => {
                stack.pop();
            }
            Op::SetVarRef(_) => {}
            Op::PushAtomValue(_) | Op::PushEmptyString | Op::NewObject => {
                stack.push(KnownTag::Unknown);
            }
            Op::DefineField(_) => {
                stack.pop();
            }
            Op::DefineArrayEl => {
                stack.pop();
            }
            Op::Append => {
                stack.pop();
                stack.pop();
                stack.push(KnownTag::Imm(TAG_INT));
            }
            Op::ArrayFrom(k) => {
                let new_len = stack.len() - k as usize;
                stack.truncate(new_len);
                stack.push(KnownTag::Unknown);
            }
            Op::Throw => {
                stack.pop();
                fallthrough = false;
            }
            Op::Generic {
                pop, push, ends, ..
            } => {
                let new_len = stack.len() - pop as usize;
                stack.truncate(new_len);
                for _ in 0..push {
                    stack.push(KnownTag::Unknown);
                }
                if ends {
                    fallthrough = false;
                }
            }
            Op::Catch(_) | Op::Gosub(_) | Op::Ret | Op::NipCatch(_) => {
                // Only `lower_frame_mode` handles unwind/gosub functions.
                fallthrough = false;
            }
            Op::ToPropKey2 => {
                stack.pop();
                stack.push(KnownTag::Unknown);
            }
            Op::Typeof | Op::ToPropKey | Op::ToObject => {
                stack.pop();
                stack.push(KnownTag::Unknown);
            }
            Op::GetVar(_) | Op::GetVarUndef(_) => stack.push(KnownTag::Unknown),
            Op::PutVar(_) => {
                stack.pop();
            }
            Op::GetField(_) | Op::GetLength => {
                stack.pop();
                stack.push(KnownTag::Unknown);
            }
            Op::GetField2(_) => {
                stack.push(KnownTag::Unknown);
            }
            Op::PutField(_) => {
                stack.pop();
                stack.pop();
            }
            Op::GetArrayEl => {
                stack.pop();
                stack.pop();
                stack.push(KnownTag::Unknown);
            }
            Op::GetArrayEl2 => {
                stack.pop();
                stack.push(KnownTag::Unknown);
            }
            Op::PutArrayEl => {
                stack.pop();
                stack.pop();
                stack.pop();
            }
            Op::IncLoc(i) | Op::DecLoc(i) => {
                locs[i as usize] = unary_inc_dec_tag(locs[i as usize]);
            }
            Op::AddLoc(i) => {
                let rhs = stack.pop().unwrap();
                locs[i as usize] = binary_result_tag(Op::Add, locs[i as usize], rhs);
            }
            Op::Plus => {
                let v = stack.pop().unwrap();
                let out = if v.is_numeric() { v } else { KnownTag::Unknown };
                stack.push(out);
            }
            Op::Neg | Op::Inc | Op::Dec => {
                let v = stack.pop().unwrap();
                stack.push(unary_inc_dec_tag(v));
            }
            Op::Not => {
                let v = stack.pop().unwrap();
                let out = if v.is_numeric() {
                    KnownTag::Imm(TAG_INT)
                } else {
                    KnownTag::Unknown
                };
                stack.push(out);
            }
            Op::PostInc | Op::PostDec => {
                let v = stack.pop().unwrap();
                let (old_t, new_t) = match v {
                    KnownTag::Imm(TAG_INT) => (KnownTag::Imm(TAG_INT), KnownTag::Numeric),
                    KnownTag::Imm(TAG_FLOAT64) => {
                        (KnownTag::Imm(TAG_FLOAT64), KnownTag::Imm(TAG_FLOAT64))
                    }
                    KnownTag::Numeric => (KnownTag::Numeric, KnownTag::Numeric),
                    _ => (KnownTag::Unknown, KnownTag::Unknown),
                };
                stack.push(old_t);
                stack.push(new_t);
            }
            Op::LNot | Op::IsUndefined | Op::IsNull | Op::IsUndefinedOrNull => {
                stack.pop();
                stack.push(KnownTag::Imm(TAG_BOOL));
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Shl
            | Op::Sar
            | Op::Shr
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq
            | Op::In => {
                let rhs = stack.pop().unwrap();
                let lhs = stack.pop().unwrap();
                stack.push(binary_result_tag(insn.op, lhs, rhs));
            }
            Op::Goto(t) => {
                fallthrough = false;
                jump_target = Some(t);
            }
            Op::IfFalse(t) | Op::IfTrue(t) => {
                stack.pop();
                jump_target = Some(t);
            }
            Op::Call(argc) => {
                let new_len = stack.len() - 1 - argc as usize;
                stack.truncate(new_len);
                stack.push(KnownTag::Unknown);
            }
            Op::TailCall(argc) => {
                let new_len = stack.len() - 1 - argc as usize;
                stack.truncate(new_len);
                fallthrough = false;
            }
            Op::CallMethod(argc) => {
                let new_len = stack.len() - 2 - argc as usize;
                stack.truncate(new_len);
                stack.push(KnownTag::Unknown);
            }
            Op::TailCallMethod(argc) => {
                let new_len = stack.len() - 2 - argc as usize;
                stack.truncate(new_len);
                fallthrough = false;
            }
            Op::Return => {
                stack.pop();
                fallthrough = false;
            }
            Op::ReturnUndef => {
                fallthrough = false;
            }
        }

        for (i, &lt) in locs.iter().enumerate() {
            if !lt.is_non_ref() {
                loc_always_non_ref[i] = false;
            }
        }

        if let Some(t_pc) = jump_target
            && let Some(&t_idx) = pc_to_idx.get(&t_pc)
        {
            merge_into(t_idx, &locs, &stack, &mut state_before, &mut queue);
        }
        if fallthrough && let Some(&next_idx) = pc_to_idx.get(&insn.next_pc) {
            merge_into(next_idx, &locs, &stack, &mut state_before, &mut queue);
        }
    }

    for (locs, _) in state_before.iter().flatten() {
        for (i, &lt) in locs.iter().enumerate() {
            if !lt.is_non_ref() {
                loc_always_non_ref[i] = false;
            }
        }
    }

    SsaTypeInfo {
        state_before,
        loc_always_non_ref,
    }
}

/// Checks whether a value pushed immediately before `insns[start_k]` at `init_rel_depth` from the
/// stack top (`1` = top of stack, `2` = one below top) can safely borrow its backing local/arg
/// reference without `rc++`/`rc--` until consumed inside the same basic block.
fn can_borrow_at_rel_depth(
    insns: &[DecodedInsn],
    start_k: usize,
    forbidden_loc: Option<u16>,
    init_rel_depth: i32,
    is_block_leader: &[bool],
) -> bool {
    let mut rel_depth = init_rel_depth;
    for (k, insn) in insns.iter().enumerate().skip(start_k) {
        if is_block_leader[k] {
            return false;
        }
        let op = insn.op;
        // 1. Check if `op` consumes our candidate (`rel_depth <= pop`).
        match op {
            Op::GetField(_)
            | Op::GetLength
            | Op::Neg
            | Op::Plus
            | Op::Inc
            | Op::Dec
            | Op::Not
            | Op::LNot
            | Op::IfFalse(_)
            | Op::IfTrue(_)
            | Op::IsUndefined
            | Op::IsNull
            | Op::IsUndefinedOrNull
            | Op::Drop
                if rel_depth == 1 =>
            {
                return true;
            }
            Op::GetArrayEl
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Shl
            | Op::Sar
            | Op::Shr
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq
            | Op::In
                if rel_depth <= 2 =>
            {
                return true;
            }
            Op::PutField(_) if rel_depth <= 2 => {
                // `obj` is at `rel_depth == 2` (borrowable); `val` is at `rel_depth == 1` (takes ownership).
                return rel_depth == 2;
            }
            Op::PutArrayEl if rel_depth <= 3 => {
                // `obj` (`3`) and `idx` (`2`) are borrowable; `val` (`1`) takes ownership on `JS_CLASS_ARRAY`.
                return rel_depth == 2 || rel_depth == 3;
            }
            _ => {}
        }

        // 2. Otherwise `op` must strictly operate above `rel_depth` without mutating `forbidden_loc`
        //    or branching / calling arbitrary functions.
        let (pop, push) = match op {
            Op::Nop => (0, 0),
            Op::IncLoc(m) | Op::DecLoc(m) if Some(m) != forbidden_loc => (0, 0),
            Op::PushI32(_)
            | Op::PushConst(_)
            | Op::PushBool(_)
            | Op::PushNull
            | Op::PushUndefined
            | Op::PushEmptyString
            | Op::PushAtomValue(_)
            | Op::PushThis
            | Op::GetLoc(_)
            | Op::GetLocCheck(_)
            | Op::GetArg(_)
            | Op::GetVar(_)
            | Op::GetVarUndef(_) => (0, 1),
            Op::GetLoc0Loc1 => (0, 2),
            Op::GetField(_)
            | Op::GetLength
            | Op::Neg
            | Op::Plus
            | Op::Inc
            | Op::Dec
            | Op::Not
            | Op::LNot
            | Op::IsUndefined
            | Op::IsNull
            | Op::IsUndefinedOrNull
            | Op::Typeof
                if rel_depth > 1 =>
            {
                (1, 1)
            }
            Op::SetLoc(m) if rel_depth > 1 && Some(m) != forbidden_loc => (0, 0),
            Op::PutLoc(m) | Op::PutLocCheck(m) if rel_depth > 1 && Some(m) != forbidden_loc => {
                (1, 0)
            }
            Op::Drop if rel_depth > 1 => (1, 0),
            Op::GetArrayEl
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Shl
            | Op::Sar
            | Op::Shr
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq
            | Op::In
                if rel_depth > 2 =>
            {
                (2, 1)
            }
            _ => return false,
        };
        rel_depth = rel_depth - pop + push;
    }
    false
}

struct Helpers {
    poll_interrupts: FuncId,
    check_stack: FuncId,
    init_undefined: FuncId,
    free_slots: FuncId,
    free_value: FuncId,
    to_bool: FuncId,
    box_this: FuncId,
    call: FuncId,
    binary_slow: FuncId,
    free_pair: FuncId,
    unary_slow: FuncId,
    post_inc_slow: FuncId,
    push_atom_value: FuncId,
    push_empty_string: FuncId,
    new_object: FuncId,
    define_field: FuncId,
    define_array_el: FuncId,
    append: FuncId,
    array_from: FuncId,
    throw_value: FuncId,
    to_propkey2: FuncId,
    generic_op: FuncId,
    unwind: FuncId,
    invalid_ret: FuncId,
    bind_frame: FuncId,
    close_frame: FuncId,
    get_var: FuncId,
    get_var_undef: FuncId,
    get_var_cached: FuncId,
    put_var: FuncId,
    get_field: FuncId,
    get_field_cached: FuncId,
    put_field: FuncId,
    put_field_cached: FuncId,
    get_array_el: FuncId,
    put_array_el: FuncId,
    get_closure_var: FuncId,
    throw_uninitialized: FuncId,
    on_exception: FuncId,
}

#[derive(Clone, Copy)]
struct FuncRefs {
    f_self: FuncRef,
    f_poll: FuncRef,
    f_check_stack: FuncRef,
    f_init_undef: FuncRef,
    f_free_slots: FuncRef,
    f_free: FuncRef,
    f_to_bool: FuncRef,
    f_box_this: FuncRef,
    f_call: FuncRef,
    f_bin_slow: FuncRef,
    f_free_pair: FuncRef,
    f_un_slow: FuncRef,
    f_post_inc_slow: FuncRef,
    f_push_atom_value: FuncRef,
    f_push_empty_string: FuncRef,
    f_new_object: FuncRef,
    f_define_field: FuncRef,
    f_define_array_el: FuncRef,
    f_append: FuncRef,
    f_array_from: FuncRef,
    f_throw: FuncRef,
    f_to_propkey2: FuncRef,
    f_generic_op: FuncRef,
    f_unwind: FuncRef,
    f_invalid_ret: FuncRef,
    f_bind_frame: FuncRef,
    f_close_frame: FuncRef,
    f_get_var: FuncRef,
    f_get_var_undef: FuncRef,
    f_get_var_cached: FuncRef,
    f_put_var: FuncRef,
    f_get_field: FuncRef,
    f_get_field_cached: FuncRef,
    f_put_field: FuncRef,
    f_put_field_cached: FuncRef,
    f_get_array_el: FuncRef,
    f_put_array_el: FuncRef,
    f_get_closure: FuncRef,
    f_throw_tdz: FuncRef,
    f_on_exc: FuncRef,
}

pub struct CraneliftBackend {
    module: ManuallyDrop<JITModule>,
    fb_ctx: FunctionBuilderContext,
    helpers: Helpers,
    ptr_ty: types::Type,
    stack_limit_ptr: usize,
    layout: sys::QJSJitLayout,
    rc_off: i32,
    broken: bool,
}

impl Drop for CraneliftBackend {
    fn drop(&mut self) {
        // SAFETY: `CraneliftBackend` is owned by `JitEngine`, which is only
        // dropped in `jit_free_runtime_hook` after `JS_RunGC(rt)` has freed
        // all `JSFunctionBytecode`s and no JIT-compiled functions remain active.
        unsafe {
            let module = ManuallyDrop::take(&mut self.module);
            module.free_memory();
        }
    }
}

impl CraneliftBackend {
    pub fn new(stack_limit_ptr: usize, layout: sys::QJSJitLayout) -> Result<Self, String> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("use_colocated_libcalls", "false")
            .map_err(|e| e.to_string())?;
        flag_builder
            .set("is_pic", "false")
            .map_err(|e| e.to_string())?;
        // Keep Cranelift's optimizer off: measured on the calibration workloads, `speed`
        // gave no steady-state gain over `none` (the SSA lowering already keeps values in
        // registers) but made every compile slower, which lands in a UI's first render.
        flag_builder
            .set("opt_level", "none")
            .map_err(|e| e.to_string())?;
        flag_builder
            .set(
                "enable_verifier",
                if cfg!(debug_assertions) {
                    "true"
                } else {
                    "false"
                },
            )
            .map_err(|e| e.to_string())?;

        let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| e.to_string())?;

        let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
        #[cfg(target_os = "macos")]
        {
            crate::memory::probe().map_err(|e| {
                format!(
                    "cannot map JIT code ({e}); under the hardened runtime the app needs \
                     the com.apple.security.cs.allow-jit entitlement"
                )
            })?;
            builder.memory_provider(Box::new(crate::memory::MapJitMemory::new()));
        }

        // Register QuickJS C runtime helpers.
        builder.symbol(
            "QJS_JitPollInterrupts",
            sys::QJS_JitPollInterrupts as *const u8,
        );
        builder.symbol("QJS_JitCheckStack", sys::QJS_JitCheckStack as *const u8);
        builder.symbol(
            "QJS_JitInitUndefined",
            sys::QJS_JitInitUndefined as *const u8,
        );
        builder.symbol("QJS_JitFreeSlots", sys::QJS_JitFreeSlots as *const u8);
        builder.symbol("QJS_JitFreeLast", sys::QJS_JitFreeLast as *const u8);
        builder.symbol("QJS_JitToBool", sys::QJS_JitToBool as *const u8);
        builder.symbol("QJS_JitBoxThis", sys::QJS_JitBoxThis as *const u8);
        builder.symbol("QJS_JitCall", sys::QJS_JitCall as *const u8);
        builder.symbol("QJS_JitBinarySlow", sys::QJS_JitBinarySlow as *const u8);
        builder.symbol("QJS_JitFreePair", sys::QJS_JitFreePair as *const u8);
        builder.symbol("QJS_JitUnarySlow", sys::QJS_JitUnarySlow as *const u8);
        builder.symbol("QJS_JitPostIncSlow", sys::QJS_JitPostIncSlow as *const u8);
        builder.symbol(
            "QJS_JitPushAtomValue",
            sys::QJS_JitPushAtomValue as *const u8,
        );
        builder.symbol(
            "QJS_JitPushEmptyString",
            sys::QJS_JitPushEmptyString as *const u8,
        );
        builder.symbol("QJS_JitNewObject", sys::QJS_JitNewObject as *const u8);
        builder.symbol("QJS_JitDefineField", sys::QJS_JitDefineField as *const u8);
        builder.symbol(
            "QJS_JitDefineArrayEl",
            sys::QJS_JitDefineArrayEl as *const u8,
        );
        builder.symbol("QJS_JitAppend", sys::QJS_JitAppend as *const u8);
        builder.symbol("QJS_JitArrayFrom", sys::QJS_JitArrayFrom as *const u8);
        builder.symbol("QJS_JitThrow", sys::QJS_JitThrow as *const u8);
        builder.symbol("QJS_JitToPropKey2", sys::QJS_JitToPropKey2 as *const u8);
        builder.symbol("QJS_JitOp", sys::QJS_JitOp as *const u8);
        builder.symbol("QJS_JitUnwind", sys::QJS_JitUnwind as *const u8);
        builder.symbol("QJS_JitInvalidRet", sys::QJS_JitInvalidRet as *const u8);
        builder.symbol("QJS_JitBindFrame", sys::QJS_JitBindFrame as *const u8);
        builder.symbol("QJS_JitCloseFrame", sys::QJS_JitCloseFrame as *const u8);
        builder.symbol("QJS_JitGetVar", sys::QJS_JitGetVar as *const u8);
        builder.symbol("QJS_JitGetVarUndef", sys::QJS_JitGetVarUndef as *const u8);
        builder.symbol("QJS_JitGetVarCached", sys::QJS_JitGetVarCached as *const u8);
        builder.symbol("QJS_JitPutVar", sys::QJS_JitPutVar as *const u8);
        builder.symbol("QJS_JitGetField", sys::QJS_JitGetField as *const u8);
        builder.symbol(
            "QJS_JitGetFieldCached",
            sys::QJS_JitGetFieldCached as *const u8,
        );
        builder.symbol("QJS_JitPutField", sys::QJS_JitPutField as *const u8);
        builder.symbol(
            "QJS_JitPutFieldCached",
            sys::QJS_JitPutFieldCached as *const u8,
        );
        builder.symbol("QJS_JitGetArrayEl", sys::QJS_JitGetArrayEl as *const u8);
        builder.symbol("QJS_JitPutArrayEl", sys::QJS_JitPutArrayEl as *const u8);
        builder.symbol(
            "QJS_JitGetClosureVar",
            sys::QJS_JitGetClosureVar as *const u8,
        );
        builder.symbol(
            "QJS_JitThrowUninitialized",
            sys::QJS_JitThrowUninitialized as *const u8,
        );
        builder.symbol("QJS_JitOnException", sys::QJS_JitOnException as *const u8);

        let mut module = JITModule::new(builder);
        let ptr_ty = module.target_config().pointer_type();

        let decl = |m: &mut JITModule,
                    name: &str,
                    params: &[types::Type],
                    ret: Option<types::Type>|
         -> Result<FuncId, String> {
            let mut sig = m.make_signature();
            for &p in params {
                sig.params.push(AbiParam::new(p));
            }
            if let Some(r) = ret {
                sig.returns.push(AbiParam::new(r));
            }
            m.declare_function(name, Linkage::Import, &sig)
                .map_err(|e| e.to_string())
        };

        let helpers = Helpers {
            poll_interrupts: decl(
                &mut module,
                "QJS_JitPollInterrupts",
                &[ptr_ty],
                Some(types::I32),
            )?,
            check_stack: decl(
                &mut module,
                "QJS_JitCheckStack",
                &[ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            init_undefined: decl(
                &mut module,
                "QJS_JitInitUndefined",
                &[ptr_ty, types::I32],
                None,
            )?,
            free_slots: decl(
                &mut module,
                "QJS_JitFreeSlots",
                &[ptr_ty, ptr_ty, types::I32],
                None,
            )?,
            free_value: decl(&mut module, "QJS_JitFreeLast", &[ptr_ty, ptr_ty], None)?,
            to_bool: decl(
                &mut module,
                "QJS_JitToBool",
                &[ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            box_this: decl(
                &mut module,
                "QJS_JitBoxThis",
                &[ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            call: decl(
                &mut module,
                "QJS_JitCall",
                &[
                    ptr_ty,
                    ptr_ty,
                    ptr_ty,
                    types::I32,
                    ptr_ty,
                    ptr_ty,
                    ptr_ty,
                    types::I32,
                ],
                Some(types::I32),
            )?,
            binary_slow: decl(
                &mut module,
                "QJS_JitBinarySlow",
                &[ptr_ty, types::I32, ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            free_pair: decl(
                &mut module,
                "QJS_JitFreePair",
                &[ptr_ty, ptr_ty, ptr_ty],
                None,
            )?,
            unary_slow: decl(
                &mut module,
                "QJS_JitUnarySlow",
                &[ptr_ty, types::I32, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            post_inc_slow: decl(
                &mut module,
                "QJS_JitPostIncSlow",
                &[ptr_ty, types::I32, ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            push_atom_value: decl(
                &mut module,
                "QJS_JitPushAtomValue",
                &[ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            push_empty_string: decl(
                &mut module,
                "QJS_JitPushEmptyString",
                &[ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            new_object: decl(
                &mut module,
                "QJS_JitNewObject",
                &[ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            define_field: decl(
                &mut module,
                "QJS_JitDefineField",
                &[ptr_ty, ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            define_array_el: decl(
                &mut module,
                "QJS_JitDefineArrayEl",
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            append: decl(
                &mut module,
                "QJS_JitAppend",
                &[ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            array_from: decl(
                &mut module,
                "QJS_JitArrayFrom",
                &[ptr_ty, types::I32, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            throw_value: decl(
                &mut module,
                "QJS_JitThrow",
                &[ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            to_propkey2: decl(
                &mut module,
                "QJS_JitToPropKey2",
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            unwind: decl(
                &mut module,
                "QJS_JitUnwind",
                &[ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            invalid_ret: decl(
                &mut module,
                "QJS_JitInvalidRet",
                &[ptr_ty],
                Some(types::I32),
            )?,
            bind_frame: decl(
                &mut module,
                "QJS_JitBindFrame",
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty, types::I32, types::I32],
                None,
            )?,
            close_frame: decl(&mut module, "QJS_JitCloseFrame", &[ptr_ty], None)?,
            generic_op: decl(
                &mut module,
                "QJS_JitOp",
                &[
                    ptr_ty,
                    types::I32,
                    types::I32,
                    types::I32,
                    ptr_ty,
                    ptr_ty,
                    ptr_ty,
                    ptr_ty,
                    types::I32,
                    ptr_ty,
                ],
                Some(types::I32),
            )?,
            get_var: decl(
                &mut module,
                "QJS_JitGetVar",
                &[ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            get_var_undef: decl(
                &mut module,
                "QJS_JitGetVarUndef",
                &[ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            get_var_cached: decl(
                &mut module,
                "QJS_JitGetVarCached",
                &[ptr_ty, types::I32, ptr_ty, ptr_ty, types::I32],
                Some(types::I32),
            )?,
            put_var: decl(
                &mut module,
                "QJS_JitPutVar",
                &[ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            get_field: decl(
                &mut module,
                "QJS_JitGetField",
                &[ptr_ty, ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            get_field_cached: decl(
                &mut module,
                "QJS_JitGetFieldCached",
                &[ptr_ty, ptr_ty, types::I32, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            put_field: decl(
                &mut module,
                "QJS_JitPutField",
                &[ptr_ty, ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            put_field_cached: decl(
                &mut module,
                "QJS_JitPutFieldCached",
                &[ptr_ty, ptr_ty, types::I32, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            get_array_el: decl(
                &mut module,
                "QJS_JitGetArrayEl",
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            put_array_el: decl(
                &mut module,
                "QJS_JitPutArrayEl",
                &[ptr_ty, ptr_ty, ptr_ty, ptr_ty],
                Some(types::I32),
            )?,
            get_closure_var: decl(
                &mut module,
                "QJS_JitGetClosureVar",
                &[ptr_ty, ptr_ty, types::I32, ptr_ty],
                Some(types::I32),
            )?,
            throw_uninitialized: decl(
                &mut module,
                "QJS_JitThrowUninitialized",
                &[ptr_ty, types::I32],
                None,
            )?,
            on_exception: decl(&mut module, "QJS_JitOnException", &[ptr_ty], None)?,
        };

        let rc_off = unsafe { sys::QJS_JitRefCountOffset() };

        Ok(Self {
            module: ManuallyDrop::new(module),
            fb_ctx: FunctionBuilderContext::new(),
            helpers,
            ptr_ty,
            stack_limit_ptr,
            layout,
            rc_off,
            broken: false,
        })
    }

    pub fn compile(
        &mut self,
        decoded: &DecodedFunction,
        info: &sys::QJSJitBytecodeInfo,
        caches: *mut sys::QJSJitPropCache,
        self_calls: &HashSet<usize>,
    ) -> Result<Compiled, String> {
        if self.broken {
            return Err("cranelift module unavailable after previous compilation error".into());
        }
        let ptr_ty = self.ptr_ty;
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(ptr_ty)); // ctx
        sig.params.push(AbiParam::new(ptr_ty)); // func_obj
        sig.params.push(AbiParam::new(ptr_ty)); // this_obj
        sig.params.push(AbiParam::new(types::I32)); // argc
        sig.params.push(AbiParam::new(ptr_ty)); // argv
        sig.params.push(AbiParam::new(ptr_ty)); // ret_out
        sig.returns.push(AbiParam::new(types::I32)); // 0 = done, 1 = bailout

        let func_id = self
            .module
            .declare_anonymous_function(&sig)
            .map_err(|e| e.to_string())?;

        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;

        let f_refs = FuncRefs {
            f_self: self.module.declare_func_in_func(func_id, &mut ctx.func),
            f_poll: self
                .module
                .declare_func_in_func(self.helpers.poll_interrupts, &mut ctx.func),
            f_check_stack: self
                .module
                .declare_func_in_func(self.helpers.check_stack, &mut ctx.func),
            f_init_undef: self
                .module
                .declare_func_in_func(self.helpers.init_undefined, &mut ctx.func),
            f_free_slots: self
                .module
                .declare_func_in_func(self.helpers.free_slots, &mut ctx.func),
            f_free: self
                .module
                .declare_func_in_func(self.helpers.free_value, &mut ctx.func),
            f_to_bool: self
                .module
                .declare_func_in_func(self.helpers.to_bool, &mut ctx.func),
            f_box_this: self
                .module
                .declare_func_in_func(self.helpers.box_this, &mut ctx.func),
            f_call: self
                .module
                .declare_func_in_func(self.helpers.call, &mut ctx.func),
            f_bin_slow: self
                .module
                .declare_func_in_func(self.helpers.binary_slow, &mut ctx.func),
            f_free_pair: self
                .module
                .declare_func_in_func(self.helpers.free_pair, &mut ctx.func),
            f_un_slow: self
                .module
                .declare_func_in_func(self.helpers.unary_slow, &mut ctx.func),
            f_post_inc_slow: self
                .module
                .declare_func_in_func(self.helpers.post_inc_slow, &mut ctx.func),
            f_push_atom_value: self
                .module
                .declare_func_in_func(self.helpers.push_atom_value, &mut ctx.func),
            f_push_empty_string: self
                .module
                .declare_func_in_func(self.helpers.push_empty_string, &mut ctx.func),
            f_new_object: self
                .module
                .declare_func_in_func(self.helpers.new_object, &mut ctx.func),
            f_define_field: self
                .module
                .declare_func_in_func(self.helpers.define_field, &mut ctx.func),
            f_define_array_el: self
                .module
                .declare_func_in_func(self.helpers.define_array_el, &mut ctx.func),
            f_append: self
                .module
                .declare_func_in_func(self.helpers.append, &mut ctx.func),
            f_array_from: self
                .module
                .declare_func_in_func(self.helpers.array_from, &mut ctx.func),
            f_throw: self
                .module
                .declare_func_in_func(self.helpers.throw_value, &mut ctx.func),
            f_to_propkey2: self
                .module
                .declare_func_in_func(self.helpers.to_propkey2, &mut ctx.func),
            f_generic_op: self
                .module
                .declare_func_in_func(self.helpers.generic_op, &mut ctx.func),
            f_unwind: self
                .module
                .declare_func_in_func(self.helpers.unwind, &mut ctx.func),
            f_invalid_ret: self
                .module
                .declare_func_in_func(self.helpers.invalid_ret, &mut ctx.func),
            f_bind_frame: self
                .module
                .declare_func_in_func(self.helpers.bind_frame, &mut ctx.func),
            f_close_frame: self
                .module
                .declare_func_in_func(self.helpers.close_frame, &mut ctx.func),
            f_get_var: self
                .module
                .declare_func_in_func(self.helpers.get_var, &mut ctx.func),
            f_get_var_undef: self
                .module
                .declare_func_in_func(self.helpers.get_var_undef, &mut ctx.func),
            f_get_var_cached: self
                .module
                .declare_func_in_func(self.helpers.get_var_cached, &mut ctx.func),
            f_put_var: self
                .module
                .declare_func_in_func(self.helpers.put_var, &mut ctx.func),
            f_get_field: self
                .module
                .declare_func_in_func(self.helpers.get_field, &mut ctx.func),
            f_get_field_cached: self
                .module
                .declare_func_in_func(self.helpers.get_field_cached, &mut ctx.func),
            f_put_field: self
                .module
                .declare_func_in_func(self.helpers.put_field, &mut ctx.func),
            f_put_field_cached: self
                .module
                .declare_func_in_func(self.helpers.put_field_cached, &mut ctx.func),
            f_get_array_el: self
                .module
                .declare_func_in_func(self.helpers.get_array_el, &mut ctx.func),
            f_put_array_el: self
                .module
                .declare_func_in_func(self.helpers.put_array_el, &mut ctx.func),
            f_get_closure: self
                .module
                .declare_func_in_func(self.helpers.get_closure_var, &mut ctx.func),
            f_throw_tdz: self
                .module
                .declare_func_in_func(self.helpers.throw_uninitialized, &mut ctx.func),
            f_on_exc: self
                .module
                .declare_func_in_func(self.helpers.on_exception, &mut ctx.func),
        };

        let cpool_consts: Vec<(u64, i64)> = (0..info.cpool_count.max(0) as u32)
            .map(|idx| {
                let mut u = 0u64;
                let mut tag = 0i64;
                if !info.cpool.is_null() {
                    unsafe { sys::QJS_JitInspectConst(info.cpool, idx, &mut u, &mut tag) };
                }
                (u, tag)
            })
            .collect();

        let fast_ssa_mode = !decoded.binds_frame
            && !decoded.unwinds
            && decoded.gosub_returns.is_empty()
            && !decoded.has_generic_op
            && decoded.var_count <= 64
            && decoded.arg_count <= 32;

        let layout = self.layout;
        let rc_off = self.rc_off;
        let stack_limit_ptr = self.stack_limit_ptr;
        let target_cfg = self.module.target_config();

        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut self.fb_ctx);
            let lower_env = LowerEnv {
                f: f_refs,
                ptr_ty,
                stack_limit_ptr,
                layout,
                rc_off,
                caches,
                lean: false,
            };
            OWNERSHIP_VIOLATION.with(|v| v.set(false));
            if fast_ssa_mode {
                lower_fast_ssa(&mut b, &lower_env, decoded, info, &cpool_consts, self_calls);
            } else {
                lower_frame_mode(&mut b, &lower_env, decoded, info, &cpool_consts, self_calls);
            }
            b.seal_all_blocks();
            b.finalize(target_cfg);
        }
        if OWNERSHIP_VIOLATION.with(|v| v.replace(false)) {
            self.module.clear_context(&mut ctx);
            return Err("a borrowed value reached a consumer that takes ownership".to_owned());
        }

        #[cfg(target_os = "macos")]
        let write_window = crate::memory::WriteWindow::open();
        if let Err(e) = self.module.define_function(func_id, &mut ctx) {
            self.module.clear_context(&mut ctx);
            self.broken = true;
            return Err(format!("cranelift define_function: {e}"));
        }
        let code_len = ctx
            .compiled_code()
            .map_or(0, |code| code.code_buffer().len());
        self.module.clear_context(&mut ctx);
        if let Err(e) = self.module.finalize_definitions() {
            self.broken = true;
            return Err(format!("cranelift finalize_definitions: {e}"));
        }
        #[cfg(target_os = "macos")]
        drop(write_window);

        let code_ptr = self.module.get_finalized_function(func_id);
        let entry: CompiledFn = unsafe { std::mem::transmute(code_ptr) };
        Ok(Compiled {
            entry,
            code_len,
            frame_mode: !fast_ssa_mode,
        })
    }
}

thread_local! {
    static OWNERSHIP_VIOLATION: Cell<bool> = const { Cell::new(false) };
}

/// A borrowed (not dup'd) value may only reach the consumers `can_borrow_at_rel_depth`
/// allows. Handing one to a consumer that takes ownership would store or free a reference
/// the function does not own, so the compile is rejected (the function stays in the
/// interpreter) in release builds too. Debug builds also stop at the faulty lowering.
#[inline]
fn require_owned(owned: bool) {
    debug_assert!(
        owned,
        "a borrowed value reached a consumer that takes ownership"
    );
    if !owned {
        OWNERSHIP_VIOLATION.with(|v| v.set(true));
    }
}

#[allow(clippy::too_many_arguments)]
/// A binary operator: an inline path for two ints (and, for strict equality, values whose tags
/// decide it), and otherwise `QJS_JitBinarySlow`, which takes both operands from their slots and
/// leaves the result in `dst_off`. With `inline_floats`, which a loop asks for, arithmetic and
/// ordering on two numbers is inline too; without it everything else is the runtime's, which
/// keeps the site small.
fn emit_frame_binary_op(
    b: &mut FunctionBuilder,
    (f_bin_slow, f_free_pair): (
        cranelift_codegen::ir::FuncRef,
        cranelift_codegen::ir::FuncRef,
    ),
    ptr_ty: types::Type,
    p_ctx: Value,
    slot: StackSlot,
    lhs_off: i32,
    rhs_off: i32,
    dst_off: i32,
    op: Op,
    inline_floats: bool,
    exc_block: Block,
) {
    let slow_opcode = match op {
        Op::Add => sys::QJSJitOp_QJS_OP_add as i32,
        Op::Sub => sys::QJSJitOp_QJS_OP_sub as i32,
        Op::Mul => sys::QJSJitOp_QJS_OP_mul as i32,
        Op::Div => sys::QJSJitOp_QJS_OP_div as i32,
        Op::Mod => sys::QJSJitOp_QJS_OP_mod as i32,
        Op::Pow => sys::QJSJitOp_QJS_OP_pow as i32,
        Op::Shl => sys::QJSJitOp_QJS_OP_shl as i32,
        Op::Sar => sys::QJSJitOp_QJS_OP_sar as i32,
        Op::Shr => sys::QJSJitOp_QJS_OP_shr as i32,
        Op::And => sys::QJSJitOp_QJS_OP_and as i32,
        Op::Or => sys::QJSJitOp_QJS_OP_or as i32,
        Op::Xor => sys::QJSJitOp_QJS_OP_xor as i32,
        Op::Lt => sys::QJSJitOp_QJS_OP_lt as i32,
        Op::Lte => sys::QJSJitOp_QJS_OP_lte as i32,
        Op::Gt => sys::QJSJitOp_QJS_OP_gt as i32,
        Op::Gte => sys::QJSJitOp_QJS_OP_gte as i32,
        Op::Eq => sys::QJSJitOp_QJS_OP_eq as i32,
        Op::Neq => sys::QJSJitOp_QJS_OP_neq as i32,
        Op::StrictEq => sys::QJSJitOp_QJS_OP_strict_eq as i32,
        Op::StrictNeq => sys::QJSJitOp_QJS_OP_strict_neq as i32,
        Op::In => sys::QJSJitOp_QJS_OP_in as i32,
        _ => unreachable!(),
    };

    let slow_blk = b.create_block();
    let done_blk = b.create_block();
    b.set_cold_block(slow_blk);

    let store_int = |b: &mut FunctionBuilder, v32: Value, tag: i64| {
        let u = b.ins().uextend(types::I64, v32);
        let t = b.ins().iconst(types::I64, tag);
        b.ins().stack_store(types::I64, u, slot, dst_off);
        b.ins().stack_store(types::I64, t, slot, dst_off + 8);
    };

    let has_int_path = !matches!(op, Op::Div | Op::Pow | Op::In);
    if has_int_path {
        let u1 = b.ins().stack_load(types::I64, types::I64, slot, lhs_off);
        let t1 = b
            .ins()
            .stack_load(types::I64, types::I64, slot, lhs_off + 8);
        let u2 = b.ins().stack_load(types::I64, types::I64, slot, rhs_off);
        let t2 = b
            .ins()
            .stack_load(types::I64, types::I64, slot, rhs_off + 8);
        // TAG_INT is 0: both are ints when the tags or to 0.
        let tags = b.ins().bor(t1, t2);
        let both_int = b.ins().icmp_imm_s(IntCC::Equal, tags, TAG_INT);
        let int_blk = b.create_block();
        let other_blk = if matches!(op, Op::StrictEq | Op::StrictNeq) {
            b.create_block()
        } else {
            slow_blk
        };
        b.ins().brif(both_int, int_blk, &[], other_blk, &[]);

        b.switch_to_block(int_blk);
        let a32 = b.ins().ireduce(types::I32, u1);
        let b32 = b.ins().ireduce(types::I32, u2);
        match op {
            Op::Add | Op::Sub => {
                let a64 = b.ins().sextend(types::I64, a32);
                let b64 = b.ins().sextend(types::I64, b32);
                let r64 = if matches!(op, Op::Add) {
                    b.ins().iadd(a64, b64)
                } else {
                    b.ins().isub(a64, b64)
                };
                let r32 = b.ins().ireduce(types::I32, r64);
                let back = b.ins().sextend(types::I64, r32);
                let fits = b.ins().icmp(IntCC::Equal, r64, back);
                let ok_blk = b.create_block();
                b.ins().brif(fits, ok_blk, &[], slow_blk, &[]);
                b.switch_to_block(ok_blk);
                store_int(b, r32, TAG_INT);
            }
            Op::Mul => {
                // A product that fits an int; a zero one may have to be -0, which the helper
                // decides.
                let a64 = b.ins().sextend(types::I64, a32);
                let b64 = b.ins().sextend(types::I64, b32);
                let r64 = b.ins().imul(a64, b64);
                let r32 = b.ins().ireduce(types::I32, r64);
                let back = b.ins().sextend(types::I64, r32);
                let fits = b.ins().icmp(IntCC::Equal, r64, back);
                let nonzero = b.ins().icmp_imm_s(IntCC::NotEqual, r64, 0);
                let ok = b.ins().band(fits, nonzero);
                let ok_blk = b.create_block();
                b.ins().brif(ok, ok_blk, &[], slow_blk, &[]);
                b.switch_to_block(ok_blk);
                store_int(b, r32, TAG_INT);
            }
            Op::Mod => {
                // b > 0 && a >= 0 avoids -0 and INT32_MIN % -1.
                let b_pos = b.ins().icmp_imm_s(IntCC::SignedGreaterThan, b32, 0);
                let a_nonneg = b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, a32, 0);
                let safe = b.ins().band(b_pos, a_nonneg);
                let ok_blk = b.create_block();
                b.ins().brif(safe, ok_blk, &[], slow_blk, &[]);
                b.switch_to_block(ok_blk);
                let rem = b.ins().srem(a32, b32);
                store_int(b, rem, TAG_INT);
            }
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar | Op::Shr => {
                let r = match op {
                    Op::And => b.ins().band(a32, b32),
                    Op::Or => b.ins().bor(a32, b32),
                    Op::Xor => b.ins().bxor(a32, b32),
                    _ => {
                        let sh = b.ins().band_imm_s(b32, 31);
                        match op {
                            Op::Shl => b.ins().ishl(a32, sh),
                            Op::Sar => b.ins().sshr(a32, sh),
                            _ => b.ins().ushr(a32, sh),
                        }
                    }
                };
                if matches!(op, Op::Shr) {
                    // A result past i32 is a float: the runtime makes it.
                    let neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                    let ok_blk = b.create_block();
                    b.ins().brif(neg, slow_blk, &[], ok_blk, &[]);
                    b.switch_to_block(ok_blk);
                }
                store_int(b, r, TAG_INT);
            }
            _ => {
                let cc = match op {
                    Op::Lt => IntCC::SignedLessThan,
                    Op::Lte => IntCC::SignedLessThanOrEqual,
                    Op::Gt => IntCC::SignedGreaterThan,
                    Op::Gte => IntCC::SignedGreaterThanOrEqual,
                    Op::Eq | Op::StrictEq => IntCC::Equal,
                    _ => IntCC::NotEqual,
                };
                let r = b.ins().icmp(cc, a32, b32);
                store_int(b, r, TAG_BOOL);
            }
        }
        b.ins().jump(done_blk, &[]);

        if matches!(op, Op::StrictEq | Op::StrictNeq) {
            // The same tag and bits are strictly equal unless a float (NaN), and two values of
            // different tags among object, symbol, bool, null and undefined are not. Anything
            // else (strings by content, numbers across int and float, BigInts) is the runtime's.
            b.switch_to_block(other_blk);
            let same_tag = b.ins().icmp(IntCC::Equal, t1, t2);
            let same_bits = b.ins().icmp(IntCC::Equal, u1, u2);
            let not_float = b.ins().icmp_imm_s(IntCC::NotEqual, t1, TAG_FLOAT64);
            let same = b.ins().band(same_tag, same_bits);
            let same = b.ins().band(same, not_float);
            let simple = |b: &mut FunctionBuilder, t: Value| {
                let is_obj = b.ins().icmp_imm_s(IntCC::Equal, t, TAG_OBJECT);
                let is_sym = b.ins().icmp_imm_s(IntCC::Equal, t, TAG_SYMBOL);
                let off = b.ins().iadd_imm_s(t, -TAG_BOOL);
                let prim = b.ins().icmp_imm_s(
                    IntCC::UnsignedLessThanOrEqual,
                    off,
                    TAG_UNDEFINED - TAG_BOOL,
                );
                let a = b.ins().bor(is_obj, is_sym);
                b.ins().bor(a, prim)
            };
            let s1 = simple(b, t1);
            let s2 = simple(b, t2);
            let both_simple = b.ins().band(s1, s2);
            let known = b.ins().bor(same, both_simple);
            let known_blk = b.create_block();
            b.ins().brif(known, known_blk, &[], slow_blk, &[]);
            b.switch_to_block(known_blk);
            let res = if matches!(op, Op::StrictNeq) {
                b.ins().bxor_imm_s(same, 1)
            } else {
                same
            };
            // Operands holding references are released before the result replaces them.
            let tags = b.ins().bor(t1, t2);
            let any_ref = b.ins().icmp_imm_s(IntCC::SignedLessThan, tags, 0);
            let free_blk = b.create_block();
            let store_blk = b.create_block();
            b.set_cold_block(free_blk);
            b.ins().brif(any_ref, free_blk, &[], store_blk, &[]);
            b.switch_to_block(free_blk);
            let lhs_ptr = b.ins().stack_addr(ptr_ty, slot, lhs_off);
            let rhs_ptr = b.ins().stack_addr(ptr_ty, slot, rhs_off);
            b.ins().call(f_free_pair, &[p_ctx, lhs_ptr, rhs_ptr]);
            b.ins().jump(store_blk, &[]);
            b.switch_to_block(store_blk);
            store_int(b, res, TAG_BOOL);
            b.ins().jump(done_blk, &[]);
        }
    } else {
        b.ins().jump(slow_blk, &[]);
    }

    b.switch_to_block(slow_blk);
    if inline_floats
        && matches!(
            op,
            Op::Add | Op::Sub | Op::Mul | Op::Lt | Op::Lte | Op::Gt | Op::Gte
        )
    {
        // Two numbers that are not two ints (or two ints whose sum left the int range, which a
        // double holds exactly): the float result, tagged as the helper would tag it. Two ints
        // multiplied stay the helper's, which keeps an int product an int.
        let u1 = b.ins().stack_load(types::I64, types::I64, slot, lhs_off);
        let t1 = b
            .ins()
            .stack_load(types::I64, types::I64, slot, lhs_off + 8);
        let u2 = b.ins().stack_load(types::I64, types::I64, slot, rhs_off);
        let t2 = b
            .ins()
            .stack_load(types::I64, types::I64, slot, rhs_off + 8);
        let int1 = b.ins().icmp_imm_s(IntCC::Equal, t1, TAG_INT);
        let int2 = b.ins().icmp_imm_s(IntCC::Equal, t2, TAG_INT);
        let flt1 = b.ins().icmp_imm_s(IntCC::Equal, t1, TAG_FLOAT64);
        let flt2 = b.ins().icmp_imm_s(IntCC::Equal, t2, TAG_FLOAT64);
        let num1 = b.ins().bor(int1, flt1);
        let num2 = b.ins().bor(int2, flt2);
        let mut numbers = b.ins().band(num1, num2);
        if matches!(op, Op::Mul) {
            let a_float = b.ins().bor(flt1, flt2);
            numbers = b.ins().band(numbers, a_float);
        }
        let float_blk = b.create_block();
        let helper_blk = b.create_block();
        b.set_cold_block(helper_blk);
        b.ins().brif(numbers, float_blk, &[], helper_blk, &[]);

        b.switch_to_block(float_blk);
        let to_f64 = |b: &mut FunctionBuilder, u: Value, is_int: Value| {
            let i32_v = b.ins().ireduce(types::I32, u);
            let from_int = b.ins().fcvt_from_sint(types::F64, i32_v);
            let from_bits = b.ins().bitcast(types::F64, MemFlagsData::new(), u);
            b.ins().select(is_int, from_int, from_bits)
        };
        let d1 = to_f64(b, u1, int1);
        let d2 = to_f64(b, u2, int2);
        let compare = match op {
            Op::Lt => Some(FloatCC::LessThan),
            Op::Lte => Some(FloatCC::LessThanOrEqual),
            Op::Gt => Some(FloatCC::GreaterThan),
            Op::Gte => Some(FloatCC::GreaterThanOrEqual),
            _ => None,
        };
        if let Some(cc) = compare {
            let r = b.ins().fcmp(cc, d1, d2);
            let r32 = b.ins().uextend(types::I32, r);
            store_int(b, r32, TAG_BOOL);
        } else {
            let r = match op {
                Op::Add => b.ins().fadd(d1, d2),
                Op::Sub => b.ins().fsub(d1, d2),
                _ => b.ins().fmul(d1, d2),
            };
            let bits = b.ins().bitcast(types::I64, MemFlagsData::new(), r);
            let tag = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().stack_store(types::I64, bits, slot, dst_off);
            b.ins().stack_store(types::I64, tag, slot, dst_off + 8);
        }
        b.ins().jump(done_blk, &[]);

        b.switch_to_block(helper_blk);
    }
    let lhs_ptr = b.ins().stack_addr(ptr_ty, slot, lhs_off);
    let rhs_ptr = b.ins().stack_addr(ptr_ty, slot, rhs_off);
    let dst_ptr = b.ins().stack_addr(ptr_ty, slot, dst_off);
    let op_v = b.ins().iconst(types::I32, slow_opcode as i64);
    let c = b
        .ins()
        .call(f_bin_slow, &[p_ctx, op_v, lhs_ptr, rhs_ptr, dst_ptr]);
    let err = b.inst_results(c)[0];
    b.ins().brif(err, exc_block, &[], done_blk, &[]);

    b.switch_to_block(done_blk);
}

/// Truthiness of a frame slot's value, which is consumed: inline for ints, bools, null and
/// undefined, otherwise through `QJS_JitToBool`, which releases it.
fn emit_frame_to_bool(
    b: &mut FunctionBuilder,
    f_to_bool: cranelift_codegen::ir::FuncRef,
    ptr_ty: types::Type,
    p_ctx: Value,
    slot: StackSlot,
    off: i32,
    exc_block: Block,
) -> Value {
    let u = b.ins().stack_load(types::I64, types::I64, slot, off);
    let tag = b.ins().stack_load(types::I64, types::I64, slot, off + 8);
    // As QuickJS: a tag up to undefined has its truthiness in the low 32 bits.
    let is_fast = b
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, tag, TAG_UNDEFINED);
    let fast_blk = b.create_block();
    let slow_blk = b.create_block();
    let merge_blk = b.create_block();
    b.set_cold_block(slow_blk);
    b.append_block_param(merge_blk, types::I32);
    b.ins().brif(is_fast, fast_blk, &[], slow_blk, &[]);

    b.switch_to_block(fast_blk);
    let u32_val = b.ins().ireduce(types::I32, u);
    let nz = b.ins().icmp_imm_s(IntCC::NotEqual, u32_val, 0);
    let fast_res = b.ins().uextend(types::I32, nz);
    b.ins().jump(merge_blk, &[fast_res.into()]);

    b.switch_to_block(slow_blk);
    let addr = b.ins().stack_addr(ptr_ty, slot, off);
    let c = b.ins().call(f_to_bool, &[p_ctx, addr]);
    let slow_res = b.inst_results(c)[0];
    let is_err = b.ins().icmp_imm_s(IntCC::SignedLessThan, slow_res, 0);
    b.ins()
        .brif(is_err, exc_block, &[], merge_blk, &[slow_res.into()]);

    b.switch_to_block(merge_blk);
    b.block_params(merge_blk)[0]
}

/// For each instruction, whether it is in a loop: a backward jump encloses it, or the function
/// calls itself, which makes all of it one. Code in a loop gets the inline fast paths (caches,
/// float arithmetic); code that runs once per call gets the small sequences that leave the
/// rest to a helper, which is most of what a UI compiles.
fn loop_membership(decoded: &DecodedFunction, self_calls: &HashSet<usize>) -> Vec<bool> {
    if !self_calls.is_empty() {
        return vec![true; decoded.insns.len()];
    }
    let loops: Vec<(usize, usize)> = decoded
        .insns
        .iter()
        .filter_map(|insn| match insn.op {
            Op::Goto(target) | Op::IfFalse(target) | Op::IfTrue(target) if target <= insn.pc => {
                Some((target, insn.pc))
            }
            _ => None,
        })
        .collect();
    decoded
        .insns
        .iter()
        .map(|insn| {
            loops
                .iter()
                .any(|&(head, tail)| head <= insn.pc && insn.pc <= tail)
        })
        .collect()
}

/// The plain calls (by position) whose callee can be the running function, which get the
/// inline path that calls the compiled entry directly. A function reaches itself by name:
/// `names_self` says whether the instruction that pushed the callee reads a global, a closure
/// variable or a local of that name. The callee is looked for behind the argument pushes in
/// straight-line code only; a call found to be anything else goes through `QJS_JitCall`,
/// which is always right, so a miss costs the shortcut and nothing more.
pub(crate) fn self_call_sites(
    decoded: &DecodedFunction,
    names_self: impl Fn(&Op) -> bool,
) -> HashSet<usize> {
    let mut sites = HashSet::new();
    for (at, insn) in decoded.insns.iter().enumerate() {
        let (Op::Call(argc) | Op::TailCall(argc)) = insn.op else {
            continue;
        };
        // Values still above the callee as the walk goes back.
        let mut above = argc as u32;
        let mut k = at;
        while k > 0 && !decoded.block_starts.contains(&decoded.insns[k].pc) {
            k -= 1;
            let prev = &decoded.insns[k];
            let (pops, pushes) = prev.op.stack_effect();
            if above < pushes {
                if pushes == 1 && names_self(&prev.op) {
                    sites.insert(insn.pc);
                }
                break;
            }
            above = above - pushes + pops;
        }
    }
    sites
}

#[derive(Clone, Copy)]
struct LowerEnv {
    f: FuncRefs,
    ptr_ty: types::Type,
    stack_limit_ptr: usize,
    layout: sys::QJSJitLayout,
    rc_off: i32,
    caches: *mut sys::QJSJitPropCache,
    /// Outside loops: property and global reads call their cache helper, with no inline cache.
    lean: bool,
}

#[derive(Clone, Copy)]
struct SelfCallCtx {
    /// The inline frame a call to the function itself pushes; `None` when no call can be one.
    jf_slot: Option<StackSlot>,
    jf_init_var: Option<Variable>,
    undef_this_slot: StackSlot,
    undef_this_off: i32,
    cur_pc_addr: i64,
    is_strict: bool,
}

/// Lowers pure register-SSA mode (`fast_ssa_mode`):
/// - Read-only arguments are borrowed zero-copy from `p_argv` into SSA values.
/// - Local variables and loop backedge poll counter live in Cranelift SSA `Variable`s.
/// - Intra-block borrowed receivers/operands eliminate redundant `rc++`/`rc--` pairs.
/// - The operand stack lives in SSA `StackVal`s with static `KnownTag` inference across CFG joins.
/// - Zero `eval_stack` zero-initialization in prologue and zero `eval_stack` scan in epilogue.
fn lower_fast_ssa(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    decoded: &DecodedFunction,
    info: &sys::QJSJitBytecodeInfo,
    cpool_consts: &[(u64, i64)],
    self_calls: &HashSet<usize>,
) {
    let ptr_ty = env.ptr_ty;
    let ssa_types = analyze_known_tags(decoded, cpool_consts);
    let mut next_cache = 0usize;

    let entry_block = b.create_block();
    b.append_block_params_for_function_params(entry_block);
    b.switch_to_block(entry_block);

    let p_ctx = b.block_params(entry_block)[0];
    let p_func_obj = b.block_params(entry_block)[1];
    let p_this_obj = b.block_params(entry_block)[2];
    let p_argc = b.block_params(entry_block)[3];
    let p_argv = b.block_params(entry_block)[4];
    let p_ret_out = b.block_params(entry_block)[5];

    let arg_count = decoded.arg_count as u32;
    let var_count = decoded.var_count as u32;

    let mut max_call_slots = 0u32;
    let mut has_plain_call = false;
    let mut has_backedge = false;
    for insn in &decoded.insns {
        match insn.op {
            Op::Call(argc) | Op::TailCall(argc) => {
                has_plain_call = true;
                max_call_slots = max_call_slots.max(1 + argc as u32);
            }
            Op::CallMethod(argc) | Op::TailCallMethod(argc) => {
                max_call_slots = max_call_slots.max(2 + argc as u32);
            }
            Op::ArrayFrom(n) => {
                max_call_slots = max_call_slots.max(n as u32);
            }
            Op::Goto(t) | Op::IfFalse(t) | Op::IfTrue(t) if t <= insn.pc => {
                has_backedge = true;
            }
            _ => {}
        }
    }

    // Scratch layout:
    //   [0]: free_scratch (16B, exclusive to cold `QJS_JitFreeLast`)
    //   [1..4]: scratch0, scratch1, scratch2 (48B, C helper marshaling)
    //   [4]: undef_this (16B, lazily initialized if `has_plain_call`)
    //   [5..5 + max_call_slots]: contiguous call / array_from buffer
    let base_scratch_slots = if has_plain_call { 5u32 } else { 4u32 };
    let total_scratch_slots = (base_scratch_slots + max_call_slots).max(4);
    let scratch_bytes = total_scratch_slots * JSVAL_SIZE;
    let scratch_slot = b.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        scratch_bytes,
        3,
    ));
    let free_scratch_off = 0i32;
    let scratch0_off = JSVAL_SIZE as i32;
    let scratch1_off = (2 * JSVAL_SIZE) as i32;
    let undef_this_off = (4 * JSVAL_SIZE) as i32;
    let call_base_off = (base_scratch_slots * JSVAL_SIZE) as i32;

    let jf_slot = if self_calls.is_empty() {
        None
    } else {
        Some(b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            env.layout.jf_size,
            3,
        )))
    };
    let total_frame_bytes = scratch_bytes + jf_slot.map_or(0, |_| env.layout.jf_size);

    emit_prologue_stack_check(b, env, p_ctx, p_ret_out, scratch_slot, total_frame_bytes);

    let self_call_ctx = has_plain_call.then(|| {
        let jf_init_var = b.declare_var(types::I8);
        let z8 = b.ins().iconst(types::I8, 0);
        b.def_var(jf_init_var, z8);
        SelfCallCtx {
            jf_slot,
            jf_init_var: Some(jf_init_var),
            undef_this_slot: scratch_slot,
            undef_this_off,
            cur_pc_addr: unsafe { info.buf.add(1) } as usize as i64,
            is_strict: info.is_strict_mode != 0,
        }
    });

    // Arguments: zero-copy borrowed SSA values when read-only (`!mutates_args`),
    // or owned SSA `Variable`s when `PutArg` / `SetArg` is present.
    let mut borrowed_args: Vec<(Value, Value)> = Vec::new();
    let mut mut_arg_vars: Vec<(Variable, Variable)> = Vec::new();
    if arg_count > 0 {
        if !decoded.mutates_args {
            let fast_args_blk = b.create_block();
            let slow_args_blk = b.create_block();
            let merge_args_blk = b.create_block();
            b.set_cold_block(slow_args_blk);
            for _ in 0..arg_count {
                b.append_block_param(merge_args_blk, types::I64);
                b.append_block_param(merge_args_blk, types::I64);
            }
            let has_all =
                b.ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, p_argc, arg_count as i64);
            b.ins()
                .brif(has_all, fast_args_blk, &[], slow_args_blk, &[]);

            b.switch_to_block(fast_args_blk);
            let mut fast_vals = Vec::with_capacity((arg_count * 2) as usize);
            for i in 0..arg_count {
                let off = (i * JSVAL_SIZE) as i32;
                let u = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_argv, off);
                let tag = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_argv, off + 8);
                fast_vals.push(BlockArg::from(u));
                fast_vals.push(BlockArg::from(tag));
            }
            b.ins().jump(merge_args_blk, &fast_vals);

            b.switch_to_block(slow_args_blk);
            let mut slow_vals = Vec::with_capacity((arg_count * 2) as usize);
            for i in 0..arg_count {
                let has_i_blk = b.create_block();
                let no_i_blk = b.create_block();
                let next_i_blk = b.create_block();
                b.append_block_param(next_i_blk, types::I64);
                b.append_block_param(next_i_blk, types::I64);
                let has_i = b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThan, p_argc, i as i64);
                b.ins().brif(has_i, has_i_blk, &[], no_i_blk, &[]);

                b.switch_to_block(has_i_blk);
                let off = (i * JSVAL_SIZE) as i32;
                let u = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_argv, off);
                let tag = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_argv, off + 8);
                b.ins().jump(next_i_blk, &[u.into(), tag.into()]);

                b.switch_to_block(no_i_blk);
                let zu = b.ins().iconst(types::I64, 0);
                let ut = b.ins().iconst(types::I64, TAG_UNDEFINED);
                b.ins().jump(next_i_blk, &[zu.into(), ut.into()]);

                b.switch_to_block(next_i_blk);
                let p = b.block_params(next_i_blk);
                slow_vals.push(BlockArg::from(p[0]));
                slow_vals.push(BlockArg::from(p[1]));
            }
            b.ins().jump(merge_args_blk, &slow_vals);

            b.switch_to_block(merge_args_blk);
            let params = b.block_params(merge_args_blk);
            for i in 0..arg_count as usize {
                borrowed_args.push((params[i * 2], params[i * 2 + 1]));
            }
        } else {
            for i in 0..arg_count {
                let vu = b.declare_var(types::I64);
                let vt = b.declare_var(types::I64);
                let has_i_blk = b.create_block();
                let no_i_blk = b.create_block();
                let next_i_blk = b.create_block();
                let has_i = b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThan, p_argc, i as i64);
                b.ins().brif(has_i, has_i_blk, &[], no_i_blk, &[]);

                b.switch_to_block(has_i_blk);
                let off = (i * JSVAL_SIZE) as i32;
                let u = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_argv, off);
                let tag = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_argv, off + 8);
                emit_val_dup(b, env.rc_off, StackVal::unknown(u, tag));
                b.def_var(vu, u);
                b.def_var(vt, tag);
                b.ins().jump(next_i_blk, &[]);

                b.switch_to_block(no_i_blk);
                let zu = b.ins().iconst(types::I64, 0);
                let ut = b.ins().iconst(types::I64, TAG_UNDEFINED);
                b.def_var(vu, zu);
                b.def_var(vt, ut);
                b.ins().jump(next_i_blk, &[]);

                b.switch_to_block(next_i_blk);
                mut_arg_vars.push((vu, vt));
            }
        }
    }

    let mut loc_vars: Vec<(Variable, Variable)> = Vec::with_capacity(var_count as usize);
    if var_count > 0 {
        let zu = b.ins().iconst(types::I64, 0);
        let ut = b.ins().iconst(types::I64, TAG_UNDEFINED);
        for _ in 0..var_count {
            let vu = b.declare_var(types::I64);
            let vt = b.declare_var(types::I64);
            b.def_var(vu, zu);
            b.def_var(vt, ut);
            loc_vars.push((vu, vt));
        }
    }

    let poll_var = if has_backedge {
        let pv = b.declare_var(types::I64);
        let z = b.ins().iconst(types::I64, 0);
        b.def_var(pv, z);
        Some(pv)
    } else {
        None
    };

    let ret_block = b.create_block();
    let exc_block = b.create_block();
    b.set_cold_block(exc_block);

    let mut pc_blocks: HashMap<usize, Block> = HashMap::with_capacity(decoded.block_starts.len());
    for &start_pc in &decoded.block_starts {
        let blk = b.create_block();
        let depth = decoded.block_depths.get(&start_pc).copied().unwrap_or(0);
        for _ in 0..depth {
            b.append_block_param(blk, types::I64);
            b.append_block_param(blk, types::I64);
        }
        pc_blocks.insert(start_pc, blk);
    }

    let is_block_leader: Vec<bool> = decoded
        .insns
        .iter()
        .map(|insn| pc_blocks.contains_key(&insn.pc))
        .collect();
    let borrow_flags: Vec<(bool, bool)> = decoded
        .insns
        .iter()
        .enumerate()
        .map(|(idx, insn)| match insn.op {
            Op::GetLoc(l) | Op::GetLocCheck(l) => (
                can_borrow_at_rel_depth(&decoded.insns, idx + 1, Some(l), 1, &is_block_leader),
                false,
            ),
            Op::GetArg(_) if !decoded.mutates_args => (
                can_borrow_at_rel_depth(&decoded.insns, idx + 1, None, 1, &is_block_leader),
                false,
            ),
            Op::GetLoc0Loc1 => (
                can_borrow_at_rel_depth(&decoded.insns, idx + 1, Some(0), 2, &is_block_leader),
                can_borrow_at_rel_depth(&decoded.insns, idx + 1, Some(1), 1, &is_block_leader),
            ),
            _ => (false, false),
        })
        .collect();

    b.ins().jump(pc_blocks[&0], &[]);

    let mut vstack: Vec<StackVal> = Vec::with_capacity(decoded.stack_size as usize);
    let mut terminated = true;

    let in_loop = loop_membership(decoded, self_calls);
    let lean_env = LowerEnv { lean: true, ..*env };
    let fat_env = env;
    for (insn_idx, insn) in decoded.insns.iter().enumerate() {
        let env = if in_loop[insn_idx] {
            fat_env
        } else {
            &lean_env
        };
        if let Some(&blk) = pc_blocks.get(&insn.pc) {
            if !terminated {
                require_owned(vstack.iter().all(|v| !v.borrowed));
                let args = vstack_block_args(&vstack);
                b.ins().jump(blk, &args);
            }
            b.switch_to_block(blk);
            let Some((_, entry_stack)) = ssa_types.state_before[insn_idx].as_ref() else {
                terminated = true;
                continue;
            };
            vstack.clear();
            let params = b.block_params(blk);
            debug_assert_eq!(params.len(), entry_stack.len() * 2);
            for (k, &known) in entry_stack.iter().enumerate() {
                vstack.push(StackVal::with_known(
                    params[k * 2],
                    params[k * 2 + 1],
                    known,
                ));
            }
            terminated = false;
        }
        if terminated {
            continue;
        }

        let (cur_locs, expected_stack) = ssa_types.state_before[insn_idx]
            .as_ref()
            .expect("reachable instruction must have dataflow state");
        debug_assert_eq!(vstack.len(), expected_stack.len());

        match insn.op {
            Op::Nop => {}

            Op::PushI32(v) => {
                let u = b.ins().iconst(types::I64, v as u32 as i64);
                let tag = b.ins().iconst(types::I64, TAG_INT);
                vstack.push(StackVal::with_known(u, tag, KnownTag::Imm(TAG_INT)));
            }
            Op::PushUndefined => {
                let u = b.ins().iconst(types::I64, 0);
                let tag = b.ins().iconst(types::I64, TAG_UNDEFINED);
                vstack.push(StackVal::with_known(u, tag, KnownTag::Imm(TAG_UNDEFINED)));
            }
            Op::PushNull => {
                let u = b.ins().iconst(types::I64, 0);
                let tag = b.ins().iconst(types::I64, TAG_NULL);
                vstack.push(StackVal::with_known(u, tag, KnownTag::Imm(TAG_NULL)));
            }
            Op::PushBool(v) => {
                let u = b.ins().iconst(types::I64, v as i64);
                let tag = b.ins().iconst(types::I64, TAG_BOOL);
                vstack.push(StackVal::with_known(u, tag, KnownTag::Imm(TAG_BOOL)));
            }
            Op::PushThis => {
                let u = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_this_obj, 0);
                let tag = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_this_obj, 8);
                if info.is_strict_mode != 0 {
                    let sv = StackVal::unknown(u, tag);
                    emit_val_dup(b, env.rc_off, sv);
                    vstack.push(sv);
                } else {
                    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT);
                    let obj_blk = b.create_block();
                    let box_blk = b.create_block();
                    let done_blk = b.create_block();
                    b.set_cold_block(box_blk);
                    b.append_block_param(done_blk, types::I64);
                    b.append_block_param(done_blk, types::I64);
                    b.ins().brif(is_obj, obj_blk, &[], box_blk, &[]);

                    b.switch_to_block(obj_blk);
                    emit_rc_inc(b, env.rc_off, u);
                    b.ins().jump(done_blk, &[u.into(), tag.into()]);

                    b.switch_to_block(box_blk);
                    let out_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                    let c = b
                        .ins()
                        .call(env.f.f_box_this, &[p_ctx, p_this_obj, out_ptr]);
                    let err = b.inst_results(c)[0];
                    emit_check_exc_ssa(
                        b,
                        env,
                        p_ctx,
                        scratch_slot,
                        free_scratch_off,
                        err,
                        &[],
                        &vstack,
                        exc_block,
                    );
                    let ru = sload(b, scratch_slot, scratch0_off);
                    let rt = sload(b, scratch_slot, scratch0_off + 8);
                    b.ins().jump(done_blk, &[ru.into(), rt.into()]);

                    b.switch_to_block(done_blk);
                    let p = b.block_params(done_blk);
                    vstack.push(StackVal::unknown(p[0], p[1]));
                }
            }
            Op::PushConst(cidx) => {
                let &(cu, ctag) = &cpool_consts[cidx as usize];
                if ctag >= 0 {
                    let u = b.ins().iconst(types::I64, cu as i64);
                    let tag = b.ins().iconst(types::I64, ctag);
                    vstack.push(StackVal::with_known(u, tag, KnownTag::Imm(ctag)));
                } else {
                    let cptr_addr = unsafe { info.cpool.add(cidx as usize) } as i64;
                    let cptr = b.ins().iconst(ptr_ty, cptr_addr);
                    let u = b.ins().load(types::I64, MemFlagsData::trusted(), cptr, 0);
                    let tag = b.ins().load(types::I64, MemFlagsData::trusted(), cptr, 8);
                    let sv = StackVal::unknown(u, tag);
                    emit_val_dup(b, env.rc_off, sv);
                    vstack.push(sv);
                }
            }

            // Stack manipulation
            Op::Drop => {
                let top = vstack.pop().unwrap();
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, top);
            }
            Op::Nip => {
                let top = vstack.pop().unwrap();
                let below = vstack.pop().unwrap();
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, below);
                vstack.push(top);
            }
            Op::Dup => {
                let top = *vstack.last().unwrap();
                require_owned(!top.borrowed);
                emit_val_dup(b, env.rc_off, top);
                vstack.push(top);
            }
            Op::Dup1 => {
                let b_val = vstack.pop().unwrap();
                let a_val = *vstack.last().unwrap();
                require_owned(!a_val.borrowed && !b_val.borrowed);
                emit_val_dup(b, env.rc_off, a_val);
                vstack.push(a_val);
                vstack.push(b_val);
            }
            Op::Swap => {
                let len = vstack.len();
                vstack.swap(len - 2, len - 1);
            }
            Op::Shuffle(shuffle) => {
                let (window, out) = shuffle.spec();
                let base = vstack.len() - window as usize;
                let values: Vec<StackVal> = vstack.drain(base..).collect();
                for (i, &sv) in values.iter().enumerate() {
                    require_owned(!sv.borrowed);
                    if !out.contains(&(i as u8)) {
                        emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
                    }
                }
                let mut seen = [false; 8];
                for &src in out {
                    let sv = values[src as usize];
                    if std::mem::replace(&mut seen[src as usize], true) {
                        emit_val_dup(b, env.rc_off, sv);
                    }
                    vstack.push(sv);
                }
            }

            // Locals & arguments
            Op::GetLoc(idx) => {
                let (vu, vt) = loc_vars[idx as usize];
                let borrow = borrow_flags[insn_idx].0;
                let sv = StackVal::with_known(b.use_var(vu), b.use_var(vt), cur_locs[idx as usize])
                    .as_borrowed(borrow);
                if !borrow {
                    emit_val_dup(b, env.rc_off, sv);
                }
                vstack.push(sv);
            }
            Op::GetLocCheck(idx) => {
                let (vu, vt) = loc_vars[idx as usize];
                let u = b.use_var(vu);
                let tag = b.use_var(vt);
                let known = cur_locs[idx as usize];
                let borrow = borrow_flags[insn_idx].0;
                if known.is_non_ref() && known != KnownTag::Imm(TAG_UNINITIALIZED) {
                    let sv = StackVal::with_known(u, tag, known);
                    vstack.push(sv);
                } else {
                    let is_uninit = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNINITIALIZED);
                    let tdz_blk = b.create_block();
                    let ok_blk = b.create_block();
                    b.set_cold_block(tdz_blk);
                    b.ins().brif(is_uninit, tdz_blk, &[], ok_blk, &[]);

                    b.switch_to_block(tdz_blk);
                    let idx_val = b.ins().iconst(types::I32, idx as i64);
                    b.ins().call(env.f.f_throw_tdz, &[p_ctx, idx_val]);
                    emit_free_slice_and_jump(
                        b,
                        env,
                        p_ctx,
                        scratch_slot,
                        free_scratch_off,
                        &[],
                        &vstack,
                        exc_block,
                    );

                    b.switch_to_block(ok_blk);
                    let out_known = if known == KnownTag::Imm(TAG_UNINITIALIZED) {
                        KnownTag::Unknown
                    } else {
                        known
                    };
                    let sv = StackVal::with_known(u, tag, out_known).as_borrowed(borrow);
                    if !borrow {
                        emit_val_dup(b, env.rc_off, sv);
                    }
                    vstack.push(sv);
                }
            }
            Op::GetLoc0Loc1 => {
                let (b0, b1) = borrow_flags[insn_idx];
                let (vu0, vt0) = loc_vars[0];
                let sv0 = StackVal::with_known(b.use_var(vu0), b.use_var(vt0), cur_locs[0])
                    .as_borrowed(b0);
                if !b0 {
                    emit_val_dup(b, env.rc_off, sv0);
                }
                vstack.push(sv0);
                let (vu1, vt1) = loc_vars[1];
                let sv1 = StackVal::with_known(b.use_var(vu1), b.use_var(vt1), cur_locs[1])
                    .as_borrowed(b1);
                if !b1 {
                    emit_val_dup(b, env.rc_off, sv1);
                }
                vstack.push(sv1);
            }
            Op::PutLoc(idx) => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let (vu, vt) = loc_vars[idx as usize];
                let old =
                    StackVal::with_known(b.use_var(vu), b.use_var(vt), cur_locs[idx as usize]);
                b.def_var(vu, val.u);
                b.def_var(vt, val.tag);
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, old);
            }
            Op::PutLocCheck(idx) => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let (vu, vt) = loc_vars[idx as usize];
                let old_u = b.use_var(vu);
                let old_tag = b.use_var(vt);
                let old_known = cur_locs[idx as usize];
                if !(old_known.is_non_ref() && old_known != KnownTag::Imm(TAG_UNINITIALIZED)) {
                    let is_uninit = b.ins().icmp_imm_s(IntCC::Equal, old_tag, TAG_UNINITIALIZED);
                    let tdz_blk = b.create_block();
                    let ok_blk = b.create_block();
                    b.set_cold_block(tdz_blk);
                    b.ins().brif(is_uninit, tdz_blk, &[], ok_blk, &[]);

                    b.switch_to_block(tdz_blk);
                    let idx_val = b.ins().iconst(types::I32, idx as i64);
                    b.ins().call(env.f.f_throw_tdz, &[p_ctx, idx_val]);
                    emit_free_slice_and_jump(
                        b,
                        env,
                        p_ctx,
                        scratch_slot,
                        free_scratch_off,
                        &[val],
                        &vstack,
                        exc_block,
                    );

                    b.switch_to_block(ok_blk);
                }
                let old = StackVal::with_known(old_u, old_tag, old_known);
                b.def_var(vu, val.u);
                b.def_var(vt, val.tag);
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, old);
            }
            Op::SetLoc(idx) => {
                let val = *vstack.last().unwrap();
                require_owned(!val.borrowed);
                emit_val_dup(b, env.rc_off, val);
                let (vu, vt) = loc_vars[idx as usize];
                let old =
                    StackVal::with_known(b.use_var(vu), b.use_var(vt), cur_locs[idx as usize]);
                b.def_var(vu, val.u);
                b.def_var(vt, val.tag);
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, old);
            }
            Op::SetLocUninitialized(idx) => {
                let (vu, vt) = loc_vars[idx as usize];
                let old =
                    StackVal::with_known(b.use_var(vu), b.use_var(vt), cur_locs[idx as usize]);
                let z = b.ins().iconst(types::I64, 0);
                let ut = b.ins().iconst(types::I64, TAG_UNINITIALIZED);
                b.def_var(vu, z);
                b.def_var(vt, ut);
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, old);
            }
            Op::GetArg(idx) => {
                let borrow = borrow_flags[insn_idx].0;
                let sv = if !decoded.mutates_args {
                    let (u, tag) = borrowed_args[idx as usize];
                    StackVal::unknown(u, tag).as_borrowed(borrow)
                } else {
                    let (vu, vt) = mut_arg_vars[idx as usize];
                    StackVal::unknown(b.use_var(vu), b.use_var(vt))
                };
                if !borrow {
                    emit_val_dup(b, env.rc_off, sv);
                }
                vstack.push(sv);
            }
            Op::PutArg(idx) => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let (vu, vt) = mut_arg_vars[idx as usize];
                let old = StackVal::unknown(b.use_var(vu), b.use_var(vt));
                b.def_var(vu, val.u);
                b.def_var(vt, val.tag);
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, old);
            }
            Op::SetArg(idx) => {
                let val = *vstack.last().unwrap();
                require_owned(!val.borrowed);
                emit_val_dup(b, env.rc_off, val);
                let (vu, vt) = mut_arg_vars[idx as usize];
                let old = StackVal::unknown(b.use_var(vu), b.use_var(vt));
                b.def_var(vu, val.u);
                b.def_var(vt, val.tag);
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, old);
            }
            // Closure vars
            Op::GetVarRef(idx) => {
                let pv = emit_var_ref_value_ptr(b, ptr_ty, p_func_obj, idx);
                let u = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 0);
                let tag = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 8);
                let is_uninit = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNINITIALIZED);
                let tdz_blk = b.create_block();
                let ok_blk = b.create_block();
                b.set_cold_block(tdz_blk);
                b.ins().brif(is_uninit, tdz_blk, &[], ok_blk, &[]);

                b.switch_to_block(tdz_blk);
                let dst_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let idx_val = b.ins().iconst(types::I32, idx as i64);
                b.ins()
                    .call(env.f.f_get_closure, &[p_ctx, p_func_obj, idx_val, dst_ptr]);
                emit_free_slice_and_jump(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    &[],
                    &vstack,
                    exc_block,
                );

                b.switch_to_block(ok_blk);
                let sv = StackVal::unknown(u, tag);
                emit_val_dup(b, env.rc_off, sv);
                vstack.push(sv);
            }
            Op::PutVarRef(idx) | Op::SetVarRef(idx) => {
                let val = if matches!(insn.op, Op::PutVarRef(_)) {
                    let v = vstack.pop().unwrap();
                    require_owned(!v.borrowed);
                    v
                } else {
                    let top = *vstack.last().unwrap();
                    require_owned(!top.borrowed);
                    emit_val_dup(b, env.rc_off, top);
                    top
                };
                let pv = emit_var_ref_value_ptr(b, ptr_ty, p_func_obj, idx);
                let old_u = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 0);
                let old_tag = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 8);
                b.ins().store(MemFlagsData::trusted(), val.u, pv, 0);
                b.ins().store(MemFlagsData::trusted(), val.tag, pv, 8);
                emit_val_free(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    StackVal::unknown(old_u, old_tag),
                );
            }

            Op::PushAtomValue(atom) => {
                let dst_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = b
                    .ins()
                    .call(env.f.f_push_atom_value, &[p_ctx, atom_v, dst_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[],
                    &vstack,
                    exc_block,
                );
                vstack.push(load_slot_val(
                    b,
                    scratch_slot,
                    scratch0_off,
                    KnownTag::Unknown,
                ));
            }
            Op::PushEmptyString => {
                let dst_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let c = b.ins().call(env.f.f_push_empty_string, &[p_ctx, dst_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[],
                    &vstack,
                    exc_block,
                );
                vstack.push(load_slot_val(
                    b,
                    scratch_slot,
                    scratch0_off,
                    KnownTag::Unknown,
                ));
            }
            Op::NewObject => {
                let dst_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let c = b.ins().call(env.f.f_new_object, &[p_ctx, dst_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[],
                    &vstack,
                    exc_block,
                );
                vstack.push(load_slot_val(
                    b,
                    scratch_slot,
                    scratch0_off,
                    KnownTag::Unknown,
                ));
            }
            Op::DefineField(atom) => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let obj = *vstack.last().unwrap();
                store_slot_val(b, scratch_slot, scratch0_off, obj);
                store_slot_val(b, scratch_slot, scratch1_off, val);
                let obj_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let val_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch1_off);
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = b
                    .ins()
                    .call(env.f.f_define_field, &[p_ctx, obj_ptr, atom_v, val_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[],
                    &vstack,
                    exc_block,
                );
            }
            Op::DefineArrayEl => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let n = vstack.len();
                let arr = vstack[n - 2];
                let idx = vstack[n - 1];
                store_slot_val(b, scratch_slot, scratch0_off, arr);
                store_slot_val(b, scratch_slot, scratch1_off, idx);
                let val_off = scratch0_off + (2 * JSVAL_SIZE) as i32;
                store_slot_val(b, scratch_slot, val_off, val);
                let arr_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let idx_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch1_off);
                let val_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, val_off);
                let c = b
                    .ins()
                    .call(env.f.f_define_array_el, &[p_ctx, arr_ptr, idx_ptr, val_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[val],
                    &vstack,
                    exc_block,
                );
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, val);
            }
            Op::Append => {
                let spread = vstack.pop().unwrap();
                let pos = vstack.pop().unwrap();
                let arr = vstack.pop().unwrap();
                require_owned(!spread.borrowed && !pos.borrowed && !arr.borrowed);
                let sp2_off = scratch0_off + (2 * JSVAL_SIZE) as i32;
                store_slot_val(b, scratch_slot, scratch0_off, arr);
                store_slot_val(b, scratch_slot, scratch1_off, pos);
                store_slot_val(b, scratch_slot, sp2_off, spread);
                let base = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let c = b.ins().call(env.f.f_append, &[p_ctx, base]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[spread, pos, arr],
                    &vstack,
                    exc_block,
                );
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, spread);
                vstack.push(arr);
                vstack.push(load_slot_val(
                    b,
                    scratch_slot,
                    scratch1_off,
                    KnownTag::Imm(TAG_INT),
                ));
            }
            Op::ArrayFrom(n) => {
                let base_idx = vstack.len() - n as usize;
                for (i, &sv) in vstack[base_idx..].iter().enumerate() {
                    require_owned(!sv.borrowed);
                    let off = call_base_off + ((i as u32) * JSVAL_SIZE) as i32;
                    store_slot_val(b, scratch_slot, off, sv);
                }
                vstack.truncate(base_idx);
                let argv = b.ins().stack_addr(ptr_ty, scratch_slot, call_base_off);
                let out_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let argc = b.ins().iconst(types::I32, n as i64);
                let c = b
                    .ins()
                    .call(env.f.f_array_from, &[p_ctx, argc, argv, out_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[],
                    &vstack,
                    exc_block,
                );
                vstack.push(load_slot_val(
                    b,
                    scratch_slot,
                    scratch0_off,
                    KnownTag::Unknown,
                ));
            }
            Op::In => {
                let rhs = vstack.pop().unwrap();
                let lhs = vstack.pop().unwrap();
                let res = emit_val_binary_op(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    lhs,
                    rhs,
                    Op::In,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::Throw => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                store_slot_val(b, scratch_slot, scratch0_off, val);
                let v_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                b.ins().call(env.f.f_throw, &[p_ctx, v_ptr]);
                emit_free_slice_and_jump(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    &[val],
                    &vstack,
                    exc_block,
                );
                terminated = true;
            }
            Op::ToPropKey2 => {
                let key = vstack.pop().unwrap();
                let obj = *vstack.last().unwrap();
                require_owned(!key.borrowed && !obj.borrowed);
                store_slot_val(b, scratch_slot, scratch0_off, obj);
                store_slot_val(b, scratch_slot, scratch1_off, key);
                let out_off = scratch0_off + (2 * JSVAL_SIZE) as i32;
                let obj_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let key_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch1_off);
                let out_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, out_off);
                let c = b
                    .ins()
                    .call(env.f.f_to_propkey2, &[p_ctx, obj_ptr, key_ptr, out_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[key],
                    &vstack,
                    exc_block,
                );
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, key);
                vstack.push(load_slot_val(b, scratch_slot, out_off, KnownTag::Unknown));
            }
            Op::Typeof | Op::ToPropKey | Op::ToObject => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let opcode = match insn.op {
                    Op::Typeof => sys::QJSJitOp_QJS_OP_typeof,
                    Op::ToPropKey => sys::QJSJitOp_QJS_OP_to_propkey,
                    _ => sys::QJSJitOp_QJS_OP_to_object,
                };
                let done_blk = b.create_block();
                b.append_block_param(done_blk, types::I64);
                b.append_block_param(done_blk, types::I64);
                if !matches!(insn.op, Op::Typeof) {
                    let keep = if matches!(insn.op, Op::ToObject) {
                        b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_OBJECT)
                    } else {
                        let is_int = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT);
                        let is_str = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_STRING);
                        let is_sym = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_SYMBOL);
                        let a = b.ins().bor(is_int, is_str);
                        b.ins().bor(a, is_sym)
                    };
                    let convert_blk = b.create_block();
                    b.ins().brif(
                        keep,
                        done_blk,
                        &[val.u.into(), val.tag.into()],
                        convert_blk,
                        &[],
                    );
                    b.switch_to_block(convert_blk);
                }
                store_slot_val(b, scratch_slot, scratch0_off, val);
                let src_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let out_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch1_off);
                let op_v = b.ins().iconst(types::I32, opcode as i64);
                let c = b
                    .ins()
                    .call(env.f.f_un_slow, &[p_ctx, op_v, src_ptr, out_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[val],
                    &vstack,
                    exc_block,
                );
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, val);
                let ru = sload(b, scratch_slot, scratch1_off);
                let rt = sload(b, scratch_slot, scratch1_off + 8);
                b.ins().jump(done_blk, &[ru.into(), rt.into()]);

                b.switch_to_block(done_blk);
                let p = b.block_params(done_blk);
                vstack.push(StackVal::unknown(p[0], p[1]));
            }

            // Globals (with inline Global Variable IC)
            Op::GetVar(atom) | Op::GetVarUndef(atom) => {
                let res = emit_val_get_var_ic(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    atom,
                    matches!(insn.op, Op::GetVar(_)),
                    &mut next_cache,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::PutVar(atom) => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                store_slot_val(b, scratch_slot, scratch0_off, val);
                let src_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = b.ins().call(env.f.f_put_var, &[p_ctx, atom_v, src_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[val],
                    &vstack,
                    exc_block,
                );
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, val);
            }

            // Inline Property Read/Write ICs & Dense/Typed Array Element Fast Paths
            Op::GetField(atom) => {
                let obj = vstack.pop().unwrap();
                let consume_obj = !obj.borrowed;
                let res = emit_val_get_field_ic(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    obj,
                    atom,
                    consume_obj,
                    &mut next_cache,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::GetLength => {
                let obj = vstack.pop().unwrap();
                let consume_obj = !obj.borrowed;
                let atom = unsafe { sys::QJS_JitAtomLength() };
                let res = emit_val_get_field_ic(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    obj,
                    atom,
                    consume_obj,
                    &mut next_cache,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::GetField2(atom) => {
                let obj = *vstack.last().unwrap();
                let res = emit_val_get_field_ic(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    obj,
                    atom,
                    false,
                    &mut next_cache,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::PutField(atom) => {
                let val = vstack.pop().unwrap();
                let obj = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                emit_val_put_field_ic(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    obj,
                    atom,
                    val,
                    &mut next_cache,
                    &vstack,
                    exc_block,
                );
            }
            Op::GetArrayEl => {
                let idx = vstack.pop().unwrap();
                let obj = vstack.pop().unwrap();
                let consume_obj = !obj.borrowed;
                let res = emit_val_get_array_el(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    obj,
                    idx,
                    consume_obj,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::GetArrayEl2 => {
                let idx = vstack.pop().unwrap();
                let obj = *vstack.last().unwrap();
                let res = emit_val_get_array_el(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    obj,
                    idx,
                    false,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::PutArrayEl => {
                let val = vstack.pop().unwrap();
                let idx = vstack.pop().unwrap();
                let obj = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                emit_val_put_array_el(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    obj,
                    idx,
                    val,
                    &vstack,
                    exc_block,
                );
            }

            // In-place local numeric ops
            Op::IncLoc(idx) | Op::DecLoc(idx) => {
                let delta = if matches!(insn.op, Op::IncLoc(_)) {
                    1i64
                } else {
                    -1i64
                };
                let slow_op = if matches!(insn.op, Op::IncLoc(_)) {
                    sys::QJSJitOp_QJS_OP_inc as i32
                } else {
                    sys::QJSJitOp_QJS_OP_dec as i32
                };
                let (vu, vt) = loc_vars[idx as usize];
                let cur =
                    StackVal::with_known(b.use_var(vu), b.use_var(vt), cur_locs[idx as usize]);
                let next = emit_val_inc_dec(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    cur,
                    delta,
                    slow_op,
                    None,
                    &vstack,
                    exc_block,
                );
                b.def_var(vu, next.u);
                b.def_var(vt, next.tag);
            }
            Op::AddLoc(idx) => {
                let rhs = vstack.pop().unwrap();
                require_owned(!rhs.borrowed);
                let (vu, vt) = loc_vars[idx as usize];
                let lhs =
                    StackVal::with_known(b.use_var(vu), b.use_var(vt), cur_locs[idx as usize]);
                if !(lhs.known.is_numeric() && rhs.known.is_numeric()) {
                    let z = b.ins().iconst(types::I64, 0);
                    let ut = b.ins().iconst(types::I64, TAG_UNDEFINED);
                    b.def_var(vu, z);
                    b.def_var(vt, ut);
                }
                let res = emit_val_binary_op(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    lhs,
                    rhs,
                    Op::Add,
                    &vstack,
                    exc_block,
                );
                b.def_var(vu, res.u);
                b.def_var(vt, res.tag);
            }

            // Unary ops
            Op::Neg | Op::Plus | Op::Inc | Op::Dec | Op::Not => {
                let val = vstack.pop().unwrap();
                let res = emit_val_unary_op(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    val,
                    insn.op,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }
            Op::PostInc | Op::PostDec => {
                let val = vstack.pop().unwrap();
                require_owned(!val.borrowed);
                let (old_v, new_v) = emit_val_post_inc_dec(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    val,
                    matches!(insn.op, Op::PostInc),
                    &vstack,
                    exc_block,
                );
                vstack.push(old_v);
                vstack.push(new_v);
            }
            Op::LNot => {
                let val = vstack.pop().unwrap();
                let truthy = emit_val_to_bool(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    val,
                    &vstack,
                    exc_block,
                );
                let is_zero = b.ins().icmp_imm_s(IntCC::Equal, truthy, 0);
                let res_u = b.ins().uextend(types::I64, is_zero);
                let tag_bool = b.ins().iconst(types::I64, TAG_BOOL);
                vstack.push(StackVal::with_known(
                    res_u,
                    tag_bool,
                    KnownTag::Imm(TAG_BOOL),
                ));
            }
            Op::IsUndefined | Op::IsNull | Op::IsUndefinedOrNull => {
                let val = vstack.pop().unwrap();
                emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, val);
                let cond = match insn.op {
                    Op::IsUndefined => b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_UNDEFINED),
                    Op::IsNull => b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_NULL),
                    _ => {
                        let u = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_UNDEFINED);
                        let n = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_NULL);
                        b.ins().bor(u, n)
                    }
                };
                let res_u = b.ins().uextend(types::I64, cond);
                let tag_bool = b.ins().iconst(types::I64, TAG_BOOL);
                vstack.push(StackVal::with_known(
                    res_u,
                    tag_bool,
                    KnownTag::Imm(TAG_BOOL),
                ));
            }

            // Binary ops
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Shl
            | Op::Sar
            | Op::Shr
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq => {
                let rhs = vstack.pop().unwrap();
                let lhs = vstack.pop().unwrap();
                let res = emit_val_binary_op(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    lhs,
                    rhs,
                    insn.op,
                    &vstack,
                    exc_block,
                );
                vstack.push(res);
            }

            // Control flow
            Op::Goto(target) => {
                require_owned(vstack.iter().all(|v| !v.borrowed));
                if target <= insn.pc {
                    emit_backedge_poll_ssa(
                        b,
                        env,
                        p_ctx,
                        scratch_slot,
                        free_scratch_off,
                        poll_var.unwrap(),
                        &vstack,
                        exc_block,
                    );
                }
                let args = vstack_block_args(&vstack);
                b.ins().jump(pc_blocks[&target], &args);
                terminated = true;
            }
            Op::IfFalse(target) | Op::IfTrue(target) => {
                let val = vstack.pop().unwrap();
                require_owned(vstack.iter().all(|v| !v.borrowed));
                let truthy = emit_val_to_bool(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    val,
                    &vstack,
                    exc_block,
                );
                if target <= insn.pc {
                    emit_backedge_poll_ssa(
                        b,
                        env,
                        p_ctx,
                        scratch_slot,
                        free_scratch_off,
                        poll_var.unwrap(),
                        &vstack,
                        exc_block,
                    );
                }
                let target_blk = pc_blocks[&target];
                let fall_blk = pc_blocks[&insn.next_pc];
                let args = vstack_block_args(&vstack);
                if matches!(insn.op, Op::IfTrue(_)) {
                    b.ins().brif(truthy, target_blk, &args, fall_blk, &args);
                } else {
                    b.ins().brif(truthy, fall_blk, &args, target_blk, &args);
                }
                terminated = true;
            }

            // Calls (with direct native self-recursion fast path)
            Op::Call(argc) | Op::TailCall(argc) => {
                let is_tail = matches!(insn.op, Op::TailCall(_));
                let argc_usize = argc as usize;
                let base_idx = vstack.len() - 1 - argc_usize;
                let popped: Vec<StackVal> = vstack.drain(base_idx..).collect();
                require_owned(popped.iter().all(|v| !v.borrowed));
                let callee_sv = popped[0];
                let arg_svs = &popped[1..];
                for (i, &asv) in arg_svs.iter().enumerate() {
                    let off = call_base_off + (((1 + i) as u32) * JSVAL_SIZE) as i32;
                    store_slot_val(b, scratch_slot, off, asv);
                }
                let res = emit_plain_call_ssa(
                    b,
                    env,
                    p_ctx,
                    p_func_obj,
                    scratch_slot,
                    free_scratch_off,
                    scratch0_off,
                    call_base_off,
                    self_call_ctx.unwrap(),
                    self_calls.contains(&insn.pc),
                    callee_sv,
                    arg_svs,
                    &popped,
                    &vstack,
                    exc_block,
                );
                if is_tail {
                    b.ins().store(MemFlagsData::trusted(), res.u, p_ret_out, 0);
                    b.ins()
                        .store(MemFlagsData::trusted(), res.tag, p_ret_out, 8);
                    for &sv in vstack.iter().rev() {
                        emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
                    }
                    vstack.clear();
                    b.ins().jump(ret_block, &[]);
                    terminated = true;
                } else {
                    vstack.push(res);
                }
            }
            Op::CallMethod(argc) | Op::TailCallMethod(argc) => {
                let is_tail = matches!(insn.op, Op::TailCallMethod(_));
                let count = 2 + argc as u32;
                let base_idx = vstack.len() - count as usize;
                for (i, &sv) in vstack[base_idx..].iter().enumerate() {
                    require_owned(!sv.borrowed);
                    let off = call_base_off + ((i as u32) * JSVAL_SIZE) as i32;
                    store_slot_val(b, scratch_slot, off, sv);
                }
                vstack.truncate(base_idx);

                let this_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, call_base_off);
                let func_ptr =
                    b.ins()
                        .stack_addr(ptr_ty, scratch_slot, call_base_off + JSVAL_SIZE as i32);
                let argv_ptr = b.ins().stack_addr(
                    ptr_ty,
                    scratch_slot,
                    call_base_off + (2 * JSVAL_SIZE) as i32,
                );
                let out_ptr = b.ins().stack_addr(ptr_ty, scratch_slot, scratch0_off);
                let argc_val = b.ins().iconst(types::I32, argc as i64);
                let err = emit_call(
                    b,
                    env.f.f_call,
                    p_ctx,
                    [func_ptr, this_ptr, argv_ptr, out_ptr],
                    argc_val,
                    Some((this_ptr, count)),
                );
                emit_check_exc_ssa(
                    b,
                    env,
                    p_ctx,
                    scratch_slot,
                    free_scratch_off,
                    err,
                    &[],
                    &vstack,
                    exc_block,
                );
                let ru = sload(b, scratch_slot, scratch0_off);
                let rt = sload(b, scratch_slot, scratch0_off + 8);
                if is_tail {
                    b.ins().store(MemFlagsData::trusted(), ru, p_ret_out, 0);
                    b.ins().store(MemFlagsData::trusted(), rt, p_ret_out, 8);
                    for &sv in vstack.iter().rev() {
                        emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
                    }
                    vstack.clear();
                    b.ins().jump(ret_block, &[]);
                    terminated = true;
                } else {
                    vstack.push(StackVal::unknown(ru, rt));
                }
            }

            // Returns
            Op::Return => {
                let ret_v = vstack.pop().unwrap();
                require_owned(!ret_v.borrowed);
                b.ins()
                    .store(MemFlagsData::trusted(), ret_v.u, p_ret_out, 0);
                b.ins()
                    .store(MemFlagsData::trusted(), ret_v.tag, p_ret_out, 8);
                for &sv in vstack.iter().rev() {
                    emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
                }
                vstack.clear();
                b.ins().jump(ret_block, &[]);
                terminated = true;
            }
            Op::ReturnUndef => {
                store_raw_ptr(b, p_ret_out, 0, TAG_UNDEFINED);
                for &sv in vstack.iter().rev() {
                    emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
                }
                vstack.clear();
                b.ins().jump(ret_block, &[]);
                terminated = true;
            }

            Op::Generic { .. } | Op::Catch(_) | Op::Gosub(_) | Op::Ret | Op::NipCatch(_) => {
                unreachable!("non-SSA opcode routed to lower_fast_ssa");
            }
        }
    }

    if !terminated {
        store_raw_ptr(b, p_ret_out, 0, TAG_UNDEFINED);
        for &sv in vstack.iter().rev() {
            emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
        }
        b.ins().jump(ret_block, &[]);
    }

    b.switch_to_block(ret_block);
    for &(vu, vt) in &mut_arg_vars {
        let sv = StackVal::unknown(b.use_var(vu), b.use_var(vt));
        emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
    }
    for (i, &(vu, vt)) in loc_vars.iter().enumerate() {
        if !ssa_types.loc_always_non_ref[i] {
            let sv = StackVal::unknown(b.use_var(vu), b.use_var(vt));
            emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
        }
    }
    let zero = b.ins().iconst(types::I32, 0);
    b.ins().return_(&[zero]);

    b.switch_to_block(exc_block);
    for &(vu, vt) in &mut_arg_vars {
        let sv = StackVal::unknown(b.use_var(vu), b.use_var(vt));
        emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
    }
    for (i, &(vu, vt)) in loc_vars.iter().enumerate() {
        if !ssa_types.loc_always_non_ref[i] {
            let sv = StackVal::unknown(b.use_var(vu), b.use_var(vt));
            emit_val_free(b, env, p_ctx, scratch_slot, free_scratch_off, sv);
        }
    }
    store_raw_ptr(b, p_ret_out, 0, TAG_EXCEPTION);
    let zero = b.ins().iconst(types::I32, 0);
    b.ins().return_(&[zero]);
}

/// Lowers frame-backed mode (`lower_frame_mode`) for functions that capture
/// locals via closures (`binds_frame`), use `try`/`catch`/`finally` (`unwinds` / `gosub`),
/// or execute generic opcodes (`QJS_JitOp`), while sharing the full inline IC,
/// TypedArray/dense-array, float64/int32 numeric, and direct self-recursion fast paths.
fn lower_frame_mode(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    decoded: &DecodedFunction,
    info: &sys::QJSJitBytecodeInfo,
    cpool_consts: &[(u64, i64)],
    self_calls: &HashSet<usize>,
) {
    let ptr_ty = env.ptr_ty;
    let mut next_cache = 0usize;

    let entry_block = b.create_block();
    b.append_block_params_for_function_params(entry_block);
    b.switch_to_block(entry_block);

    let p_ctx = b.block_params(entry_block)[0];
    let p_func_obj = b.block_params(entry_block)[1];
    let p_this_obj = b.block_params(entry_block)[2];
    let p_argc = b.block_params(entry_block)[3];
    let p_argv = b.block_params(entry_block)[4];
    let p_ret_out = b.block_params(entry_block)[5];

    let arg_count = decoded.arg_count as u32;
    let var_count = decoded.var_count as u32;
    let stack_size = decoded.stack_size as u32;

    let has_plain_call = decoded
        .insns
        .iter()
        .any(|insn| matches!(insn.op, Op::Call(_) | Op::TailCall(_)));

    // Frame layout:
    //   [args: arg_count]
    //   [vars: var_count]
    //   [eval_stack: stack_size]
    //   [free_scratch: 1]
    //   [scratch0..2: 3]
    //   [undef_this: 1]
    //   [poll_counter: 1]
    let total_slots = arg_count + var_count + stack_size;
    let frame_slots = (total_slots + 6).max(6);
    let frame_bytes = frame_slots * JSVAL_SIZE;
    let frame_slot = b.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        frame_bytes,
        3,
    ));

    let args_off = 0i32;
    let vars_off = (arg_count * JSVAL_SIZE) as i32;
    let stack_off = ((arg_count + var_count) * JSVAL_SIZE) as i32;
    let free_scratch_off = (total_slots * JSVAL_SIZE) as i32;
    let scratch0_off = ((total_slots + 1) * JSVAL_SIZE) as i32;
    let scratch1_off = ((total_slots + 2) * JSVAL_SIZE) as i32;
    let undef_this_off = ((total_slots + 4) * JSVAL_SIZE) as i32;
    let poll_off = ((total_slots + 5) * JSVAL_SIZE) as i32;

    let jf_slot = if self_calls.is_empty() {
        None
    } else {
        Some(b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            env.layout.jf_size,
            3,
        )))
    };
    let var_refs_bytes = if decoded.binds_frame {
        (decoded.var_ref_count as u32).max(1) * 8
    } else {
        0
    };
    let total_stack_bytes =
        frame_bytes + jf_slot.map_or(0, |_| env.layout.jf_size) + var_refs_bytes;

    emit_prologue_stack_check(b, env, p_ctx, p_ret_out, frame_slot, total_stack_bytes);

    let self_call_ctx = has_plain_call.then(|| {
        store_slot_const(b, frame_slot, undef_this_off, 0, TAG_UNDEFINED);
        SelfCallCtx {
            jf_slot,
            jf_init_var: None,
            undef_this_slot: frame_slot,
            undef_this_off,
            cur_pc_addr: unsafe { info.buf.add(1) } as usize as i64,
            is_strict: info.is_strict_mode != 0,
        }
    });

    for i in 0..arg_count {
        let dst_off = args_off + (i * JSVAL_SIZE) as i32;
        let has_arg_blk = b.create_block();
        let no_arg_blk = b.create_block();
        let next_blk = b.create_block();
        let idx_val = b.ins().iconst(types::I32, i as i64);
        let cmp = b.ins().icmp(IntCC::SignedLessThan, idx_val, p_argc);
        b.ins().brif(cmp, has_arg_blk, &[], no_arg_blk, &[]);

        b.switch_to_block(has_arg_blk);
        let src_off = (i * JSVAL_SIZE) as i32;
        let u = b
            .ins()
            .load(types::I64, MemFlagsData::trusted(), p_argv, src_off);
        let tag = b
            .ins()
            .load(types::I64, MemFlagsData::trusted(), p_argv, src_off + 8);
        sstore(b, u, frame_slot, dst_off);
        sstore(b, tag, frame_slot, dst_off + 8);
        emit_val_dup(b, env.rc_off, StackVal::unknown(u, tag));
        b.ins().jump(next_blk, &[]);

        b.switch_to_block(no_arg_blk);
        store_slot_const(b, frame_slot, dst_off, 0, TAG_UNDEFINED);
        b.ins().jump(next_blk, &[]);

        b.switch_to_block(next_blk);
    }

    let zero64 = b.ins().iconst(types::I64, 0);
    let init_undef_slots = var_count + stack_size;
    if init_undef_slots <= 16 {
        let undef_tag = b.ins().iconst(types::I64, TAG_UNDEFINED);
        for i in 0..init_undef_slots {
            let off = vars_off + (i * JSVAL_SIZE) as i32;
            sstore(b, zero64, frame_slot, off);
            sstore(b, undef_tag, frame_slot, off + 8);
        }
    } else {
        let vars_ptr = b.ins().stack_addr(ptr_ty, frame_slot, vars_off);
        let cnt_val = b.ins().iconst(types::I32, init_undef_slots as i64);
        b.ins().call(env.f.f_init_undef, &[vars_ptr, cnt_val]);
    }
    sstore(b, zero64, frame_slot, poll_off);

    if decoded.binds_frame {
        let var_refs_slot = b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            var_refs_bytes,
            3,
        ));
        let args_ptr = b.ins().stack_addr(ptr_ty, frame_slot, args_off);
        let vars_ptr = b.ins().stack_addr(ptr_ty, frame_slot, vars_off);
        let refs_ptr = b.ins().stack_addr(ptr_ty, var_refs_slot, 0);
        let ref_count = b.ins().iconst(types::I32, decoded.var_ref_count as i64);
        let arg_count_val = b.ins().iconst(types::I32, arg_count as i64);
        b.ins().call(
            env.f.f_bind_frame,
            &[
                p_ctx,
                args_ptr,
                vars_ptr,
                refs_ptr,
                ref_count,
                arg_count_val,
            ],
        );
    }

    let ret_block = b.create_block();
    let exc_block = b.create_block();
    b.set_cold_block(exc_block);

    let mut pc_blocks: HashMap<usize, Block> = HashMap::new();
    for &start_pc in &decoded.block_starts {
        pc_blocks.insert(start_pc, b.create_block());
    }

    b.ins().jump(pc_blocks[&0], &[]);

    let mut terminated = true;
    let in_loop = loop_membership(decoded, self_calls);
    for (insn_idx, insn) in decoded.insns.iter().enumerate() {
        if let Some(&blk) = pc_blocks.get(&insn.pc) {
            if !terminated {
                b.ins().jump(blk, &[]);
            }
            b.switch_to_block(blk);
            terminated = false;
        }
        if terminated {
            continue;
        }

        let sp = insn.stack_before as u32;
        let slot_off = |depth: u32| -> i32 { stack_off + (depth * JSVAL_SIZE) as i32 };
        let loc_off = |idx: u16| -> i32 { vars_off + ((idx as u32) * JSVAL_SIZE) as i32 };
        let arg_off = |idx: u16| -> i32 { args_off + ((idx as u32) * JSVAL_SIZE) as i32 };

        match insn.op {
            Op::Nop => {}

            Op::PushI32(v) => {
                store_slot_const(b, frame_slot, slot_off(sp), v as u32 as i64, TAG_INT);
            }
            Op::PushUndefined => {
                store_slot_const(b, frame_slot, slot_off(sp), 0, TAG_UNDEFINED);
            }
            Op::PushNull => {
                store_slot_const(b, frame_slot, slot_off(sp), 0, TAG_NULL);
            }
            Op::PushBool(v) => {
                store_slot_const(b, frame_slot, slot_off(sp), v as i64, TAG_BOOL);
            }
            Op::PushThis => {
                let dst = slot_off(sp);
                let u = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_this_obj, 0);
                let tag = b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), p_this_obj, 8);
                if info.is_strict_mode != 0 {
                    sstore(b, u, frame_slot, dst);
                    sstore(b, tag, frame_slot, dst + 8);
                    emit_val_dup(b, env.rc_off, StackVal::unknown(u, tag));
                } else {
                    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT);
                    let obj_blk = b.create_block();
                    let box_blk = b.create_block();
                    let done_blk = b.create_block();
                    b.set_cold_block(box_blk);
                    b.ins().brif(is_obj, obj_blk, &[], box_blk, &[]);

                    b.switch_to_block(obj_blk);
                    sstore(b, u, frame_slot, dst);
                    sstore(b, tag, frame_slot, dst + 8);
                    emit_rc_inc(b, env.rc_off, u);
                    b.ins().jump(done_blk, &[]);

                    b.switch_to_block(box_blk);
                    let out_ptr = b.ins().stack_addr(ptr_ty, frame_slot, dst);
                    let c = b
                        .ins()
                        .call(env.f.f_box_this, &[p_ctx, p_this_obj, out_ptr]);
                    let err = b.inst_results(c)[0];
                    emit_check_exc(b, err, exc_block);
                    b.ins().jump(done_blk, &[]);

                    b.switch_to_block(done_blk);
                }
            }
            Op::PushConst(cidx) => {
                let &(cu, ctag) = &cpool_consts[cidx as usize];
                let dst = slot_off(sp);
                if ctag >= 0 {
                    store_slot_const(b, frame_slot, dst, cu as i64, ctag);
                } else {
                    let cptr_addr = unsafe { info.cpool.add(cidx as usize) } as i64;
                    let cptr = b.ins().iconst(ptr_ty, cptr_addr);
                    let u = b.ins().load(types::I64, MemFlagsData::trusted(), cptr, 0);
                    let tag = b.ins().load(types::I64, MemFlagsData::trusted(), cptr, 8);
                    sstore(b, u, frame_slot, dst);
                    sstore(b, tag, frame_slot, dst + 8);
                    emit_val_dup(b, env.rc_off, StackVal::unknown(u, tag));
                }
            }

            Op::Drop => {
                emit_free_and_undef(b, env, p_ctx, frame_slot, slot_off(sp - 1));
            }
            Op::Nip => {
                let s0 = slot_off(sp - 2);
                let s1 = slot_off(sp - 1);
                emit_free_slot(b, env, p_ctx, frame_slot, s0);
                copy_slot(b, frame_slot, s1, s0);
                store_slot_const(b, frame_slot, s1, 0, TAG_UNDEFINED);
            }
            Op::Dup => {
                let s0 = slot_off(sp - 1);
                let dst = slot_off(sp);
                let sv = load_slot_val(b, frame_slot, s0, KnownTag::Unknown);
                store_slot_val(b, frame_slot, dst, sv);
                emit_val_dup(b, env.rc_off, sv);
            }
            Op::Dup1 => {
                let s0 = slot_off(sp - 2);
                let s1 = slot_off(sp - 1);
                let s2 = slot_off(sp);
                copy_slot(b, frame_slot, s1, s2);
                let sv0 = load_slot_val(b, frame_slot, s0, KnownTag::Unknown);
                store_slot_val(b, frame_slot, s1, sv0);
                emit_val_dup(b, env.rc_off, sv0);
            }
            Op::Shuffle(shuffle) => {
                let (window, out) = shuffle.spec();
                let base = sp - window as u32;
                let values: Vec<StackVal> = (0..window as u32)
                    .map(|i| load_slot_val(b, frame_slot, slot_off(base + i), KnownTag::Unknown))
                    .collect();
                for (i, _) in values.iter().enumerate() {
                    if !out.contains(&(i as u8)) {
                        emit_free_slot(b, env, p_ctx, frame_slot, slot_off(base + i as u32));
                    }
                }
                let mut seen = [false; 8];
                for (i, &src) in out.iter().enumerate() {
                    let dst = slot_off(base + i as u32);
                    let sv = values[src as usize];
                    store_slot_val(b, frame_slot, dst, sv);
                    if std::mem::replace(&mut seen[src as usize], true) {
                        emit_val_dup(b, env.rc_off, sv);
                    }
                }
                for i in out.len()..window as usize {
                    store_slot_const(b, frame_slot, slot_off(base + i as u32), 0, TAG_UNDEFINED);
                }
            }
            Op::Swap => {
                let s0 = slot_off(sp - 2);
                let s1 = slot_off(sp - 1);
                copy_slot(b, frame_slot, s0, scratch0_off);
                copy_slot(b, frame_slot, s1, s0);
                copy_slot(b, frame_slot, scratch0_off, s1);
            }

            Op::GetLoc(idx) => {
                let sv = load_slot_val(b, frame_slot, loc_off(idx), KnownTag::Unknown);
                store_slot_val(b, frame_slot, slot_off(sp), sv);
                emit_val_dup(b, env.rc_off, sv);
            }
            Op::GetLocCheck(idx) => {
                let src = loc_off(idx);
                let dst = slot_off(sp);
                let tag = sload(b, frame_slot, src + 8);
                let is_uninit = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNINITIALIZED);
                let tdz_blk = b.create_block();
                let ok_blk = b.create_block();
                b.set_cold_block(tdz_blk);
                b.ins().brif(is_uninit, tdz_blk, &[], ok_blk, &[]);
                b.switch_to_block(tdz_blk);
                let idx_val = b.ins().iconst(types::I32, idx as i64);
                b.ins().call(env.f.f_throw_tdz, &[p_ctx, idx_val]);
                b.ins().jump(exc_block, &[]);
                b.switch_to_block(ok_blk);
                let sv = load_slot_val(b, frame_slot, src, KnownTag::Unknown);
                store_slot_val(b, frame_slot, dst, sv);
                emit_val_dup(b, env.rc_off, sv);
            }
            Op::GetLoc0Loc1 => {
                let sv0 = load_slot_val(b, frame_slot, loc_off(0), KnownTag::Unknown);
                store_slot_val(b, frame_slot, slot_off(sp), sv0);
                emit_val_dup(b, env.rc_off, sv0);
                let sv1 = load_slot_val(b, frame_slot, loc_off(1), KnownTag::Unknown);
                store_slot_val(b, frame_slot, slot_off(sp + 1), sv1);
                emit_val_dup(b, env.rc_off, sv1);
            }
            Op::PutLoc(idx) => {
                let src = slot_off(sp - 1);
                let dst = loc_off(idx);
                emit_free_slot(b, env, p_ctx, frame_slot, dst);
                copy_slot(b, frame_slot, src, dst);
                store_slot_const(b, frame_slot, src, 0, TAG_UNDEFINED);
            }
            Op::PutLocCheck(idx) => {
                let src = slot_off(sp - 1);
                let dst = loc_off(idx);
                let tag = sload(b, frame_slot, dst + 8);
                let is_uninit = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNINITIALIZED);
                let tdz_blk = b.create_block();
                let ok_blk = b.create_block();
                b.set_cold_block(tdz_blk);
                b.ins().brif(is_uninit, tdz_blk, &[], ok_blk, &[]);
                b.switch_to_block(tdz_blk);
                let idx_val = b.ins().iconst(types::I32, idx as i64);
                b.ins().call(env.f.f_throw_tdz, &[p_ctx, idx_val]);
                b.ins().jump(exc_block, &[]);
                b.switch_to_block(ok_blk);
                emit_free_slot(b, env, p_ctx, frame_slot, dst);
                copy_slot(b, frame_slot, src, dst);
                store_slot_const(b, frame_slot, src, 0, TAG_UNDEFINED);
            }
            Op::SetLoc(idx) => {
                let src = slot_off(sp - 1);
                let dst = loc_off(idx);
                let sv = load_slot_val(b, frame_slot, src, KnownTag::Unknown);
                emit_val_dup(b, env.rc_off, sv);
                emit_free_slot(b, env, p_ctx, frame_slot, dst);
                store_slot_val(b, frame_slot, dst, sv);
            }
            Op::SetLocUninitialized(idx) => {
                let dst = loc_off(idx);
                emit_free_slot(b, env, p_ctx, frame_slot, dst);
                store_slot_const(b, frame_slot, dst, 0, TAG_UNINITIALIZED);
            }
            Op::GetArg(idx) => {
                let sv = load_slot_val(b, frame_slot, arg_off(idx), KnownTag::Unknown);
                store_slot_val(b, frame_slot, slot_off(sp), sv);
                emit_val_dup(b, env.rc_off, sv);
            }
            Op::PutArg(idx) => {
                let src = slot_off(sp - 1);
                let dst = arg_off(idx);
                emit_free_slot(b, env, p_ctx, frame_slot, dst);
                copy_slot(b, frame_slot, src, dst);
                store_slot_const(b, frame_slot, src, 0, TAG_UNDEFINED);
            }
            Op::SetArg(idx) => {
                let src = slot_off(sp - 1);
                let dst = arg_off(idx);
                let sv = load_slot_val(b, frame_slot, src, KnownTag::Unknown);
                emit_val_dup(b, env.rc_off, sv);
                emit_free_slot(b, env, p_ctx, frame_slot, dst);
                store_slot_val(b, frame_slot, dst, sv);
            }

            Op::GetVarRef(idx) => {
                let dst = slot_off(sp);
                let pv = emit_var_ref_value_ptr(b, ptr_ty, p_func_obj, idx);
                let u = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 0);
                let tag = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 8);
                let is_uninit = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNINITIALIZED);
                let tdz_blk = b.create_block();
                let ok_blk = b.create_block();
                b.set_cold_block(tdz_blk);
                b.ins().brif(is_uninit, tdz_blk, &[], ok_blk, &[]);
                b.switch_to_block(tdz_blk);
                let dst_ptr = b.ins().stack_addr(ptr_ty, frame_slot, dst);
                let idx_val = b.ins().iconst(types::I32, idx as i64);
                b.ins()
                    .call(env.f.f_get_closure, &[p_ctx, p_func_obj, idx_val, dst_ptr]);
                b.ins().jump(exc_block, &[]);
                b.switch_to_block(ok_blk);
                let sv = StackVal::unknown(u, tag);
                store_slot_val(b, frame_slot, dst, sv);
                emit_val_dup(b, env.rc_off, sv);
            }
            Op::PutVarRef(idx) | Op::SetVarRef(idx) => {
                let src = slot_off(sp - 1);
                let pv = emit_var_ref_value_ptr(b, ptr_ty, p_func_obj, idx);
                let old_u = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 0);
                let old_tag = b.ins().load(types::I64, MemFlagsData::trusted(), pv, 8);
                let sv = load_slot_val(b, frame_slot, src, KnownTag::Unknown);
                b.ins().store(MemFlagsData::trusted(), sv.u, pv, 0);
                b.ins().store(MemFlagsData::trusted(), sv.tag, pv, 8);
                if matches!(insn.op, Op::PutVarRef(_)) {
                    store_slot_const(b, frame_slot, src, 0, TAG_UNDEFINED);
                } else {
                    emit_val_dup(b, env.rc_off, sv);
                }
                emit_val_free(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    StackVal::unknown(old_u, old_tag),
                );
            }

            Op::PushAtomValue(atom) => {
                let dst_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp));
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = b
                    .ins()
                    .call(env.f.f_push_atom_value, &[p_ctx, atom_v, dst_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::PushEmptyString => {
                let dst_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp));
                let c = b.ins().call(env.f.f_push_empty_string, &[p_ctx, dst_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::NewObject => {
                let dst_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp));
                let c = b.ins().call(env.f.f_new_object, &[p_ctx, dst_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::DefineField(atom) => {
                let obj_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 2));
                let val_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 1));
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = b
                    .ins()
                    .call(env.f.f_define_field, &[p_ctx, obj_ptr, atom_v, val_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::DefineArrayEl => {
                let arr_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 3));
                let idx_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 2));
                let val_off = slot_off(sp - 1);
                let val_ptr = b.ins().stack_addr(ptr_ty, frame_slot, val_off);
                let c = b
                    .ins()
                    .call(env.f.f_define_array_el, &[p_ctx, arr_ptr, idx_ptr, val_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
                emit_free_and_undef(b, env, p_ctx, frame_slot, val_off);
            }
            Op::Append => {
                let base = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 3));
                let c = b.ins().call(env.f.f_append, &[p_ctx, base]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
                emit_free_and_undef(b, env, p_ctx, frame_slot, slot_off(sp - 1));
            }
            Op::ArrayFrom(n) => {
                let first = sp - n as u32;
                let argv = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(first));
                let out_ptr = b.ins().stack_addr(ptr_ty, frame_slot, scratch0_off);
                let argc = b.ins().iconst(types::I32, n as i64);
                let c = b
                    .ins()
                    .call(env.f.f_array_from, &[p_ctx, argc, argv, out_ptr]);
                let err = b.inst_results(c)[0];
                for i in 0..n as u32 {
                    store_slot_const(b, frame_slot, slot_off(first + i), 0, TAG_UNDEFINED);
                }
                emit_check_exc(b, err, exc_block);
                copy_slot(b, frame_slot, scratch0_off, slot_off(first));
            }
            Op::In => {
                let s0 = slot_off(sp - 2);
                let s1 = slot_off(sp - 1);
                let lhs = pop_frame_slot(b, frame_slot, s0);
                let rhs = pop_frame_slot(b, frame_slot, s1);
                let res = emit_val_binary_op(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    lhs,
                    rhs,
                    Op::In,
                    &[],
                    exc_block,
                );
                store_slot_val(b, frame_slot, s0, res);
            }
            Op::Throw => {
                let v_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 1));
                b.ins().call(env.f.f_throw, &[p_ctx, v_ptr]);
                b.ins().jump(exc_block, &[]);
                terminated = true;
            }
            Op::Generic {
                opcode,
                a,
                b: operand_b,
                ends,
                ..
            } => {
                let sp_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp));
                let end_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(stack_size));
                let op_v = b.ins().iconst(types::I32, opcode as i64);
                let a_v = b.ins().iconst(types::I32, a as i64);
                let b_v = b.ins().iconst(types::I32, operand_b as i64);
                let c = b.ins().call(
                    env.f.f_generic_op,
                    &[
                        p_ctx, op_v, a_v, b_v, sp_ptr, end_ptr, p_func_obj, p_this_obj, p_argc,
                        p_argv,
                    ],
                );
                let err = b.inst_results(c)[0];
                if ends {
                    b.ins().jump(exc_block, &[]);
                    terminated = true;
                } else {
                    emit_check_exc(b, err, exc_block);
                }
            }
            Op::Catch(target) => {
                store_slot_const(b, frame_slot, slot_off(sp), target as i64, TAG_CATCH_OFFSET);
            }
            Op::Gosub(target) => {
                store_slot_const(b, frame_slot, slot_off(sp), insn.next_pc as i64, TAG_INT);
                b.ins().jump(pc_blocks[&target], &[]);
                terminated = true;
            }
            Op::Ret => {
                let top = slot_off(sp - 1);
                let pos = sload(b, frame_slot, top);
                let tag = sload(b, frame_slot, top + 8);
                store_slot_const(b, frame_slot, top, 0, TAG_UNDEFINED);
                let is_int = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_INT);
                let dispatch = b.create_block();
                let invalid = b.create_block();
                b.set_cold_block(invalid);
                b.ins().brif(is_int, dispatch, &[], invalid, &[]);
                b.switch_to_block(dispatch);
                for &resume in &decoded.gosub_returns {
                    let next = b.create_block();
                    let hit = b.ins().icmp_imm_s(IntCC::Equal, pos, resume as i64);
                    b.ins().brif(hit, pc_blocks[&resume], &[], next, &[]);
                    b.switch_to_block(next);
                }
                b.ins().jump(invalid, &[]);
                b.switch_to_block(invalid);
                b.ins().call(env.f.f_invalid_ret, &[p_ctx]);
                b.ins().jump(exc_block, &[]);
                terminated = true;
            }
            Op::NipCatch(catch_slot) => {
                let value = slot_off(sp - 1);
                let catch_off = slot_off(catch_slot as u32);
                for depth in catch_slot as u32 + 1..sp - 1 {
                    emit_free_and_undef(b, env, p_ctx, frame_slot, slot_off(depth));
                }
                copy_slot(b, frame_slot, value, catch_off);
                if sp - 1 != catch_slot as u32 {
                    store_slot_const(b, frame_slot, value, 0, TAG_UNDEFINED);
                }
            }
            Op::ToPropKey2 => {
                let key_off = slot_off(sp - 1);
                let obj_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 2));
                let key_ptr = b.ins().stack_addr(ptr_ty, frame_slot, key_off);
                let out_ptr = b.ins().stack_addr(ptr_ty, frame_slot, scratch0_off);
                let c = b
                    .ins()
                    .call(env.f.f_to_propkey2, &[p_ctx, obj_ptr, key_ptr, out_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
                emit_free_slot(b, env, p_ctx, frame_slot, key_off);
                copy_slot(b, frame_slot, scratch0_off, key_off);
            }
            Op::Typeof | Op::ToPropKey | Op::ToObject => {
                let opcode = match insn.op {
                    Op::Typeof => sys::QJSJitOp_QJS_OP_typeof,
                    Op::ToPropKey => sys::QJSJitOp_QJS_OP_to_propkey,
                    _ => sys::QJSJitOp_QJS_OP_to_object,
                };
                let s0 = slot_off(sp - 1);
                let done_blk = b.create_block();
                if !matches!(insn.op, Op::Typeof) {
                    let tag = sload(b, frame_slot, s0 + 8);
                    let keep = if matches!(insn.op, Op::ToObject) {
                        b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT)
                    } else {
                        let is_int = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_INT);
                        let is_str = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_STRING);
                        let is_sym = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_SYMBOL);
                        let a = b.ins().bor(is_int, is_str);
                        b.ins().bor(a, is_sym)
                    };
                    let convert_blk = b.create_block();
                    b.ins().brif(keep, done_blk, &[], convert_blk, &[]);
                    b.switch_to_block(convert_blk);
                }
                let src_ptr = b.ins().stack_addr(ptr_ty, frame_slot, s0);
                let out_ptr = b.ins().stack_addr(ptr_ty, frame_slot, scratch0_off);
                let op_v = b.ins().iconst(types::I32, opcode as i64);
                let c = b
                    .ins()
                    .call(env.f.f_un_slow, &[p_ctx, op_v, src_ptr, out_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
                emit_free_slot(b, env, p_ctx, frame_slot, s0);
                copy_slot(b, frame_slot, scratch0_off, s0);
                b.ins().jump(done_blk, &[]);
                b.switch_to_block(done_blk);
            }

            // Frame mode calls the cache helpers on the slots in place. The inline cache
            // expansion the SSA lowering uses is some 150 IR instructions and 20 blocks per
            // property access: worth it in a hot loop, but most of the cost of compiling the
            // call- and property-heavy functions that need a frame, which gain little from it.
            Op::GetVar(atom) | Op::GetVarUndef(atom) => {
                let throw_ref_error = matches!(insn.op, Op::GetVar(_));
                let cache = frame_cache_ptr(b, env, &mut next_cache);
                let dst_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp));
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = match cache {
                    Some(cache) => {
                        let throw_v = b.ins().iconst(types::I32, throw_ref_error as i64);
                        b.ins().call(
                            env.f.f_get_var_cached,
                            &[p_ctx, atom_v, dst_ptr, cache, throw_v],
                        )
                    }
                    None if throw_ref_error => {
                        b.ins().call(env.f.f_get_var, &[p_ctx, atom_v, dst_ptr])
                    }
                    None => b
                        .ins()
                        .call(env.f.f_get_var_undef, &[p_ctx, atom_v, dst_ptr]),
                };
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::PutVar(atom) => {
                let src = slot_off(sp - 1);
                let src_ptr = b.ins().stack_addr(ptr_ty, frame_slot, src);
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = b.ins().call(env.f.f_put_var, &[p_ctx, atom_v, src_ptr]);
                let err = b.inst_results(c)[0];
                emit_free_and_undef(b, env, p_ctx, frame_slot, src);
                emit_check_exc(b, err, exc_block);
            }

            Op::GetField(_) | Op::GetLength | Op::GetField2(_) => {
                // The value replaces the object in its slot, or for get_field2 lands above it.
                let atom = match insn.op {
                    Op::GetField(atom) | Op::GetField2(atom) => atom,
                    _ => unsafe { sys::QJS_JitAtomLength() },
                };
                let cache = frame_cache_ptr(b, env, &mut next_cache);
                let obj_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 1));
                let out_ptr = if matches!(insn.op, Op::GetField2(_)) {
                    b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp))
                } else {
                    obj_ptr
                };
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = match cache {
                    Some(cache) => b.ins().call(
                        env.f.f_get_field_cached,
                        &[p_ctx, obj_ptr, atom_v, out_ptr, cache],
                    ),
                    None => b
                        .ins()
                        .call(env.f.f_get_field, &[p_ctx, obj_ptr, atom_v, out_ptr]),
                };
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::PutField(atom) => {
                let cache = frame_cache_ptr(b, env, &mut next_cache);
                let obj_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 2));
                let val_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 1));
                let atom_v = b.ins().iconst(types::I32, atom as i64);
                let c = match cache {
                    Some(cache) => b.ins().call(
                        env.f.f_put_field_cached,
                        &[p_ctx, obj_ptr, atom_v, val_ptr, cache],
                    ),
                    None => b
                        .ins()
                        .call(env.f.f_put_field, &[p_ctx, obj_ptr, atom_v, val_ptr]),
                };
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::GetArrayEl | Op::GetArrayEl2 => {
                // The element replaces the object, or for get_array_el2 the index above it.
                let obj_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 2));
                let idx_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 1));
                let out_ptr = if matches!(insn.op, Op::GetArrayEl2) {
                    idx_ptr
                } else {
                    obj_ptr
                };
                let c = b
                    .ins()
                    .call(env.f.f_get_array_el, &[p_ctx, obj_ptr, idx_ptr, out_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }
            Op::PutArrayEl => {
                let obj_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 3));
                let idx_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 2));
                let val_ptr = b.ins().stack_addr(ptr_ty, frame_slot, slot_off(sp - 1));
                let c = b
                    .ins()
                    .call(env.f.f_put_array_el, &[p_ctx, obj_ptr, idx_ptr, val_ptr]);
                let err = b.inst_results(c)[0];
                emit_check_exc(b, err, exc_block);
            }

            Op::IncLoc(idx) | Op::DecLoc(idx) => {
                let loff = loc_off(idx);
                let delta = if matches!(insn.op, Op::IncLoc(_)) {
                    1i64
                } else {
                    -1i64
                };
                let slow_op = if matches!(insn.op, Op::IncLoc(_)) {
                    sys::QJSJitOp_QJS_OP_inc as i32
                } else {
                    sys::QJSJitOp_QJS_OP_dec as i32
                };
                let cur = load_slot_val(b, frame_slot, loff, KnownTag::Unknown);
                let next = emit_val_inc_dec(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    cur,
                    delta,
                    slow_op,
                    Some(loff),
                    &[],
                    exc_block,
                );
                store_slot_val(b, frame_slot, loff, next);
            }
            Op::AddLoc(idx) => {
                let s_rhs = slot_off(sp - 1);
                let s_loc = loc_off(idx);
                let lhs = load_slot_val(b, frame_slot, s_loc, KnownTag::Unknown);
                let rhs = pop_frame_slot(b, frame_slot, s_rhs);
                let res = emit_val_binary_op_ext(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    lhs,
                    rhs,
                    Op::Add,
                    Some(s_loc),
                    &[],
                    exc_block,
                );
                store_slot_val(b, frame_slot, s_loc, res);
            }

            Op::Neg | Op::Plus | Op::Inc | Op::Dec | Op::Not => {
                let s0 = slot_off(sp - 1);
                let val = pop_frame_slot(b, frame_slot, s0);
                let res = emit_val_unary_op(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    val,
                    insn.op,
                    &[],
                    exc_block,
                );
                store_slot_val(b, frame_slot, s0, res);
            }
            Op::PostInc | Op::PostDec => {
                let s0 = slot_off(sp - 1);
                let s1 = slot_off(sp);
                let val = pop_frame_slot(b, frame_slot, s0);
                let (old_v, new_v) = emit_val_post_inc_dec(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    scratch0_off,
                    scratch1_off,
                    val,
                    matches!(insn.op, Op::PostInc),
                    &[],
                    exc_block,
                );
                store_slot_val(b, frame_slot, s0, old_v);
                store_slot_val(b, frame_slot, s1, new_v);
            }
            Op::LNot => {
                let s0 = slot_off(sp - 1);
                let val = pop_frame_slot(b, frame_slot, s0);
                let truthy = emit_val_to_bool(
                    b,
                    env,
                    p_ctx,
                    frame_slot,
                    free_scratch_off,
                    scratch0_off,
                    val,
                    &[],
                    exc_block,
                );
                let is_zero = b.ins().icmp_imm_s(IntCC::Equal, truthy, 0);
                let res_u = b.ins().uextend(types::I64, is_zero);
                let tag_bool = b.ins().iconst(types::I64, TAG_BOOL);
                sstore(b, res_u, frame_slot, s0);
                sstore(b, tag_bool, frame_slot, s0 + 8);
            }
            Op::IsUndefined | Op::IsNull | Op::IsUndefinedOrNull => {
                let s0 = slot_off(sp - 1);
                let tag = sload(b, frame_slot, s0 + 8);
                emit_free_slot(b, env, p_ctx, frame_slot, s0);
                let cond = match insn.op {
                    Op::IsUndefined => b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNDEFINED),
                    Op::IsNull => b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_NULL),
                    _ => {
                        let u = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_UNDEFINED);
                        let n = b.ins().icmp_imm_s(IntCC::Equal, tag, TAG_NULL);
                        b.ins().bor(u, n)
                    }
                };
                let res_u = b.ins().uextend(types::I64, cond);
                let tag_bool = b.ins().iconst(types::I64, TAG_BOOL);
                sstore(b, res_u, frame_slot, s0);
                sstore(b, tag_bool, frame_slot, s0 + 8);
            }

            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Shl
            | Op::Sar
            | Op::Shr
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq => {
                let s0 = slot_off(sp - 2);
                let s1 = slot_off(sp - 1);
                emit_frame_binary_op(
                    b,
                    (env.f.f_bin_slow, env.f.f_free_pair),
                    ptr_ty,
                    p_ctx,
                    frame_slot,
                    s0,
                    s1,
                    s0,
                    insn.op,
                    in_loop[insn_idx],
                    exc_block,
                );
            }

            Op::Goto(target) => {
                if target <= insn.pc {
                    emit_backedge_poll(b, env.f.f_poll, p_ctx, frame_slot, poll_off, exc_block);
                }
                b.ins().jump(pc_blocks[&target], &[]);
                terminated = true;
            }
            Op::IfFalse(target) | Op::IfTrue(target) => {
                let s0 = slot_off(sp - 1);
                let truthy = emit_frame_to_bool(
                    b,
                    env.f.f_to_bool,
                    ptr_ty,
                    p_ctx,
                    frame_slot,
                    s0,
                    exc_block,
                );
                if target <= insn.pc {
                    emit_backedge_poll(b, env.f.f_poll, p_ctx, frame_slot, poll_off, exc_block);
                }
                let target_blk = pc_blocks[&target];
                let fall_blk = pc_blocks[&insn.next_pc];
                if matches!(insn.op, Op::IfTrue(_)) {
                    b.ins().brif(truthy, target_blk, &[], fall_blk, &[]);
                } else {
                    b.ins().brif(truthy, fall_blk, &[], target_blk, &[]);
                }
                terminated = true;
            }

            Op::Call(argc) | Op::TailCall(argc) => {
                let is_tail = matches!(insn.op, Op::TailCall(_));
                let argc_u = argc as u32;
                let func_depth = sp - 1 - argc_u;
                let func_off = slot_off(func_depth);
                let res = emit_plain_call_frame(
                    b,
                    env,
                    p_ctx,
                    p_func_obj,
                    frame_slot,
                    scratch0_off,
                    func_off,
                    argc_u,
                    is_tail,
                    self_call_ctx.unwrap(),
                    self_calls.contains(&insn.pc),
                    exc_block,
                );
                if is_tail {
                    b.ins().store(MemFlagsData::trusted(), res.u, p_ret_out, 0);
                    b.ins()
                        .store(MemFlagsData::trusted(), res.tag, p_ret_out, 8);
                    b.ins().jump(ret_block, &[]);
                    terminated = true;
                } else {
                    store_slot_val(b, frame_slot, func_off, res);
                }
            }
            Op::CallMethod(argc) | Op::TailCallMethod(argc) => {
                let is_tail = matches!(insn.op, Op::TailCallMethod(_));
                let argc_u = argc as u32;
                let this_depth = sp - 2 - argc_u;
                let this_off = slot_off(this_depth);
                let func_off = slot_off(this_depth + 1);
                let argv_off = slot_off(this_depth + 2);

                let func_ptr = b.ins().stack_addr(ptr_ty, frame_slot, func_off);
                let this_ptr = b.ins().stack_addr(ptr_ty, frame_slot, this_off);
                let argv_ptr = b.ins().stack_addr(ptr_ty, frame_slot, argv_off);
                let out_ptr = b.ins().stack_addr(ptr_ty, frame_slot, scratch0_off);
                let argc_val = b.ins().iconst(types::I32, argc as i64);

                let free_opt = if is_tail {
                    None
                } else {
                    Some((this_ptr, argc_u + 2))
                };
                let err = emit_call(
                    b,
                    env.f.f_call,
                    p_ctx,
                    [func_ptr, this_ptr, argv_ptr, out_ptr],
                    argc_val,
                    free_opt,
                );
                emit_check_exc(b, err, exc_block);
                if is_tail {
                    let u = sload(b, frame_slot, scratch0_off);
                    let tag = sload(b, frame_slot, scratch0_off + 8);
                    b.ins().store(MemFlagsData::trusted(), u, p_ret_out, 0);
                    b.ins().store(MemFlagsData::trusted(), tag, p_ret_out, 8);
                    b.ins().jump(ret_block, &[]);
                    terminated = true;
                } else {
                    copy_slot(b, frame_slot, scratch0_off, this_off);
                }
            }

            Op::Return => {
                let ret_src = slot_off(sp - 1);
                let u = sload(b, frame_slot, ret_src);
                let tag = sload(b, frame_slot, ret_src + 8);
                b.ins().store(MemFlagsData::trusted(), u, p_ret_out, 0);
                b.ins().store(MemFlagsData::trusted(), tag, p_ret_out, 8);
                store_slot_const(b, frame_slot, ret_src, 0, TAG_UNDEFINED);
                b.ins().jump(ret_block, &[]);
                terminated = true;
            }
            Op::ReturnUndef => {
                store_raw_ptr(b, p_ret_out, 0, TAG_UNDEFINED);
                b.ins().jump(ret_block, &[]);
                terminated = true;
            }
        }
    }

    if !terminated {
        store_raw_ptr(b, p_ret_out, 0, TAG_UNDEFINED);
        b.ins().jump(ret_block, &[]);
    }

    b.switch_to_block(ret_block);
    if decoded.var_ref_count != 0 {
        b.ins().call(env.f.f_close_frame, &[p_ctx]);
    }
    emit_cleanup_slots(b, env, p_ctx, frame_slot, total_slots);
    let zero = b.ins().iconst(types::I32, 0);
    b.ins().return_(&[zero]);

    b.switch_to_block(exc_block);
    if decoded.unwinds {
        let base = b.ins().stack_addr(ptr_ty, frame_slot, stack_off);
        let end = b.ins().stack_addr(
            ptr_ty,
            frame_slot,
            stack_off + (stack_size * JSVAL_SIZE) as i32,
        );
        let c = b.ins().call(env.f.f_unwind, &[p_ctx, base, end]);
        let pos = b.inst_results(c)[0];
        for &handler in &decoded.catch_targets {
            let next = b.create_block();
            let hit = b.ins().icmp_imm_s(IntCC::Equal, pos, handler as i64);
            b.ins().brif(hit, pc_blocks[&handler], &[], next, &[]);
            b.switch_to_block(next);
        }
    }
    if decoded.var_ref_count != 0 {
        b.ins().call(env.f.f_close_frame, &[p_ctx]);
    }
    emit_cleanup_slots(b, env, p_ctx, frame_slot, total_slots);
    store_raw_ptr(b, p_ret_out, 0, TAG_EXCEPTION);
    let zero = b.ins().iconst(types::I32, 0);
    b.ins().return_(&[zero]);
}

#[inline]
fn vstack_block_args(vstack: &[StackVal]) -> Vec<BlockArg> {
    let mut args = Vec::with_capacity(vstack.len() * 2);
    for sv in vstack {
        args.push(BlockArg::from(sv.u));
        args.push(BlockArg::from(sv.tag));
    }
    args
}

#[inline]
fn sload(b: &mut FunctionBuilder, slot: StackSlot, off: i32) -> Value {
    b.ins().stack_load(types::I64, types::I64, slot, off)
}

#[inline]
fn sstore(b: &mut FunctionBuilder, val: Value, slot: StackSlot, off: i32) {
    b.ins().stack_store(types::I64, val, slot, off);
}

#[inline]
fn load_slot_val(b: &mut FunctionBuilder, slot: StackSlot, off: i32, known: KnownTag) -> StackVal {
    let u = sload(b, slot, off);
    let tag = sload(b, slot, off + 8);
    StackVal::with_known(u, tag, known)
}

#[inline]
fn store_slot_val(b: &mut FunctionBuilder, slot: StackSlot, off: i32, sv: StackVal) {
    sstore(b, sv.u, slot, off);
    sstore(b, sv.tag, slot, off + 8);
}

/// Moves a `JSValue` out of `frame_slot[off]` into SSA registers and clears the frame slot to
/// `JS_UNDEFINED` so frame unwinding/epilogue will not double-free it.
#[inline]
/// The address of the next property cache of a frame-mode function, in bytecode order as
/// the engine allocated them; `None` when the function has no caches.
fn frame_cache_ptr(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    next_cache: &mut usize,
) -> Option<Value> {
    let site = *next_cache;
    *next_cache += 1;
    if env.caches.is_null() {
        return None;
    }
    let addr = unsafe { env.caches.add(site) } as usize as i64;
    Some(b.ins().iconst(env.ptr_ty, addr))
}

fn pop_frame_slot(b: &mut FunctionBuilder, slot: StackSlot, off: i32) -> StackVal {
    let sv = load_slot_val(b, slot, off, KnownTag::Unknown);
    store_slot_const(b, slot, off, 0, TAG_UNDEFINED);
    sv
}

fn store_raw_ptr(b: &mut FunctionBuilder, ptr: Value, u: i64, tag: i64) {
    let u_val = b.ins().iconst(types::I64, u);
    let tag_val = b.ins().iconst(types::I64, tag);
    b.ins().store(MemFlagsData::trusted(), u_val, ptr, 0);
    b.ins().store(MemFlagsData::trusted(), tag_val, ptr, 8);
}

fn store_slot_const(b: &mut FunctionBuilder, slot: StackSlot, off: i32, u: i64, tag: i64) {
    let u_val = b.ins().iconst(types::I64, u);
    let tag_val = b.ins().iconst(types::I64, tag);
    sstore(b, u_val, slot, off);
    sstore(b, tag_val, slot, off + 8);
}

fn copy_slot(b: &mut FunctionBuilder, slot: StackSlot, src_off: i32, dst_off: i32) -> Value {
    let u = sload(b, slot, src_off);
    let tag = sload(b, slot, src_off + 8);
    sstore(b, u, slot, dst_off);
    sstore(b, tag, slot, dst_off + 8);
    tag
}

fn emit_prologue_stack_check(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    p_ret_out: Value,
    anchor_slot: StackSlot,
    frame_bytes: u32,
) {
    let ptr_ty = env.ptr_ty;
    let stack_check_slow_block = b.create_block();
    let stack_ok_block = b.create_block();
    let stack_ovf_block = b.create_block();
    b.set_cold_block(stack_check_slow_block);
    b.set_cold_block(stack_ovf_block);

    let req_i64 = (frame_bytes as i64) + 4096;
    let req_val = b.ins().iconst(ptr_ty, req_i64);
    let limit_addr = b.ins().iconst(ptr_ty, env.stack_limit_ptr as i64);
    let limit = b.ins().load(ptr_ty, MemFlagsData::trusted(), limit_addr, 0);
    let has_limit = b.ins().icmp_imm_s(IntCC::NotEqual, limit, 0);
    let sp_approx = b.ins().stack_addr(ptr_ty, anchor_slot, 0);
    let underflow = b.ins().icmp(IntCC::UnsignedLessThan, sp_approx, req_val);
    let sp_after = b.ins().isub(sp_approx, req_val);
    let below_limit = b.ins().icmp(IntCC::UnsignedLessThan, sp_after, limit);
    let too_low = b.ins().bor(underflow, below_limit);
    let need_check = b.ins().band(has_limit, too_low);
    b.ins()
        .brif(need_check, stack_check_slow_block, &[], stack_ok_block, &[]);

    b.switch_to_block(stack_check_slow_block);
    let req_bytes = b.ins().iconst(ptr_ty, req_i64);
    let ovf_call = b.ins().call(env.f.f_check_stack, &[p_ctx, req_bytes]);
    let ovf_res = b.inst_results(ovf_call)[0];
    b.ins()
        .brif(ovf_res, stack_ovf_block, &[], stack_ok_block, &[]);

    b.switch_to_block(stack_ovf_block);
    store_raw_ptr(b, p_ret_out, 0, TAG_EXCEPTION);
    let zero = b.ins().iconst(types::I32, 0);
    b.ins().return_(&[zero]);

    b.switch_to_block(stack_ok_block);
}

#[inline]
fn emit_rc_inc(b: &mut FunctionBuilder, rc_off: i32, ptr: Value) {
    let rc = b
        .ins()
        .load(types::I32, MemFlagsData::trusted(), ptr, rc_off);
    let next = b.ins().iadd_imm_s(rc, 1);
    b.ins().store(MemFlagsData::trusted(), next, ptr, rc_off);
}

#[inline]
fn emit_val_dup(b: &mut FunctionBuilder, rc_off: i32, val: StackVal) {
    if val.known.is_non_ref() {
        return;
    }
    let is_ref = b.ins().icmp_imm_s(IntCC::SignedLessThan, val.tag, 0);
    let dup_blk = b.create_block();
    let cont_blk = b.create_block();
    b.ins().brif(is_ref, dup_blk, &[], cont_blk, &[]);
    b.switch_to_block(dup_blk);
    emit_rc_inc(b, rc_off, val.u);
    b.ins().jump(cont_blk, &[]);
    b.switch_to_block(cont_blk);
}

/// Releases a known-refcounted heap pointer (`tag < 0`, e.g. verified `TAG_OBJECT`).
fn emit_known_ref_free(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    free_slot: StackSlot,
    free_off: i32,
    u: Value,
    tag: Value,
) {
    let free_blk = b.create_block();
    let cont_blk = b.create_block();
    b.set_cold_block(free_blk);

    let rc = b
        .ins()
        .load(types::I32, MemFlagsData::trusted(), u, env.rc_off);
    let next = b.ins().iadd_imm_s(rc, -1);
    b.ins().store(MemFlagsData::trusted(), next, u, env.rc_off);
    let last = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, next, 0);
    b.ins().brif(last, free_blk, &[], cont_blk, &[]);

    b.switch_to_block(free_blk);
    sstore(b, u, free_slot, free_off);
    sstore(b, tag, free_slot, free_off + 8);
    let addr = b.ins().stack_addr(env.ptr_ty, free_slot, free_off);
    b.ins().call(env.f.f_free, &[p_ctx, addr]);
    b.ins().jump(cont_blk, &[]);

    b.switch_to_block(cont_blk);
}

#[inline]
fn emit_val_free(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    free_slot: StackSlot,
    free_off: i32,
    val: StackVal,
) {
    if val.borrowed || val.known.is_non_ref() {
        return;
    }
    let is_ref = b.ins().icmp_imm_s(IntCC::SignedLessThan, val.tag, 0);
    let dec_blk = b.create_block();
    let free_blk = b.create_block();
    let cont_blk = b.create_block();
    b.set_cold_block(free_blk);
    b.ins().brif(is_ref, dec_blk, &[], cont_blk, &[]);

    b.switch_to_block(dec_blk);
    let rc = b
        .ins()
        .load(types::I32, MemFlagsData::trusted(), val.u, env.rc_off);
    let next = b.ins().iadd_imm_s(rc, -1);
    b.ins()
        .store(MemFlagsData::trusted(), next, val.u, env.rc_off);
    let last = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, next, 0);
    b.ins().brif(last, free_blk, &[], cont_blk, &[]);

    b.switch_to_block(free_blk);
    sstore(b, val.u, free_slot, free_off);
    sstore(b, val.tag, free_slot, free_off + 8);
    let addr = b.ins().stack_addr(env.ptr_ty, free_slot, free_off);
    b.ins().call(env.f.f_free, &[p_ctx, addr]);
    b.ins().jump(cont_blk, &[]);

    b.switch_to_block(cont_blk);
}

fn emit_free_slot(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    off: i32,
) {
    let tag = b.ins().stack_load(types::I64, types::I64, slot, off + 8);
    let is_ref = b.ins().icmp_imm_s(IntCC::SignedLessThan, tag, 0);
    let dec_blk = b.create_block();
    let free_blk = b.create_block();
    let cont_blk = b.create_block();
    b.set_cold_block(free_blk);
    b.ins().brif(is_ref, dec_blk, &[], cont_blk, &[]);
    b.switch_to_block(dec_blk);
    let u = sload(b, slot, off);
    let rc = b
        .ins()
        .load(types::I32, MemFlagsData::trusted(), u, env.rc_off);
    let next = b.ins().iadd_imm_s(rc, -1);
    b.ins().store(MemFlagsData::trusted(), next, u, env.rc_off);
    let last = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, next, 0);
    b.ins().brif(last, free_blk, &[], cont_blk, &[]);
    b.switch_to_block(free_blk);
    let addr = b.ins().stack_addr(env.ptr_ty, slot, off);
    b.ins().call(env.f.f_free, &[p_ctx, addr]);
    b.ins().jump(cont_blk, &[]);
    b.switch_to_block(cont_blk);
}

fn emit_free_and_undef(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    off: i32,
) {
    emit_free_slot(b, env, p_ctx, slot, off);
    store_slot_const(b, slot, off, 0, TAG_UNDEFINED);
}

fn emit_cleanup_slots(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    slot_count: u32,
) {
    if slot_count <= 8 {
        for i in 0..slot_count {
            emit_free_slot(b, env, p_ctx, slot, (i * JSVAL_SIZE) as i32);
        }
    } else {
        let base_ptr = b.ins().stack_addr(env.ptr_ty, slot, 0);
        let cnt_val = b.ins().iconst(types::I32, slot_count as i64);
        b.ins()
            .call(env.f.f_free_slots, &[p_ctx, base_ptr, cnt_val]);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_free_slice_and_jump(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    free_slot: StackSlot,
    free_off: i32,
    extra: &[StackVal],
    vstack: &[StackVal],
    exc_block: Block,
) {
    for &sv in extra {
        emit_val_free(b, env, p_ctx, free_slot, free_off, sv);
    }
    for &sv in vstack.iter().rev() {
        emit_val_free(b, env, p_ctx, free_slot, free_off, sv);
    }
    b.ins().jump(exc_block, &[]);
}

#[allow(clippy::too_many_arguments)]
fn emit_check_exc_ssa(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    free_slot: StackSlot,
    free_off: i32,
    err_i32: Value,
    extra_unconsumed: &[StackVal],
    vstack: &[StackVal],
    exc_block: Block,
) {
    let has_any_ref = extra_unconsumed
        .iter()
        .any(|v| !v.borrowed && !v.known.is_non_ref())
        || vstack.iter().any(|v| !v.borrowed && !v.known.is_non_ref());
    let ok_blk = b.create_block();
    if !has_any_ref {
        b.ins().brif(err_i32, exc_block, &[], ok_blk, &[]);
    } else {
        let fail_blk = b.create_block();
        b.set_cold_block(fail_blk);
        b.ins().brif(err_i32, fail_blk, &[], ok_blk, &[]);
        b.switch_to_block(fail_blk);
        emit_free_slice_and_jump(
            b,
            env,
            p_ctx,
            free_slot,
            free_off,
            extra_unconsumed,
            vstack,
            exc_block,
        );
    }
    b.switch_to_block(ok_blk);
}

/// The address of closure variable `idx`'s value: `func_obj->u.func.var_refs[idx]->pvalue`.
fn emit_var_ref_value_ptr(
    b: &mut FunctionBuilder,
    ptr_ty: types::Type,
    p_func_obj: Value,
    idx: u16,
) -> Value {
    let flags = MemFlagsData::trusted();
    let obj = b.ins().load(ptr_ty, flags, p_func_obj, 0);
    let refs_off = unsafe { sys::QJS_JitFuncVarRefsOffset() } as i32;
    let refs = b.ins().load(ptr_ty, flags, obj, refs_off);
    let var_ref = b.ins().load(ptr_ty, flags, refs, (idx as i32) * 8);
    let pvalue_off = unsafe { sys::QJS_JitVarRefValueOffset() } as i32;
    b.ins().load(ptr_ty, flags, var_ref, pvalue_off)
}

fn emit_check_exc(b: &mut FunctionBuilder, err_i32: Value, exc_block: Block) {
    let ok_blk = b.create_block();
    b.ins().brif(err_i32, exc_block, &[], ok_blk, &[]);
    b.switch_to_block(ok_blk);
}

/// SSA-register loop backedge interrupt polling (zero memory loads/stores per iteration).
#[allow(clippy::too_many_arguments)]
fn emit_backedge_poll_ssa(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    free_slot: StackSlot,
    free_off: i32,
    poll_var: Variable,
    vstack: &[StackVal],
    exc_block: Block,
) {
    let cur = b.use_var(poll_var);
    let next = b.ins().iadd_imm_s(cur, 1);
    b.def_var(poll_var, next);
    let masked = b.ins().band_imm_s(next, 1023);
    let do_poll = b.ins().icmp_imm_s(IntCC::Equal, masked, 0);
    let poll_blk = b.create_block();
    let fail_blk = b.create_block();
    let cont_blk = b.create_block();
    b.set_cold_block(poll_blk);
    b.set_cold_block(fail_blk);
    b.ins().brif(do_poll, poll_blk, &[], cont_blk, &[]);

    b.switch_to_block(poll_blk);
    let c = b.ins().call(env.f.f_poll, &[p_ctx]);
    let interrupted = b.inst_results(c)[0];
    b.ins().brif(interrupted, fail_blk, &[], cont_blk, &[]);

    b.switch_to_block(fail_blk);
    emit_free_slice_and_jump(b, env, p_ctx, free_slot, free_off, &[], vstack, exc_block);

    b.switch_to_block(cont_blk);
}

fn emit_backedge_poll(
    b: &mut FunctionBuilder,
    f_poll: FuncRef,
    p_ctx: Value,
    slot: StackSlot,
    poll_off: i32,
    exc_block: Block,
) {
    let cur = sload(b, slot, poll_off);
    let next = b.ins().iadd_imm_s(cur, 1);
    sstore(b, next, slot, poll_off);
    let masked = b.ins().band_imm_s(next, 1023);
    let do_poll = b.ins().icmp_imm_s(IntCC::Equal, masked, 0);
    let poll_blk = b.create_block();
    let cont_blk = b.create_block();
    b.set_cold_block(poll_blk);
    b.ins().brif(do_poll, poll_blk, &[], cont_blk, &[]);
    b.switch_to_block(poll_blk);
    let c = b.ins().call(f_poll, &[p_ctx]);
    let interrupted = b.inst_results(c)[0];
    b.ins().brif(interrupted, exc_block, &[], cont_blk, &[]);
    b.switch_to_block(cont_blk);
}

/// Branchless conversion of a numeric (`TAG_INT` or `TAG_FLOAT64`) `StackVal` to `types::F64`.
#[inline]
fn emit_num_to_f64(b: &mut FunctionBuilder, val: StackVal) -> Value {
    if val.known.is_f64() {
        b.ins().bitcast(types::F64, MemFlagsData::new(), val.u)
    } else if val.known.is_int() {
        let i32_v = b.ins().ireduce(types::I32, val.u);
        b.ins().fcvt_from_sint(types::F64, i32_v)
    } else {
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT);
        let i32_v = b.ins().ireduce(types::I32, val.u);
        let from_i = b.ins().fcvt_from_sint(types::F64, i32_v);
        let from_f = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
        b.ins().select(is_int, from_i, from_f)
    }
}

/// Trap-free, bit-exact ECMA-262 `ToInt32(f64)` on raw IEEE-754 `f64` bits (`types::I64`),
/// matching QuickJS `JS_ToInt32Free` across all 2^64 doubles (`-0.0`, fractions, negatives,
/// `|d| >= 2^31`, `|d| >= 2^63`, `>= 2^84`, `NaN`, and `±Infinity`).
fn emit_f64_bits_to_i32(b: &mut FunctionBuilder, bits: Value) -> Value {
    let ushr = b.ins().ushr_imm_s(bits, 52);
    let exp64 = b.ins().band_imm_s(ushr, 0x7ff);
    let is_fast = b
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, exp64, 1085);

    let fast_blk = b.create_block();
    let big_blk = b.create_block();
    let win_blk = b.create_block();
    let zero_blk = b.create_block();
    let merge_blk = b.create_block();
    b.set_cold_block(big_blk);
    b.set_cold_block(win_blk);
    b.set_cold_block(zero_blk);
    b.append_block_param(merge_blk, types::I32);

    b.ins().brif(is_fast, fast_blk, &[], big_blk, &[]);

    b.switch_to_block(fast_blk);
    let d = b.ins().bitcast(types::F64, MemFlagsData::new(), bits);
    let i64_v = b.ins().fcvt_to_sint(types::I64, d);
    let fast32 = b.ins().ireduce(types::I32, i64_v);
    b.ins().jump(merge_blk, &[fast32.into()]);

    b.switch_to_block(big_blk);
    let in_win = b
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, exp64, 1106);
    b.ins().brif(in_win, win_blk, &[], zero_blk, &[]);

    b.switch_to_block(win_blk);
    let mant_mask = b.ins().iconst(types::I64, 0x000f_ffff_ffff_ffff);
    let mant_hi = b.ins().iconst(types::I64, 0x0010_0000_0000_0000);
    let mant0 = b.ins().band(bits, mant_mask);
    let mant = b.ins().bor(mant0, mant_hi);
    let shift = b.ins().iadd_imm_s(exp64, -1075);
    let shifted = b.ins().ishl(mant, shift);
    let mag32 = b.ins().ireduce(types::I32, shifted);
    let neg32 = b.ins().ineg(mag32);
    let is_neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, bits, 0);
    let win32 = b.ins().select(is_neg, neg32, mag32);
    b.ins().jump(merge_blk, &[win32.into()]);

    b.switch_to_block(zero_blk);
    let z32 = b.ins().iconst(types::I32, 0);
    b.ins().jump(merge_blk, &[z32.into()]);

    b.switch_to_block(merge_blk);
    b.block_params(merge_blk)[0]
}

fn emit_num_to_i32(b: &mut FunctionBuilder, val: StackVal) -> Value {
    if val.known.is_int() {
        b.ins().ireduce(types::I32, val.u)
    } else if val.known.is_f64() {
        emit_f64_bits_to_i32(b, val.u)
    } else {
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT);
        let int_blk = b.create_block();
        let f64_blk = b.create_block();
        let merge_blk = b.create_block();
        b.append_block_param(merge_blk, types::I32);
        b.ins().brif(is_int, int_blk, &[], f64_blk, &[]);

        b.switch_to_block(int_blk);
        let i32_v = b.ins().ireduce(types::I32, val.u);
        b.ins().jump(merge_blk, &[i32_v.into()]);

        b.switch_to_block(f64_blk);
        let f32_v = emit_f64_bits_to_i32(b, val.u);
        b.ins().jump(merge_blk, &[f32_v.into()]);

        b.switch_to_block(merge_blk);
        b.block_params(merge_blk)[0]
    }
}

#[inline]
fn emit_is_numeric_tag(b: &mut FunctionBuilder, val: StackVal) -> Value {
    if val.known.is_numeric() {
        b.ins().iconst(types::I8, 1)
    } else {
        let is_i = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT);
        let is_f = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_FLOAT64);
        b.ins().bor(is_i, is_f)
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_val_to_bool(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch_off: i32,
    val: StackVal,
    vstack: &[StackVal],
    exc_block: Block,
) -> Value {
    if val.known.is_bool() || val.known.is_int() {
        let u32_v = b.ins().ireduce(types::I32, val.u);
        let nz = b.ins().icmp_imm_s(IntCC::NotEqual, u32_v, 0);
        return b.ins().uextend(types::I32, nz);
    }
    if val.known.is_f64() {
        let d = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
        let z = b.ins().f64const(0.0);
        let nz = b.ins().fcmp(FloatCC::OrderedNotEqual, d, z);
        return b.ins().uextend(types::I32, nz);
    }
    if matches!(
        val.known,
        KnownTag::Imm(TAG_NULL) | KnownTag::Imm(TAG_UNDEFINED)
    ) {
        return b.ins().iconst(types::I32, 0);
    }

    let is_fast = b
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, val.tag, TAG_UNDEFINED);
    let fast_blk = b.create_block();
    let check_f64_blk = b.create_block();
    let f64_blk = b.create_block();
    let merge_blk = b.create_block();
    b.append_block_param(merge_blk, types::I32);
    b.ins().brif(is_fast, fast_blk, &[], check_f64_blk, &[]);

    b.switch_to_block(fast_blk);
    let u32_val = b.ins().ireduce(types::I32, val.u);
    let nz = b.ins().icmp_imm_s(IntCC::NotEqual, u32_val, 0);
    let fast_res = b.ins().uextend(types::I32, nz);
    b.ins().jump(merge_blk, &[fast_res.into()]);

    b.switch_to_block(check_f64_blk);
    if val.known.is_numeric() {
        b.ins().jump(f64_blk, &[]);
    } else {
        let slow_blk = b.create_block();
        b.set_cold_block(slow_blk);
        let is_f64 = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_FLOAT64);
        b.ins().brif(is_f64, f64_blk, &[], slow_blk, &[]);

        b.switch_to_block(slow_blk);
        if val.borrowed {
            emit_val_dup(b, env.rc_off, val);
        }
        store_slot_val(b, slot, scratch_off, val);
        let addr = b.ins().stack_addr(env.ptr_ty, slot, scratch_off);
        let c = b.ins().call(env.f.f_to_bool, &[p_ctx, addr]);
        let slow_res = b.inst_results(c)[0];
        let is_err = b.ins().icmp_imm_s(IntCC::SignedLessThan, slow_res, 0);
        emit_check_exc_ssa(
            b,
            env,
            p_ctx,
            slot,
            free_off,
            is_err,
            &[],
            vstack,
            exc_block,
        );
        b.ins().jump(merge_blk, &[slow_res.into()]);
    }

    b.switch_to_block(f64_blk);
    let d = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
    let z = b.ins().f64const(0.0);
    let fnz = b.ins().fcmp(FloatCC::OrderedNotEqual, d, z);
    let f_res = b.ins().uextend(types::I32, fnz);
    b.ins().jump(merge_blk, &[f_res.into()]);

    b.switch_to_block(merge_blk);
    b.block_params(merge_blk)[0]
}

#[allow(clippy::too_many_arguments)]
fn emit_val_inc_dec(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    cur: StackVal,
    delta: i64,
    slow_opcode: i32,
    in_place_frame_loc: Option<i32>,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    let out_known = unary_inc_dec_tag(cur.known);
    if cur.known.is_f64() {
        let f_cur = b.ins().bitcast(types::F64, MemFlagsData::new(), cur.u);
        let f_delta = b.ins().f64const(delta as f64);
        let f_next = b.ins().fadd(f_cur, f_delta);
        let next_bits = b.ins().bitcast(types::I64, MemFlagsData::new(), f_next);
        let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
        return StackVal::with_known(next_bits, ftag, KnownTag::Imm(TAG_FLOAT64));
    }

    let fast_blk = b.create_block();
    let f64_blk = b.create_block();
    let done_blk = b.create_block();
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    if cur.known.is_int() {
        b.ins().jump(fast_blk, &[]);
    } else if cur.known.is_numeric() {
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, cur.tag, TAG_INT);
        b.ins().brif(is_int, fast_blk, &[], f64_blk, &[]);
    } else {
        let non_int_blk = b.create_block();
        let slow_blk = b.create_block();
        b.set_cold_block(slow_blk);
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, cur.tag, TAG_INT);
        b.ins().brif(is_int, fast_blk, &[], non_int_blk, &[]);

        b.switch_to_block(non_int_blk);
        let is_f64 = b.ins().icmp_imm_s(IntCC::Equal, cur.tag, TAG_FLOAT64);
        b.ins().brif(is_f64, f64_blk, &[], slow_blk, &[]);

        b.switch_to_block(slow_blk);
        store_slot_val(b, slot, scratch0_off, cur);
        let src_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch0_off);
        let out_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch1_off);
        let op_v = b.ins().iconst(types::I32, slow_opcode as i64);
        let c = b
            .ins()
            .call(env.f.f_un_slow, &[p_ctx, op_v, src_ptr, out_ptr]);
        let err = b.inst_results(c)[0];
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
        if let Some(loff) = in_place_frame_loc {
            emit_free_slot(b, env, p_ctx, slot, loff);
        } else {
            emit_val_free(b, env, p_ctx, slot, free_off, cur);
        }
        let ru = sload(b, slot, scratch1_off);
        let rt = sload(b, slot, scratch1_off + 8);
        b.ins().jump(done_blk, &[ru.into(), rt.into()]);
    }

    b.switch_to_block(fast_blk);
    let i32_v = b.ins().ireduce(types::I32, cur.u);
    let i64_v = b.ins().sextend(types::I64, i32_v);
    let sum = b.ins().iadd_imm_s(i64_v, delta);
    let sum32 = b.ins().ireduce(types::I32, sum);
    let check = b.ins().sextend(types::I64, sum32);
    let fits = b.ins().icmp(IntCC::Equal, sum, check);
    let fit_blk = b.create_block();
    let ovf_blk = b.create_block();
    b.set_cold_block(ovf_blk);
    b.ins().brif(fits, fit_blk, &[], ovf_blk, &[]);

    b.switch_to_block(fit_blk);
    let sum_u = b.ins().uextend(types::I64, sum32);
    let itag = b.ins().iconst(types::I64, TAG_INT);
    b.ins().jump(done_blk, &[sum_u.into(), itag.into()]);

    b.switch_to_block(ovf_blk);
    let f = b.ins().fcvt_from_sint(types::F64, sum);
    let fbits = b.ins().bitcast(types::I64, MemFlagsData::new(), f);
    let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
    b.ins().jump(done_blk, &[fbits.into(), ftag.into()]);

    b.switch_to_block(f64_blk);
    let f_cur = b.ins().bitcast(types::F64, MemFlagsData::new(), cur.u);
    let f_delta = b.ins().f64const(delta as f64);
    let f_next = b.ins().fadd(f_cur, f_delta);
    let next_bits = b.ins().bitcast(types::I64, MemFlagsData::new(), f_next);
    let ftag2 = b.ins().iconst(types::I64, TAG_FLOAT64);
    b.ins().jump(done_blk, &[next_bits.into(), ftag2.into()]);

    b.switch_to_block(done_blk);
    let p = b.block_params(done_blk);
    StackVal::with_known(p[0], p[1], out_known)
}

#[allow(clippy::too_many_arguments)]
fn emit_val_unary_op(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    val: StackVal,
    op: Op,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    let out_known = match op {
        Op::Plus => {
            if val.known.is_numeric() {
                return val.unborrowed();
            }
            KnownTag::Unknown
        }
        Op::Neg | Op::Inc | Op::Dec => unary_inc_dec_tag(val.known),
        Op::Not => {
            if val.known.is_numeric() {
                let i32_v = emit_num_to_i32(b, val);
                let res32 = b.ins().bnot(i32_v);
                let res_u = b.ins().uextend(types::I64, res32);
                let itag = b.ins().iconst(types::I64, TAG_INT);
                return StackVal::with_known(res_u, itag, KnownTag::Imm(TAG_INT));
            }
            KnownTag::Unknown
        }
        _ => unreachable!(),
    };

    if val.known.is_f64() && matches!(op, Op::Neg | Op::Inc | Op::Dec) {
        let f = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
        let res = match op {
            Op::Neg => b.ins().fneg(f),
            Op::Inc => {
                let d = b.ins().f64const(1.0);
                b.ins().fadd(f, d)
            }
            _ => {
                let d = b.ins().f64const(-1.0);
                b.ins().fadd(f, d)
            }
        };
        let rbits = b.ins().bitcast(types::I64, MemFlagsData::new(), res);
        let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
        return StackVal::with_known(rbits, ftag, KnownTag::Imm(TAG_FLOAT64));
    }

    let slow_opcode = match op {
        Op::Neg => sys::QJSJitOp_QJS_OP_neg as i32,
        Op::Plus => sys::QJSJitOp_QJS_OP_plus as i32,
        Op::Inc => sys::QJSJitOp_QJS_OP_inc as i32,
        Op::Dec => sys::QJSJitOp_QJS_OP_dec as i32,
        Op::Not => sys::QJSJitOp_QJS_OP_not as i32,
        _ => unreachable!(),
    };

    let fast_blk = b.create_block();
    let non_int_blk = b.create_block();
    let slow_blk = b.create_block();
    let done_blk = b.create_block();
    b.set_cold_block(slow_blk);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    if val.known.is_int() {
        b.ins().jump(fast_blk, &[]);
    } else {
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT);
        b.ins().brif(is_int, fast_blk, &[], non_int_blk, &[]);
    }

    b.switch_to_block(fast_blk);
    let i32_v = b.ins().ireduce(types::I32, val.u);
    match op {
        Op::Plus => {
            b.ins().jump(done_blk, &[val.u.into(), val.tag.into()]);
        }
        Op::Not => {
            let res32 = b.ins().bnot(i32_v);
            let res_u = b.ins().uextend(types::I64, res32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[res_u.into(), itag.into()]);
        }
        Op::Neg => {
            let is_zero = b.ins().icmp_imm_s(IntCC::Equal, i32_v, 0);
            let is_min = b.ins().icmp_imm_s(IntCC::Equal, i32_v, i32::MIN as i64);
            let zero_blk = b.create_block();
            let check_min_blk = b.create_block();
            let min_blk = b.create_block();
            let normal_blk = b.create_block();
            b.set_cold_block(zero_blk);
            b.set_cold_block(min_blk);
            b.ins().brif(is_zero, zero_blk, &[], check_min_blk, &[]);

            b.switch_to_block(zero_blk);
            let nz_bits = b.ins().iconst(types::I64, (-0.0f64).to_bits() as i64);
            let ftag0 = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[nz_bits.into(), ftag0.into()]);

            b.switch_to_block(check_min_blk);
            b.ins().brif(is_min, min_blk, &[], normal_blk, &[]);

            b.switch_to_block(min_blk);
            let min_bits = b.ins().iconst(types::I64, 2147483648.0f64.to_bits() as i64);
            let ftag1 = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[min_bits.into(), ftag1.into()]);

            b.switch_to_block(normal_blk);
            let neg32 = b.ins().ineg(i32_v);
            let neg_u = b.ins().uextend(types::I64, neg32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[neg_u.into(), itag.into()]);
        }
        Op::Inc | Op::Dec => {
            let delta = if matches!(op, Op::Inc) { 1 } else { -1 };
            let i64_v = b.ins().sextend(types::I64, i32_v);
            let sum = b.ins().iadd_imm_s(i64_v, delta);
            let sum32 = b.ins().ireduce(types::I32, sum);
            let check = b.ins().sextend(types::I64, sum32);
            let fits = b.ins().icmp(IntCC::Equal, sum, check);
            let fit_blk = b.create_block();
            let ovf_blk = b.create_block();
            b.set_cold_block(ovf_blk);
            b.ins().brif(fits, fit_blk, &[], ovf_blk, &[]);

            b.switch_to_block(fit_blk);
            let sum_u = b.ins().uextend(types::I64, sum32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[sum_u.into(), itag.into()]);

            b.switch_to_block(ovf_blk);
            let f = b.ins().fcvt_from_sint(types::F64, sum);
            let fbits = b.ins().bitcast(types::I64, MemFlagsData::new(), f);
            let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[fbits.into(), ftag.into()]);
        }
        _ => unreachable!(),
    }

    b.switch_to_block(non_int_blk);
    let f64_blk = b.create_block();
    if val.known.is_numeric() {
        b.ins().jump(f64_blk, &[]);
    } else {
        let is_f64 = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_FLOAT64);
        b.ins().brif(is_f64, f64_blk, &[], slow_blk, &[]);
    }
    b.switch_to_block(f64_blk);
    match op {
        Op::Plus => {
            b.ins().jump(done_blk, &[val.u.into(), val.tag.into()]);
        }
        Op::Neg => {
            let f = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
            let neg = b.ins().fneg(f);
            let nbits = b.ins().bitcast(types::I64, MemFlagsData::new(), neg);
            let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[nbits.into(), ftag.into()]);
        }
        Op::Inc | Op::Dec => {
            let delta = if matches!(op, Op::Inc) { 1.0 } else { -1.0 };
            let f = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
            let d = b.ins().f64const(delta);
            let res = b.ins().fadd(f, d);
            let rbits = b.ins().bitcast(types::I64, MemFlagsData::new(), res);
            let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[rbits.into(), ftag.into()]);
        }
        Op::Not => {
            let i32_v = emit_f64_bits_to_i32(b, val.u);
            let res32 = b.ins().bnot(i32_v);
            let res_u = b.ins().uextend(types::I64, res32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[res_u.into(), itag.into()]);
        }
        _ => unreachable!(),
    }

    b.switch_to_block(slow_blk);
    store_slot_val(b, slot, scratch0_off, val);
    let src_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch0_off);
    let out_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch1_off);
    let op_v = b.ins().iconst(types::I32, slow_opcode as i64);
    let c = b
        .ins()
        .call(env.f.f_un_slow, &[p_ctx, op_v, src_ptr, out_ptr]);
    let err = b.inst_results(c)[0];
    emit_check_exc_ssa(
        b,
        env,
        p_ctx,
        slot,
        free_off,
        err,
        &[val],
        vstack,
        exc_block,
    );
    emit_val_free(b, env, p_ctx, slot, free_off, val);
    let ru = sload(b, slot, scratch1_off);
    let rt = sload(b, slot, scratch1_off + 8);
    b.ins().jump(done_blk, &[ru.into(), rt.into()]);

    b.switch_to_block(done_blk);
    let p = b.block_params(done_blk);
    StackVal::with_known(p[0], p[1], out_known)
}

#[allow(clippy::too_many_arguments)]
fn emit_val_post_inc_dec(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    val: StackVal,
    is_inc: bool,
    vstack: &[StackVal],
    exc_block: Block,
) -> (StackVal, StackVal) {
    let delta = if is_inc { 1i64 } else { -1i64 };
    let slow_op = if is_inc {
        sys::QJSJitOp_QJS_OP_post_inc as i32
    } else {
        sys::QJSJitOp_QJS_OP_post_dec as i32
    };
    let (old_known, new_known) = match val.known {
        KnownTag::Imm(TAG_INT) => (KnownTag::Imm(TAG_INT), KnownTag::Numeric),
        KnownTag::Imm(TAG_FLOAT64) => (KnownTag::Imm(TAG_FLOAT64), KnownTag::Imm(TAG_FLOAT64)),
        KnownTag::Numeric => (KnownTag::Numeric, KnownTag::Numeric),
        _ => (KnownTag::Unknown, KnownTag::Unknown),
    };

    let fast_blk = b.create_block();
    let non_int_blk = b.create_block();
    let f64_blk = b.create_block();
    let slow_blk = b.create_block();
    let done_blk = b.create_block();
    b.set_cold_block(slow_blk);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    let is_int = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT);
    b.ins().brif(is_int, fast_blk, &[], non_int_blk, &[]);

    b.switch_to_block(fast_blk);
    let i32_v = b.ins().ireduce(types::I32, val.u);
    let i64_v = b.ins().sextend(types::I64, i32_v);
    let sum = b.ins().iadd_imm_s(i64_v, delta);
    let sum32 = b.ins().ireduce(types::I32, sum);
    let check = b.ins().sextend(types::I64, sum32);
    let fits = b.ins().icmp(IntCC::Equal, sum, check);
    let fit_blk = b.create_block();
    let ovf_blk = b.create_block();
    b.set_cold_block(ovf_blk);
    b.ins().brif(fits, fit_blk, &[], ovf_blk, &[]);

    b.switch_to_block(fit_blk);
    let sum_u = b.ins().uextend(types::I64, sum32);
    let int_tag = b.ins().iconst(types::I64, TAG_INT);
    b.ins().jump(
        done_blk,
        &[val.u.into(), int_tag.into(), sum_u.into(), int_tag.into()],
    );

    b.switch_to_block(ovf_blk);
    let f = b.ins().fcvt_from_sint(types::F64, sum);
    let fbits = b.ins().bitcast(types::I64, MemFlagsData::new(), f);
    let int_tag2 = b.ins().iconst(types::I64, TAG_INT);
    let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
    b.ins().jump(
        done_blk,
        &[val.u.into(), int_tag2.into(), fbits.into(), ftag.into()],
    );

    b.switch_to_block(non_int_blk);
    let is_f64 = b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_FLOAT64);
    b.ins().brif(is_f64, f64_blk, &[], slow_blk, &[]);

    b.switch_to_block(f64_blk);
    let f_cur = b.ins().bitcast(types::F64, MemFlagsData::new(), val.u);
    let f_delta = b.ins().f64const(delta as f64);
    let f_next = b.ins().fadd(f_cur, f_delta);
    let next_bits = b.ins().bitcast(types::I64, MemFlagsData::new(), f_next);
    let ftag2 = b.ins().iconst(types::I64, TAG_FLOAT64);
    b.ins().jump(
        done_blk,
        &[val.u.into(), ftag2.into(), next_bits.into(), ftag2.into()],
    );

    b.switch_to_block(slow_blk);
    let src_off = scratch1_off + JSVAL_SIZE as i32;
    store_slot_val(b, slot, src_off, val);
    let src_ptr = b.ins().stack_addr(env.ptr_ty, slot, src_off);
    let old_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch0_off);
    let new_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch1_off);
    let op_v = b.ins().iconst(types::I32, slow_op as i64);
    let c = b.ins().call(
        env.f.f_post_inc_slow,
        &[p_ctx, op_v, src_ptr, old_ptr, new_ptr],
    );
    let err = b.inst_results(c)[0];
    emit_check_exc_ssa(
        b,
        env,
        p_ctx,
        slot,
        free_off,
        err,
        &[val],
        vstack,
        exc_block,
    );
    emit_val_free(b, env, p_ctx, slot, free_off, val);
    let ou = sload(b, slot, scratch0_off);
    let ot = sload(b, slot, scratch0_off + 8);
    let nu = sload(b, slot, scratch1_off);
    let nt = sload(b, slot, scratch1_off + 8);
    b.ins()
        .jump(done_blk, &[ou.into(), ot.into(), nu.into(), nt.into()]);

    b.switch_to_block(done_blk);
    let p = b.block_params(done_blk);
    (
        StackVal::with_known(p[0], p[1], old_known),
        StackVal::with_known(p[2], p[3], new_known),
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn emit_val_binary_op(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    lhs: StackVal,
    rhs: StackVal,
    op: Op,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    emit_val_binary_op_ext(
        b,
        env,
        p_ctx,
        slot,
        free_off,
        scratch0_off,
        scratch1_off,
        lhs,
        rhs,
        op,
        None,
        vstack,
        exc_block,
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_val_binary_op_ext(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    lhs: StackVal,
    rhs: StackVal,
    op: Op,
    in_place_lhs_loc: Option<i32>,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    let out_known = binary_result_tag(op, lhs.known, rhs.known);

    if lhs.known.is_numeric()
        && rhs.known.is_numeric()
        && (lhs.known.is_f64() || rhs.known.is_f64())
    {
        match op {
            Op::Add | Op::Sub | Op::Mul => {
                let d1 = emit_num_to_f64(b, lhs);
                let d2 = emit_num_to_f64(b, rhs);
                let r = match op {
                    Op::Add => b.ins().fadd(d1, d2),
                    Op::Sub => b.ins().fsub(d1, d2),
                    _ => b.ins().fmul(d1, d2),
                };
                let rbits = b.ins().bitcast(types::I64, MemFlagsData::new(), r);
                let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
                return StackVal::with_known(rbits, ftag, KnownTag::Imm(TAG_FLOAT64));
            }
            Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq => {
                let d1 = emit_num_to_f64(b, lhs);
                let d2 = emit_num_to_f64(b, rhs);
                let fcc = match op {
                    Op::Lt => FloatCC::LessThan,
                    Op::Lte => FloatCC::LessThanOrEqual,
                    Op::Gt => FloatCC::GreaterThan,
                    Op::Gte => FloatCC::GreaterThanOrEqual,
                    Op::Eq | Op::StrictEq => FloatCC::Equal,
                    _ => FloatCC::NotEqual,
                };
                let cmp = b.ins().fcmp(fcc, d1, d2);
                let ru = b.ins().uextend(types::I64, cmp);
                let btag = b.ins().iconst(types::I64, TAG_BOOL);
                return StackVal::with_known(ru, btag, KnownTag::Imm(TAG_BOOL));
            }
            _ => {}
        }
    }

    if lhs.known.is_numeric()
        && rhs.known.is_numeric()
        && !(lhs.known.is_int() && rhs.known.is_int())
        && matches!(op, Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar)
    {
        let a32 = emit_num_to_i32(b, lhs);
        let b32 = emit_num_to_i32(b, rhs);
        let r32 = match op {
            Op::And => b.ins().band(a32, b32),
            Op::Or => b.ins().bor(a32, b32),
            Op::Xor => b.ins().bxor(a32, b32),
            Op::Shl => {
                let sh = b.ins().band_imm_s(b32, 31);
                b.ins().ishl(a32, sh)
            }
            _ => {
                let sh = b.ins().band_imm_s(b32, 31);
                b.ins().sshr(a32, sh)
            }
        };
        let ru = b.ins().uextend(types::I64, r32);
        let itag = b.ins().iconst(types::I64, TAG_INT);
        return StackVal::with_known(ru, itag, KnownTag::Imm(TAG_INT));
    }

    if lhs.known.is_int() && rhs.known.is_int() {
        let a32 = b.ins().ireduce(types::I32, lhs.u);
        let b32 = b.ins().ireduce(types::I32, rhs.u);
        match op {
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar => {
                let r32 = match op {
                    Op::And => b.ins().band(a32, b32),
                    Op::Or => b.ins().bor(a32, b32),
                    Op::Xor => b.ins().bxor(a32, b32),
                    Op::Shl => {
                        let sh = b.ins().band_imm_s(b32, 31);
                        b.ins().ishl(a32, sh)
                    }
                    _ => {
                        let sh = b.ins().band_imm_s(b32, 31);
                        b.ins().sshr(a32, sh)
                    }
                };
                let ru = b.ins().uextend(types::I64, r32);
                let itag = b.ins().iconst(types::I64, TAG_INT);
                return StackVal::with_known(ru, itag, KnownTag::Imm(TAG_INT));
            }
            Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq => {
                let cc = match op {
                    Op::Lt => IntCC::SignedLessThan,
                    Op::Lte => IntCC::SignedLessThanOrEqual,
                    Op::Gt => IntCC::SignedGreaterThan,
                    Op::Gte => IntCC::SignedGreaterThanOrEqual,
                    Op::Eq | Op::StrictEq => IntCC::Equal,
                    _ => IntCC::NotEqual,
                };
                let cmp = b.ins().icmp(cc, a32, b32);
                let ru = b.ins().uextend(types::I64, cmp);
                let btag = b.ins().iconst(types::I64, TAG_BOOL);
                return StackVal::with_known(ru, btag, KnownTag::Imm(TAG_BOOL));
            }
            _ => {}
        }
    }

    let slow_opcode = match op {
        Op::Add => sys::QJSJitOp_QJS_OP_add as i32,
        Op::Sub => sys::QJSJitOp_QJS_OP_sub as i32,
        Op::Mul => sys::QJSJitOp_QJS_OP_mul as i32,
        Op::Div => sys::QJSJitOp_QJS_OP_div as i32,
        Op::Mod => sys::QJSJitOp_QJS_OP_mod as i32,
        Op::Pow => sys::QJSJitOp_QJS_OP_pow as i32,
        Op::Shl => sys::QJSJitOp_QJS_OP_shl as i32,
        Op::Sar => sys::QJSJitOp_QJS_OP_sar as i32,
        Op::Shr => sys::QJSJitOp_QJS_OP_shr as i32,
        Op::And => sys::QJSJitOp_QJS_OP_and as i32,
        Op::Or => sys::QJSJitOp_QJS_OP_or as i32,
        Op::Xor => sys::QJSJitOp_QJS_OP_xor as i32,
        Op::Lt => sys::QJSJitOp_QJS_OP_lt as i32,
        Op::Lte => sys::QJSJitOp_QJS_OP_lte as i32,
        Op::Gt => sys::QJSJitOp_QJS_OP_gt as i32,
        Op::Gte => sys::QJSJitOp_QJS_OP_gte as i32,
        Op::Eq => sys::QJSJitOp_QJS_OP_eq as i32,
        Op::Neq => sys::QJSJitOp_QJS_OP_neq as i32,
        Op::StrictEq => sys::QJSJitOp_QJS_OP_strict_eq as i32,
        Op::StrictNeq => sys::QJSJitOp_QJS_OP_strict_neq as i32,
        Op::In => sys::QJSJitOp_QJS_OP_in as i32,
        _ => unreachable!(),
    };

    let done_blk = b.create_block();
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    if matches!(op, Op::Div) {
        let div_num_blk = b.create_block();
        if lhs.known.is_numeric() && rhs.known.is_numeric() {
            b.ins().jump(div_num_blk, &[]);
        } else {
            let slow_blk = b.create_block();
            b.set_cold_block(slow_blk);
            let n1 = emit_is_numeric_tag(b, lhs);
            let n2 = emit_is_numeric_tag(b, rhs);
            let both_num = b.ins().band(n1, n2);
            b.ins().brif(both_num, div_num_blk, &[], slow_blk, &[]);

            b.switch_to_block(slow_blk);
            emit_binary_slow_call(
                b,
                env,
                p_ctx,
                slot,
                free_off,
                scratch0_off,
                scratch1_off,
                lhs,
                rhs,
                slow_opcode,
                in_place_lhs_loc,
                vstack,
                exc_block,
                done_blk,
            );
        }

        b.switch_to_block(div_num_blk);
        let d1 = emit_num_to_f64(b, lhs);
        let d2 = emit_num_to_f64(b, rhs);
        let d = b.ins().fdiv(d1, d2);
        let bits = b.ins().bitcast(types::I64, MemFlagsData::new(), d);
        let not_neg_zero = b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, bits, (-0.0f64).to_bits() as i64);
        let min_f = b.ins().f64const(i32::MIN as f64);
        let max_f = b.ins().f64const(i32::MAX as f64);
        let ge_min = b.ins().fcmp(FloatCC::GreaterThanOrEqual, d, min_f);
        let le_max = b.ins().fcmp(FloatCC::LessThanOrEqual, d, max_f);
        let in_range = b.ins().band(ge_min, le_max);
        let can_conv = b.ins().band(not_neg_zero, in_range);

        let check_exact_blk = b.create_block();
        let float_res_blk = b.create_block();
        let int_res_blk = b.create_block();
        b.ins()
            .brif(can_conv, check_exact_blk, &[], float_res_blk, &[]);

        b.switch_to_block(check_exact_blk);
        let i32_v = b.ins().fcvt_to_sint(types::I32, d);
        let back = b.ins().fcvt_from_sint(types::F64, i32_v);
        let is_exact = b.ins().fcmp(FloatCC::Equal, d, back);
        b.ins().brif(is_exact, int_res_blk, &[], float_res_blk, &[]);

        b.switch_to_block(int_res_blk);
        let iu = b.ins().uextend(types::I64, i32_v);
        let itag = b.ins().iconst(types::I64, TAG_INT);
        b.ins().jump(done_blk, &[iu.into(), itag.into()]);

        b.switch_to_block(float_res_blk);
        let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
        b.ins().jump(done_blk, &[bits.into(), ftag.into()]);

        b.switch_to_block(done_blk);
        let p = b.block_params(done_blk);
        return StackVal::with_known(p[0], p[1], out_known);
    }

    if matches!(op, Op::Pow | Op::In) {
        emit_binary_slow_call(
            b,
            env,
            p_ctx,
            slot,
            free_off,
            scratch0_off,
            scratch1_off,
            lhs,
            rhs,
            slow_opcode,
            in_place_lhs_loc,
            vstack,
            exc_block,
            done_blk,
        );
        b.switch_to_block(done_blk);
        let p = b.block_params(done_blk);
        return StackVal::with_known(p[0], p[1], out_known);
    }

    let slow_blk = b.create_block();
    b.set_cold_block(slow_blk);

    let has_float_path = matches!(
        op,
        Op::Add
            | Op::Sub
            | Op::Mul
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Shl
            | Op::Sar
            | Op::Shr
            | Op::Lt
            | Op::Lte
            | Op::Gt
            | Op::Gte
            | Op::Eq
            | Op::Neq
            | Op::StrictEq
            | Op::StrictNeq
    );

    let int_blk = b.create_block();
    let non_int_blk = if has_float_path {
        b.create_block()
    } else {
        slow_blk
    };

    if lhs.known.is_int() && rhs.known.is_int() {
        b.ins().jump(int_blk, &[]);
    } else {
        let i1 = if lhs.known.is_int() {
            b.ins().iconst(types::I8, 1)
        } else {
            b.ins().icmp_imm_s(IntCC::Equal, lhs.tag, TAG_INT)
        };
        let i2 = if rhs.known.is_int() {
            b.ins().iconst(types::I8, 1)
        } else {
            b.ins().icmp_imm_s(IntCC::Equal, rhs.tag, TAG_INT)
        };
        let both_int = b.ins().band(i1, i2);
        b.ins().brif(both_int, int_blk, &[], non_int_blk, &[]);
    }

    b.switch_to_block(int_blk);
    let a32 = b.ins().ireduce(types::I32, lhs.u);
    let b32 = b.ins().ireduce(types::I32, rhs.u);
    match op {
        Op::Add | Op::Sub | Op::Mul => {
            let a64 = b.ins().sextend(types::I64, a32);
            let b64 = b.ins().sextend(types::I64, b32);
            let r64 = match op {
                Op::Add => b.ins().iadd(a64, b64),
                Op::Sub => b.ins().isub(a64, b64),
                _ => b.ins().imul(a64, b64),
            };
            if matches!(op, Op::Mul) {
                let is_zero = b.ins().icmp_imm_s(IntCC::Equal, r64, 0);
                let or_ab = b.ins().bor(a32, b32);
                let has_neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, or_ab, 0);
                let neg_zero = b.ins().band(is_zero, has_neg);
                let nz_blk = b.create_block();
                let check_fit_blk = b.create_block();
                b.set_cold_block(nz_blk);
                b.ins().brif(neg_zero, nz_blk, &[], check_fit_blk, &[]);

                b.switch_to_block(nz_blk);
                let nz_bits = b.ins().iconst(types::I64, (-0.0f64).to_bits() as i64);
                let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
                b.ins().jump(done_blk, &[nz_bits.into(), ftag.into()]);

                b.switch_to_block(check_fit_blk);
            }
            let r32 = b.ins().ireduce(types::I32, r64);
            let back = b.ins().sextend(types::I64, r32);
            let fits = b.ins().icmp(IntCC::Equal, r64, back);
            let ok_blk = b.create_block();
            let ovf_blk = b.create_block();
            b.set_cold_block(ovf_blk);
            b.ins().brif(fits, ok_blk, &[], ovf_blk, &[]);

            b.switch_to_block(ok_blk);
            let ru = b.ins().uextend(types::I64, r32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[ru.into(), itag.into()]);

            b.switch_to_block(ovf_blk);
            let f = b.ins().fcvt_from_sint(types::F64, r64);
            let fbits = b.ins().bitcast(types::I64, MemFlagsData::new(), f);
            let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[fbits.into(), ftag.into()]);
        }
        Op::Mod => {
            let b_pos = b.ins().icmp_imm_s(IntCC::SignedGreaterThan, b32, 0);
            let a_nonneg = b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, a32, 0);
            let safe = b.ins().band(b_pos, a_nonneg);
            let ok_blk = b.create_block();
            b.ins().brif(safe, ok_blk, &[], slow_blk, &[]);
            b.switch_to_block(ok_blk);
            let rem = b.ins().srem(a32, b32);
            let ru = b.ins().uextend(types::I64, rem);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[ru.into(), itag.into()]);
        }
        Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar => {
            let r32 = match op {
                Op::And => b.ins().band(a32, b32),
                Op::Or => b.ins().bor(a32, b32),
                Op::Xor => b.ins().bxor(a32, b32),
                Op::Shl => {
                    let sh = b.ins().band_imm_s(b32, 31);
                    b.ins().ishl(a32, sh)
                }
                _ => {
                    let sh = b.ins().band_imm_s(b32, 31);
                    b.ins().sshr(a32, sh)
                }
            };
            let ru = b.ins().uextend(types::I64, r32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[ru.into(), itag.into()]);
        }
        Op::Shr => {
            let sh = b.ins().band_imm_s(b32, 31);
            let r32 = b.ins().ushr(a32, sh);
            let neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, r32, 0);
            let hi_blk = b.create_block();
            let lo_blk = b.create_block();
            b.set_cold_block(hi_blk);
            b.ins().brif(neg, hi_blk, &[], lo_blk, &[]);

            b.switch_to_block(hi_blk);
            let f = b.ins().fcvt_from_uint(types::F64, r32);
            let fbits = b.ins().bitcast(types::I64, MemFlagsData::new(), f);
            let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
            b.ins().jump(done_blk, &[fbits.into(), ftag.into()]);

            b.switch_to_block(lo_blk);
            let ru = b.ins().uextend(types::I64, r32);
            let itag = b.ins().iconst(types::I64, TAG_INT);
            b.ins().jump(done_blk, &[ru.into(), itag.into()]);
        }
        _ => {
            let cc = match op {
                Op::Lt => IntCC::SignedLessThan,
                Op::Lte => IntCC::SignedLessThanOrEqual,
                Op::Gt => IntCC::SignedGreaterThan,
                Op::Gte => IntCC::SignedGreaterThanOrEqual,
                Op::Eq | Op::StrictEq => IntCC::Equal,
                _ => IntCC::NotEqual,
            };
            let cmp = b.ins().icmp(cc, a32, b32);
            let ru = b.ins().uextend(types::I64, cmp);
            let btag = b.ins().iconst(types::I64, TAG_BOOL);
            b.ins().jump(done_blk, &[ru.into(), btag.into()]);
        }
    }

    if has_float_path {
        b.switch_to_block(non_int_blk);
        let float_blk = b.create_block();
        let after_float_blk = if matches!(op, Op::StrictEq | Op::StrictNeq) {
            b.create_block()
        } else {
            slow_blk
        };

        if lhs.known.is_numeric() && rhs.known.is_numeric() {
            b.ins().jump(float_blk, &[]);
        } else {
            let n1 = emit_is_numeric_tag(b, lhs);
            let n2 = emit_is_numeric_tag(b, rhs);
            let both_num = b.ins().band(n1, n2);
            b.ins().brif(both_num, float_blk, &[], after_float_blk, &[]);
        }

        b.switch_to_block(float_blk);
        match op {
            Op::Add | Op::Sub | Op::Mul => {
                let d1 = emit_num_to_f64(b, lhs);
                let d2 = emit_num_to_f64(b, rhs);
                let r = match op {
                    Op::Add => b.ins().fadd(d1, d2),
                    Op::Sub => b.ins().fsub(d1, d2),
                    _ => b.ins().fmul(d1, d2),
                };
                let rbits = b.ins().bitcast(types::I64, MemFlagsData::new(), r);
                let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
                b.ins().jump(done_blk, &[rbits.into(), ftag.into()]);
            }
            Op::And | Op::Or | Op::Xor | Op::Shl | Op::Sar => {
                let a32 = emit_num_to_i32(b, lhs);
                let b32 = emit_num_to_i32(b, rhs);
                let r32 = match op {
                    Op::And => b.ins().band(a32, b32),
                    Op::Or => b.ins().bor(a32, b32),
                    Op::Xor => b.ins().bxor(a32, b32),
                    Op::Shl => {
                        let sh = b.ins().band_imm_s(b32, 31);
                        b.ins().ishl(a32, sh)
                    }
                    _ => {
                        let sh = b.ins().band_imm_s(b32, 31);
                        b.ins().sshr(a32, sh)
                    }
                };
                let ru = b.ins().uextend(types::I64, r32);
                let itag = b.ins().iconst(types::I64, TAG_INT);
                b.ins().jump(done_blk, &[ru.into(), itag.into()]);
            }
            Op::Shr => {
                let a32 = emit_num_to_i32(b, lhs);
                let b32 = emit_num_to_i32(b, rhs);
                let sh = b.ins().band_imm_s(b32, 31);
                let r32 = b.ins().ushr(a32, sh);
                let neg = b.ins().icmp_imm_s(IntCC::SignedLessThan, r32, 0);
                let hi_blk = b.create_block();
                let lo_blk = b.create_block();
                b.set_cold_block(hi_blk);
                b.ins().brif(neg, hi_blk, &[], lo_blk, &[]);

                b.switch_to_block(hi_blk);
                let f = b.ins().fcvt_from_uint(types::F64, r32);
                let fbits = b.ins().bitcast(types::I64, MemFlagsData::new(), f);
                let ftag = b.ins().iconst(types::I64, TAG_FLOAT64);
                b.ins().jump(done_blk, &[fbits.into(), ftag.into()]);

                b.switch_to_block(lo_blk);
                let ru = b.ins().uextend(types::I64, r32);
                let itag = b.ins().iconst(types::I64, TAG_INT);
                b.ins().jump(done_blk, &[ru.into(), itag.into()]);
            }
            _ => {
                let d1 = emit_num_to_f64(b, lhs);
                let d2 = emit_num_to_f64(b, rhs);
                let fcc = match op {
                    Op::Lt => FloatCC::LessThan,
                    Op::Lte => FloatCC::LessThanOrEqual,
                    Op::Gt => FloatCC::GreaterThan,
                    Op::Gte => FloatCC::GreaterThanOrEqual,
                    Op::Eq | Op::StrictEq => FloatCC::Equal,
                    _ => FloatCC::NotEqual,
                };
                let cmp = b.ins().fcmp(fcc, d1, d2);
                let ru = b.ins().uextend(types::I64, cmp);
                let btag = b.ins().iconst(types::I64, TAG_BOOL);
                b.ins().jump(done_blk, &[ru.into(), btag.into()]);
            }
        }

        if matches!(op, Op::StrictEq | Op::StrictNeq) {
            b.switch_to_block(after_float_blk);
            let same_tag = b.ins().icmp(IntCC::Equal, lhs.tag, rhs.tag);
            let same_bits = b.ins().icmp(IntCC::Equal, lhs.u, rhs.u);
            let not_float = b.ins().icmp_imm_s(IntCC::NotEqual, lhs.tag, TAG_FLOAT64);
            let same = b.ins().band(same_tag, same_bits);
            let same = b.ins().band(same, not_float);
            let simple = |b: &mut FunctionBuilder, t: Value| {
                let is_obj = b.ins().icmp_imm_s(IntCC::Equal, t, TAG_OBJECT);
                let is_sym = b.ins().icmp_imm_s(IntCC::Equal, t, TAG_SYMBOL);
                let off = b.ins().iadd_imm_s(t, -TAG_BOOL);
                let prim = b.ins().icmp_imm_s(
                    IntCC::UnsignedLessThanOrEqual,
                    off,
                    TAG_UNDEFINED - TAG_BOOL,
                );
                let a = b.ins().bor(is_obj, is_sym);
                b.ins().bor(a, prim)
            };
            let s1 = simple(b, lhs.tag);
            let s2 = simple(b, rhs.tag);
            let both_simple = b.ins().band(s1, s2);
            let known = b.ins().bor(same, both_simple);
            let known_blk = b.create_block();
            b.ins().brif(known, known_blk, &[], slow_blk, &[]);

            b.switch_to_block(known_blk);
            let res = if matches!(op, Op::StrictNeq) {
                b.ins().bxor_imm_s(same, 1)
            } else {
                same
            };
            emit_val_free(b, env, p_ctx, slot, free_off, lhs);
            emit_val_free(b, env, p_ctx, slot, free_off, rhs);
            let ru = b.ins().uextend(types::I64, res);
            let btag = b.ins().iconst(types::I64, TAG_BOOL);
            b.ins().jump(done_blk, &[ru.into(), btag.into()]);
        }
    }

    b.switch_to_block(slow_blk);
    emit_binary_slow_call(
        b,
        env,
        p_ctx,
        slot,
        free_off,
        scratch0_off,
        scratch1_off,
        lhs,
        rhs,
        slow_opcode,
        in_place_lhs_loc,
        vstack,
        exc_block,
        done_blk,
    );

    b.switch_to_block(done_blk);
    let p = b.block_params(done_blk);
    StackVal::with_known(p[0], p[1], out_known)
}

#[allow(clippy::too_many_arguments)]
fn emit_binary_slow_call(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    lhs: StackVal,
    rhs: StackVal,
    slow_opcode: i32,
    in_place_lhs_loc: Option<i32>,
    vstack: &[StackVal],
    exc_block: Block,
    done_blk: Block,
) {
    if in_place_lhs_loc.is_some() || lhs.borrowed {
        emit_val_dup(b, env.rc_off, lhs);
    }
    if rhs.borrowed {
        emit_val_dup(b, env.rc_off, rhs);
    }
    store_slot_val(b, slot, scratch0_off, lhs);
    store_slot_val(b, slot, scratch1_off, rhs);
    let lhs_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch0_off);
    let rhs_ptr = b.ins().stack_addr(env.ptr_ty, slot, scratch1_off);
    let op_v = b.ins().iconst(types::I32, slow_opcode as i64);
    let c = b
        .ins()
        .call(env.f.f_bin_slow, &[p_ctx, op_v, lhs_ptr, rhs_ptr, lhs_ptr]);
    let err = b.inst_results(c)[0];
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
    if let Some(loff) = in_place_lhs_loc {
        emit_free_slot(b, env, p_ctx, slot, loff);
    }
    let ru = sload(b, slot, scratch0_off);
    let rt = sload(b, slot, scratch0_off + 8);
    b.ins().jump(done_blk, &[ru.into(), rt.into()]);
}

#[allow(clippy::too_many_arguments)]
fn emit_shape_slot_guard(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    sh: Value,
    idx_u32: Value,
    atom: u32,
    flags_mask: u32,
    flags_expected: u32,
    hit_blk: Block,
    miss_blk: Block,
) {
    let ptr_ty = env.ptr_ty;
    let l = &env.layout;
    let mflags = MemFlagsData::trusted();

    let prop_cnt = b
        .ins()
        .load(types::I32, mflags, sh, l.shape_prop_count_off as i32);
    let in_bounds = b.ins().icmp(IntCC::UnsignedLessThan, idx_u32, prop_cnt);
    let check_prop_blk = b.create_block();
    b.ins().brif(in_bounds, check_prop_blk, &[], miss_blk, &[]);

    b.switch_to_block(check_prop_blk);
    let hash_mask32 = b
        .ins()
        .load(types::I32, mflags, sh, l.shape_prop_hash_mask_off as i32);
    let hash_mask = b.ins().uextend(ptr_ty, hash_mask32);
    let hash_size = b.ins().iadd_imm_s(hash_mask, 1);
    let hash_bytes = b.ins().ishl_imm_s(hash_size, 2);
    let idx_ptr = b.ins().uextend(ptr_ty, idx_u32);
    let prs_off = b.ins().ishl_imm_s(idx_ptr, 3);
    let off_total = b.ins().iadd(hash_bytes, prs_off);
    let prs_ptr = b.ins().iadd(sh, off_total);
    let base_off = l.shape_hash_table_off as i32;

    let prs_atom = b.ins().load(types::I32, mflags, prs_ptr, base_off + 4);
    let prs_word0 = b.ins().load(types::I32, mflags, prs_ptr, base_off);
    let atom_ok = b.ins().icmp_imm_s(IntCC::Equal, prs_atom, atom as i64);
    let masked = b.ins().band_imm_s(prs_word0, flags_mask as i64);
    let flags_ok = b
        .ins()
        .icmp_imm_s(IntCC::Equal, masked, flags_expected as i64);
    let hit = b.ins().band(atom_ok, flags_ok);
    b.ins().brif(hit, hit_blk, &[], miss_blk, &[]);
}

#[allow(clippy::too_many_arguments)]
fn emit_val_get_var_ic(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    atom: u32,
    throw_ref_error: bool,
    next_cache: &mut usize,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    let cache_idx = *next_cache;
    *next_cache += 1;
    let ptr_ty = env.ptr_ty;

    if env.caches.is_null() {
        let out_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
        let atom_v = b.ins().iconst(types::I32, atom as i64);
        let callee = if throw_ref_error {
            env.f.f_get_var
        } else {
            env.f.f_get_var_undef
        };
        let c = b.ins().call(callee, &[p_ctx, atom_v, out_ptr]);
        let err = b.inst_results(c)[0];
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
        return load_slot_val(b, slot, scratch0_off, KnownTag::Unknown);
    }

    let l = &env.layout;
    let mflags = MemFlagsData::trusted();
    let cache_addr = unsafe { env.caches.add(cache_idx) } as usize as i64;
    let cache_ptr = b.ins().iconst(ptr_ty, cache_addr);

    if env.lean {
        let out_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
        let atom_v = b.ins().iconst(types::I32, atom as i64);
        let throw_v = b.ins().iconst(types::I32, throw_ref_error as i64);
        let c = b.ins().call(
            env.f.f_get_var_cached,
            &[p_ctx, atom_v, out_ptr, cache_ptr, throw_v],
        );
        let err = b.inst_results(c)[0];
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
        return load_slot_val(b, slot, scratch0_off, KnownTag::Unknown);
    }

    let gobj_blk = b.create_block();
    let gobj_slot_blk = b.create_block();
    let gobj_hit_blk = b.create_block();
    let check_gvar_blk = b.create_block();
    let gvar_blk = b.create_block();
    let gvar_slot_blk = b.create_block();
    let gvar_hit_blk = b.create_block();
    let miss_blk = b.create_block();
    let done_blk = b.create_block();
    b.set_cold_block(miss_blk);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    let kind = b
        .ins()
        .uload8(types::I32, mflags, cache_ptr, l.cache_kind_off as i32);
    let is_gobj = b.ins().icmp_imm_s(IntCC::Equal, kind, JIT_CACHE_GLOBAL_OBJ);
    b.ins().brif(is_gobj, gobj_blk, &[], check_gvar_blk, &[]);

    // JIT_CACHE_GLOBAL_OBJ: fast read from `ctx->global_obj` (e.g. `Math`, `Int32Array`, `Object`)
    // guarded by unchanged `ctx->global_var_obj->shape->prop_count` (no lexical shadowing).
    b.switch_to_block(gobj_blk);
    let p_var_g = b
        .ins()
        .load(ptr_ty, mflags, p_ctx, l.ctx_global_var_obj_off as i32);
    let var_sh_g = b
        .ins()
        .load(ptr_ty, mflags, p_var_g, l.obj_shape_off as i32);
    let cur_var_cnt = b
        .ins()
        .load(types::I32, mflags, var_sh_g, l.shape_prop_count_off as i32);
    let cached_var_cnt = b.ins().load(
        types::I32,
        mflags,
        cache_ptr,
        l.cache_var_prop_count_off as i32,
    );
    let cnt_eq = b.ins().icmp(IntCC::Equal, cur_var_cnt, cached_var_cnt);
    let p_glob = b
        .ins()
        .load(ptr_ty, mflags, p_ctx, l.ctx_global_obj_off as i32);
    let glob_flags = b
        .ins()
        .uload8(types::I32, mflags, p_glob, l.obj_flags_off as i32);
    let glob_exotic = b.ins().band_imm_s(glob_flags, l.obj_is_exotic_mask as i64);
    let not_exotic = b.ins().icmp_imm_s(IntCC::Equal, glob_exotic, 0);
    let gobj_pre_ok = b.ins().band(cnt_eq, not_exotic);
    b.ins().brif(gobj_pre_ok, gobj_slot_blk, &[], miss_blk, &[]);

    b.switch_to_block(gobj_slot_blk);
    let glob_sh = b.ins().load(ptr_ty, mflags, p_glob, l.obj_shape_off as i32);
    let gobj_idx32 = b
        .ins()
        .load(types::I32, mflags, cache_ptr, l.cache_idx_off as i32);
    emit_shape_slot_guard(
        b,
        env,
        glob_sh,
        gobj_idx32,
        atom,
        l.shape_prop_flags_mask_get,
        0,
        gobj_hit_blk,
        miss_blk,
    );

    b.switch_to_block(gobj_hit_blk);
    let glob_props = b.ins().load(ptr_ty, mflags, p_glob, l.obj_prop_off as i32);
    let gobj_idx_ptr = b.ins().uextend(ptr_ty, gobj_idx32);
    let gobj_off = b.ins().ishl_imm_s(gobj_idx_ptr, 4);
    let gobj_val_ptr = b.ins().iadd(glob_props, gobj_off);
    let gu = b.ins().load(types::I64, mflags, gobj_val_ptr, 0);
    let gtag = b.ins().load(types::I64, mflags, gobj_val_ptr, 8);
    emit_val_dup(b, env.rc_off, StackVal::unknown(gu, gtag));
    b.ins().jump(done_blk, &[gu.into(), gtag.into()]);

    // JIT_CACHE_GLOBAL_VAR: fast read from `ctx->global_var_obj` (`let` / `const` / `var`).
    b.switch_to_block(check_gvar_blk);
    let is_gvar = b.ins().icmp_imm_s(IntCC::Equal, kind, JIT_CACHE_GLOBAL_VAR);
    b.ins().brif(is_gvar, gvar_blk, &[], miss_blk, &[]);

    b.switch_to_block(gvar_blk);
    let p_var = b
        .ins()
        .load(ptr_ty, mflags, p_ctx, l.ctx_global_var_obj_off as i32);
    let var_sh = b.ins().load(ptr_ty, mflags, p_var, l.obj_shape_off as i32);
    let gvar_idx32 = b
        .ins()
        .load(types::I32, mflags, cache_ptr, l.cache_idx_off as i32);
    emit_shape_slot_guard(
        b,
        env,
        var_sh,
        gvar_idx32,
        atom,
        l.shape_prop_flags_mask_get,
        0,
        gvar_slot_blk,
        miss_blk,
    );

    b.switch_to_block(gvar_slot_blk);
    let var_props = b.ins().load(ptr_ty, mflags, p_var, l.obj_prop_off as i32);
    let gvar_idx_ptr = b.ins().uextend(ptr_ty, gvar_idx32);
    let gvar_off = b.ins().ishl_imm_s(gvar_idx_ptr, 4);
    let gvar_val_ptr = b.ins().iadd(var_props, gvar_off);
    let vu = b.ins().load(types::I64, mflags, gvar_val_ptr, 0);
    let vtag = b.ins().load(types::I64, mflags, gvar_val_ptr, 8);
    let not_uninit = b.ins().icmp_imm_s(IntCC::NotEqual, vtag, TAG_UNINITIALIZED);
    b.ins().brif(not_uninit, gvar_hit_blk, &[], miss_blk, &[]);

    b.switch_to_block(gvar_hit_blk);
    emit_val_dup(b, env.rc_off, StackVal::unknown(vu, vtag));
    b.ins().jump(done_blk, &[vu.into(), vtag.into()]);

    b.switch_to_block(miss_blk);
    let out_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let atom_v = b.ins().iconst(types::I32, atom as i64);
    let throw_v = b.ins().iconst(types::I32, throw_ref_error as i64);
    let c = b.ins().call(
        env.f.f_get_var_cached,
        &[p_ctx, atom_v, out_ptr, cache_ptr, throw_v],
    );
    let err = b.inst_results(c)[0];
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
    let mu = sload(b, slot, scratch0_off);
    let mtag = sload(b, slot, scratch0_off + 8);
    b.ins().jump(done_blk, &[mu.into(), mtag.into()]);

    b.switch_to_block(done_blk);
    let p = b.block_params(done_blk);
    StackVal::unknown(p[0], p[1])
}

#[allow(clippy::too_many_arguments)]
fn emit_val_get_field_ic(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    obj: StackVal,
    atom: u32,
    consume_obj: bool,
    next_cache: &mut usize,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    require_owned(!consume_obj || !obj.borrowed);
    let cache_idx = *next_cache;
    *next_cache += 1;
    let ptr_ty = env.ptr_ty;

    if env.caches.is_null() || env.lean || obj.known.is_non_ref() {
        store_slot_val(b, slot, scratch0_off, obj);
        let out_off = if consume_obj {
            scratch0_off
        } else {
            scratch1_off
        };
        let obj_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
        let out_ptr = b.ins().stack_addr(ptr_ty, slot, out_off);
        let atom_v = b.ins().iconst(types::I32, atom as i64);
        let c = if env.caches.is_null() {
            b.ins()
                .call(env.f.f_get_field, &[p_ctx, obj_ptr, atom_v, out_ptr])
        } else {
            let cache_addr = unsafe { env.caches.add(cache_idx) } as usize as i64;
            let cache_ptr = b.ins().iconst(ptr_ty, cache_addr);
            b.ins().call(
                env.f.f_get_field_cached,
                &[p_ctx, obj_ptr, atom_v, out_ptr, cache_ptr],
            )
        };
        let err = b.inst_results(c)[0];
        let extra: &[StackVal] = if consume_obj { &[obj] } else { &[] };
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, extra, vstack, exc_block);
        return load_slot_val(b, slot, out_off, KnownTag::Unknown);
    }

    let l = &env.layout;
    let mflags = MemFlagsData::trusted();
    let cache_addr = unsafe { env.caches.add(cache_idx) } as usize as i64;
    let cache_ptr = b.ins().iconst(ptr_ty, cache_addr);

    let obj_blk = b.create_block();
    let own_blk = b.create_block();
    let own_slot_blk = b.create_block();
    let own_hit_blk = b.create_block();
    let check_proto_blk = b.create_block();
    let proto_blk = b.create_block();
    let proto_slot_blk = b.create_block();
    let proto_hit_blk = b.create_block();
    let miss_blk = b.create_block();
    let done_blk = b.create_block();
    b.set_cold_block(miss_blk);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, obj.tag, TAG_OBJECT);
    b.ins().brif(is_obj, obj_blk, &[], miss_blk, &[]);

    b.switch_to_block(obj_blk);
    let kind = b
        .ins()
        .uload8(types::I32, mflags, cache_ptr, l.cache_kind_off as i32);
    let sh = b.ins().load(ptr_ty, mflags, obj.u, l.obj_shape_off as i32);
    let cached_sh = b
        .ins()
        .load(ptr_ty, mflags, cache_ptr, l.cache_shape_off as i32);
    let idx32 = b
        .ins()
        .load(types::I32, mflags, cache_ptr, l.cache_idx_off as i32);
    let is_own = b.ins().icmp_imm_s(IntCC::Equal, kind, JIT_CACHE_OWN);
    b.ins().brif(is_own, own_blk, &[], check_proto_blk, &[]);

    // Two-stage JIT_CACHE_OWN:
    // Stage 1: Single pointer compare against pinned hashed `JSShape*` (`p->shape != NULL`).
    // Stage 2: Polymorphic / unhashed slot guard fallback without calling into C.
    b.switch_to_block(own_blk);
    let sh_eq = b.ins().icmp(IntCC::Equal, sh, cached_sh);
    b.ins().brif(sh_eq, own_hit_blk, &[], own_slot_blk, &[]);

    b.switch_to_block(own_slot_blk);
    emit_shape_slot_guard(
        b,
        env,
        sh,
        idx32,
        atom,
        l.shape_prop_flags_mask_get,
        0,
        own_hit_blk,
        miss_blk,
    );

    b.switch_to_block(own_hit_blk);
    let prop_base = b.ins().load(ptr_ty, mflags, obj.u, l.obj_prop_off as i32);
    let idx_ptr = b.ins().uextend(ptr_ty, idx32);
    let val_off = b.ins().ishl_imm_s(idx_ptr, 4);
    let val_ptr = b.ins().iadd(prop_base, val_off);
    let ru = b.ins().load(types::I64, mflags, val_ptr, 0);
    let rtag = b.ins().load(types::I64, mflags, val_ptr, 8);
    emit_val_dup(b, env.rc_off, StackVal::unknown(ru, rtag));
    if consume_obj {
        emit_known_ref_free(b, env, p_ctx, slot, free_off, obj.u, obj.tag);
    }
    b.ins().jump(done_blk, &[ru.into(), rtag.into()]);

    // JIT_CACHE_PROTO: receiver shape matches pinned hashed shape, shape lookup is valid
    // (`!is_exotic || fast_array`), and prototype holds plain data property `atom` at `idx32`.
    b.switch_to_block(check_proto_blk);
    let is_proto = b.ins().icmp_imm_s(IntCC::Equal, kind, JIT_CACHE_PROTO);
    let proto_sh_eq = b.ins().icmp(IntCC::Equal, sh, cached_sh);
    let proto_cand = b.ins().band(is_proto, proto_sh_eq);
    b.ins().brif(proto_cand, proto_blk, &[], miss_blk, &[]);

    b.switch_to_block(proto_blk);
    let obj_flags = b
        .ins()
        .uload8(types::I32, mflags, obj.u, l.obj_flags_off as i32);
    let is_ex = b.ins().band_imm_s(obj_flags, l.obj_is_exotic_mask as i64);
    let not_ex = b.ins().icmp_imm_s(IntCC::Equal, is_ex, 0);
    let is_fa = b.ins().band_imm_s(obj_flags, l.obj_fast_array_mask as i64);
    let fa_ok = b.ins().icmp_imm_s(IntCC::NotEqual, is_fa, 0);
    let lookup_ok = b.ins().bor(not_ex, fa_ok);
    let proto = b.ins().load(ptr_ty, mflags, sh, l.shape_proto_off as i32);
    let has_proto = b.ins().icmp_imm_s(IntCC::NotEqual, proto, 0);
    let proto_ok = b.ins().band(lookup_ok, has_proto);
    b.ins().brif(proto_ok, proto_slot_blk, &[], miss_blk, &[]);

    b.switch_to_block(proto_slot_blk);
    let proto_sh = b.ins().load(ptr_ty, mflags, proto, l.obj_shape_off as i32);
    emit_shape_slot_guard(
        b,
        env,
        proto_sh,
        idx32,
        atom,
        l.shape_prop_flags_mask_get,
        0,
        proto_hit_blk,
        miss_blk,
    );

    b.switch_to_block(proto_hit_blk);
    let p_props = b.ins().load(ptr_ty, mflags, proto, l.obj_prop_off as i32);
    let p_idx_ptr = b.ins().uextend(ptr_ty, idx32);
    let p_off = b.ins().ishl_imm_s(p_idx_ptr, 4);
    let p_val_ptr = b.ins().iadd(p_props, p_off);
    let pru = b.ins().load(types::I64, mflags, p_val_ptr, 0);
    let prtag = b.ins().load(types::I64, mflags, p_val_ptr, 8);
    emit_val_dup(b, env.rc_off, StackVal::unknown(pru, prtag));
    if consume_obj {
        emit_known_ref_free(b, env, p_ctx, slot, free_off, obj.u, obj.tag);
    }
    b.ins().jump(done_blk, &[pru.into(), prtag.into()]);

    b.switch_to_block(miss_blk);
    store_slot_val(b, slot, scratch0_off, obj);
    let out_off = if consume_obj {
        scratch0_off
    } else {
        scratch1_off
    };
    let obj_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let out_ptr = b.ins().stack_addr(ptr_ty, slot, out_off);
    let atom_v = b.ins().iconst(types::I32, atom as i64);
    let c = b.ins().call(
        env.f.f_get_field_cached,
        &[p_ctx, obj_ptr, atom_v, out_ptr, cache_ptr],
    );
    let err = b.inst_results(c)[0];
    let extra: &[StackVal] = if consume_obj { &[obj] } else { &[] };
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, extra, vstack, exc_block);
    let mu = sload(b, slot, out_off);
    let mtag = sload(b, slot, out_off + 8);
    b.ins().jump(done_blk, &[mu.into(), mtag.into()]);

    b.switch_to_block(done_blk);
    let p = b.block_params(done_blk);
    StackVal::unknown(p[0], p[1])
}

#[allow(clippy::too_many_arguments)]
fn emit_val_put_field_ic(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    obj: StackVal,
    atom: u32,
    val: StackVal,
    next_cache: &mut usize,
    vstack: &[StackVal],
    exc_block: Block,
) {
    require_owned(!val.borrowed);
    let cache_idx = *next_cache;
    *next_cache += 1;
    let ptr_ty = env.ptr_ty;

    if env.caches.is_null() || obj.known.is_non_ref() {
        if obj.borrowed {
            emit_val_dup(b, env.rc_off, obj);
        }
        store_slot_val(b, slot, scratch0_off, obj);
        store_slot_val(b, slot, scratch1_off, val);
        let obj_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
        let val_ptr = b.ins().stack_addr(ptr_ty, slot, scratch1_off);
        let atom_v = b.ins().iconst(types::I32, atom as i64);
        let c = if env.caches.is_null() {
            b.ins()
                .call(env.f.f_put_field, &[p_ctx, obj_ptr, atom_v, val_ptr])
        } else {
            let cache_addr = unsafe { env.caches.add(cache_idx) } as usize as i64;
            let cache_ptr = b.ins().iconst(ptr_ty, cache_addr);
            b.ins().call(
                env.f.f_put_field_cached,
                &[p_ctx, obj_ptr, atom_v, val_ptr, cache_ptr],
            )
        };
        let err = b.inst_results(c)[0];
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
        return;
    }

    let l = &env.layout;
    let mflags = MemFlagsData::trusted();
    let cache_addr = unsafe { env.caches.add(cache_idx) } as usize as i64;
    let cache_ptr = b.ins().iconst(ptr_ty, cache_addr);

    let obj_blk = b.create_block();
    let own_blk = b.create_block();
    let own_slot_blk = b.create_block();
    let own_hit_blk = b.create_block();
    let miss_blk = b.create_block();
    let done_blk = b.create_block();
    b.set_cold_block(miss_blk);

    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, obj.tag, TAG_OBJECT);
    b.ins().brif(is_obj, obj_blk, &[], miss_blk, &[]);

    b.switch_to_block(obj_blk);
    let kind = b
        .ins()
        .uload8(types::I32, mflags, cache_ptr, l.cache_kind_off as i32);
    let is_own = b.ins().icmp_imm_s(IntCC::Equal, kind, JIT_CACHE_OWN);
    b.ins().brif(is_own, own_blk, &[], miss_blk, &[]);

    b.switch_to_block(own_blk);
    let sh = b.ins().load(ptr_ty, mflags, obj.u, l.obj_shape_off as i32);
    let cached_sh = b
        .ins()
        .load(ptr_ty, mflags, cache_ptr, l.cache_shape_off as i32);
    let idx32 = b
        .ins()
        .load(types::I32, mflags, cache_ptr, l.cache_idx_off as i32);
    let sh_eq = b.ins().icmp(IntCC::Equal, sh, cached_sh);
    b.ins().brif(sh_eq, own_hit_blk, &[], own_slot_blk, &[]);

    b.switch_to_block(own_slot_blk);
    emit_shape_slot_guard(
        b,
        env,
        sh,
        idx32,
        atom,
        l.shape_prop_flags_mask_put,
        l.shape_prop_flags_val_put,
        own_hit_blk,
        miss_blk,
    );

    b.switch_to_block(own_hit_blk);
    let prop_base = b.ins().load(ptr_ty, mflags, obj.u, l.obj_prop_off as i32);
    let idx_ptr = b.ins().uextend(ptr_ty, idx32);
    let prop_off = b.ins().ishl_imm_s(idx_ptr, 4);
    let prop_ptr = b.ins().iadd(prop_base, prop_off);
    let old_u = b.ins().load(types::I64, mflags, prop_ptr, 0);
    let old_tag = b.ins().load(types::I64, mflags, prop_ptr, 8);
    b.ins().store(mflags, val.u, prop_ptr, 0);
    b.ins().store(mflags, val.tag, prop_ptr, 8);
    emit_val_free(
        b,
        env,
        p_ctx,
        slot,
        free_off,
        StackVal::unknown(old_u, old_tag),
    );
    if !obj.borrowed {
        emit_known_ref_free(b, env, p_ctx, slot, free_off, obj.u, obj.tag);
    }
    b.ins().jump(done_blk, &[]);

    b.switch_to_block(miss_blk);
    if obj.borrowed {
        emit_val_dup(b, env.rc_off, obj);
    }
    store_slot_val(b, slot, scratch0_off, obj);
    store_slot_val(b, slot, scratch1_off, val);
    let obj_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let val_ptr = b.ins().stack_addr(ptr_ty, slot, scratch1_off);
    let atom_v = b.ins().iconst(types::I32, atom as i64);
    let c = b.ins().call(
        env.f.f_put_field_cached,
        &[p_ctx, obj_ptr, atom_v, val_ptr, cache_ptr],
    );
    let err = b.inst_results(c)[0];
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
    b.ins().jump(done_blk, &[]);

    b.switch_to_block(done_blk);
}

#[allow(clippy::too_many_arguments)]
fn emit_val_get_array_el(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    scratch1_off: i32,
    obj: StackVal,
    idx: StackVal,
    consume_obj: bool,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    require_owned(!consume_obj || !obj.borrowed);
    let ptr_ty = env.ptr_ty;
    let l = &env.layout;
    let mf = MemFlagsData::trusted();

    if obj.known.is_non_ref() || idx.known.is_never_int() {
        if idx.borrowed {
            emit_val_dup(b, env.rc_off, idx);
        }
        let idx_owned = idx.unborrowed();
        let out_off = if consume_obj {
            scratch0_off
        } else {
            scratch0_off + (2 * JSVAL_SIZE) as i32
        };
        store_slot_val(b, slot, scratch0_off, obj);
        store_slot_val(b, slot, scratch1_off, idx_owned);
        let obj_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
        let idx_ptr = b.ins().stack_addr(ptr_ty, slot, scratch1_off);
        let out_ptr = b.ins().stack_addr(ptr_ty, slot, out_off);
        let c = b
            .ins()
            .call(env.f.f_get_array_el, &[p_ctx, obj_ptr, idx_ptr, out_ptr]);
        let err = b.inst_results(c)[0];
        let (eb, ei) = ([idx_owned, obj], [idx_owned]);
        let extra: &[StackVal] = if consume_obj { &eb } else { &ei };
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, extra, vstack, exc_block);
        return load_slot_val(b, slot, out_off, KnownTag::Unknown);
    }

    let (bounds_blk, cls_blk, js_arr_blk) = (b.create_block(), b.create_block(), b.create_block());
    let (ck_i32, i32_blk, ck_f64, f64_blk) = (
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
    );
    let (ck_u8, u8_blk, ck_i8, i8_blk) = (
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
    );
    let (fast_hit, miss_blk, done_blk) = (b.create_block(), b.create_block(), b.create_block());
    b.set_cold_block(miss_blk);
    b.append_block_param(fast_hit, types::I64);
    b.append_block_param(fast_hit, types::I64);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, obj.tag, TAG_OBJECT);
    let fast_ty = if idx.known.is_int() {
        is_obj
    } else {
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, idx.tag, TAG_INT);
        b.ins().band(is_obj, is_int)
    };
    b.ins().brif(fast_ty, bounds_blk, &[], miss_blk, &[]);

    b.switch_to_block(bounds_blk);
    let idx32 = b.ins().ireduce(types::I32, idx.u);
    let cnt = b
        .ins()
        .load(types::I32, mf, obj.u, l.obj_array_count_off as i32);
    let in_b = b.ins().icmp(IntCC::UnsignedLessThan, idx32, cnt);
    b.ins().brif(in_b, cls_blk, &[], miss_blk, &[]);

    b.switch_to_block(cls_blk);
    let cls = b
        .ins()
        .uload16(types::I32, mf, obj.u, l.obj_class_id_off as i32);
    let vbase = b
        .ins()
        .load(ptr_ty, mf, obj.u, l.obj_array_values_off as i32);
    let idx_p = b.ins().uextend(ptr_ty, idx32);
    let is_arr = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_array as i64);
    b.ins().brif(is_arr, js_arr_blk, &[], ck_i32, &[]);

    b.switch_to_block(js_arr_blk);
    let sh_arr = b.ins().ishl_imm_s(idx_p, 4);
    let ep = b.ins().iadd(vbase, sh_arr);
    let au = b.ins().load(types::I64, mf, ep, 0);
    let atag = b.ins().load(types::I64, mf, ep, 8);
    emit_val_dup(b, env.rc_off, StackVal::unknown(au, atag));
    b.ins().jump(fast_hit, &[au.into(), atag.into()]);

    b.switch_to_block(ck_i32);
    let is_i32 = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_int32_array as i64);
    b.ins().brif(is_i32, i32_blk, &[], ck_f64, &[]);

    b.switch_to_block(i32_blk);
    let sh32 = b.ins().ishl_imm_s(idx_p, 2);
    let p32 = b.ins().iadd(vbase, sh32);
    let raw32 = b.ins().load(types::I32, mf, p32, 0);
    let u32v = b.ins().uextend(types::I64, raw32);
    let ti = b.ins().iconst(types::I64, TAG_INT);
    b.ins().jump(fast_hit, &[u32v.into(), ti.into()]);

    b.switch_to_block(ck_f64);
    let is_f64 = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_float64_array as i64);
    b.ins().brif(is_f64, f64_blk, &[], ck_u8, &[]);

    b.switch_to_block(f64_blk);
    let sh64 = b.ins().ishl_imm_s(idx_p, 3);
    let pf = b.ins().iadd(vbase, sh64);
    let uf = b.ins().load(types::I64, mf, pf, 0);
    let tf = b.ins().iconst(types::I64, TAG_FLOAT64);
    b.ins().jump(fast_hit, &[uf.into(), tf.into()]);

    b.switch_to_block(ck_u8);
    let u8a = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_uint8_array as i64);
    let u8c = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_uint8c_array as i64);
    let any_u8 = b.ins().bor(u8a, u8c);
    b.ins().brif(any_u8, u8_blk, &[], ck_i8, &[]);

    b.switch_to_block(u8_blk);
    let pu8 = b.ins().iadd(vbase, idx_p);
    let uu8 = b.ins().uload8(types::I64, mf, pu8, 0);
    let tu8 = b.ins().iconst(types::I64, TAG_INT);
    b.ins().jump(fast_hit, &[uu8.into(), tu8.into()]);

    b.switch_to_block(ck_i8);
    let is_i8 = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_int8_array as i64);
    b.ins().brif(is_i8, i8_blk, &[], miss_blk, &[]);

    b.switch_to_block(i8_blk);
    let pi8 = b.ins().iadd(vbase, idx_p);
    let raw_i8 = b.ins().sload8(types::I32, mf, pi8, 0);
    let ui8 = b.ins().uextend(types::I64, raw_i8);
    let ti8 = b.ins().iconst(types::I64, TAG_INT);
    b.ins().jump(fast_hit, &[ui8.into(), ti8.into()]);

    b.switch_to_block(fast_hit);
    let fu = b.block_params(fast_hit)[0];
    let ftag = b.block_params(fast_hit)[1];
    if consume_obj {
        emit_known_ref_free(b, env, p_ctx, slot, free_off, obj.u, obj.tag);
    }
    b.ins().jump(done_blk, &[fu.into(), ftag.into()]);

    b.switch_to_block(miss_blk);
    if idx.borrowed {
        emit_val_dup(b, env.rc_off, idx);
    }
    let idx_owned = idx.unborrowed();
    let out_off = if consume_obj {
        scratch0_off
    } else {
        scratch0_off + (2 * JSVAL_SIZE) as i32
    };
    store_slot_val(b, slot, scratch0_off, obj);
    store_slot_val(b, slot, scratch1_off, idx_owned);
    let obj_ptr = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let idx_sp = b.ins().stack_addr(ptr_ty, slot, scratch1_off);
    let out_ptr = b.ins().stack_addr(ptr_ty, slot, out_off);
    let c = b
        .ins()
        .call(env.f.f_get_array_el, &[p_ctx, obj_ptr, idx_sp, out_ptr]);
    let err = b.inst_results(c)[0];
    let (eb, ei) = ([idx_owned, obj], [idx_owned]);
    let extra: &[StackVal] = if consume_obj { &eb } else { &ei };
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, extra, vstack, exc_block);
    let mu = sload(b, slot, out_off);
    let mtag = sload(b, slot, out_off + 8);
    b.ins().jump(done_blk, &[mu.into(), mtag.into()]);

    b.switch_to_block(done_blk);
    StackVal::unknown(b.block_params(done_blk)[0], b.block_params(done_blk)[1])
}

fn emit_typed_array_mutable_guard(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    obj_u: Value,
    mutable_blk: Block,
    miss_blk: Block,
) {
    let ptr_ty = env.ptr_ty;
    let l = &env.layout;
    let mf = MemFlagsData::trusted();
    let ta = b
        .ins()
        .load(ptr_ty, mf, obj_u, l.obj_typed_array_off as i32);
    let bobj = b.ins().load(ptr_ty, mf, ta, l.ta_buffer_off as i32);
    let abuf = b
        .ins()
        .load(ptr_ty, mf, bobj, l.obj_array_buffer_off as i32);
    let imm = b
        .ins()
        .uload8(types::I32, mf, abuf, l.abuf_immutable_off as i32);
    let ok = b.ins().icmp_imm_s(IntCC::Equal, imm, 0);
    b.ins().brif(ok, mutable_blk, &[], miss_blk, &[]);
}

#[allow(clippy::too_many_arguments)]
fn emit_val_put_array_el(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    obj: StackVal,
    idx: StackVal,
    val: StackVal,
    vstack: &[StackVal],
    exc_block: Block,
) {
    require_owned(!val.borrowed);
    let ptr_ty = env.ptr_ty;
    let l = &env.layout;
    let mf = MemFlagsData::trusted();
    let s1_off = scratch0_off + JSVAL_SIZE as i32;
    let s2_off = scratch0_off + (2 * JSVAL_SIZE) as i32;

    if obj.known.is_non_ref() || idx.known.is_never_int() {
        if obj.borrowed {
            emit_val_dup(b, env.rc_off, obj);
        }
        if idx.borrowed {
            emit_val_dup(b, env.rc_off, idx);
        }
        store_slot_val(b, slot, scratch0_off, obj);
        store_slot_val(b, slot, s1_off, idx);
        store_slot_val(b, slot, s2_off, val);
        let op = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
        let ip = b.ins().stack_addr(ptr_ty, slot, s1_off);
        let vp = b.ins().stack_addr(ptr_ty, slot, s2_off);
        let c = b.ins().call(env.f.f_put_array_el, &[p_ctx, op, ip, vp]);
        let err = b.inst_results(c)[0];
        emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
        return;
    }

    let (bounds_blk, cls_blk, js_arr_blk) = (b.create_block(), b.create_block(), b.create_block());
    let (ck_i32, i32_g, i32_w) = (b.create_block(), b.create_block(), b.create_block());
    let (ck_f64, f64_g, f64_w) = (b.create_block(), b.create_block(), b.create_block());
    let (ck_u8, u8_g, u8_w) = (b.create_block(), b.create_block(), b.create_block());
    let (fast_done, miss_blk, done_blk) = (b.create_block(), b.create_block(), b.create_block());
    b.set_cold_block(miss_blk);

    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, obj.tag, TAG_OBJECT);
    let fast_ty = if idx.known.is_int() {
        is_obj
    } else {
        let is_int = b.ins().icmp_imm_s(IntCC::Equal, idx.tag, TAG_INT);
        b.ins().band(is_obj, is_int)
    };
    b.ins().brif(fast_ty, bounds_blk, &[], miss_blk, &[]);

    b.switch_to_block(bounds_blk);
    let idx32 = b.ins().ireduce(types::I32, idx.u);
    let cnt = b
        .ins()
        .load(types::I32, mf, obj.u, l.obj_array_count_off as i32);
    let in_b = b.ins().icmp(IntCC::UnsignedLessThan, idx32, cnt);
    b.ins().brif(in_b, cls_blk, &[], miss_blk, &[]);

    b.switch_to_block(cls_blk);
    let cls = b
        .ins()
        .uload16(types::I32, mf, obj.u, l.obj_class_id_off as i32);
    let vbase = b
        .ins()
        .load(ptr_ty, mf, obj.u, l.obj_array_values_off as i32);
    let idx_p = b.ins().uextend(ptr_ty, idx32);
    let is_arr = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_array as i64);
    b.ins().brif(is_arr, js_arr_blk, &[], ck_i32, &[]);

    b.switch_to_block(js_arr_blk);
    let sh_arr = b.ins().ishl_imm_s(idx_p, 4);
    let ep = b.ins().iadd(vbase, sh_arr);
    let ou = b.ins().load(types::I64, mf, ep, 0);
    let otag = b.ins().load(types::I64, mf, ep, 8);
    b.ins().store(mf, val.u, ep, 0);
    b.ins().store(mf, val.tag, ep, 8);
    emit_val_free(b, env, p_ctx, slot, free_off, StackVal::unknown(ou, otag));
    b.ins().jump(fast_done, &[]);

    b.switch_to_block(ck_i32);
    let c32 = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_int32_array as i64);
    let vi = if val.known.is_int() {
        b.ins().iconst(types::I8, 1)
    } else {
        b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT)
    };
    let ok32 = b.ins().band(c32, vi);
    b.ins().brif(ok32, i32_g, &[], ck_f64, &[]);

    b.switch_to_block(i32_g);
    emit_typed_array_mutable_guard(b, env, obj.u, i32_w, miss_blk);
    b.switch_to_block(i32_w);
    let sh32 = b.ins().ishl_imm_s(idx_p, 2);
    let p32 = b.ins().iadd(vbase, sh32);
    let w32 = b.ins().ireduce(types::I32, val.u);
    b.ins().store(mf, w32, p32, 0);
    b.ins().jump(fast_done, &[]);

    b.switch_to_block(ck_f64);
    let cf = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_float64_array as i64);
    let vn = emit_is_numeric_tag(b, val);
    let ok64 = b.ins().band(cf, vn);
    b.ins().brif(ok64, f64_g, &[], ck_u8, &[]);

    b.switch_to_block(f64_g);
    emit_typed_array_mutable_guard(b, env, obj.u, f64_w, miss_blk);
    b.switch_to_block(f64_w);
    let sh64 = b.ins().ishl_imm_s(idx_p, 3);
    let pf = b.ins().iadd(vbase, sh64);
    let wf = emit_num_to_f64(b, val);
    b.ins().store(mf, wf, pf, 0);
    b.ins().jump(fast_done, &[]);

    b.switch_to_block(ck_u8);
    let cu8 = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_uint8_array as i64);
    let ci8 = b
        .ins()
        .icmp_imm_s(IntCC::Equal, cls, l.class_id_int8_array as i64);
    let vi2 = if val.known.is_int() {
        b.ins().iconst(types::I8, 1)
    } else {
        b.ins().icmp_imm_s(IntCC::Equal, val.tag, TAG_INT)
    };
    let cbyte = b.ins().bor(cu8, ci8);
    let ok_u8 = b.ins().band(cbyte, vi2);
    b.ins().brif(ok_u8, u8_g, &[], miss_blk, &[]);

    b.switch_to_block(u8_g);
    emit_typed_array_mutable_guard(b, env, obj.u, u8_w, miss_blk);
    b.switch_to_block(u8_w);
    let pu8 = b.ins().iadd(vbase, idx_p);
    let wb = b.ins().ireduce(types::I32, val.u);
    b.ins().istore8(mf, wb, pu8, 0);
    b.ins().jump(fast_done, &[]);

    b.switch_to_block(fast_done);
    if !obj.borrowed {
        emit_known_ref_free(b, env, p_ctx, slot, free_off, obj.u, obj.tag);
    }
    b.ins().jump(done_blk, &[]);

    b.switch_to_block(miss_blk);
    if obj.borrowed {
        emit_val_dup(b, env.rc_off, obj);
    }
    if idx.borrowed {
        emit_val_dup(b, env.rc_off, idx);
    }
    store_slot_val(b, slot, scratch0_off, obj);
    store_slot_val(b, slot, s1_off, idx);
    store_slot_val(b, slot, s2_off, val);
    let op = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let ip = b.ins().stack_addr(ptr_ty, slot, s1_off);
    let vp = b.ins().stack_addr(ptr_ty, slot, s2_off);
    let c = b.ins().call(env.f.f_put_array_el, &[p_ctx, op, ip, vp]);
    let err = b.inst_results(c)[0];
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
    b.ins().jump(done_blk, &[]);

    b.switch_to_block(done_blk);
}

fn emit_store_static_jit_frame_fields(b: &mut FunctionBuilder, env: &LowerEnv, sc: SelfCallCtx) {
    let ptr_ty = env.ptr_ty;
    let l = &env.layout;
    let mf = MemFlagsData::trusted();
    let jfp = b
        .ins()
        .stack_addr(ptr_ty, sc.jf_slot.expect("a self-call site"), 0);
    let zp = b.ins().iconst(ptr_ty, 0);
    let z32 = b.ins().iconst(types::I32, 0);
    let z64 = b.ins().iconst(types::I64, 0);
    let utag = b.ins().iconst(types::I64, TAG_UNDEFINED);
    let pcp = b.ins().iconst(ptr_ty, sc.cur_pc_addr);
    let sv = b.ins().iconst(types::I32, sc.is_strict as i64);

    b.ins().store(mf, zp, jfp, l.sf_arg_buf_off as i32);
    b.ins().store(mf, zp, jfp, l.sf_var_buf_off as i32);
    b.ins().store(mf, zp, jfp, l.sf_var_refs_off as i32);
    b.ins().store(mf, pcp, jfp, l.sf_cur_pc_off as i32);
    b.ins()
        .istore16(mf, z32, jfp, l.sf_var_ref_count_off as i32);
    b.ins().istore16(mf, z32, jfp, l.sf_arg_count_off as i32);
    b.ins().istore8(mf, sv, jfp, l.sf_is_strict_mode_off as i32);
    b.ins()
        .istore8(mf, z32, jfp, l.sf_is_constructor_off as i32);
    b.ins().store(mf, zp, jfp, l.sf_cur_sp_off as i32);
    b.ins().store(mf, zp, jfp, l.sf_cur_gc_obj_off as i32);
    b.ins().store(mf, z64, jfp, l.jf_new_target_off as i32);
    b.ins()
        .store(mf, utag, jfp, (l.jf_new_target_off + 8) as i32);
}

fn emit_push_inline_jit_frame(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    rt: Value,
    caller_func_u: Value,
    sc: SelfCallCtx,
) -> Value {
    let ptr_ty = env.ptr_ty;
    let l = &env.layout;
    let mf = MemFlagsData::trusted();

    if let Some(init_var) = sc.jf_init_var {
        let is_init = b.use_var(init_var);
        let init_blk = b.create_block();
        let push_blk = b.create_block();
        b.set_cold_block(init_blk);
        b.ins().brif(is_init, push_blk, &[], init_blk, &[]);
        b.switch_to_block(init_blk);
        emit_store_static_jit_frame_fields(b, env, sc);
        store_slot_const(b, sc.undef_this_slot, sc.undef_this_off, 0, TAG_UNDEFINED);
        let one8 = b.ins().iconst(types::I8, 1);
        b.def_var(init_var, one8);
        b.ins().jump(push_blk, &[]);
        b.switch_to_block(push_blk);
    } else {
        emit_store_static_jit_frame_fields(b, env, sc);
    }

    let prev_sf = b.ins().load(ptr_ty, mf, rt, l.rt_current_sf_off as i32);
    let obj_tag = b.ins().iconst(types::I64, TAG_OBJECT);
    let jfp = b
        .ins()
        .stack_addr(ptr_ty, sc.jf_slot.expect("a self-call site"), 0);
    b.ins().store(mf, prev_sf, jfp, l.sf_prev_frame_off as i32);
    b.ins()
        .store(mf, caller_func_u, jfp, l.sf_cur_func_off as i32);
    b.ins()
        .store(mf, obj_tag, jfp, (l.sf_cur_func_off + 8) as i32);
    b.ins().store(mf, jfp, rt, l.rt_current_sf_off as i32);
    prev_sf
}

#[allow(clippy::too_many_arguments)]
fn emit_plain_call_ssa(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    p_func_obj: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    call_base_off: i32,
    sc: SelfCallCtx,
    may_be_self: bool,
    callee_sv: StackVal,
    arg_svs: &[StackVal],
    popped: &[StackVal],
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    let (ptr_ty, l, mf, argc_u) = (
        env.ptr_ty,
        &env.layout,
        MemFlagsData::trusted(),
        arg_svs.len() as u32,
    );
    if !may_be_self {
        return emit_general_call_ssa(
            b,
            env,
            p_ctx,
            slot,
            free_off,
            scratch0_off,
            call_base_off,
            sc,
            callee_sv,
            argc_u,
            vstack,
            exc_block,
        );
    }
    let (ck_self, ck_en, poll_blk, poll_fail) = (
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
    );
    let (self_blk, self_exc, self_ok, gen_blk, done_blk) = (
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
    );
    b.set_cold_block(poll_blk);
    b.set_cold_block(poll_fail);
    b.set_cold_block(self_exc);
    b.set_cold_block(gen_blk);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, callee_sv.tag, TAG_OBJECT);
    b.ins().brif(is_obj, ck_self, &[], gen_blk, &[]);
    b.switch_to_block(ck_self);
    let my_u = b.ins().load(types::I64, mf, p_func_obj, 0);
    let is_same = b.ins().icmp(IntCC::Equal, callee_sv.u, my_u);
    b.ins().brif(is_same, ck_en, &[], gen_blk, &[]);
    b.switch_to_block(ck_en);
    let rt = b.ins().load(ptr_ty, mf, p_ctx, l.ctx_rt_off as i32);
    let jen = b
        .ins()
        .uload8(types::I32, mf, rt, l.rt_jit_enabled_off as i32);
    let is_en = b.ins().icmp_imm_s(IntCC::NotEqual, jen, 0);
    b.ins().brif(is_en, self_blk, &[], gen_blk, &[]);

    b.switch_to_block(self_blk);
    let cur_dc = b
        .ins()
        .load(types::I64, mf, rt, l.rt_jit_direct_calls_off as i32);
    let next_dc = b.ins().iadd_imm_s(cur_dc, 1);
    b.ins()
        .store(mf, next_dc, rt, l.rt_jit_direct_calls_off as i32);
    let do_self = b.create_block();
    let masked_dc = b.ins().band_imm_s(next_dc, 1023);
    let do_poll = b.ins().icmp_imm_s(IntCC::Equal, masked_dc, 0);
    b.ins().brif(do_poll, poll_blk, &[], do_self, &[]);

    b.switch_to_block(poll_blk);
    let pc = b.ins().call(env.f.f_poll, &[p_ctx]);
    let interrupted = b.inst_results(pc)[0];
    b.ins().brif(interrupted, poll_fail, &[], do_self, &[]);
    b.switch_to_block(poll_fail);
    emit_free_slice_and_jump(b, env, p_ctx, slot, free_off, popped, vstack, exc_block);

    b.switch_to_block(do_self);
    let prev_sf = emit_push_inline_jit_frame(b, env, rt, my_u, sc);
    let undef_p = b
        .ins()
        .stack_addr(ptr_ty, sc.undef_this_slot, sc.undef_this_off);
    let argv_p = b
        .ins()
        .stack_addr(ptr_ty, slot, call_base_off + JSVAL_SIZE as i32);
    let out_p = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let argc_v = b.ins().iconst(types::I32, argc_u as i64);
    let self_call = b.ins().call(
        env.f.f_self,
        &[p_ctx, p_func_obj, undef_p, argc_v, argv_p, out_p],
    );
    // The inline self-call has no interpreter to fall back to, so it relies on compiled code
    // never bailing out (see `CompiledFn`). Trap rather than read an unwritten `*ret_out`.
    let self_rc = b.inst_results(self_call)[0];
    b.ins()
        .trapnz(self_rc, TrapCode::unwrap_user(SELF_CALL_BAILOUT_TRAP));
    let (su, stag) = (
        sload(b, slot, scratch0_off),
        sload(b, slot, scratch0_off + 8),
    );
    let is_exc = b.ins().icmp_imm_s(IntCC::Equal, stag, TAG_EXCEPTION);
    b.ins().brif(is_exc, self_exc, &[], self_ok, &[]);

    b.switch_to_block(self_exc);
    b.ins().call(env.f.f_on_exc, &[p_ctx]);
    b.ins().store(mf, prev_sf, rt, l.rt_current_sf_off as i32);
    emit_free_slice_and_jump(b, env, p_ctx, slot, free_off, popped, vstack, exc_block);

    b.switch_to_block(self_ok);
    b.ins().store(mf, prev_sf, rt, l.rt_current_sf_off as i32);
    for &sv in popped {
        emit_val_free(b, env, p_ctx, slot, free_off, sv);
    }
    b.ins().jump(done_blk, &[su.into(), stag.into()]);

    b.switch_to_block(gen_blk);
    let res = emit_general_call_ssa(
        b,
        env,
        p_ctx,
        slot,
        free_off,
        scratch0_off,
        call_base_off,
        sc,
        callee_sv,
        argc_u,
        vstack,
        exc_block,
    );
    b.ins().jump(done_blk, &[res.u.into(), res.tag.into()]);

    b.switch_to_block(done_blk);
    StackVal::unknown(b.block_params(done_blk)[0], b.block_params(done_blk)[1])
}

/// A plain call through `QJS_JitCall`, the arguments already in the call slots: the whole of
/// a call whose callee cannot be the running function.
#[allow(clippy::too_many_arguments)]
fn emit_general_call_ssa(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    slot: StackSlot,
    free_off: i32,
    scratch0_off: i32,
    call_base_off: i32,
    sc: SelfCallCtx,
    callee_sv: StackVal,
    argc_u: u32,
    vstack: &[StackVal],
    exc_block: Block,
) -> StackVal {
    let ptr_ty = env.ptr_ty;
    store_slot_val(b, slot, call_base_off, callee_sv);
    store_slot_const(b, sc.undef_this_slot, sc.undef_this_off, 0, TAG_UNDEFINED);
    let gfp = b.ins().stack_addr(ptr_ty, slot, call_base_off);
    let gtp = b
        .ins()
        .stack_addr(ptr_ty, sc.undef_this_slot, sc.undef_this_off);
    let gap = b
        .ins()
        .stack_addr(ptr_ty, slot, call_base_off + JSVAL_SIZE as i32);
    let gop = b.ins().stack_addr(ptr_ty, slot, scratch0_off);
    let gav = b.ins().iconst(types::I32, argc_u as i64);
    let err = emit_call(
        b,
        env.f.f_call,
        p_ctx,
        [gfp, gtp, gap, gop],
        gav,
        Some((gfp, argc_u + 1)),
    );
    emit_check_exc_ssa(b, env, p_ctx, slot, free_off, err, &[], vstack, exc_block);
    StackVal::unknown(
        sload(b, slot, scratch0_off),
        sload(b, slot, scratch0_off + 8),
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_plain_call_frame(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    p_func_obj: Value,
    frame_slot: StackSlot,
    scratch0_off: i32,
    func_off: i32,
    argc_u: u32,
    is_tail: bool,
    sc: SelfCallCtx,
    may_be_self: bool,
    exc_block: Block,
) -> StackVal {
    if !may_be_self {
        return emit_general_call_frame(
            b,
            env,
            p_ctx,
            frame_slot,
            scratch0_off,
            func_off,
            argc_u,
            is_tail,
            sc,
            exc_block,
        );
    }
    let (ptr_ty, l, mf) = (env.ptr_ty, &env.layout, MemFlagsData::trusted());
    let (ck_self, ck_en, poll_blk) = (b.create_block(), b.create_block(), b.create_block());
    let (self_blk, self_exc, self_ok, gen_blk, done_blk) = (
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
        b.create_block(),
    );
    b.set_cold_block(poll_blk);
    b.set_cold_block(self_exc);
    b.set_cold_block(gen_blk);
    b.append_block_param(done_blk, types::I64);
    b.append_block_param(done_blk, types::I64);

    let (cu, ctag) = (
        sload(b, frame_slot, func_off),
        sload(b, frame_slot, func_off + 8),
    );
    let is_obj = b.ins().icmp_imm_s(IntCC::Equal, ctag, TAG_OBJECT);
    b.ins().brif(is_obj, ck_self, &[], gen_blk, &[]);
    b.switch_to_block(ck_self);
    let my_u = b.ins().load(types::I64, mf, p_func_obj, 0);
    let is_same = b.ins().icmp(IntCC::Equal, cu, my_u);
    b.ins().brif(is_same, ck_en, &[], gen_blk, &[]);
    b.switch_to_block(ck_en);
    let rt = b.ins().load(ptr_ty, mf, p_ctx, l.ctx_rt_off as i32);
    let jen = b
        .ins()
        .uload8(types::I32, mf, rt, l.rt_jit_enabled_off as i32);
    let is_en = b.ins().icmp_imm_s(IntCC::NotEqual, jen, 0);
    b.ins().brif(is_en, self_blk, &[], gen_blk, &[]);

    b.switch_to_block(self_blk);
    let cur_dc = b
        .ins()
        .load(types::I64, mf, rt, l.rt_jit_direct_calls_off as i32);
    let next_dc = b.ins().iadd_imm_s(cur_dc, 1);
    b.ins()
        .store(mf, next_dc, rt, l.rt_jit_direct_calls_off as i32);
    let do_self = b.create_block();
    let masked_dc = b.ins().band_imm_s(next_dc, 1023);
    let do_poll = b.ins().icmp_imm_s(IntCC::Equal, masked_dc, 0);
    b.ins().brif(do_poll, poll_blk, &[], do_self, &[]);

    b.switch_to_block(poll_blk);
    let pc = b.ins().call(env.f.f_poll, &[p_ctx]);
    let interrupted = b.inst_results(pc)[0];
    b.ins().brif(interrupted, exc_block, &[], do_self, &[]);

    b.switch_to_block(do_self);
    let prev_sf = emit_push_inline_jit_frame(b, env, rt, my_u, sc);
    let undef_p = b
        .ins()
        .stack_addr(ptr_ty, sc.undef_this_slot, sc.undef_this_off);
    let argv_p = b
        .ins()
        .stack_addr(ptr_ty, frame_slot, func_off + JSVAL_SIZE as i32);
    let out_p = b.ins().stack_addr(ptr_ty, frame_slot, scratch0_off);
    let argc_v = b.ins().iconst(types::I32, argc_u as i64);
    let self_call = b.ins().call(
        env.f.f_self,
        &[p_ctx, p_func_obj, undef_p, argc_v, argv_p, out_p],
    );
    // The inline self-call has no interpreter to fall back to, so it relies on compiled code
    // never bailing out (see `CompiledFn`). Trap rather than read an unwritten `*ret_out`.
    let self_rc = b.inst_results(self_call)[0];
    b.ins()
        .trapnz(self_rc, TrapCode::unwrap_user(SELF_CALL_BAILOUT_TRAP));
    let (su, stag) = (
        sload(b, frame_slot, scratch0_off),
        sload(b, frame_slot, scratch0_off + 8),
    );
    let is_exc = b.ins().icmp_imm_s(IntCC::Equal, stag, TAG_EXCEPTION);
    b.ins().brif(is_exc, self_exc, &[], self_ok, &[]);

    b.switch_to_block(self_exc);
    b.ins().call(env.f.f_on_exc, &[p_ctx]);
    b.ins().store(mf, prev_sf, rt, l.rt_current_sf_off as i32);
    b.ins().jump(exc_block, &[]);

    b.switch_to_block(self_ok);
    b.ins().store(mf, prev_sf, rt, l.rt_current_sf_off as i32);
    if !is_tail {
        emit_free_slot(b, env, p_ctx, frame_slot, func_off);
        for i in 1..=argc_u {
            emit_free_and_undef(
                b,
                env,
                p_ctx,
                frame_slot,
                func_off + (i * JSVAL_SIZE) as i32,
            );
        }
    }
    b.ins().jump(done_blk, &[su.into(), stag.into()]);

    b.switch_to_block(gen_blk);
    let res = emit_general_call_frame(
        b,
        env,
        p_ctx,
        frame_slot,
        scratch0_off,
        func_off,
        argc_u,
        is_tail,
        sc,
        exc_block,
    );
    b.ins().jump(done_blk, &[res.u.into(), res.tag.into()]);

    b.switch_to_block(done_blk);
    StackVal::unknown(b.block_params(done_blk)[0], b.block_params(done_blk)[1])
}

/// A plain call through `QJS_JitCall` on the frame's slots: the whole of a call whose callee
/// cannot be the running function.
#[allow(clippy::too_many_arguments)]
fn emit_general_call_frame(
    b: &mut FunctionBuilder,
    env: &LowerEnv,
    p_ctx: Value,
    frame_slot: StackSlot,
    scratch0_off: i32,
    func_off: i32,
    argc_u: u32,
    is_tail: bool,
    sc: SelfCallCtx,
    exc_block: Block,
) -> StackVal {
    let ptr_ty = env.ptr_ty;
    let gfp = b.ins().stack_addr(ptr_ty, frame_slot, func_off);
    let gtp = b
        .ins()
        .stack_addr(ptr_ty, sc.undef_this_slot, sc.undef_this_off);
    let gap = b
        .ins()
        .stack_addr(ptr_ty, frame_slot, func_off + JSVAL_SIZE as i32);
    let gop = b.ins().stack_addr(ptr_ty, frame_slot, scratch0_off);
    let gav = b.ins().iconst(types::I32, argc_u as i64);
    let fopt = if is_tail {
        None
    } else {
        Some((gfp, argc_u + 1))
    };
    let err = emit_call(b, env.f.f_call, p_ctx, [gfp, gtp, gap, gop], gav, fopt);
    emit_check_exc(b, err, exc_block);
    StackVal::unknown(
        sload(b, frame_slot, scratch0_off),
        sload(b, frame_slot, scratch0_off + 8),
    )
}

fn emit_call(
    b: &mut FunctionBuilder,
    f_call: FuncRef,
    p_ctx: Value,
    ptrs: [Value; 4],
    argc_val: Value,
    free: Option<(Value, u32)>,
) -> Value {
    let [func_ptr, this_ptr, argv_ptr, out_ptr] = ptrs;
    let (free_base, free_count) = match free {
        Some((base, count)) => (base, b.ins().iconst(types::I32, count as i64)),
        None => (func_ptr, b.ins().iconst(types::I32, 0)),
    };
    let c = b.ins().call(
        f_call,
        &[
            p_ctx, func_ptr, this_ptr, argc_val, argv_ptr, out_ptr, free_base, free_count,
        ],
    );
    b.inst_results(c)[0]
}
