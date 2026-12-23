#ifndef QJS_H
#define QJS_H

#include "quickjs.h"

JSValue QJS_NewBool(JSContext *ctx, bool val);

JSValue QJS_NewInt32(JSContext *ctx, int32_t val);
int QJS_ToUint32(JSContext *ctx, uint32_t *pres, JSValue val);

JSValue QJS_NewFloat64(JSContext *ctx, double val);

JSValue QJS_NewUint32(JSContext *ctx, uint32_t val);
JSValue QJS_NewUndefined(JSContext *ctx);
JSValue QJS_NewNull(JSContext *ctx);
bool QJS_IsNumber(JSContext *ctx, JSValue v);
bool QJS_IsBigInt(JSContext *ctx, JSValue v);
bool QJS_IsBool(JSContext *ctx, JSValue v);
bool QJS_IsUndefined(JSContext *ctx, JSValue v);
bool QJS_IsException(JSContext *ctx, JSValue v);
bool QJS_IsNull(JSContext *ctx, JSValue v);
bool QJS_IsString(JSContext *ctx, JSValue v);
bool QJS_IsSymbol(JSContext *ctx, JSValue v);
bool QJS_IsObject(JSContext *ctx, JSValue v);

/* Debug Only */
int QJS_GetRefCount(JSValue v);

/*
 * Free memory allocated by QuickJS APIs (eg JS_WriteObject).
 *
 * Bindgen allowlists currently don't expose `js_free` (lowercase), so we wrap it.
 */
void QJS_Free(JSContext *ctx, void *ptr);

/*
 * Stable identity helpers for JSValue that avoid reading uninitialized union/padding bytes
 * (important when JSValue is a struct on 64-bit builds).
 */
int32_t QJS_ValueIdentTag(JSValue v);
uint64_t QJS_ValueIdentPayload(JSValue v);

/*
 * Bytes the runtime has allocated, read in O(1).
 *
 * JS_ComputeMemoryUsage() reports the same figure as malloc_size but walks the whole heap. A host
 * that collects between frames can read this after JS_RunGC() and set a GC threshold relative to
 * the live heap, without that walk on every frame.
 */
size_t QJS_GetMallocSize(JSRuntime *rt);
void QJS_DiscardPendingJobs(JSRuntime *rt);

/*
* create class
*
* @param name: Name of the JavaScript constructor function
* @param constructorCb: constructor callback function
* @param callAsFuncCb: callback function when call object as function
* #param finalizer: finalizer callback to release resource required by constructor
* @return A JSValue representing the constructor function for the class.
*
* in quickjs-ng, class ID is managed at Runtime level
* caller is responsible for avoid duplicated registration
*/
JSValue QJS_CreateClass(JSContext *ctx, const char *class_name, JSCFunction *constructorCb,
                        JSClassCall *callAsFuncCb, JSClassFinalizer *finalizer, JSClassGCMark *gc_mark);

/*
 * create object of class represented by @param constructor
 *
 * @param: privateDate is option opaque to save into object
 */
JSValue QJS_ObjectMake(JSContext *ctx, JSValue constructor, void *privateDate);

/*
 * get private date from object
 */
void *QJS_ObjectGetPrivate(JSValue object);

#ifdef CONFIG_RONG_JIT

/*
 * QuickJS opcode enum mirrored from quickjs-opcode.h so Rust JIT code stays
 * automatically in sync with the vendored quickjs-ng bytecode numbering.
 */
typedef enum QJSJitOp {
#define FMT(f)
#define DEF(id, size, n_pop, n_push, f) QJS_OP_ ## id,
#define def(id, size, n_pop, n_push, f)
#include "quickjs-opcode.h"
#undef def
#undef DEF
#undef FMT
    QJS_OP_COUNT
} QJSJitOp;

typedef int (*QJSJitCallHook)(
    JSContext *caller_ctx,
    void *jit_opaque,
    void *bytecode,
    const JSValue *func_obj,
    const JSValue *this_obj,
    const JSValue *new_target,
    int argc,
    const JSValue *argv,
    int flags,
    JSValue *ret_out
);

typedef void (*QJSJitFreeBytecodeHook)(
    void *jit_opaque,
    void *bytecode,
    void *jit_data
);

typedef void (*QJSJitFreeRuntimeHook)(void *jit_opaque);

typedef struct QJSJitBytecodeInfo {
    const uint8_t *buf;
    uint32_t len;
    uint16_t arg_count;
    uint16_t var_count;
    uint16_t stack_size;
    uint16_t var_ref_count;
    uint16_t closure_var_count;
    uint8_t is_strict_mode;
    uint8_t func_kind;
    int32_t cpool_count;
    const JSValue *cpool;
    JSContext *realm;
} QJSJitBytecodeInfo;

typedef int (*QJSJitNativeFn)(
    JSContext *ctx,
    const JSValue *func_obj,
    const JSValue *this_obj,
    int argc,
    const JSValue *argv,
    JSValue *ret_out
);

/*
 * Runtime-verified QuickJS internal field offsets and bitfield masks used by
 * Cranelift inline IC, fast-array, and self-recursion lowering.
 */
typedef struct QJSJitLayout {
    uint32_t obj_class_id_off;
    uint32_t obj_flags_off;
    uint8_t obj_is_exotic_mask;
    uint8_t obj_fast_array_mask;
    uint16_t class_id_array;
    uint16_t class_id_bytecode_func;
    uint16_t class_id_uint8c_array;
    uint16_t class_id_int8_array;
    uint16_t class_id_uint8_array;
    uint16_t class_id_int32_array;
    uint16_t class_id_float64_array;
    uint32_t obj_shape_off;
    uint32_t obj_prop_off;
    uint32_t obj_array_values_off;
    uint32_t obj_array_count_off;
    uint32_t obj_typed_array_off;
    uint32_t ta_buffer_off;
    uint32_t obj_array_buffer_off;
    uint32_t abuf_immutable_off;
    uint32_t shape_prop_hash_mask_off;
    uint32_t shape_prop_count_off;
    uint32_t shape_proto_off;
    uint32_t shape_hash_table_off;
    uint32_t shape_prop_flags_mask_get;
    uint32_t shape_prop_flags_mask_put;
    uint32_t shape_prop_flags_val_put;
    uint32_t cache_shape_off;
    uint32_t cache_idx_off;
    uint32_t cache_var_prop_count_off;
    uint32_t cache_kind_off;
    uint32_t ctx_rt_off;
    uint32_t ctx_global_obj_off;
    uint32_t ctx_global_var_obj_off;
    uint32_t rt_current_sf_off;
    uint32_t rt_jit_enabled_off;
    uint32_t rt_jit_direct_calls_off;
    uint32_t jf_size;
    uint32_t sf_prev_frame_off;
    uint32_t sf_cur_func_off;
    uint32_t sf_arg_buf_off;
    uint32_t sf_var_buf_off;
    uint32_t sf_var_refs_off;
    uint32_t sf_cur_pc_off;
    uint32_t sf_var_ref_count_off;
    uint32_t sf_arg_count_off;
    uint32_t sf_is_strict_mode_off;
    uint32_t sf_is_constructor_off;
    uint32_t sf_cur_sp_off;
    uint32_t sf_cur_gc_obj_off;
    uint32_t jf_new_target_off;
} QJSJitLayout;

void QJS_SetJitHooks(
    JSRuntime *rt,
    void *opaque,
    QJSJitCallHook call_hook,
    QJSJitFreeBytecodeHook free_bc_hook,
    QJSJitFreeRuntimeHook free_rt_hook
);
void *QJS_GetJitOpaque(JSRuntime *rt);
void QJS_SetJitEnabled(JSRuntime *rt, int enabled);
uint64_t QJS_JitGetDirectCalls(JSRuntime *rt);
const uintptr_t *QJS_JitStackLimitPtr(JSRuntime *rt);

void QJS_JitGetBytecodeInfo(const void *bc, QJSJitBytecodeInfo *out);
int QJS_JitNamesSelf(const void *bc, int kind, uint32_t value);
uint32_t QJS_JitDescribeBytecode(JSContext *ctx, const void *bc, char *buf, uint32_t size);
void QJS_JitGetLayout(QJSJitLayout *out);
void QJS_JitInspectConst(const JSValue *cpool, uint32_t idx, uint64_t *u_out, int64_t *tag_out);
void *QJS_JitGetBytecodeData(const void *bc);
void QJS_JitSetBytecodeData(void *bc, void *data);
void QJS_JitSetBytecodeEntry(void *bc, QJSJitNativeFn fn);
uint32_t QJS_JitIncCallCount(void *bc);
uint32_t QJS_JitValueSize(void);
int QJS_JitCheckValueLayout(void);
void QJS_JitOnException(JSContext *ctx);
void QJS_JitInitUndefined(JSValue *slots, uint32_t count);
void QJS_JitFreeSlots(JSContext *ctx, const JSValue *slots, uint32_t count);
int QJS_JitInvoke(
    JSContext *ctx,
    QJSJitNativeFn fn,
    const void *bc,
    const JSValue *func_obj,
    const JSValue *this_obj,
    const JSValue *new_target,
    int argc,
    const JSValue *argv,
    JSValue *ret_out
);
int QJS_JitInvokeDirect(
    JSContext *caller_ctx,
    const void *bc,
    const JSValue *func_obj,
    const JSValue *this_obj,
    const JSValue *new_target,
    int argc,
    const JSValue *argv,
    JSValue *ret_out
);

int QJS_JitPollInterrupts(JSContext *ctx);
int QJS_JitCheckStack(JSContext *ctx, size_t frame_bytes);
void QJS_JitFreeLast(JSContext *ctx, const JSValue *v);
int32_t QJS_JitRefCountOffset(void);

/*
 * A property read/write site's cache: the slot the property was found in, on the receiver itself
 * or, with the receiver's shared shape held, on its prototype.
 */
typedef struct QJSJitPropCache {
    void *shape;
    uint32_t idx;
    uint32_t var_prop_count;
    uint16_t fills;
    uint8_t kind;
} QJSJitPropCache;
QJSJitPropCache *QJS_JitAllocCaches(JSContext *ctx, void *bc, uint32_t count);
void QJS_JitFreeCaches(JSRuntime *rt, void *bc);
void QJS_JitMarkCaches(JSRuntime *rt, void *bc, JS_MarkFunc *mark_func);
int QJS_JitGetFieldCached(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *out,
                          QJSJitPropCache *cache);
int QJS_JitPutFieldCached(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *val,
                          QJSJitPropCache *cache);
int QJS_JitGetVarCached(JSContext *ctx, uint32_t atom, JSValue *out, QJSJitPropCache *cache,
                        int throw_ref_error);
int QJS_JitToBool(JSContext *ctx, JSValue *v);
int QJS_JitBoxThis(JSContext *ctx, const JSValue *this_obj, JSValue *out);
void QJS_JitThrowUninitialized(JSContext *ctx, uint32_t idx);
int QJS_JitCall(
    JSContext *ctx,
    const JSValue *func_obj,
    const JSValue *this_obj,
    int argc,
    const JSValue *argv,
    JSValue *ret_out,
    JSValue *free_base,
    int free_count
);
void QJS_JitFreePair(JSContext *ctx, JSValue *a, JSValue *b);
int QJS_JitBinarySlow(JSContext *ctx, int opcode, JSValue *a, JSValue *b, JSValue *dst);
int QJS_JitUnarySlow(
    JSContext *ctx,
    int opcode,
    const JSValue *a,
    JSValue *out
);
int QJS_JitPostIncSlow(
    JSContext *ctx,
    int opcode,
    const JSValue *a,
    JSValue *old_out,
    JSValue *new_out
);
int QJS_JitPushAtomValue(JSContext *ctx, uint32_t atom, JSValue *out);
int QJS_JitPushEmptyString(JSContext *ctx, JSValue *out);
int QJS_JitNewObject(JSContext *ctx, JSValue *out);
int QJS_JitArrayFrom(JSContext *ctx, int argc, const JSValue *argv, JSValue *out);
int QJS_JitThrow(JSContext *ctx, const JSValue *val);
int QJS_JitUnwind(JSContext *ctx, JSValue *stack_base, JSValue *stack_end);
int QJS_JitInvalidRet(JSContext *ctx);
void QJS_JitBindFrame(JSContext *ctx, JSValue *arg_buf, JSValue *var_buf, void **var_refs,
                      uint32_t var_ref_count, uint32_t arg_count);
void QJS_JitCloseFrame(JSContext *ctx);
int QJS_JitOp(JSContext *ctx, int opcode, uint32_t a, uint32_t b, JSValue *sp, JSValue *slots_end, const JSValue *func_obj, const JSValue *this_obj, int argc, const JSValue *argv);
int QJS_JitToPropKey2(JSContext *ctx, const JSValue *obj, const JSValue *key, JSValue *out);
int QJS_JitDefineField(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *val);
int QJS_JitDefineArrayEl(JSContext *ctx, const JSValue *arr, const JSValue *idx, const JSValue *val);
int QJS_JitAppend(JSContext *ctx, JSValue *sp);
int QJS_JitGetVar(JSContext *ctx, uint32_t atom, JSValue *out);
int QJS_JitGetVarUndef(JSContext *ctx, uint32_t atom, JSValue *out);
int QJS_JitPutVar(JSContext *ctx, uint32_t atom, const JSValue *val);
int QJS_JitGetField(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *out);
int QJS_JitPutField(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *val);
int QJS_JitGetArrayEl(JSContext *ctx, JSValue *obj, JSValue *idx, JSValue *out);
int QJS_JitPutArrayEl(JSContext *ctx, JSValue *obj, JSValue *idx, JSValue *val);
uint32_t QJS_JitAtomLength(void);
uint32_t QJS_JitFuncVarRefsOffset(void);
uint32_t QJS_JitVarRefValueOffset(void);
int QJS_JitGetClosureVar(JSContext *ctx, const JSValue *func_obj, uint32_t idx, JSValue *out);

#endif /* CONFIG_RONG_JIT */

#endif
