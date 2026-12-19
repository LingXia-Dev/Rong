//! QuickJS-NG bytecode decoder and CFG/stack-depth validator for the baseline JIT.

// C enum `QJSJitOp` is `u32` on Unix clang and `i32` on Windows MSVC, so
// explicit `as u32` casts are required for cross-platform compilation.
#![allow(clippy::unnecessary_cast)]

use rong_quickjs_sys as sys;
use std::collections::{BTreeSet, HashMap, VecDeque};

/// Maximum total JSValue slots (`arg_count + var_count + stack_size`) eligible
/// for JIT compilation, bounding native stack frame size and Cranelift IR size.
pub const MAX_FRAME_SLOTS: u32 = 512;

/// Reason why a `JSFunctionBytecode` was not compiled by the baseline JIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    NotNormalFunction,
    BytecodeTooLarge,
    FrameTooLarge,
    EmptyBytecode,
    TruncatedBytecode,
    InvalidBranchTarget,
    InvalidOperandIndex,
    StackMismatch,
    StackOverflow,
    UnsupportedOpcode(u8),
}

/// QuickJS's stack shuffles: each rearranges the top `window` slots into `out`, where `out[i]`
/// names the source slot (0 the deepest of the window). A source used twice takes a reference
/// per extra copy; one not used is freed. Mirrors the interpreter's cases exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shuffle {
    Nip1,
    Dup2,
    Dup3,
    Insert2,
    Insert3,
    Insert4,
    Perm3,
    Perm4,
    Perm5,
    Swap2,
    Rot3l,
    Rot3r,
    Rot4l,
    Rot5l,
}

impl Shuffle {
    pub fn spec(self) -> (u8, &'static [u8]) {
        match self {
            Shuffle::Nip1 => (3, &[1, 2]),
            Shuffle::Dup2 => (2, &[0, 1, 0, 1]),
            Shuffle::Dup3 => (3, &[0, 1, 2, 0, 1, 2]),
            Shuffle::Insert2 => (2, &[1, 0, 1]),
            Shuffle::Insert3 => (3, &[2, 0, 1, 2]),
            Shuffle::Insert4 => (4, &[3, 0, 1, 2, 3]),
            Shuffle::Perm3 => (3, &[1, 0, 2]),
            Shuffle::Perm4 => (4, &[2, 0, 1, 3]),
            Shuffle::Perm5 => (5, &[3, 0, 1, 2, 4]),
            Shuffle::Swap2 => (4, &[2, 3, 0, 1]),
            Shuffle::Rot3l => (3, &[1, 2, 0]),
            Shuffle::Rot3r => (3, &[2, 0, 1]),
            Shuffle::Rot4l => (4, &[1, 2, 3, 0]),
            Shuffle::Rot5l => (5, &[1, 2, 3, 4, 0]),
        }
    }
}

fn is_for_of_start(op: Op) -> bool {
    matches!(op, Op::Generic { opcode, .. } if opcode as u32 == sys::QJSJitOp_QJS_OP_for_of_start as u32)
}

/// Opcodes that run through `QJS_JitOp`: the operands each reads and its stack effect, as
/// `quickjs-opcode.h` declares them. `None` when `op` is not one of them.
fn decode_generic(
    op: u32,
    raw: u8,
    buf: &[u8],
    pc: usize,
) -> Result<Option<(Op, usize)>, RejectReason> {
    use sys::*;
    let generic = |a: u32, b: u32, pop: u16, push: u16| Op::Generic {
        opcode: raw,
        a,
        b,
        pop,
        push,
        ends: false,
    };
    let none = |pop, push| Ok(Some((generic(0, 0, pop, push), 1)));
    let atom = |pop, push| -> Result<Option<(Op, usize)>, RejectReason> {
        Ok(Some((generic(read_u32(buf, pc + 1)?, 0, pop, push), 5)))
    };
    let atom_u8 = |pop, push| -> Result<Option<(Op, usize)>, RejectReason> {
        Ok(Some((
            generic(
                read_u32(buf, pc + 1)?,
                read_u8(buf, pc + 5)? as u32,
                pop,
                push,
            ),
            6,
        )))
    };
    let u8_op = |pop, push| -> Result<Option<(Op, usize)>, RejectReason> {
        Ok(Some((
            generic(read_u8(buf, pc + 1)? as u32, 0, pop, push),
            2,
        )))
    };
    let u16_op = |pop, push| -> Result<Option<(Op, usize)>, RejectReason> {
        Ok(Some((
            generic(read_u16(buf, pc + 1)? as u32, 0, pop, push),
            3,
        )))
    };
    let is = |code: QJSJitOp| op == code as u32;
    if is(QJSJitOp_QJS_OP_regexp) {
        return none(2, 1);
    }
    if is(QJSJitOp_QJS_OP_delete)
        || is(QJSJitOp_QJS_OP_instanceof)
        || is(QJSJitOp_QJS_OP_private_in)
        || is(QJSJitOp_QJS_OP_get_private_field)
        || is(QJSJitOp_QJS_OP_set_proto)
    {
        return none(2, 1);
    }
    if is(QJSJitOp_QJS_OP_typeof_is_undefined)
        || is(QJSJitOp_QJS_OP_typeof_is_function)
        || is(QJSJitOp_QJS_OP_get_super)
    {
        return none(1, 1);
    }
    if is(QJSJitOp_QJS_OP_put_private_field) {
        return none(3, 0);
    }
    if is(QJSJitOp_QJS_OP_define_private_field) || is(QJSJitOp_QJS_OP_get_super_value) {
        return none(3, 1);
    }
    if is(QJSJitOp_QJS_OP_check_brand)
        || is(QJSJitOp_QJS_OP_set_name_computed)
        || is(QJSJitOp_QJS_OP_set_home_object)
    {
        return none(2, 2);
    }
    if is(QJSJitOp_QJS_OP_add_brand) {
        return none(2, 0);
    }
    if is(QJSJitOp_QJS_OP_put_super_value) {
        return none(4, 0);
    }
    if is(QJSJitOp_QJS_OP_private_symbol) || is(QJSJitOp_QJS_OP_delete_var) {
        return atom(0, 1);
    }
    if is(QJSJitOp_QJS_OP_push_bigint_i32) {
        return Ok(Some((generic(read_i32(buf, pc + 1)? as u32, 0, 0, 1), 5)));
    }
    if is(QJSJitOp_QJS_OP_set_name) {
        return atom(1, 1);
    }
    if is(QJSJitOp_QJS_OP_put_var_init) {
        return atom(1, 0);
    }
    if is(QJSJitOp_QJS_OP_copy_data_properties) {
        return u8_op(3, 3);
    }
    if is(QJSJitOp_QJS_OP_define_method) {
        return atom_u8(2, 1);
    }
    if is(QJSJitOp_QJS_OP_define_method_computed) {
        // The flags byte is `b`, as define_method's is.
        return Ok(Some((generic(0, read_u8(buf, pc + 1)? as u32, 3, 1), 2)));
    }
    if is(QJSJitOp_QJS_OP_throw_error) {
        let op = Op::Generic {
            opcode: raw,
            a: read_u32(buf, pc + 1)?,
            b: read_u8(buf, pc + 5)? as u32,
            pop: 0,
            push: 0,
            ends: true,
        };
        return Ok(Some((op, 6)));
    }
    if is(QJSJitOp_QJS_OP_define_var) || is(QJSJitOp_QJS_OP_check_define_var) {
        return atom_u8(0, 0);
    }
    if is(QJSJitOp_QJS_OP_define_func) {
        return atom_u8(1, 0);
    }
    if is(QJSJitOp_QJS_OP_define_class) {
        return atom_u8(2, 2);
    }
    if is(QJSJitOp_QJS_OP_define_class_computed) {
        return atom_u8(3, 3);
    }
    if is(QJSJitOp_QJS_OP_apply) {
        return u16_op(3, 1);
    }
    if is(QJSJitOp_QJS_OP_call_constructor) {
        let argc = read_u16(buf, pc + 1)?;
        return Ok(Some((generic(argc as u32, 0, argc + 2, 1), 3)));
    }
    if is(QJSJitOp_QJS_OP_special_object) {
        return u8_op(0, 1);
    }
    if is(QJSJitOp_QJS_OP_put_loc_check_init)
        || is(QJSJitOp_QJS_OP_put_var_ref_check)
        || is(QJSJitOp_QJS_OP_put_var_ref_check_init)
    {
        return u16_op(1, 0);
    }
    if is(QJSJitOp_QJS_OP_import) {
        return none(2, 1);
    }
    if is(QJSJitOp_QJS_OP_check_ctor) {
        return none(0, 0);
    }
    if is(QJSJitOp_QJS_OP_check_ctor_return) {
        return none(1, 2);
    }
    if is(QJSJitOp_QJS_OP_init_ctor) {
        return none(0, 1);
    }
    if is(QJSJitOp_QJS_OP_close_loc) {
        return u16_op(0, 0);
    }
    if is(QJSJitOp_QJS_OP_rest) {
        return u16_op(0, 1);
    }
    if is(QJSJitOp_QJS_OP_fclosure) {
        return atom(0, 1);
    }
    if is(QJSJitOp_QJS_OP_for_in_start) {
        return none(1, 1);
    }
    if is(QJSJitOp_QJS_OP_for_in_next) || is(QJSJitOp_QJS_OP_for_of_start) {
        return none(1, 3);
    }
    if is(QJSJitOp_QJS_OP_for_of_next) {
        return u8_op(3, 5);
    }
    if is(QJSJitOp_QJS_OP_iterator_close) {
        return none(3, 0);
    }
    if is(QJSJitOp_QJS_OP_fclosure8) {
        return u8_op(0, 1);
    }
    Ok(None)
}

/// Decoded QuickJS instruction normalized into a compact enum for Cranelift lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Nop,
    // Constants & literals
    PushI32(i32),
    PushConst(u32),
    PushUndefined,
    PushNull,
    PushBool(bool),
    PushThis,

    // Stack manipulation
    Drop,
    Nip,
    Dup,
    Dup1,
    Swap,
    /// A fixed rearrangement of the top stack slots; see [`Shuffle`].
    Shuffle(Shuffle),
    /// `try`: pushes a catch offset naming the handler at this bytecode position.
    Catch(usize),
    /// `finally`: pushes the return position and enters the finally block at the target.
    Gosub(usize),
    /// Leaves a finally block for the position its gosub pushed.
    Ret,
    /// Drops everything above the nearest catch offset, which the top value then replaces;
    /// the operand is that catch offset's slot, fixed by the stack analysis.
    NipCatch(u16),
    /// An opcode compiled through `QJS_JitOp`, which runs the interpreter's own case on the
    /// frame's stack slots. `pop`/`push` are its stack effect; `ends` marks one that always throws.
    Generic {
        opcode: u8,
        a: u32,
        b: u32,
        pop: u16,
        push: u16,
        ends: bool,
    },

    // Locals & arguments
    GetLoc(u16),
    GetLocCheck(u16),
    GetLoc0Loc1,
    PutLoc(u16),
    PutLocCheck(u16),
    SetLoc(u16),
    SetLocUninitialized(u16),
    GetArg(u16),
    PutArg(u16),
    SetArg(u16),

    // Closure variables (reading/writing outer captured variables)
    GetVarRef(u16),
    PutVarRef(u16),
    SetVarRef(u16),

    // Global variables
    PushAtomValue(u32),
    NewObject,
    DefineField(u32),
    DefineArrayEl,
    Append,
    ArrayFrom(u16),
    In,
    ToPropKey,
    ToPropKey2,
    ToObject,
    Throw,
    PushEmptyString,
    Typeof,
    GetVar(u32),
    GetVarUndef(u32),
    PutVar(u32),

    // Object / array properties
    GetField(u32),
    GetField2(u32),
    PutField(u32),
    GetArrayEl,
    GetArrayEl2,
    PutArrayEl,
    GetLength,

    // In-place local numeric ops
    IncLoc(u16),
    DecLoc(u16),
    AddLoc(u16),

    // Unary ops
    Neg,
    Plus,
    Inc,
    Dec,
    PostInc,
    PostDec,
    Not,
    LNot,
    IsUndefined,
    IsNull,
    IsUndefinedOrNull,

    // Binary ops
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Sar,
    Shr,
    And,
    Or,
    Xor,
    Lt,
    Lte,
    Gt,
    Gte,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,

    // Control flow
    Goto(usize),
    IfFalse(usize),
    IfTrue(usize),

    // Calls & returns
    Call(u16),
    TailCall(u16),
    CallMethod(u16),
    TailCallMethod(u16),
    Return,
    ReturnUndef,
}

#[derive(Debug, Clone, Copy)]
pub struct DecodedInsn {
    pub pc: usize,
    pub next_pc: usize,
    pub stack_before: u16,
    pub op: Op,
}

#[derive(Debug)]
pub struct DecodedFunction {
    pub insns: Vec<DecodedInsn>,
    pub block_starts: BTreeSet<usize>,
    /// Handler positions of the function's `catch` instructions, where an exception may land.
    pub catch_targets: BTreeSet<usize>,
    /// Positions after each gosub, where a `ret` may continue.
    pub gosub_returns: BTreeSet<usize>,
    /// Whether catch offsets can be on the stack, so an exception unwinds through them.
    pub unwinds: bool,
    /// Locals captured by closures: the frame must describe the compiled slots.
    pub var_ref_count: u16,
    /// Whether the running frame must point at the compiled slots (`QJS_JitBindFrame`).
    pub binds_frame: bool,
    /// Whether any instruction writes to formal arguments (`PutArg` / `SetArg`).
    pub mutates_args: bool,
    /// Whether any instruction dispatches via `QJS_JitOp` (`Op::Generic`).
    pub has_generic_op: bool,
    /// Operand stack depth upon entry to each reachable basic block (`start_pc -> stack_before`).
    pub block_depths: HashMap<usize, u16>,
    pub arg_count: u16,
    pub var_count: u16,
    pub stack_size: u16,
}

fn read_u8(buf: &[u8], pos: usize) -> Result<u8, RejectReason> {
    buf.get(pos).copied().ok_or(RejectReason::TruncatedBytecode)
}

fn read_i8(buf: &[u8], pos: usize) -> Result<i8, RejectReason> {
    Ok(read_u8(buf, pos)? as i8)
}

fn read_u16(buf: &[u8], pos: usize) -> Result<u16, RejectReason> {
    let bytes: [u8; 2] = buf
        .get(pos..pos + 2)
        .ok_or(RejectReason::TruncatedBytecode)?
        .try_into()
        .unwrap();
    Ok(u16::from_le_bytes(bytes))
}

fn read_i16(buf: &[u8], pos: usize) -> Result<i16, RejectReason> {
    Ok(read_u16(buf, pos)? as i16)
}

fn read_u32(buf: &[u8], pos: usize) -> Result<u32, RejectReason> {
    let bytes: [u8; 4] = buf
        .get(pos..pos + 4)
        .ok_or(RejectReason::TruncatedBytecode)?
        .try_into()
        .unwrap();
    Ok(u32::from_le_bytes(bytes))
}

fn read_i32(buf: &[u8], pos: usize) -> Result<i32, RejectReason> {
    Ok(read_u32(buf, pos)? as i32)
}

fn branch_target(insn_pc: usize, diff: isize, len: usize) -> Result<usize, RejectReason> {
    let target = (insn_pc as isize) + 1 + diff;
    if target < 0 || (target as usize) >= len {
        return Err(RejectReason::InvalidBranchTarget);
    }
    Ok(target as usize)
}

impl Op {
    /// Returns `(pop_count, push_count)` for operand stack depth verification.
    pub fn stack_effect(self) -> (u32, u32) {
        match self {
            Op::Nop | Op::SetLocUninitialized(_) | Op::IncLoc(_) | Op::DecLoc(_) | Op::Goto(_) => {
                (0, 0)
            }
            Op::PushI32(_)
            | Op::PushConst(_)
            | Op::PushUndefined
            | Op::PushNull
            | Op::PushBool(_)
            | Op::PushThis
            | Op::GetLoc(_)
            | Op::GetLocCheck(_)
            | Op::GetArg(_)
            | Op::GetVarRef(_)
            | Op::GetVar(_)
            | Op::GetVarUndef(_)
            | Op::PushAtomValue(_)
            | Op::NewObject
            | Op::PushEmptyString => (0, 1),
            Op::GetLoc0Loc1 => (0, 2),
            Op::Drop
            | Op::PutLoc(_)
            | Op::PutLocCheck(_)
            | Op::PutArg(_)
            | Op::PutVarRef(_)
            | Op::PutVar(_)
            | Op::AddLoc(_)
            | Op::IfFalse(_)
            | Op::IfTrue(_)
            | Op::Return => (1, 0),
            Op::ReturnUndef => (0, 0),
            Op::Dup | Op::PostInc | Op::PostDec => (1, 2),
            Op::Dup1 => (2, 3),
            Op::Nip => (2, 1),
            Op::Swap | Op::ToPropKey2 => (2, 2),
            Op::Catch(_) | Op::Gosub(_) => (0, 1),
            Op::Ret => (1, 0),
            Op::NipCatch(_) => (1, 1),
            Op::Generic { pop, push, .. } => (pop as u32, push as u32),
            Op::Shuffle(s) => {
                let (window, out) = s.spec();
                (window as u32, out.len() as u32)
            }
            Op::SetLoc(_)
            | Op::SetArg(_)
            | Op::SetVarRef(_)
            | Op::GetField(_)
            | Op::GetLength
            | Op::Neg
            | Op::Plus
            | Op::Inc
            | Op::Dec
            | Op::Not
            | Op::Typeof
            | Op::ToPropKey
            | Op::ToObject
            | Op::LNot
            | Op::IsUndefined
            | Op::IsNull
            | Op::IsUndefinedOrNull => (1, 1),
            Op::GetField2(_) => (1, 2),
            Op::PutField(_) => (2, 0),
            Op::GetArrayEl => (2, 1),
            Op::GetArrayEl2 => (2, 2),
            Op::PutArrayEl => (3, 0),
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
            | Op::StrictNeq => (2, 1),
            Op::Call(argc) => (1 + argc as u32, 1),
            Op::ArrayFrom(n) => (n as u32, 1),
            Op::DefineField(_) => (2, 1),
            Op::DefineArrayEl | Op::Append => (3, 2),
            Op::In => (2, 1),
            Op::Throw => (1, 0),
            Op::TailCall(argc) => (1 + argc as u32, 0),
            Op::CallMethod(argc) => (2 + argc as u32, 1),
            Op::TailCallMethod(argc) => (2 + argc as u32, 0),
        }
    }
}

/// Decodes and validates a QuickJS function's bytecode buffer.
pub fn decode_bytecode(
    info: &sys::QJSJitBytecodeInfo,
    max_bytecode_len: usize,
) -> Result<DecodedFunction, RejectReason> {
    if info.func_kind != 0 {
        return Err(RejectReason::NotNormalFunction);
    }
    let len = info.len as usize;
    if len == 0 || info.buf.is_null() {
        return Err(RejectReason::EmptyBytecode);
    }
    if len > max_bytecode_len {
        return Err(RejectReason::BytecodeTooLarge);
    }
    let total_slots = (info.arg_count as u32) + (info.var_count as u32) + (info.stack_size as u32);
    if total_slots > MAX_FRAME_SLOTS {
        return Err(RejectReason::FrameTooLarge);
    }

    let buf = unsafe { std::slice::from_raw_parts(info.buf, len) };

    let mut insns = Vec::new();
    let mut pc_to_idx = HashMap::new();
    let mut block_starts = BTreeSet::new();
    block_starts.insert(0usize);

    let mut pc = 0usize;
    while pc < len {
        let raw = buf[pc];
        let op_enum = raw as u32;
        let generic = decode_generic(op_enum, raw, buf, pc)?;
        let (op, size) = match op_enum {
            _ if generic.is_some() => generic.unwrap(),
            x if x == sys::QJSJitOp_QJS_OP_nop as u32 => (Op::Nop, 1),

            // Push literals
            x if x == sys::QJSJitOp_QJS_OP_push_i32 as u32 => {
                (Op::PushI32(read_i32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_push_i8 as u32 => {
                (Op::PushI32(read_i8(buf, pc + 1)? as i32), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_push_i16 as u32 => {
                (Op::PushI32(read_i16(buf, pc + 1)? as i32), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_push_minus1 as u32 => (Op::PushI32(-1), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_0 as u32 => (Op::PushI32(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_1 as u32 => (Op::PushI32(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_2 as u32 => (Op::PushI32(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_3 as u32 => (Op::PushI32(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_4 as u32 => (Op::PushI32(4), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_5 as u32 => (Op::PushI32(5), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_6 as u32 => (Op::PushI32(6), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_7 as u32 => (Op::PushI32(7), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_const as u32 => {
                (Op::PushConst(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_push_const8 as u32 => {
                (Op::PushConst(read_u8(buf, pc + 1)? as u32), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_undefined as u32 => (Op::PushUndefined, 1),
            x if x == sys::QJSJitOp_QJS_OP_null as u32 => (Op::PushNull, 1),
            x if x == sys::QJSJitOp_QJS_OP_push_false as u32 => (Op::PushBool(false), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_true as u32 => (Op::PushBool(true), 1),
            x if x == sys::QJSJitOp_QJS_OP_push_this as u32 => (Op::PushThis, 1),

            // Stack ops
            x if x == sys::QJSJitOp_QJS_OP_drop as u32 => (Op::Drop, 1),
            x if x == sys::QJSJitOp_QJS_OP_nip as u32 => (Op::Nip, 1),
            x if x == sys::QJSJitOp_QJS_OP_dup as u32 => (Op::Dup, 1),
            x if x == sys::QJSJitOp_QJS_OP_dup1 as u32 => (Op::Dup1, 1),
            x if x == sys::QJSJitOp_QJS_OP_swap as u32 => (Op::Swap, 1),
            x if x == sys::QJSJitOp_QJS_OP_nip1 as u32 => (Op::Shuffle(Shuffle::Nip1), 1),
            x if x == sys::QJSJitOp_QJS_OP_dup2 as u32 => (Op::Shuffle(Shuffle::Dup2), 1),
            x if x == sys::QJSJitOp_QJS_OP_dup3 as u32 => (Op::Shuffle(Shuffle::Dup3), 1),
            x if x == sys::QJSJitOp_QJS_OP_insert2 as u32 => (Op::Shuffle(Shuffle::Insert2), 1),
            x if x == sys::QJSJitOp_QJS_OP_insert3 as u32 => (Op::Shuffle(Shuffle::Insert3), 1),
            x if x == sys::QJSJitOp_QJS_OP_insert4 as u32 => (Op::Shuffle(Shuffle::Insert4), 1),
            x if x == sys::QJSJitOp_QJS_OP_perm3 as u32 => (Op::Shuffle(Shuffle::Perm3), 1),
            x if x == sys::QJSJitOp_QJS_OP_perm4 as u32 => (Op::Shuffle(Shuffle::Perm4), 1),
            x if x == sys::QJSJitOp_QJS_OP_perm5 as u32 => (Op::Shuffle(Shuffle::Perm5), 1),
            x if x == sys::QJSJitOp_QJS_OP_swap2 as u32 => (Op::Shuffle(Shuffle::Swap2), 1),
            x if x == sys::QJSJitOp_QJS_OP_rot3l as u32 => (Op::Shuffle(Shuffle::Rot3l), 1),
            x if x == sys::QJSJitOp_QJS_OP_rot3r as u32 => (Op::Shuffle(Shuffle::Rot3r), 1),
            x if x == sys::QJSJitOp_QJS_OP_rot4l as u32 => (Op::Shuffle(Shuffle::Rot4l), 1),
            x if x == sys::QJSJitOp_QJS_OP_rot5l as u32 => (Op::Shuffle(Shuffle::Rot5l), 1),

            // Locals
            x if x == sys::QJSJitOp_QJS_OP_get_loc as u32 => {
                (Op::GetLoc(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_loc8 as u32 => {
                (Op::GetLoc(read_u8(buf, pc + 1)? as u16), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_loc0_loc1 as u32 => (Op::GetLoc0Loc1, 1),
            x if x == sys::QJSJitOp_QJS_OP_get_loc0 as u32 => (Op::GetLoc(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_loc1 as u32 => (Op::GetLoc(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_loc2 as u32 => (Op::GetLoc(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_loc3 as u32 => (Op::GetLoc(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_loc as u32 => {
                (Op::PutLoc(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_loc8 as u32 => {
                (Op::PutLoc(read_u8(buf, pc + 1)? as u16), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_loc0 as u32 => (Op::PutLoc(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_loc1 as u32 => (Op::PutLoc(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_loc2 as u32 => (Op::PutLoc(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_loc3 as u32 => (Op::PutLoc(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_loc as u32 => {
                (Op::SetLoc(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_set_loc8 as u32 => {
                (Op::SetLoc(read_u8(buf, pc + 1)? as u16), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_set_loc0 as u32 => (Op::SetLoc(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_loc1 as u32 => (Op::SetLoc(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_loc2 as u32 => (Op::SetLoc(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_loc3 as u32 => (Op::SetLoc(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_loc_uninitialized as u32 => {
                (Op::SetLocUninitialized(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_loc_check as u32 => {
                (Op::GetLocCheck(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_loc_check as u32 => {
                (Op::PutLocCheck(read_u16(buf, pc + 1)?), 3)
            }

            // Arguments
            x if x == sys::QJSJitOp_QJS_OP_get_arg as u32 => {
                (Op::GetArg(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_arg0 as u32 => (Op::GetArg(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_arg1 as u32 => (Op::GetArg(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_arg2 as u32 => (Op::GetArg(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_arg3 as u32 => (Op::GetArg(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_arg as u32 => {
                (Op::PutArg(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_arg0 as u32 => (Op::PutArg(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_arg1 as u32 => (Op::PutArg(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_arg2 as u32 => (Op::PutArg(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_arg3 as u32 => (Op::PutArg(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_arg as u32 => {
                (Op::SetArg(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_set_arg0 as u32 => (Op::SetArg(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_arg1 as u32 => (Op::SetArg(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_arg2 as u32 => (Op::SetArg(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_arg3 as u32 => (Op::SetArg(3), 1),

            // Closure vars
            x if x == sys::QJSJitOp_QJS_OP_get_var_ref as u32
                || x == sys::QJSJitOp_QJS_OP_get_var_ref_check as u32 =>
            {
                (Op::GetVarRef(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_var_ref0 as u32 => (Op::GetVarRef(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_var_ref1 as u32 => (Op::GetVarRef(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_var_ref2 as u32 => (Op::GetVarRef(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_get_var_ref3 as u32 => (Op::GetVarRef(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_var_ref as u32 => {
                (Op::PutVarRef(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_var_ref0 as u32 => (Op::PutVarRef(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_var_ref1 as u32 => (Op::PutVarRef(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_var_ref2 as u32 => (Op::PutVarRef(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_put_var_ref3 as u32 => (Op::PutVarRef(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_var_ref as u32 => {
                (Op::SetVarRef(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_set_var_ref0 as u32 => (Op::SetVarRef(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_var_ref1 as u32 => (Op::SetVarRef(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_var_ref2 as u32 => (Op::SetVarRef(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_set_var_ref3 as u32 => (Op::SetVarRef(3), 1),

            // Globals
            x if x == sys::QJSJitOp_QJS_OP_get_var as u32 => {
                (Op::GetVar(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_var_undef as u32 => {
                (Op::GetVarUndef(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_var as u32 => {
                (Op::PutVar(read_u32(buf, pc + 1)?), 5)
            }

            // Properties & arrays
            x if x == sys::QJSJitOp_QJS_OP_get_field as u32 => {
                (Op::GetField(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_field2 as u32 => {
                (Op::GetField2(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_put_field as u32 => {
                (Op::PutField(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_get_array_el as u32 => (Op::GetArrayEl, 1),
            x if x == sys::QJSJitOp_QJS_OP_get_array_el2 as u32 => (Op::GetArrayEl2, 1),
            x if x == sys::QJSJitOp_QJS_OP_put_array_el as u32 => (Op::PutArrayEl, 1),
            x if x == sys::QJSJitOp_QJS_OP_get_length as u32 => (Op::GetLength, 1),

            // In-place local ops
            x if x == sys::QJSJitOp_QJS_OP_inc_loc as u32 => {
                (Op::IncLoc(read_u8(buf, pc + 1)? as u16), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_dec_loc as u32 => {
                (Op::DecLoc(read_u8(buf, pc + 1)? as u16), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_add_loc as u32 => {
                (Op::AddLoc(read_u8(buf, pc + 1)? as u16), 2)
            }

            // Unary ops
            x if x == sys::QJSJitOp_QJS_OP_neg as u32 => (Op::Neg, 1),
            x if x == sys::QJSJitOp_QJS_OP_plus as u32 => (Op::Plus, 1),
            x if x == sys::QJSJitOp_QJS_OP_inc as u32 => (Op::Inc, 1),
            x if x == sys::QJSJitOp_QJS_OP_dec as u32 => (Op::Dec, 1),
            x if x == sys::QJSJitOp_QJS_OP_post_inc as u32 => (Op::PostInc, 1),
            x if x == sys::QJSJitOp_QJS_OP_post_dec as u32 => (Op::PostDec, 1),
            x if x == sys::QJSJitOp_QJS_OP_not as u32 => (Op::Not, 1),
            x if x == sys::QJSJitOp_QJS_OP_typeof as u32 => (Op::Typeof, 1),
            x if x == sys::QJSJitOp_QJS_OP_object as u32 => (Op::NewObject, 1),
            x if x == sys::QJSJitOp_QJS_OP_define_field as u32 => {
                (Op::DefineField(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_define_array_el as u32 => (Op::DefineArrayEl, 1),
            x if x == sys::QJSJitOp_QJS_OP_append as u32 => (Op::Append, 1),
            x if x == sys::QJSJitOp_QJS_OP_array_from as u32 => {
                (Op::ArrayFrom(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_in as u32 => (Op::In, 1),
            x if x == sys::QJSJitOp_QJS_OP_to_propkey as u32 => (Op::ToPropKey, 1),
            x if x == sys::QJSJitOp_QJS_OP_to_propkey2 as u32 => (Op::ToPropKey2, 1),
            x if x == sys::QJSJitOp_QJS_OP_to_object as u32 => (Op::ToObject, 1),
            x if x == sys::QJSJitOp_QJS_OP_throw as u32 => (Op::Throw, 1),
            x if x == sys::QJSJitOp_QJS_OP_push_atom_value as u32 => {
                (Op::PushAtomValue(read_u32(buf, pc + 1)?), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_push_empty_string as u32 => (Op::PushEmptyString, 1),
            x if x == sys::QJSJitOp_QJS_OP_lnot as u32 => (Op::LNot, 1),
            x if x == sys::QJSJitOp_QJS_OP_is_undefined as u32 => (Op::IsUndefined, 1),
            x if x == sys::QJSJitOp_QJS_OP_is_null as u32 => (Op::IsNull, 1),
            x if x == sys::QJSJitOp_QJS_OP_is_undefined_or_null as u32 => {
                (Op::IsUndefinedOrNull, 1)
            }

            // Binary ops
            x if x == sys::QJSJitOp_QJS_OP_add as u32 => (Op::Add, 1),
            x if x == sys::QJSJitOp_QJS_OP_sub as u32 => (Op::Sub, 1),
            x if x == sys::QJSJitOp_QJS_OP_mul as u32 => (Op::Mul, 1),
            x if x == sys::QJSJitOp_QJS_OP_div as u32 => (Op::Div, 1),
            x if x == sys::QJSJitOp_QJS_OP_mod as u32 => (Op::Mod, 1),
            x if x == sys::QJSJitOp_QJS_OP_pow as u32 => (Op::Pow, 1),
            x if x == sys::QJSJitOp_QJS_OP_shl as u32 => (Op::Shl, 1),
            x if x == sys::QJSJitOp_QJS_OP_sar as u32 => (Op::Sar, 1),
            x if x == sys::QJSJitOp_QJS_OP_shr as u32 => (Op::Shr, 1),
            x if x == sys::QJSJitOp_QJS_OP_and as u32 => (Op::And, 1),
            x if x == sys::QJSJitOp_QJS_OP_or as u32 => (Op::Or, 1),
            x if x == sys::QJSJitOp_QJS_OP_xor as u32 => (Op::Xor, 1),
            x if x == sys::QJSJitOp_QJS_OP_lt as u32 => (Op::Lt, 1),
            x if x == sys::QJSJitOp_QJS_OP_lte as u32 => (Op::Lte, 1),
            x if x == sys::QJSJitOp_QJS_OP_gt as u32 => (Op::Gt, 1),
            x if x == sys::QJSJitOp_QJS_OP_gte as u32 => (Op::Gte, 1),
            x if x == sys::QJSJitOp_QJS_OP_eq as u32 => (Op::Eq, 1),
            x if x == sys::QJSJitOp_QJS_OP_neq as u32 => (Op::Neq, 1),
            x if x == sys::QJSJitOp_QJS_OP_strict_eq as u32 => (Op::StrictEq, 1),
            x if x == sys::QJSJitOp_QJS_OP_strict_neq as u32 => (Op::StrictNeq, 1),

            // Control flow
            x if x == sys::QJSJitOp_QJS_OP_catch as u32 => (
                Op::Catch(branch_target(pc, read_i32(buf, pc + 1)? as isize, len)?),
                5,
            ),
            x if x == sys::QJSJitOp_QJS_OP_gosub as u32 => (
                Op::Gosub(branch_target(pc, read_i32(buf, pc + 1)? as isize, len)?),
                5,
            ),
            x if x == sys::QJSJitOp_QJS_OP_ret as u32 => (Op::Ret, 1),
            x if x == sys::QJSJitOp_QJS_OP_nip_catch as u32 => (Op::NipCatch(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_goto as u32 => {
                let target = branch_target(pc, read_i32(buf, pc + 1)? as isize, len)?;
                (Op::Goto(target), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_goto16 as u32 => {
                let target = branch_target(pc, read_i16(buf, pc + 1)? as isize, len)?;
                (Op::Goto(target), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_goto8 as u32 => {
                let target = branch_target(pc, read_i8(buf, pc + 1)? as isize, len)?;
                (Op::Goto(target), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_if_false as u32 => {
                let target = branch_target(pc, read_i32(buf, pc + 1)? as isize, len)?;
                (Op::IfFalse(target), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_if_false8 as u32 => {
                let target = branch_target(pc, read_i8(buf, pc + 1)? as isize, len)?;
                (Op::IfFalse(target), 2)
            }
            x if x == sys::QJSJitOp_QJS_OP_if_true as u32 => {
                let target = branch_target(pc, read_i32(buf, pc + 1)? as isize, len)?;
                (Op::IfTrue(target), 5)
            }
            x if x == sys::QJSJitOp_QJS_OP_if_true8 as u32 => {
                let target = branch_target(pc, read_i8(buf, pc + 1)? as isize, len)?;
                (Op::IfTrue(target), 2)
            }

            // Calls & returns
            x if x == sys::QJSJitOp_QJS_OP_call as u32 => (Op::Call(read_u16(buf, pc + 1)?), 3),
            x if x == sys::QJSJitOp_QJS_OP_call0 as u32 => (Op::Call(0), 1),
            x if x == sys::QJSJitOp_QJS_OP_call1 as u32 => (Op::Call(1), 1),
            x if x == sys::QJSJitOp_QJS_OP_call2 as u32 => (Op::Call(2), 1),
            x if x == sys::QJSJitOp_QJS_OP_call3 as u32 => (Op::Call(3), 1),
            x if x == sys::QJSJitOp_QJS_OP_tail_call as u32 => {
                (Op::TailCall(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_call_method as u32 => {
                (Op::CallMethod(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_tail_call_method as u32 => {
                (Op::TailCallMethod(read_u16(buf, pc + 1)?), 3)
            }
            x if x == sys::QJSJitOp_QJS_OP_return as u32 => (Op::Return, 1),
            x if x == sys::QJSJitOp_QJS_OP_return_undef as u32 => (Op::ReturnUndef, 1),

            _ => return Err(RejectReason::UnsupportedOpcode(raw)),
        };

        let next_pc = pc + size;
        if next_pc > len {
            return Err(RejectReason::TruncatedBytecode);
        }

        let bad_operand = match op {
            Op::PushConst(cidx) => {
                info.cpool_count <= 0
                    || info.cpool.is_null()
                    || (cidx as usize) >= (info.cpool_count as usize)
            }
            Op::GetLoc(i)
            | Op::GetLocCheck(i)
            | Op::PutLoc(i)
            | Op::PutLocCheck(i)
            | Op::SetLoc(i)
            | Op::SetLocUninitialized(i)
            | Op::IncLoc(i)
            | Op::DecLoc(i)
            | Op::AddLoc(i) => i >= info.var_count,
            Op::GetLoc0Loc1 => info.var_count < 2,
            Op::GetArg(i) | Op::PutArg(i) | Op::SetArg(i) => i >= info.arg_count,
            Op::GetVarRef(i) | Op::PutVarRef(i) | Op::SetVarRef(i) => i >= info.closure_var_count,
            _ => false,
        };
        if bad_operand {
            return Err(RejectReason::InvalidOperandIndex);
        }

        let idx = insns.len();
        pc_to_idx.insert(pc, idx);

        match op {
            Op::Goto(t) => {
                block_starts.insert(t);
                if next_pc < len {
                    block_starts.insert(next_pc);
                }
            }
            Op::IfFalse(t) | Op::IfTrue(t) | Op::Catch(t) | Op::Gosub(t) => {
                block_starts.insert(t);
                if next_pc < len {
                    block_starts.insert(next_pc);
                }
            }
            Op::Return
            | Op::ReturnUndef
            | Op::Throw
            | Op::Ret
            | Op::Generic { ends: true, .. }
            | Op::TailCall(_)
            | Op::TailCallMethod(_)
                if next_pc < len =>
            {
                block_starts.insert(next_pc);
            }
            _ => {}
        }

        insns.push(DecodedInsn {
            pc,
            next_pc,
            stack_before: 0,
            op,
        });
        pc = next_pc;
    }

    // Verify all branch targets land on valid instruction boundaries and compute
    // deterministic stack depths via BFS from PC 0. Alongside each depth, the slots that hold
    // catch offsets: an exception lands on the top one, and nip_catch drops down to it.
    let mut depths: Vec<Option<(u16, Vec<u16>)>> = vec![None; insns.len()];
    let mut catch_targets = BTreeSet::new();
    let mut gosub_returns = BTreeSet::new();
    let mut queue = VecDeque::new();
    depths[0] = Some((0, Vec::new()));
    queue.push_back(0usize);

    while let Some(idx) = queue.pop_front() {
        let (depth, catches) = depths[idx].clone().unwrap();
        let depth = depth as u32;
        let insn = insns[idx];
        let (after_u32, after_catches) = match insn.op {
            Op::NipCatch(_) => {
                let top = *catches.last().ok_or(RejectReason::StackMismatch)?;
                if depth < 1 || depth <= top as u32 {
                    return Err(RejectReason::StackMismatch);
                }
                insns[idx].op = Op::NipCatch(top);
                let mut rest = catches.clone();
                rest.pop();
                (top as u32 + 1, rest)
            }
            op => {
                let (pop, push) = op.stack_effect();
                if depth < pop {
                    return Err(RejectReason::StackMismatch);
                }
                let after = depth - pop + push;
                // A catch offset survives unless the instruction shrinks the stack below it:
                // pop/push counts include values an instruction keeps (for_of_next is 3 -> 5,
                // keeping its iterator, next method and catch offset), so only the net drop counts.
                let floor = depth - pop.saturating_sub(push);
                let mut kept: Vec<u16> = catches
                    .iter()
                    .copied()
                    .filter(|&c| (c as u32) < floor)
                    .collect();
                if let Op::Catch(_) = op {
                    kept.push(depth as u16);
                }
                if is_for_of_start(op) {
                    // iter next catch_offset: the loop's catch offset sits on top.
                    kept.push((after - 1) as u16);
                }
                (after, kept)
            }
        };
        if after_u32 > info.stack_size as u32 {
            return Err(RejectReason::StackOverflow);
        }
        let after = after_u32 as u16;

        let mut visit = |target_pc: usize, state: (u16, Vec<u16>)| -> Result<(), RejectReason> {
            let &target_idx = pc_to_idx
                .get(&target_pc)
                .ok_or(RejectReason::InvalidBranchTarget)?;
            match &depths[target_idx] {
                None => {
                    depths[target_idx] = Some(state);
                    queue.push_back(target_idx);
                }
                Some(prev) if *prev != state => return Err(RejectReason::StackMismatch),
                Some(_) => {}
            }
            Ok(())
        };
        let next = (after, after_catches.clone());

        match insn.op {
            Op::Goto(t) => visit(t, next)?,
            Op::IfFalse(t) | Op::IfTrue(t) => {
                visit(t, next.clone())?;
                if insn.next_pc < len {
                    visit(insn.next_pc, next)?;
                }
            }
            Op::Catch(t) => {
                // The exception replaces the catch offset: same depth, that catch no longer live.
                catch_targets.insert(t);
                visit(t, (after, catches.clone()))?;
                if insn.next_pc < len {
                    visit(insn.next_pc, next)?;
                }
            }
            Op::Gosub(t) => {
                // The finally block runs with the return position pushed; its ret resumes here.
                visit(t, next)?;
                if insn.next_pc < len {
                    gosub_returns.insert(insn.next_pc);
                    visit(insn.next_pc, (depth as u16, catches.clone()))?;
                }
            }
            Op::Return
            | Op::ReturnUndef
            | Op::Throw
            | Op::Ret
            | Op::Generic { ends: true, .. }
            | Op::TailCall(_)
            | Op::TailCallMethod(_) => {}
            _ => {
                if insn.next_pc < len {
                    visit(insn.next_pc, next)?;
                }
            }
        }
    }

    // Record computed stack depths; keep only reachable instructions or mark them.
    for (i, insn) in insns.iter_mut().enumerate() {
        if let Some((d, _)) = &depths[i] {
            insn.stack_before = *d;
        } else {
            // Unreachable dead bytecode: replace with Nop.
            insn.op = Op::Nop;
        }
    }
    block_starts.retain(|pc| pc_to_idx.get(pc).is_some_and(|&i| depths[i].is_some()));
    catch_targets.retain(|pc| block_starts.contains(pc));
    gosub_returns.retain(|pc| block_starts.contains(pc));

    let unwinds = insns
        .iter()
        .any(|insn| matches!(insn.op, Op::Catch(_)) || is_for_of_start(insn.op));
    let binds_frame = info.var_ref_count != 0
        || insns.iter().any(|insn| {
            matches!(insn.op, Op::Generic { opcode, a, .. }
                if opcode as u32 == sys::QJSJitOp_QJS_OP_put_loc_check_init as u32
                    || opcode as u32 == sys::QJSJitOp_QJS_OP_close_loc as u32
                    || (opcode as u32 == sys::QJSJitOp_QJS_OP_special_object as u32 && a == 1))
        });
    let mutates_args = insns
        .iter()
        .any(|insn| matches!(insn.op, Op::PutArg(_) | Op::SetArg(_)));
    let has_generic_op = insns
        .iter()
        .any(|insn| matches!(insn.op, Op::Generic { .. }));
    let mut block_depths = HashMap::with_capacity(block_starts.len());
    for &start_pc in &block_starts {
        if let Some(&idx) = pc_to_idx.get(&start_pc)
            && let Some((d, _)) = &depths[idx]
        {
            block_depths.insert(start_pc, *d);
        }
    }
    Ok(DecodedFunction {
        insns,
        block_starts,
        catch_targets,
        gosub_returns,
        unwinds,
        var_ref_count: info.var_ref_count,
        binds_frame,
        mutates_args,
        has_generic_op,
        block_depths,
        arg_count: info.arg_count,
        var_count: info.var_count,
        stack_size: info.stack_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_info(buf: &[u8]) -> sys::QJSJitBytecodeInfo {
        sys::QJSJitBytecodeInfo {
            buf: buf.as_ptr(),
            len: buf.len() as u32,
            arg_count: 1,
            var_count: 1,
            stack_size: 4,
            var_ref_count: 0,
            closure_var_count: 0,
            is_strict_mode: 1,
            func_kind: 0,
            cpool_count: 0,
            cpool: std::ptr::null(),
            realm: std::ptr::null_mut(),
        }
    }

    #[test]
    fn rejects_non_normal_and_captured_and_empty_and_oversized() {
        let code = [sys::QJSJitOp_QJS_OP_return_undef as u8];
        let mut info = make_info(&code);
        info.func_kind = 1;
        assert_eq!(
            decode_bytecode(&info, 1024).unwrap_err(),
            RejectReason::NotNormalFunction
        );

        let mut info = make_info(&[]);
        info.buf = std::ptr::null();
        assert_eq!(
            decode_bytecode(&info, 1024).unwrap_err(),
            RejectReason::EmptyBytecode
        );

        let info = make_info(&code);
        assert_eq!(
            decode_bytecode(&info, 0).unwrap_err(),
            RejectReason::BytecodeTooLarge
        );

        let mut huge_frame = make_info(&code);
        huge_frame.var_count = (MAX_FRAME_SLOTS as u16) + 1;
        assert_eq!(
            decode_bytecode(&huge_frame, 1024).unwrap_err(),
            RejectReason::FrameTooLarge
        );
    }

    #[test]
    fn rejects_truncated_invalid_branch_stack_mismatch_and_unsupported() {
        // push_i32 needs 4 immediate bytes, only 2 provided
        let trunc = [sys::QJSJitOp_QJS_OP_push_i32 as u8, 1, 2];
        assert_eq!(
            decode_bytecode(&make_info(&trunc), 1024).unwrap_err(),
            RejectReason::TruncatedBytecode
        );

        // goto8 jumping out of bounds (+50)
        let bad_branch = [sys::QJSJitOp_QJS_OP_goto8 as u8, 50];
        assert_eq!(
            decode_bytecode(&make_info(&bad_branch), 1024).unwrap_err(),
            RejectReason::InvalidBranchTarget
        );

        // drop on empty stack -> StackMismatch
        let underflow = [
            sys::QJSJitOp_QJS_OP_drop as u8,
            sys::QJSJitOp_QJS_OP_return_undef as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&underflow), 1024).unwrap_err(),
            RejectReason::StackMismatch
        );

        // Exceeds info.stack_size (4)
        let overflow = [
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_return_undef as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&overflow), 1024).unwrap_err(),
            RejectReason::StackOverflow
        );

        // Unsupported opcode (OP_with_get_var: `with` scopes stay in the interpreter)
        let unsupported = [
            sys::QJSJitOp_QJS_OP_with_get_var as u8,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&unsupported), 1024).unwrap_err(),
            RejectReason::UnsupportedOpcode(sys::QJSJitOp_QJS_OP_with_get_var as u8)
        );
    }

    #[test]
    fn rejects_invalid_operand_indices_and_huge_call_argc() {
        // get_loc 1 when var_count == 1
        let bad_loc = [
            sys::QJSJitOp_QJS_OP_get_loc1 as u8,
            sys::QJSJitOp_QJS_OP_return as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&bad_loc), 1024).unwrap_err(),
            RejectReason::InvalidOperandIndex
        );

        // get_loc0_loc1 when var_count == 1
        let bad_pair = [
            sys::QJSJitOp_QJS_OP_get_loc0_loc1 as u8,
            sys::QJSJitOp_QJS_OP_drop as u8,
            sys::QJSJitOp_QJS_OP_return as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&bad_pair), 1024).unwrap_err(),
            RejectReason::InvalidOperandIndex
        );

        // get_arg 1 when arg_count == 1
        let bad_arg = [
            sys::QJSJitOp_QJS_OP_get_arg1 as u8,
            sys::QJSJitOp_QJS_OP_return as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&bad_arg), 1024).unwrap_err(),
            RejectReason::InvalidOperandIndex
        );

        // get_var_ref 0 when closure_var_count == 0
        let bad_ref = [
            sys::QJSJitOp_QJS_OP_get_var_ref0 as u8,
            sys::QJSJitOp_QJS_OP_return as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&bad_ref), 1024).unwrap_err(),
            RejectReason::InvalidOperandIndex
        );

        // push_const8 0 when cpool_count == 0
        let bad_const = [
            sys::QJSJitOp_QJS_OP_push_const8 as u8,
            0,
            sys::QJSJitOp_QJS_OP_return as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&bad_const), 1024).unwrap_err(),
            RejectReason::InvalidOperandIndex
        );

        // call(u16::MAX) must not overflow u16 stack depth math
        let huge_call = [
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_call as u8,
            0xff,
            0xff,
            sys::QJSJitOp_QJS_OP_return as u8,
        ];
        assert_eq!(
            decode_bytecode(&make_info(&huge_call), 1024).unwrap_err(),
            RejectReason::StackMismatch
        );
    }

    #[test]
    fn decodes_tail_calls_as_terminal_cfg_edges() {
        // if_false8(+4) -> pc=7; pc=3: push_0, tail_call(0); pc=7: push_1, return
        let code = [
            sys::QJSJitOp_QJS_OP_get_arg0 as u8,  // pc 0
            sys::QJSJitOp_QJS_OP_if_false8 as u8, // pc 1..3
            5,                                    // target = 1 + 1 + 5 = 7
            sys::QJSJitOp_QJS_OP_push_0 as u8,    // pc 3
            sys::QJSJitOp_QJS_OP_tail_call as u8, // pc 4..7
            0,
            0,
            sys::QJSJitOp_QJS_OP_push_1 as u8, // pc 7
            sys::QJSJitOp_QJS_OP_return as u8, // pc 8
        ];
        let decoded = decode_bytecode(&make_info(&code), 1024).expect("tail_call should decode");
        assert!(decoded.block_starts.contains(&7));
        assert_eq!(decoded.insns[3].op, Op::TailCall(0));
        assert_eq!(decoded.insns[3].stack_before, 1);
        assert_eq!(decoded.insns[4].stack_before, 0);
    }

    #[test]
    fn excludes_unreachable_block_starts_after_terminal_return() {
        // pc 0: push_0; pc 1: return; pc 2: nop (dead); pc 3: return_undef (dead)
        let code = [
            sys::QJSJitOp_QJS_OP_push_0 as u8,
            sys::QJSJitOp_QJS_OP_return as u8,
            sys::QJSJitOp_QJS_OP_nop as u8,
            sys::QJSJitOp_QJS_OP_return_undef as u8,
        ];
        let decoded = decode_bytecode(&make_info(&code), 1024).expect("should decode");
        assert!(decoded.block_starts.contains(&0));
        assert!(!decoded.block_starts.contains(&2));
    }
}
