bool _QJS_SetCFuncMagic(JSValue func_obj, int magic){
    JSObject *p;
    if (JS_VALUE_GET_TAG(func_obj) != JS_TAG_OBJECT)
        return false;

    p = JS_VALUE_GET_OBJ(func_obj);
    p->u.cfunc.magic = magic;
    return true;
}

int _QJS_GetCFuncMagic(JSValue func_obj){
    JSObject *p;
    if (JS_VALUE_GET_TAG(func_obj) != JS_TAG_OBJECT)
        return -1;

    p = JS_VALUE_GET_OBJ(func_obj);
    return p->u.cfunc.magic;
}

int QJS_GetRefCount(JSValue v)
{
    int count=-1;
    if (JS_VALUE_HAS_REF_COUNT(v)) {
        // The count lives in the allocator block header since QuickJS-NG 0.18.
        count = JS_REF_COUNT(JS_VALUE_GET_PTR(v));
    }
    return count;
}

void QJS_Free(JSContext *ctx, void *ptr)
{
    if (ptr) {
        js_free(ctx, ptr);
    }
}

size_t QJS_GetMallocSize(JSRuntime *rt)
{
    return rt->malloc_state.malloc_size;
}

/* Drops every queued job unrun. Freeing a job's values can queue another. */
void QJS_DiscardPendingJobs(JSRuntime *rt)
{
    while (!list_empty(&rt->job_list)) {
        JSJobEntry *e = list_entry(rt->job_list.next, JSJobEntry, link);
        list_del(&e->link);
        for (int i = 0; i < e->argc; i++)
            JS_FreeValueRT(rt, e->argv[i]);
        js_free_rt(rt, e);
    }
}

int32_t QJS_ValueIdentTag(JSValue v)
{
    return JS_VALUE_GET_NORM_TAG(v);
}

uint64_t QJS_ValueIdentPayload(JSValue v)
{
    int32_t tag = JS_VALUE_GET_NORM_TAG(v);

    if (tag == JS_TAG_FLOAT64) {
        union {
            double d;
            uint64_t u;
        } bits;
        bits.d = JS_VALUE_GET_FLOAT64(v);
        return bits.u;
    }

    if (tag < 0) {
        return (uint64_t)(uintptr_t)JS_VALUE_GET_PTR(v);
    }

    if (tag == JS_TAG_SHORT_BIG_INT) {
        return (uint32_t)JS_VALUE_GET_SHORT_BIG_INT(v);
    }

    return (uint32_t)JS_VALUE_GET_INT(v);
}

#ifdef CONFIG_RONG_JIT

void QJS_SetJitHooks(
    JSRuntime *rt,
    void *opaque,
    QJSJitCallHook call_hook,
    QJSJitFreeBytecodeHook free_bc_hook,
    QJSJitFreeRuntimeHook free_rt_hook
)
{
    rt->jit_opaque = opaque;
    rt->jit_call = call_hook;
    rt->jit_free_bytecode = free_bc_hook;
    rt->jit_free_runtime = free_rt_hook;
    rt->jit_enabled = (call_hook != NULL) ? 1 : 0;
}

void *QJS_GetJitOpaque(JSRuntime *rt)
{
    return rt->jit_opaque;
}

void QJS_SetJitEnabled(JSRuntime *rt, int enabled)
{
    rt->jit_enabled = enabled ? 1 : 0;
}

uint64_t QJS_JitGetDirectCalls(JSRuntime *rt)
{
    return rt->jit_direct_calls;
}

const uintptr_t *QJS_JitStackLimitPtr(JSRuntime *rt)
{
    return &rt->stack_limit;
}

void QJS_JitGetBytecodeInfo(const void *bc, QJSJitBytecodeInfo *out)
{
    const JSFunctionBytecode *b = (const JSFunctionBytecode *)bc;
    out->buf = b->byte_code_buf;
    out->len = (uint32_t)b->byte_code_len;
    out->arg_count = b->arg_count;
    out->var_count = b->var_count;
    out->stack_size = b->stack_size;
    out->var_ref_count = b->var_ref_count;
    out->closure_var_count = b->closure_var_count;
    out->is_strict_mode = b->is_strict_mode;
    out->func_kind = b->func_kind;
    out->cpool_count = b->cpool_count;
    out->cpool = b->cpool;
    out->realm = b->realm;
}

/* Whether a global (kind 0, by atom), a closure variable (1) or a local (2) has the function's
   own name: a call through one of them can be a call to the function itself. */
int QJS_JitNamesSelf(const void *bc, int kind, uint32_t value)
{
    const JSFunctionBytecode *b = bc;
    JSAtom name = b->func_name, other = JS_ATOM_NULL;
    if (name == JS_ATOM_NULL || name == JS_ATOM_empty_string)
        return 0;
    switch (kind) {
    case 0:
        other = (JSAtom)value;
        break;
    case 1:
        if (b->closure_var && value < (uint32_t)b->closure_var_count)
            other = b->closure_var[value].var_name;
        break;
    case 2:
        if (b->vardefs && value < (uint32_t)b->var_count)
            other = b->vardefs[b->arg_count + value].var_name;
        break;
    }
    return other == name;
}

/* Writes "name file:line" for a profiler's symbol map; returns the length written. */
uint32_t QJS_JitDescribeBytecode(JSContext *ctx, const void *bc, char *buf, uint32_t size)
{
    const JSFunctionBytecode *b = (const JSFunctionBytecode *)bc;
    char name[64], file[96];
    int n;
    if (size == 0)
        return 0;
    JS_AtomGetStr(ctx, name, sizeof(name), b->func_name);
    JS_AtomGetStr(ctx, file, sizeof(file), b->filename);
    n = snprintf(buf, size, "%s %s:%d", name[0] ? name : "<anonymous>", file, b->line_num);
    if (n < 0)
        n = 0;
    return (uint32_t)n < size ? (uint32_t)n : size - 1;
}

void *QJS_JitGetBytecodeData(const void *bc)
{
    const JSFunctionBytecode *b = (const JSFunctionBytecode *)bc;
    return b->jit_data;
}

void QJS_JitSetBytecodeData(void *bc, void *data)
{
    JSFunctionBytecode *b = (JSFunctionBytecode *)bc;
    b->jit_data = data;
}

void QJS_JitSetBytecodeEntry(void *bc, QJSJitNativeFn fn)
{
    JSFunctionBytecode *b = (JSFunctionBytecode *)bc;
    b->jit_entry = fn;
}

uint32_t QJS_JitIncCallCount(void *bc)
{
    JSFunctionBytecode *b = (JSFunctionBytecode *)bc;
    return ++b->jit_call_count;
}

uint32_t QJS_JitValueSize(void)
{
    return (uint32_t)sizeof(JSValue);
}

/*
 * The frame compiled code runs under: the interpreter's frame, plus the new.target the
 * interpreter keeps in a local. Undefined for a plain call.
 */
typedef struct QJSJitFrame {
    JSStackFrame sf;
    JSValue new_target;
} QJSJitFrame;

void QJS_JitGetLayout(QJSJitLayout *out)
{
    JSObject dummy_obj;
    uint8_t *raw_obj = (uint8_t *)&dummy_obj;
    uint32_t flags_off = (uint32_t)sizeof(JSGCObjectHeader);
    JSShapeProperty dummy_prs;
    uint32_t w_get = 0, w_put_mask = 0, w_put_val = 0;

    memset(out, 0, sizeof(*out));
    memset(&dummy_obj, 0, sizeof(dummy_obj));
    dummy_obj.is_exotic = 1;
    out->obj_is_exotic_mask = raw_obj[flags_off];

    memset(&dummy_obj, 0, sizeof(dummy_obj));
    dummy_obj.fast_array = 1;
    out->obj_fast_array_mask = raw_obj[flags_off];

    memset(&dummy_prs, 0, sizeof(dummy_prs));
    dummy_prs.flags = JS_PROP_TMASK;
    memcpy(&w_get, &dummy_prs, sizeof(uint32_t));

    memset(&dummy_prs, 0, sizeof(dummy_prs));
    dummy_prs.flags = JS_PROP_TMASK | JS_PROP_WRITABLE | JS_PROP_LENGTH;
    memcpy(&w_put_mask, &dummy_prs, sizeof(uint32_t));

    memset(&dummy_prs, 0, sizeof(dummy_prs));
    dummy_prs.flags = JS_PROP_WRITABLE;
    memcpy(&w_put_val, &dummy_prs, sizeof(uint32_t));

    out->obj_class_id_off = (uint32_t)offsetof(JSObject, class_id);
    out->obj_flags_off = flags_off;
    out->class_id_array = (uint16_t)JS_CLASS_ARRAY;
    out->class_id_bytecode_func = (uint16_t)JS_CLASS_BYTECODE_FUNCTION;
    out->class_id_uint8c_array = (uint16_t)JS_CLASS_UINT8C_ARRAY;
    out->class_id_int8_array = (uint16_t)JS_CLASS_INT8_ARRAY;
    out->class_id_uint8_array = (uint16_t)JS_CLASS_UINT8_ARRAY;
    out->class_id_int32_array = (uint16_t)JS_CLASS_INT32_ARRAY;
    out->class_id_float64_array = (uint16_t)JS_CLASS_FLOAT64_ARRAY;
    out->obj_shape_off = (uint32_t)offsetof(JSObject, shape);
    out->obj_prop_off = (uint32_t)offsetof(JSObject, prop);
    out->obj_array_values_off = (uint32_t)offsetof(JSObject, u.array.u.values);
    out->obj_array_count_off = (uint32_t)offsetof(JSObject, u.array.count);
    out->obj_typed_array_off = (uint32_t)offsetof(JSObject, u.typed_array);
    out->ta_buffer_off = (uint32_t)offsetof(JSTypedArray, buffer);
    out->obj_array_buffer_off = (uint32_t)offsetof(JSObject, u.array_buffer);
    out->abuf_immutable_off = (uint32_t)offsetof(JSArrayBuffer, immutable);
    out->shape_prop_hash_mask_off = (uint32_t)offsetof(JSShape, prop_hash_mask);
    out->shape_prop_count_off = (uint32_t)offsetof(JSShape, prop_count);
    out->shape_proto_off = (uint32_t)offsetof(JSShape, proto);
    out->shape_hash_table_off = (uint32_t)offsetof(JSShape, hash_table);
    out->shape_prop_flags_mask_get = w_get;
    out->shape_prop_flags_mask_put = w_put_mask;
    out->shape_prop_flags_val_put = w_put_val;
    out->cache_shape_off = (uint32_t)offsetof(QJSJitPropCache, shape);
    out->cache_idx_off = (uint32_t)offsetof(QJSJitPropCache, idx);
    out->cache_var_prop_count_off = (uint32_t)offsetof(QJSJitPropCache, var_prop_count);
    out->cache_kind_off = (uint32_t)offsetof(QJSJitPropCache, kind);
    out->ctx_rt_off = (uint32_t)offsetof(JSContext, rt);
#ifdef JS_NAN_BOXING
    /* JSValue is a bare uint64_t here; QJS_JitCheckValueLayout rejects the JIT anyway. */
    out->ctx_global_obj_off = (uint32_t)offsetof(JSContext, global_obj);
    out->ctx_global_var_obj_off = (uint32_t)offsetof(JSContext, global_var_obj);
#else
    out->ctx_global_obj_off =
        (uint32_t)(offsetof(JSContext, global_obj) + offsetof(JSValue, u));
    out->ctx_global_var_obj_off =
        (uint32_t)(offsetof(JSContext, global_var_obj) + offsetof(JSValue, u));
#endif
    out->rt_current_sf_off = (uint32_t)offsetof(JSRuntime, current_stack_frame);
    out->rt_jit_enabled_off = (uint32_t)offsetof(JSRuntime, jit_enabled);
    out->rt_jit_direct_calls_off = (uint32_t)offsetof(JSRuntime, jit_direct_calls);
    out->jf_size = (uint32_t)sizeof(QJSJitFrame);
    out->sf_prev_frame_off = (uint32_t)offsetof(JSStackFrame, prev_frame);
    out->sf_cur_func_off = (uint32_t)offsetof(JSStackFrame, cur_func);
    out->sf_arg_buf_off = (uint32_t)offsetof(JSStackFrame, arg_buf);
    out->sf_var_buf_off = (uint32_t)offsetof(JSStackFrame, var_buf);
    out->sf_var_refs_off = (uint32_t)offsetof(JSStackFrame, var_refs);
    out->sf_cur_pc_off = (uint32_t)offsetof(JSStackFrame, cur_pc);
    out->sf_var_ref_count_off = (uint32_t)offsetof(JSStackFrame, var_ref_count);
    out->sf_arg_count_off = (uint32_t)offsetof(JSStackFrame, arg_count);
    out->sf_is_strict_mode_off = (uint32_t)offsetof(JSStackFrame, is_strict_mode);
    out->sf_is_constructor_off = (uint32_t)offsetof(JSStackFrame, is_constructor);
    out->sf_cur_sp_off = (uint32_t)offsetof(JSStackFrame, cur_sp);
    out->sf_cur_gc_obj_off = (uint32_t)offsetof(JSStackFrame, cur_gc_obj);
    out->jf_new_target_off = (uint32_t)offsetof(QJSJitFrame, new_target);
}

void QJS_JitInspectConst(const JSValue *cpool, uint32_t idx, uint64_t *u_out, int64_t *tag_out)
{
#ifdef JS_NAN_BOXING
    /* Unreachable: the JIT never compiles on NaN-boxing (32-bit) builds. */
    (void)cpool;
    (void)idx;
    *u_out = 0;
    *tag_out = JS_TAG_UNDEFINED;
#else
    JSValue v = cpool[idx];
    int64_t tag = v.tag;
    uint64_t u = 0;
    if (tag == JS_TAG_FLOAT64) {
        double d = JS_VALUE_GET_FLOAT64(v);
        memcpy(&u, &d, sizeof(uint64_t));
    } else if (tag < 0) {
        u = (uint64_t)(uintptr_t)JS_VALUE_GET_PTR(v);
    } else if (tag == JS_TAG_INT || tag == JS_TAG_BOOL || tag == JS_TAG_CATCH_OFFSET ||
               tag == JS_TAG_SHORT_BIG_INT) {
        u = (uint64_t)(uint32_t)JS_VALUE_GET_INT(v);
    }
    *u_out = u;
    *tag_out = tag;
#endif
}

int QJS_JitCheckValueLayout(void)
{
#ifdef JS_NAN_BOXING
    return 0;
#else
    QJSJitLayout l;
    QJS_JitGetLayout(&l);
    return sizeof(JSValue) == 16 &&
           offsetof(JSValue, u) == 0 &&
           offsetof(JSValue, tag) == 8 &&
           offsetof(JSStackFrame, prev_frame) == 0 &&
           /* A compiled self-call writes the frame field by field; a field added to
              JSStackFrame would be left uninitialised, so pin the whole layout. */
           sizeof(JSStackFrame) == 80 &&
           offsetof(JSStackFrame, is_constructor) == 61 &&
           offsetof(JSStackFrame, cur_sp) == 64 &&
           offsetof(JSStackFrame, cur_gc_obj) == 72 &&
           sizeof(QJSJitFrame) >= 8 &&
           (sizeof(QJSJitFrame) % 8) == 0 &&
           sizeof(JSShapeProperty) == 8 &&
           offsetof(JSShapeProperty, atom) == 4 &&
           sizeof(JSProperty) == 16 &&
           offsetof(JSProperty, u.value) == 0 &&
           sizeof(((JSObject *)0)->class_id) == 2 &&
           sizeof(((JSObject *)0)->u.array.count) == 4 &&
           sizeof(((JSShape *)0)->prop_count) == 4 &&
           sizeof(((JSShape *)0)->prop_hash_mask) == 4 &&
           sizeof(((QJSJitPropCache *)0)->var_prop_count) == 4 &&
           sizeof(((JSStackFrame *)0)->is_strict_mode) == 1 &&
           sizeof(((JSStackFrame *)0)->is_constructor) == 1 &&
           sizeof(((JSArrayBuffer *)0)->immutable) == 1 &&
           l.obj_is_exotic_mask != 0 &&
           l.obj_fast_array_mask != 0 &&
           (l.obj_is_exotic_mask & l.obj_fast_array_mask) == 0 &&
           l.shape_prop_flags_mask_get != 0 &&
           l.shape_prop_flags_val_put != 0 &&
           (l.shape_prop_flags_mask_put & l.shape_prop_flags_val_put) ==
               l.shape_prop_flags_val_put;
#endif
}

void QJS_JitOnException(JSContext *ctx)
{
    JSRuntime *rt = ctx->rt;
    if (needs_backtrace(rt->current_exception) || JS_IsUndefined(ctx->error_back_trace)) {
        build_backtrace(ctx, rt->current_exception, JS_UNDEFINED, NULL, 0, 0, 0);
    }
}

void QJS_JitInitUndefined(JSValue *slots, uint32_t count)
{
    for (uint32_t i = 0; i < count; i++) {
        slots[i] = JS_UNDEFINED;
    }
}

void QJS_JitFreeSlots(JSContext *ctx, const JSValue *slots, uint32_t count)
{
    for (uint32_t i = 0; i < count; i++) {
        JS_FreeValue(ctx, slots[i]);
    }
}

static inline int jit_invoke_impl(
    JSContext *ctx,
    QJSJitNativeFn fn,
    const JSFunctionBytecode *b,
    const JSValue *func_obj,
    const JSValue *this_obj,
    const JSValue *new_target,
    int argc,
    const JSValue *argv,
    JSValue *ret_out
)
{
    JSRuntime *rt = ctx->rt;
    QJSJitFrame frame;
    JSStackFrame *sf = &frame.sf;
    int rc;

    sf->prev_frame = rt->current_stack_frame;
    sf->cur_func = *func_obj;
    sf->arg_buf = NULL;
    sf->var_buf = NULL;
    sf->var_refs = NULL;
    sf->cur_pc = b->byte_code_buf + 1;
    sf->var_ref_count = 0;
    sf->arg_count = 0;
    sf->is_strict_mode = b->is_strict_mode;
    sf->is_constructor = !JS_IsUndefined(*new_target);
    sf->cur_sp = NULL;
    sf->cur_gc_obj = NULL;
    frame.new_target = *new_target;
    rt->current_stack_frame = sf;

    rc = fn(ctx, func_obj, this_obj, argc, argv, ret_out);

    if (unlikely(rc == 0 && JS_IsException(*ret_out))) {
        QJS_JitOnException(ctx);
    }
    rt->current_stack_frame = sf->prev_frame;
    return rc;
}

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
)
{
    return jit_invoke_impl(
        ctx,
        fn,
        (const JSFunctionBytecode *)bc,
        func_obj,
        this_obj,
        new_target,
        argc,
        argv,
        ret_out
    );
}

int QJS_JitInvokeDirect(
    JSContext *caller_ctx,
    const void *bc,
    const JSValue *func_obj,
    const JSValue *this_obj,
    const JSValue *new_target,
    int argc,
    const JSValue *argv,
    JSValue *ret_out
)
{
    const JSFunctionBytecode *b = (const JSFunctionBytecode *)bc;
    JSRuntime *rt = caller_ctx->rt;
    JSContext *exec_ctx = b->realm ? b->realm : caller_ctx;
    rt->jit_direct_calls++;
    if (likely(jit_invoke_impl(exec_ctx, b->jit_entry, b, func_obj, this_obj, new_target, argc,
                               argv, ret_out) == 0)) {
        return 1;
    }
    rt->jit_direct_calls--;
    return 0;
}

int QJS_JitPollInterrupts(JSContext *ctx)
{
    return js_poll_interrupts(ctx);
}

int QJS_JitCheckStack(JSContext *ctx, size_t frame_bytes)
{
    if (js_check_stack_overflow(ctx->rt, frame_bytes)) {
        JS_ThrowStackOverflow(ctx);
        return 1;
    }
    return 0;
}

/* Frees a value whose reference count compiled code has already dropped to zero. */
void QJS_JitFreeLast(JSContext *ctx, const JSValue *v)
{
    js_free_value_rt(ctx->rt, *v);
}

/* Where a reference-counted value's count lives, relative to its pointer. */
int32_t QJS_JitRefCountOffset(void)
{
    return (int32_t)offsetof(JSMallocBlockHeader, ref_count) -
           (int32_t)offsetof(JSMallocBlockHeader, user_data);
}

/* Truthiness of a frame slot's value, which it releases (the slot is left undefined). */
int QJS_JitToBool(JSContext *ctx, JSValue *v)
{
    JSValue val = *v;
    *v = JS_UNDEFINED;
    int r = JS_ToBool(ctx, val);
    JS_FreeValue(ctx, val);
    return r;
}

int QJS_JitBoxThis(JSContext *ctx, const JSValue *this_obj, JSValue *out)
{
    JSValue v = *this_obj;
    uint32_t tag = JS_VALUE_GET_TAG(v);
    JSValue val;
    if ((int32_t)tag == JS_TAG_OBJECT) {
        val = JS_DupValue(ctx, v);
    } else if (tag == JS_TAG_NULL || tag == JS_TAG_UNDEFINED) {
        val = JS_DupValue(ctx, ctx->global_obj);
    } else {
        val = JS_ToObject(ctx, v);
        if (JS_IsException(val)) {
            *out = JS_EXCEPTION;
            return 1;
        }
    }
    *out = val;
    return 0;
}

void QJS_JitThrowUninitialized(JSContext *ctx, uint32_t idx)
{
    JSStackFrame *sf = ctx->rt->current_stack_frame;
    JSFunctionBytecode *b = sf ? JS_GetFunctionBytecode(sf->cur_func) : NULL;
    if (b) {
        JS_ThrowReferenceErrorUninitialized2(ctx, b, (int)idx, false);
    } else {
        JS_ThrowReferenceErrorUninitialized(ctx, JS_ATOM_NULL);
    }
}

static int jit_call(
    JSContext *ctx,
    const JSValue *func_obj,
    const JSValue *this_obj,
    int argc,
    const JSValue *argv,
    JSValue *ret_out
)
{
    /* Fast path: direct JIT-to-JIT dispatch without JS_CallInternal or Rust hook overhead. */
    if (likely(JS_VALUE_GET_TAG(*func_obj) == JS_TAG_OBJECT)) {
        JSObject *p = JS_VALUE_GET_OBJ(*func_obj);
        if (likely(p->class_id == JS_CLASS_BYTECODE_FUNCTION)) {
            JSFunctionBytecode *b = p->u.func.function_bytecode;
            QJSJitNativeFn fn = b->jit_entry;
            JSRuntime *rt = ctx->rt;
            if (likely(fn != NULL && rt->jit_enabled)) {
                if (unlikely((++rt->jit_direct_calls & 1023) == 0) && js_poll_interrupts(ctx)) {
                    *ret_out = JS_EXCEPTION;
                    return 1;
                }
                JSContext *exec_ctx = b->realm ? b->realm : ctx;
                JSValue undef = JS_UNDEFINED;
                int rc = jit_invoke_impl(exec_ctx, fn, b, func_obj, this_obj, &undef, argc, argv,
                                         ret_out);
                if (likely(rc == 0)) {
                    return JS_IsException(*ret_out) ? 1 : 0;
                }
            }
        }
    }

    JSValue res = JS_CallInternal(
        ctx,
        *func_obj,
        *this_obj,
        JS_UNDEFINED,
        argc,
        (JSValue *)argv,
        /* argv is the caller's frame slots, which it frees after the call: the callee may use
           them as its arguments in place, as with the interpreter's own calls. */
        0
    );
    *ret_out = res;
    return JS_IsException(res) ? 1 : 0;
}

/* A call from compiled code; afterwards it frees `free_count` frame slots from `free_base`
   (callee, this, arguments), which keeps that out of every call site's code. */
int QJS_JitCall(
    JSContext *ctx,
    const JSValue *func_obj,
    const JSValue *this_obj,
    int argc,
    const JSValue *argv,
    JSValue *ret_out,
    JSValue *free_base,
    int free_count
)
{
    int rc = jit_call(ctx, func_obj, this_obj, argc, argv, ret_out);
    for (int i = 0; i < free_count; i++) {
        JSValue v = free_base[i];
        free_base[i] = JS_UNDEFINED;
        JS_FreeValue(ctx, v);
    }
    return rc;
}

/*
 * A binary operator on two frame slots. The operands move out of their slots, as the
 * interpreter's helpers consume them, and the result goes to `dst` (one of the two slots, or a
 * local for add_loc). On failure the slots are left undefined and the operands released.
 */
/* Releases two frame slots whose values compiled code is done with. */
void QJS_JitFreePair(JSContext *ctx, JSValue *a, JSValue *b)
{
    JSValue va = *a, vb = *b;
    *a = JS_UNDEFINED;
    *b = JS_UNDEFINED;
    JS_FreeValue(ctx, va);
    JS_FreeValue(ctx, vb);
}

int QJS_JitBinarySlow(
    JSContext *ctx,
    int opcode,
    JSValue *a,
    JSValue *b,
    JSValue *dst
)
{
    JSValue sp[2];
    JSValue *out = dst;
    int ret;
    /* The interpreter's own number paths, so results match it to the tag (div makes an int
       when it can, the others a float). */
    if (opcode == OP_add || opcode == OP_sub || opcode == OP_mul || opcode == OP_div) {
        int ta = JS_VALUE_GET_TAG(*a), tb = JS_VALUE_GET_TAG(*b);
        if ((ta == JS_TAG_INT || ta == JS_TAG_FLOAT64) &&
            (tb == JS_TAG_INT || tb == JS_TAG_FLOAT64)) {
            double d1 = ta == JS_TAG_INT ? JS_VALUE_GET_INT(*a) : JS_VALUE_GET_FLOAT64(*a);
            double d2 = tb == JS_TAG_INT ? JS_VALUE_GET_INT(*b) : JS_VALUE_GET_FLOAT64(*b);
            JSValue r;
            if (ta == JS_TAG_INT && tb == JS_TAG_INT && opcode != OP_div) {
                int64_t v1 = JS_VALUE_GET_INT(*a), v2 = JS_VALUE_GET_INT(*b);
                int64_t i = opcode == OP_add ? v1 + v2 : opcode == OP_sub ? v1 - v2 : v1 * v2;
                if ((int)i != i)
                    r = js_float64((double)i);
                else if (opcode == OP_mul && i == 0 && (v1 | v2) < 0)
                    r = js_float64(-0.0);
                else
                    r = js_int32((int32_t)i);
            } else if (opcode == OP_div) {
                r = js_number(d1 / d2);
            } else {
                r = js_float64(opcode == OP_add ? d1 + d2 : opcode == OP_sub ? d1 - d2 : d1 * d2);
            }
            *b = JS_UNDEFINED;
            *dst = r;
            return 0;
        }
    }
    sp[0] = *a;
    sp[1] = *b;
    *a = JS_UNDEFINED;
    *b = JS_UNDEFINED;
    switch ((OPCodeEnum)opcode) {
    case OP_add:
        ret = js_add_slow(ctx, sp + 2);
        break;
    case OP_sub:
    case OP_mul:
    case OP_div:
    case OP_mod:
    case OP_pow:
        ret = js_binary_arith_slow(ctx, sp + 2, (OPCodeEnum)opcode);
        break;
    case OP_shr:
        ret = js_shr_slow(ctx, sp + 2);
        break;
    case OP_shl:
    case OP_sar:
    case OP_and:
    case OP_or:
    case OP_xor:
        ret = js_binary_logic_slow(ctx, sp + 2, (OPCodeEnum)opcode);
        break;
    case OP_lt:
    case OP_lte:
    case OP_gt:
    case OP_gte:
        ret = js_relational_slow(ctx, sp + 2, (OPCodeEnum)opcode);
        break;
    case OP_eq:
        ret = js_eq_slow(ctx, sp + 2, false);
        break;
    case OP_neq:
        ret = js_eq_slow(ctx, sp + 2, true);
        break;
    case OP_strict_eq:
        ret = js_strict_eq_slow(ctx, sp + 2, false);
        break;
    case OP_strict_neq:
        ret = js_strict_eq_slow(ctx, sp + 2, true);
        break;
    case OP_in:
        /* Unlike the arithmetic helpers it leaves its operands to the caller on failure. */
        ret = js_operator_in(ctx, sp + 2);
        if (ret) {
            JS_FreeValue(ctx, sp[0]);
            JS_FreeValue(ctx, sp[1]);
        }
        break;
    default:
        JS_FreeValue(ctx, sp[0]);
        JS_FreeValue(ctx, sp[1]);
        JS_ThrowInternalError(ctx, "unsupported JIT binary slow opcode %d", opcode);
        *out = JS_EXCEPTION;
        return 1;
    }
    if (ret) {
        *out = JS_EXCEPTION;
        return 1;
    }
    *out = sp[0];
    return 0;
}

int QJS_JitUnarySlow(
    JSContext *ctx,
    int opcode,
    const JSValue *a,
    JSValue *out
)
{
    JSValue sp[1];
    int ret;
    sp[0] = JS_DupValue(ctx, *a);
    switch ((OPCodeEnum)opcode) {
    case OP_neg:
    case OP_plus:
    case OP_inc:
    case OP_dec:
        ret = js_unary_arith_slow(ctx, sp + 1, (OPCodeEnum)opcode);
        break;
    case OP_not:
        ret = js_not_slow(ctx, sp + 1);
        break;
    case OP_to_object:
        ret = 0;
        if (JS_VALUE_GET_TAG(sp[0]) != JS_TAG_OBJECT) {
            JSValue obj = JS_ToObject(ctx, sp[0]);
            JS_FreeValue(ctx, sp[0]);
            sp[0] = obj;
            ret = JS_IsException(obj) ? -1 : 0;
        }
        break;
    case OP_to_propkey: {
        JSValue key = JS_ToPropertyKey(ctx, sp[0]);
        JS_FreeValue(ctx, sp[0]);
        sp[0] = key;
        ret = JS_IsException(key) ? -1 : 0;
        break;
    }
    case OP_typeof: {
        JSAtom atom = js_operator_typeof(ctx, sp[0]);
        JS_FreeValue(ctx, sp[0]);
        sp[0] = JS_AtomToString(ctx, atom);
        ret = JS_IsException(sp[0]) ? -1 : 0;
        break;
    }
    default:
        JS_FreeValue(ctx, sp[0]);
        JS_ThrowInternalError(ctx, "unsupported JIT unary slow opcode %d", opcode);
        *out = JS_EXCEPTION;
        return 1;
    }
    if (ret) {
        *out = JS_EXCEPTION;
        return 1;
    }
    *out = sp[0];
    return 0;
}

int QJS_JitPostIncSlow(
    JSContext *ctx,
    int opcode,
    const JSValue *a,
    JSValue *old_out,
    JSValue *new_out
)
{
    JSValue sp[2];
    int ret;
    sp[0] = JS_DupValue(ctx, *a);
    sp[1] = JS_UNDEFINED;
    ret = js_post_inc_slow(ctx, sp + 1, (OPCodeEnum)opcode);
    if (ret) {
        JS_FreeValue(ctx, sp[0]);
        *old_out = JS_EXCEPTION;
        *new_out = JS_EXCEPTION;
        return 1;
    }
    *old_out = sp[0];
    *new_out = sp[1];
    return 0;
}

int QJS_JitPushAtomValue(JSContext *ctx, uint32_t atom, JSValue *out)
{
    *out = JS_AtomToValue(ctx, (JSAtom)atom);
    return JS_IsException(*out) ? 1 : 0;
}

int QJS_JitNewObject(JSContext *ctx, JSValue *out)
{
    *out = JS_NewObject(ctx);
    return JS_IsException(*out) ? 1 : 0;
}

/* Takes `argv` whatever happens, as JS_NewArrayFrom does: the caller clears those slots. */
int QJS_JitArrayFrom(JSContext *ctx, int argc, const JSValue *argv, JSValue *out)
{
    *out = JS_NewArrayFrom(ctx, argc, argv);
    return JS_IsException(*out) ? 1 : 0;
}

static int jit_define_field(JSContext *ctx, const JSValue *obj, uint32_t atom, const JSValue *val)
{
    return JS_DefinePropertyValue(ctx, *obj, (JSAtom)atom, js_dup(*val),
                                  JS_PROP_C_W_E | JS_PROP_THROW) < 0;
}

int QJS_JitDefineArrayEl(JSContext *ctx, const JSValue *arr, const JSValue *idx, const JSValue *val)
{
    return JS_DefinePropertyValueValue(ctx, *arr, js_dup(*idx), js_dup(*val),
                                       JS_PROP_C_W_E | JS_PROP_THROW) < 0;
}

/* `sp` is the array's slot: array, position and the spread value follow it, as on the
   interpreter's stack. Only the position changes, and only on success. */
int QJS_JitAppend(JSContext *ctx, JSValue *sp)
{
    return js_append_enumerate(ctx, sp + 3) ? 1 : 0;
}

/* obj key -> obj key': the object is tested first, then the key converted. */
int QJS_JitToPropKey2(JSContext *ctx, const JSValue *obj, const JSValue *key, JSValue *out)
{
    if (unlikely(JS_IsUndefined(*obj) || JS_IsNull(*obj))) {
        JS_ThrowTypeError(ctx, "value has no property");
        return 1;
    }
    *out = JS_ToPropertyKey(ctx, *key);
    return JS_IsException(*out) ? 1 : 0;
}

/*
 * Opcodes compiled through one helper: `sp` points one past the top of the JIT's stack slots,
 * laid out as the interpreter's stack, and each case is the interpreter's own. Values the
 * interpreter consumes by moving `sp` down are left as JS_UNDEFINED, as the JIT keeps every slot
 * above its stack top, so its cleanup frees exactly what the interpreter's unwinding would.
 * Returns 1 with a pending exception.
 */
int QJS_JitOp(
    JSContext *ctx,
    int opcode,
    uint32_t a,
    uint32_t b,
    JSValue *sp,
    JSValue *slots_end,
    const JSValue *func_obj,
    const JSValue *this_obj,
    int argc,
    const JSValue *argv
)
{
    JSValue *top = sp;
    JSObject *fp = JS_VALUE_GET_OBJ(*func_obj);
    JSFunctionBytecode *fb = fp->u.func.function_bytecode;
    JSStackFrame *sf = ctx->rt->current_stack_frame;
    /* Compiled code always runs under a QJSJitFrame. */
    JSValue new_target = ((QJSJitFrame *)sf)->new_target;
    int ret, failed = 0;
    (void)this_obj;

    switch ((OPCodeEnum)opcode) {
    case OP_private_symbol:
        *sp = JS_NewSymbolFromAtom(ctx, (JSAtom)a, JS_ATOM_TYPE_PRIVATE);
        sp++;
        if (JS_IsException(sp[-1]))
            goto exception;
        break;
    case OP_regexp:
        sp[-2] = js_regexp_constructor_internal(ctx, JS_UNDEFINED, sp[-2], sp[-1]);
        sp--;
        if (JS_IsException(sp[-1]))
            goto exception;
        break;
    case OP_push_bigint_i32:
        *sp++ = __JS_NewShortBigInt(ctx, (int)a);
        break;
    case OP_delete:
        if (js_operator_delete(ctx, sp))
            goto exception;
        sp--;
        break;
    case OP_delete_var:
        ret = JS_DeleteGlobalVar(ctx, (JSAtom)a);
        if (ret < 0)
            goto exception;
        *sp++ = js_bool(ret);
        break;
    case OP_instanceof:
        if (js_operator_instanceof(ctx, sp))
            goto exception;
        sp--;
        break;
    case OP_private_in:
        if (js_operator_private_in(ctx, sp))
            goto exception;
        sp--;
        break;
    case OP_typeof_is_undefined:
    case OP_typeof_is_function: {
        JSAtom want = opcode == OP_typeof_is_undefined ? JS_ATOM_undefined : JS_ATOM_function;
        bool is = (JSAtom)js_operator_typeof(ctx, sp[-1]) == want;
        JS_FreeValue(ctx, sp[-1]);
        sp[-1] = js_bool(is);
        break;
    }
    case OP_get_private_field: {
        JSValue val = JS_GetPrivateField(ctx, sp[-2], sp[-1]);
        JS_FreeValue(ctx, sp[-1]);
        JS_FreeValue(ctx, sp[-2]);
        sp[-2] = val;
        sp--;
        if (JS_IsException(val))
            goto exception;
        break;
    }
    case OP_put_private_field:
        ret = JS_SetPrivateField(ctx, sp[-3], sp[-1], sp[-2]);
        JS_FreeValue(ctx, sp[-3]);
        JS_FreeValue(ctx, sp[-1]);
        sp -= 3;
        if (ret < 0)
            goto exception;
        break;
    case OP_define_private_field:
        ret = JS_DefinePrivateField(ctx, sp[-3], sp[-2], sp[-1]);
        JS_FreeValue(ctx, sp[-2]);
        sp -= 2;
        if (ret < 0)
            goto exception;
        break;
    case OP_check_brand:
        ret = JS_CheckBrand(ctx, sp[-2], sp[-1]);
        if (ret < 0)
            goto exception;
        if (!ret) {
            JS_ThrowTypeError(ctx, "invalid brand on object");
            goto exception;
        }
        break;
    case OP_add_brand:
        if (JS_AddBrand(ctx, sp[-2], sp[-1]) < 0)
            goto exception;
        JS_FreeValue(ctx, sp[-2]);
        JS_FreeValue(ctx, sp[-1]);
        sp -= 2;
        break;
    case OP_set_name:
        if (JS_DefineObjectName(ctx, sp[-1], (JSAtom)a, JS_PROP_CONFIGURABLE) < 0)
            goto exception;
        break;
    case OP_set_name_computed:
        if (JS_DefineObjectNameComputed(ctx, sp[-1], sp[-2], JS_PROP_CONFIGURABLE) < 0)
            goto exception;
        break;
    case OP_set_proto: {
        JSValue proto = sp[-1];
        if (JS_IsObject(proto) || JS_IsNull(proto)) {
            if (JS_SetPrototypeInternal(ctx, sp[-2], proto, true) < 0)
                goto exception;
        }
        JS_FreeValue(ctx, proto);
        sp--;
        break;
    }
    case OP_set_home_object:
        js_method_set_home_object(ctx, sp[-1], sp[-2]);
        break;
    case OP_copy_data_properties: {
        int mask = (int)a;
        if (JS_CopyDataProperties(ctx, sp[-1 - (mask & 3)], sp[-1 - ((mask >> 2) & 7)],
                                  sp[-1 - ((mask >> 5) & 7)], 0))
            goto exception;
        break;
    }
    case OP_define_method:
    case OP_define_method_computed: {
        JSValue getter = JS_UNDEFINED, setter = JS_UNDEFINED, value = JS_UNDEFINED, obj;
        JSAtom atom;
        int flags, op_flags = (int)b;
        bool is_computed = opcode == OP_define_method_computed;
        if (is_computed) {
            atom = JS_ValueToAtom(ctx, sp[-2]);
            if (atom == JS_ATOM_NULL)
                goto exception;
        } else {
            atom = (JSAtom)a;
        }
        obj = sp[-2 - is_computed];
        flags = JS_PROP_HAS_CONFIGURABLE | JS_PROP_CONFIGURABLE | JS_PROP_HAS_ENUMERABLE | JS_PROP_THROW;
        if (op_flags & 4)
            flags |= JS_PROP_ENUMERABLE;
        op_flags &= 3;
        if (op_flags == 0) {
            value = sp[-1];
            flags |= JS_PROP_HAS_VALUE | JS_PROP_HAS_WRITABLE | JS_PROP_WRITABLE;
        } else if (op_flags == 1) {
            getter = sp[-1];
            flags |= JS_PROP_HAS_GET;
        } else {
            setter = sp[-1];
            flags |= JS_PROP_HAS_SET;
        }
        ret = js_method_set_properties(ctx, sp[-1], atom, flags, obj);
        if (ret >= 0)
            ret = JS_DefineProperty(ctx, obj, atom, value, getter, setter, flags);
        JS_FreeValue(ctx, sp[-1]);
        if (is_computed) {
            JS_FreeAtom(ctx, atom);
            JS_FreeValue(ctx, sp[-2]);
        }
        sp -= 1 + is_computed;
        if (ret < 0)
            goto exception;
        break;
    }
    case OP_get_super: {
        JSValue proto = JS_GetPrototype(ctx, sp[-1]);
        if (JS_IsException(proto))
            goto exception;
        JS_FreeValue(ctx, sp[-1]);
        sp[-1] = proto;
        break;
    }
    case OP_get_super_value: {
        JSValue val;
        JSAtom atom = JS_ValueToAtom(ctx, sp[-1]);
        if (atom == JS_ATOM_NULL)
            goto exception;
        val = JS_GetPropertyInternal(ctx, sp[-2], atom, sp[-3], false);
        JS_FreeAtom(ctx, atom);
        if (JS_IsException(val))
            goto exception;
        JS_FreeValue(ctx, sp[-1]);
        JS_FreeValue(ctx, sp[-2]);
        JS_FreeValue(ctx, sp[-3]);
        sp[-3] = val;
        sp -= 2;
        break;
    }
    case OP_put_super_value: {
        JSAtom atom;
        if (JS_VALUE_GET_TAG(sp[-3]) != JS_TAG_OBJECT) {
            JS_ThrowTypeErrorNotAnObject(ctx);
            goto exception;
        }
        atom = JS_ValueToAtom(ctx, sp[-2]);
        if (atom == JS_ATOM_NULL)
            goto exception;
        ret = JS_SetPropertyInternal2(ctx, sp[-3], atom, sp[-1], sp[-4], JS_PROP_THROW_STRICT);
        JS_FreeAtom(ctx, atom);
        JS_FreeValue(ctx, sp[-4]);
        JS_FreeValue(ctx, sp[-3]);
        JS_FreeValue(ctx, sp[-2]);
        sp -= 4;
        if (ret < 0)
            goto exception;
        break;
    }
    case OP_throw_error:
        switch ((int)b) {
        case 0: JS_ThrowTypeErrorReadOnly(ctx, JS_PROP_THROW, (JSAtom)a); break;
        case 1: JS_ThrowSyntaxErrorVarRedeclaration(ctx, (JSAtom)a); break;
        case 2: JS_ThrowReferenceErrorUninitialized(ctx, (JSAtom)a); break;
        case 3: JS_ThrowReferenceError(ctx, "unsupported reference to 'super'"); break;
        case 4: JS_ThrowTypeError(ctx, "iterator does not have a throw method"); break;
        default: JS_ThrowInternalError(ctx, "invalid throw var type %d", (int)b); break;
        }
        goto exception;
    case OP_define_var:
        if (JS_DefineGlobalVar(ctx, (JSAtom)a, (int)b))
            goto exception;
        break;
    case OP_check_define_var:
        if (JS_CheckDefineGlobalVar(ctx, (JSAtom)a, (int)b))
            goto exception;
        break;
    case OP_define_func:
        if (JS_DefineGlobalFunction(ctx, (JSAtom)a, sp[-1], (int)b))
            goto exception;
        JS_FreeValue(ctx, sp[-1]);
        sp--;
        break;
    case OP_put_var_init:
        ret = JS_SetGlobalVar(ctx, (JSAtom)a, sp[-1], OP_put_var_init - OP_put_var);
        sp--;
        if (ret < 0)
            goto exception;
        break;
    case OP_apply: {
        JSValue val = js_function_apply(ctx, sp[-3], 2, vc(&sp[-2]), (int)a);
        if (JS_IsException(val))
            goto exception;
        JS_FreeValue(ctx, sp[-3]);
        JS_FreeValue(ctx, sp[-2]);
        JS_FreeValue(ctx, sp[-1]);
        sp -= 3;
        *sp++ = val;
        break;
    }
    case OP_call_constructor: {
        int n = (int)a, i;
        JSValue *call_argv = sp - n;
        JSValue val = JS_CallConstructorInternal(ctx, call_argv[-2], call_argv[-1], n,
                                                 vc(call_argv), 0);
        if (JS_IsException(val))
            goto exception;
        for (i = -2; i < n; i++)
            JS_FreeValue(ctx, call_argv[i]);
        sp -= n + 2;
        *sp++ = val;
        break;
    }
    case OP_define_class:
    case OP_define_class_computed:
        if (js_op_define_class(ctx, sp, (JSAtom)a, (int)b, fp->u.func.var_refs, sf,
                               opcode == OP_define_class_computed) < 0)
            goto exception;
        break;
    case OP_special_object:
        switch ((int)a) {
        case OP_SPECIAL_OBJECT_ARGUMENTS:
            *sp++ = js_build_arguments(ctx, argc, vc((JSValue *)argv));
            break;
        case OP_SPECIAL_OBJECT_THIS_FUNC:
            *sp++ = js_dup(*func_obj);
            break;
        case OP_SPECIAL_OBJECT_NEW_TARGET:
            *sp++ = js_dup(new_target);
            break;
        case OP_SPECIAL_OBJECT_HOME_OBJECT:
            *sp++ = fp->u.func.home_object ? js_dup(JS_MKPTR(JS_TAG_OBJECT, fp->u.func.home_object))
                                           : JS_UNDEFINED;
            break;
        case OP_SPECIAL_OBJECT_VAR_OBJECT:
            *sp++ = JS_NewObjectProto(ctx, JS_NULL);
            break;
        case OP_SPECIAL_OBJECT_IMPORT_META:
            *sp++ = js_import_meta(ctx);
            break;
        case OP_SPECIAL_OBJECT_NULL_PROTO:
            *sp++ = JS_NewObjectProtoClass(ctx, JS_NULL, JS_CLASS_OBJECT);
            break;
        case OP_SPECIAL_OBJECT_MAPPED_ARGUMENTS:
            /* Aliases the argument slots QJS_JitBindFrame gave the frame. */
            *sp++ = js_build_mapped_arguments(ctx, argc, vc((JSValue *)argv), sf,
                                              min_int(argc, fb->arg_count));
            break;
        default:
            JS_ThrowInternalError(ctx, "unsupported JIT special object %d", (int)a);
            goto exception;
        }
        if (JS_IsException(sp[-1]))
            goto exception;
        break;
    case OP_rest: {
        int first = (int)a, i = min_int(first, argc), n = argc - i;
        *sp++ = js_create_array(ctx, n, n ? vc((JSValue *)&argv[i]) : NULL);
        if (JS_IsException(sp[-1]))
            goto exception;
        break;
    }
    case OP_for_in_start:
        if (js_for_in_start(ctx, sp))
            goto exception;
        break;
    case OP_for_in_next:
        if (js_for_in_next(ctx, sp))
            goto exception;
        sp += 2;
        break;
    case OP_for_of_start:
        if (js_for_of_start(ctx, sp, false))
            goto exception;
        sp += 1;
        /* Catch offset 0: an exception unwinding through the loop closes its iterator. */
        *sp++ = JS_NewCatchOffset(ctx, 0);
        break;
    case OP_for_of_next:
        if (js_for_of_next(ctx, sp, -3 - (int)a))
            goto exception;
        sp += 2;
        break;
    case OP_iterator_close:
        /* iter_obj next catch_offset -> */
        sp--; /* drop the catch offset */
        JS_FreeValue(ctx, sp[-1]); /* drop the next method */
        sp--;
        if (!JS_IsUndefined(sp[-1])) {
            if (JS_IteratorClose(ctx, sp[-1], false))
                goto exception;
            JS_FreeValue(ctx, sp[-1]);
        }
        sp--;
        break;
    case OP_put_loc_check_init:
        if (unlikely(!JS_IsUninitialized(sf->var_buf[a]))) {
            JS_ThrowReferenceError(ctx, "'this' can be initialized only once");
            goto exception;
        }
        set_value(ctx, &sf->var_buf[a], sp[-1]);
        sp[-1] = JS_UNDEFINED;
        sp--;
        break;
    case OP_put_var_ref_check:
    case OP_put_var_ref_check_init: {
        JSVarRef *var_ref = fp->u.func.var_refs[a];
        bool uninit = JS_IsUninitialized(*var_ref->pvalue);
        if (unlikely(opcode == OP_put_var_ref_check ? uninit : !uninit)) {
            JS_ThrowReferenceErrorUninitialized2(ctx, fb, (int)a, true);
            goto exception;
        }
        set_value(ctx, var_ref->pvalue, sp[-1]);
        sp[-1] = JS_UNDEFINED;
        sp--;
        break;
    }
    case OP_check_ctor_return:
        /* true if 'this' is what the constructor returns */
        if (!JS_IsObject(sp[-1])) {
            if (!JS_IsUndefined(sp[-1])) {
                JS_ThrowTypeError(ctx, "derived class constructor must return an object or undefined");
                goto exception;
            }
            *sp++ = JS_TRUE;
        } else {
            *sp++ = JS_FALSE;
        }
        break;
    case OP_check_ctor:
        if (JS_IsUndefined(new_target)) {
            JS_ThrowTypeError(ctx, "class constructors must be invoked with 'new'");
            goto exception;
        }
        break;
    case OP_init_ctor: {
        JSValue super, val;
        if (JS_IsUndefined(new_target)) {
            JS_ThrowTypeError(ctx, "class constructors must be invoked with 'new'");
            goto exception;
        }
        super = JS_GetPrototype(ctx, *func_obj);
        if (JS_IsException(super))
            goto exception;
        val = JS_CallConstructor2(ctx, super, new_target, argc, vc((JSValue *)argv));
        JS_FreeValue(ctx, super);
        if (JS_IsException(val))
            goto exception;
        *sp++ = val;
        break;
    }
    case OP_close_loc:
        close_lexical_var(ctx, fb, sf, (int)a);
        break;
    case OP_import: {
        JSValue val = js_dynamic_import(ctx, sp[-2], sp[-1]);
        if (JS_IsException(val))
            goto exception;
        JS_FreeValue(ctx, sp[-2]);
        JS_FreeValue(ctx, sp[-1]);
        sp--;
        sp[-1] = val;
        break;
    }
    case OP_fclosure:
    case OP_fclosure8:
        *sp++ = js_closure(ctx, js_dup(fb->cpool[a]), fp->u.func.var_refs, sf);
        if (JS_IsException(sp[-1]))
            goto exception;
        break;
    default:
        JS_ThrowInternalError(ctx, "unsupported JIT generic opcode %d", opcode);
        goto exception;
    }
    goto done;
exception:
    failed = 1;
done:
    /* Everything above the final top was consumed, or never written. */
    for (JSValue *v = sp; v <= top && v < slots_end; v++)
        *v = JS_UNDEFINED;
    return failed;
}

/*
 * The interpreter's exception unwinding over the JIT's stack slots, `stack_base` to `stack_end`
 * (the slots above the stack top hold JS_UNDEFINED). Returns the bytecode position of the
 * handler a catch offset names, with the exception in that offset's slot; 0 when none catches,
 * with every slot freed. Iterators of loops being unwound are closed on the way.
 */
int QJS_JitUnwind(JSContext *ctx, JSValue *stack_base, JSValue *stack_end)
{
    JSRuntime *rt = ctx->rt;
    JSValue *sp = stack_end;

    QJS_JitOnException(ctx);
    if (!JS_IsUncatchableError(rt->current_exception)) {
        while (sp > stack_base) {
            JSValue val = *--sp;
            *sp = JS_UNDEFINED;
            JS_FreeValue(ctx, val);
            if (JS_VALUE_GET_TAG(val) == JS_TAG_CATCH_OFFSET) {
                int pos = JS_VALUE_GET_INT(val);
                if (pos == 0) {
                    /* enumerator: close it with a throw */
                    JS_FreeValue(ctx, sp[-1]); /* drop the next method */
                    sp[-1] = JS_UNDEFINED;
                    sp--;
                    JS_IteratorClose(ctx, sp[-1], true);
                } else {
                    *sp = rt->current_exception;
                    rt->current_exception = JS_UNINITIALIZED;
                    JS_FreeValueRT(rt, ctx->error_back_trace);
                    ctx->error_back_trace = JS_UNDEFINED;
                    return pos;
                }
            }
        }
    }
    return 0;
}

/*
 * Points the running frame at compiled code's argument, local and var-ref slots, as
 * JS_CallInternal does for its own, so closures, mapped arguments and the frame-reading
 * opcodes see the locals in place. The var-ref slots start empty.
 */
void QJS_JitBindFrame(JSContext *ctx, JSValue *arg_buf, JSValue *var_buf, void **var_refs,
                      uint32_t var_ref_count, uint32_t arg_count)
{
    JSStackFrame *sf = ctx->rt->current_stack_frame;
    sf->arg_buf = arg_buf;
    sf->var_buf = var_buf;
    sf->var_refs = (JSVarRef **)var_refs;
    sf->var_ref_count = (uint16_t)var_ref_count;
    sf->arg_count = (uint16_t)arg_count;
    for (uint32_t i = 0; i < var_ref_count; i++)
        var_refs[i] = NULL;
}

/* Detaches the closures still pointing into the frame, before its slots are freed. */
void QJS_JitCloseFrame(JSContext *ctx)
{
    close_var_refs(ctx->rt, ctx->rt->current_stack_frame);
}

int QJS_JitInvalidRet(JSContext *ctx)
{
    JS_ThrowInternalError(ctx, "invalid ret value");
    return 1;
}

int QJS_JitThrow(JSContext *ctx, const JSValue *val)
{
    JS_Throw(ctx, JS_DupValue(ctx, *val));
    return 1;
}

int QJS_JitPushEmptyString(JSContext *ctx, JSValue *out)
{
    *out = js_empty_string(ctx->rt);
    return 0;
}

int QJS_JitGetVar(JSContext *ctx, uint32_t atom, JSValue *out)
{
    JSValue val = JS_GetGlobalVar(ctx, (JSAtom)atom, true);
    *out = val;
    return JS_IsException(val) ? 1 : 0;
}

int QJS_JitGetVarUndef(JSContext *ctx, uint32_t atom, JSValue *out)
{
    JSValue val = JS_GetGlobalVar(ctx, (JSAtom)atom, false);
    *out = val;
    return JS_IsException(val) ? 1 : 0;
}

int QJS_JitPutVar(JSContext *ctx, uint32_t atom, const JSValue *val)
{
    int ret = JS_SetGlobalVar(ctx, (JSAtom)atom, JS_DupValue(ctx, *val), 0);
    return ret < 0 ? 1 : 0;
}

static int jit_get_field(JSContext *ctx, const JSValue *obj, uint32_t atom, JSValue *out)
{
    /* The interpreter's OP_get_field fast path: an own or inherited plain data property is read
       straight from the shape, without JS_GetProperty's generic lookup. */
    if (likely(JS_VALUE_GET_TAG(*obj) == JS_TAG_OBJECT)) {
        JSObject *p = JS_VALUE_GET_OBJ(*obj);
        JSProperty *pr;
        JSShapeProperty *prs;
        for (;;) {
            prs = find_own_property(&pr, p, (JSAtom)atom);
            if (prs) {
                if (unlikely(prs->flags & JS_PROP_TMASK))
                    break;
                *out = js_dup(pr->u.value);
                return 0;
            }
            if (unlikely(p->is_exotic))
                break;
            p = p->shape->proto;
            if (!p) {
                *out = JS_UNDEFINED;
                return 0;
            }
        }
    }
    JSValue val = JS_GetPropertyInternal(ctx, *obj, (JSAtom)atom, *obj, false);
    *out = val;
    return JS_IsException(val) ? 1 : 0;
}

typedef struct QJSJitCaches {
    uint32_t count;
    QJSJitPropCache entries[];
} QJSJitCaches;

/* Zeroed caches for a function's read sites, owned by its bytecode. */
QJSJitPropCache *QJS_JitAllocCaches(JSContext *ctx, void *bc, uint32_t count)
{
    JSFunctionBytecode *b = bc;
    QJSJitCaches *c;
    if (b->jit_caches)
        return NULL;
    c = js_mallocz_rt(ctx->rt, sizeof(*c) + count * sizeof(QJSJitPropCache));
    if (!c)
        return NULL;
    c->count = count;
    b->jit_caches = c;
    return c->entries;
}

void QJS_JitFreeCaches(JSRuntime *rt, void *bc)
{
    JSFunctionBytecode *b = bc;
    QJSJitCaches *c = b->jit_caches;
    if (!c)
        return;
    for (uint32_t i = 0; i < c->count; i++) {
        if (c->entries[i].shape)
            js_free_shape(rt, c->entries[i].shape);
    }
    js_free_rt(rt, c);
    b->jit_caches = NULL;
}

void QJS_JitMarkCaches(JSRuntime *rt, void *bc, JS_MarkFunc *mark_func)
{
    JSFunctionBytecode *b = bc;
    QJSJitCaches *c = b->jit_caches;
    if (!c)
        return;
    for (uint32_t i = 0; i < c->count; i++) {
        if (c->entries[i].shape)
            mark_func(rt, &((JSShape *)c->entries[i].shape)->header);
    }
}

/* A site whose receivers keep moving the property stops refilling: it reads as the interpreter
   does. */
#define JIT_CACHE_MAX_FILLS 16

enum { JIT_CACHE_EMPTY, JIT_CACHE_OWN, JIT_CACHE_PROTO, JIT_CACHE_GLOBAL_VAR, JIT_CACHE_GLOBAL_OBJ };

static void jit_cache_set(JSRuntime *rt, QJSJitPropCache *cache, int kind, JSShape *sh,
                          uint32_t idx)
{
    if (cache->fills >= JIT_CACHE_MAX_FILLS)
        return;
    cache->fills++;
    if (cache->shape)
        js_free_shape(rt, cache->shape);
    cache->shape = sh ? js_dup_shape(sh) : NULL;
    cache->kind = kind;
    cache->idx = idx;
}

/* Whether slot `idx` of `o` holds data property `atom`. Atoms are unique within a shape and a
   deleted entry's atom is cleared, so this alone identifies the property. */
static inline bool jit_slot_is(JSObject *o, uint32_t idx, JSAtom atom)
{
    JSShape *sh = o->shape;
    JSShapeProperty *prs;
    if (unlikely(idx >= (uint32_t)sh->prop_count))
        return false;
    prs = &get_shape_prop(sh)[idx];
    return prs->atom == atom && !(prs->flags & JS_PROP_TMASK);
}

/* Whether an object's shape alone answers a lookup of a non-index atom: true for ordinary
   objects and for fast arrays, whose exotic part is their index elements only. */
static inline bool jit_shape_lookup_ok(JSObject *p)
{
    return !p->is_exotic || p->fast_array;
}

/*
 * get_field with a per-site cache of where the property was. On the receiver: its slot, checked
 * against the receiver's own shape, so it holds for any receiver that keeps the property in that
 * slot. On the prototype: also the receiver's shape, which must be a hashed one, held. A hashed
 * shape is shared and never changed in place while anyone else holds it (js_shape_prepare_update
 * clones it), so it still lacks the property and still names the same prototype, whose slot is
 * then checked like an own one. Shapes do not record the class, so the receiver is checked to be
 * one whose shape answers the lookup.
 */
static int jit_get_field_cached(JSContext *ctx, const JSValue *obj, uint32_t atom, JSValue *out,
                                QJSJitPropCache *cache)
{
    JSValue val;
    if (likely(JS_VALUE_GET_TAG(*obj) == JS_TAG_OBJECT)) {
        JSObject *p = JS_VALUE_GET_OBJ(*obj);
        JSShape *sh = p->shape;
        JSProperty *pr;
        JSShapeProperty *prs;
        JSObject *o;
        if (likely(cache->kind == JIT_CACHE_OWN)) {
            if (likely(sh == cache->shape || jit_slot_is(p, cache->idx, (JSAtom)atom))) {
                *out = js_dup(p->prop[cache->idx].u.value);
                return 0;
            }
        } else if (cache->kind == JIT_CACHE_PROTO && sh == cache->shape &&
                   jit_shape_lookup_ok(p) && jit_slot_is(sh->proto, cache->idx, (JSAtom)atom)) {
            *out = js_dup(sh->proto->prop[cache->idx].u.value);
            return 0;
        }
        if (unlikely(__JS_AtomIsTaggedInt((JSAtom)atom)))
            goto generic;
        /* JS_GetPropertyInternal's walk for a plain data property, filling the cache. */
        for (o = p;;) {
            prs = find_own_property(&pr, o, (JSAtom)atom);
            if (prs) {
                if (unlikely(prs->flags & JS_PROP_TMASK))
                    goto generic;
                if (o == p) {
                    uint32_t slot_idx = (uint32_t)(pr - p->prop);
                    JSShape *pinned_sh = sh->is_hashed ? sh : NULL;
                    if (cache->kind != JIT_CACHE_OWN || cache->idx != slot_idx ||
                        cache->shape != pinned_sh) {
                        /* If switching between two different hashed shapes that share the same
                           slot index, drop the monomorphic shape pointer so the slot guard handles
                           polymorphic shapes inline without churning the cache. */
                        if (cache->kind == JIT_CACHE_OWN && cache->idx == slot_idx &&
                            cache->shape != NULL) {
                            pinned_sh = NULL;
                        }
                        jit_cache_set(ctx->rt, cache, JIT_CACHE_OWN, pinned_sh, slot_idx);
                    }
                } else if (o == sh->proto && sh->is_hashed) {
                    jit_cache_set(ctx->rt, cache, JIT_CACHE_PROTO, sh, (uint32_t)(pr - o->prop));
                }
                *out = js_dup(pr->u.value);
                return 0;
            }
            if (unlikely(!jit_shape_lookup_ok(o)))
                goto generic;
            o = o->shape->proto;
            if (!o) {
                *out = JS_UNDEFINED;
                return 0;
            }
        }
    }
generic:
    val = JS_GetPropertyInternal(ctx, *obj, (JSAtom)atom, *obj, false);
    *out = val;
    return JS_IsException(val) ? 1 : 0;
}

static int jit_put_field(JSContext *ctx, const JSValue *obj, uint32_t atom, const JSValue *val)
{
    int ret = JS_SetPropertyInternal(
        ctx,
        *obj,
        (JSAtom)atom,
        JS_DupValue(ctx, *val),
        JS_PROP_THROW_STRICT
    );
    return ret < 0 ? 1 : 0;
}

static int jit_put_field_cached(JSContext *ctx, const JSValue *obj, uint32_t atom,
                                const JSValue *val, QJSJitPropCache *cache)
{
    if (likely(JS_VALUE_GET_TAG(*obj) == JS_TAG_OBJECT &&
               !__JS_AtomIsTaggedInt((JSAtom)atom))) {
        JSObject *p = JS_VALUE_GET_OBJ(*obj);
        JSShape *sh = p->shape;
        if (likely(cache->kind == JIT_CACHE_OWN)) {
            if (likely(sh == cache->shape)) {
                set_value(ctx, &p->prop[cache->idx].u.value, JS_DupValue(ctx, *val));
                return 0;
            }
            if (cache->idx < (uint32_t)sh->prop_count) {
                JSShapeProperty *cprs = &get_shape_prop(sh)[cache->idx];
                if (likely(cprs->atom == (JSAtom)atom &&
                           (cprs->flags & (JS_PROP_TMASK | JS_PROP_WRITABLE | JS_PROP_LENGTH)) ==
                               JS_PROP_WRITABLE)) {
                    if (cache->shape != NULL) {
                        jit_cache_set(ctx->rt, cache, JIT_CACHE_OWN, NULL, cache->idx);
                    }
                    set_value(ctx, &p->prop[cache->idx].u.value, JS_DupValue(ctx, *val));
                    return 0;
                }
            }
        }
        JSProperty *pr;
        JSShapeProperty *prs = find_own_property(&pr, p, (JSAtom)atom);
        if (prs && likely((prs->flags & (JS_PROP_TMASK | JS_PROP_WRITABLE | JS_PROP_LENGTH)) ==
                          JS_PROP_WRITABLE)) {
            uint32_t slot_idx = (uint32_t)(pr - p->prop);
            JSShape *pinned_sh = sh->is_hashed ? sh : NULL;
            if (cache->kind == JIT_CACHE_OWN && cache->idx == slot_idx && cache->shape != NULL) {
                pinned_sh = NULL;
            }
            jit_cache_set(ctx->rt, cache, JIT_CACHE_OWN, pinned_sh, slot_idx);
            set_value(ctx, &pr->u.value, JS_DupValue(ctx, *val));
            return 0;
        }
    }
    return jit_put_field(ctx, obj, atom, val);
}

static int jit_get_array_el(JSContext *ctx, const JSValue *obj, const JSValue *idx, JSValue *out)
{
    JSValue val;
    if (likely(JS_VALUE_GET_TAG(*obj) == JS_TAG_OBJECT &&
               JS_VALUE_GET_TAG(*idx) == JS_TAG_INT)) {
        JSObject *p = JS_VALUE_GET_OBJ(*obj);
        int32_t i = JS_VALUE_GET_INT(*idx);
        if (likely(i >= 0)) {
            if (likely(p->class_id == JS_CLASS_ARRAY && (uint32_t)i < (uint32_t)p->u.array.count)) {
                *out = js_dup(p->u.array.u.values[i]);
                return 0;
            }
            if (js_get_fast_array_element(ctx, p, (uint32_t)i, &val)) {
                *out = val;
                return JS_IsException(val) ? 1 : 0;
            }
        }
    }
    val = JS_GetPropertyValue(ctx, *obj, JS_DupValue(ctx, *idx));
    *out = val;
    return JS_IsException(val) ? 1 : 0;
}

static int jit_put_array_el(JSContext *ctx, const JSValue *obj, const JSValue *idx, const JSValue *val)
{
    int ret;
    if (likely(JS_VALUE_GET_TAG(*obj) == JS_TAG_OBJECT &&
               JS_VALUE_GET_TAG(*idx) == JS_TAG_INT)) {
        JSObject *p = JS_VALUE_GET_OBJ(*obj);
        int32_t i = JS_VALUE_GET_INT(*idx);
        if (likely(i >= 0 && (uint32_t)i < (uint32_t)p->u.array.count)) {
            if (likely(p->class_id == JS_CLASS_ARRAY)) {
                set_value(ctx, &p->u.array.u.values[i], JS_DupValue(ctx, *val));
                return 0;
            }
            int vtag = JS_VALUE_GET_TAG(*val);
            if ((vtag == JS_TAG_INT || vtag == JS_TAG_FLOAT64) &&
                p->class_id >= JS_CLASS_UINT8C_ARRAY && p->class_id <= JS_CLASS_FLOAT64_ARRAY &&
                p->class_id != JS_CLASS_BIG_INT64_ARRAY &&
                p->class_id != JS_CLASS_BIG_UINT64_ARRAY &&
                !typed_array_is_immutable(p)) {
                switch (p->class_id) {
                case JS_CLASS_INT8_ARRAY:
                case JS_CLASS_UINT8_ARRAY:
                    if (vtag == JS_TAG_INT) {
                        p->u.array.u.uint8_ptr[i] = (uint8_t)JS_VALUE_GET_INT(*val);
                        return 0;
                    }
                    break;
                case JS_CLASS_UINT8C_ARRAY:
                    if (vtag == JS_TAG_INT) {
                        int32_t c = JS_VALUE_GET_INT(*val);
                        p->u.array.u.uint8_ptr[i] = (uint8_t)(c < 0 ? 0 : (c > 255 ? 255 : c));
                        return 0;
                    }
                    break;
                case JS_CLASS_INT16_ARRAY:
                case JS_CLASS_UINT16_ARRAY:
                    if (vtag == JS_TAG_INT) {
                        p->u.array.u.uint16_ptr[i] = (uint16_t)JS_VALUE_GET_INT(*val);
                        return 0;
                    }
                    break;
                case JS_CLASS_INT32_ARRAY:
                case JS_CLASS_UINT32_ARRAY:
                    if (vtag == JS_TAG_INT) {
                        p->u.array.u.uint32_ptr[i] = (uint32_t)JS_VALUE_GET_INT(*val);
                        return 0;
                    }
                    break;
                case JS_CLASS_FLOAT32_ARRAY: {
                    double d = vtag == JS_TAG_INT
                        ? (double)JS_VALUE_GET_INT(*val)
                        : JS_VALUE_GET_FLOAT64(*val);
                    p->u.array.u.float_ptr[i] = (float)d;
                    return 0;
                }
                case JS_CLASS_FLOAT64_ARRAY: {
                    double d = vtag == JS_TAG_INT
                        ? (double)JS_VALUE_GET_INT(*val)
                        : JS_VALUE_GET_FLOAT64(*val);
                    p->u.array.u.double_ptr[i] = d;
                    return 0;
                }
                default:
                    break;
                }
            }
        }
    }
    ret = JS_SetPropertyValue(
        ctx,
        *obj,
        JS_DupValue(ctx, *idx),
        JS_DupValue(ctx, *val),
        JS_PROP_THROW_STRICT
    );
    return ret < 0 ? 1 : 0;
}

uint32_t QJS_JitAtomLength(void)
{
    return JS_ATOM_length;
}

int QJS_JitGetClosureVar(JSContext *ctx, const JSValue *func_obj, uint32_t idx, JSValue *out)
{
    JSObject *p = JS_VALUE_GET_OBJ(*func_obj);
    JSValue val = *p->u.func.var_refs[idx]->pvalue;
    if (unlikely(JS_IsUninitialized(val))) {
        JSFunctionBytecode *b = p->u.func.function_bytecode;
        JSAtom name = (b->closure_var && idx < b->closure_var_count)
            ? b->closure_var[idx].var_name
            : JS_ATOM_NULL;
        JS_ThrowReferenceErrorUninitialized(ctx, name);
        *out = JS_EXCEPTION;
        return 1;
    }
    *out = JS_DupValue(ctx, val);
    return 0;
}

/* Where a closure variable's value pointer is: function object -> var_refs -> JSVarRef. */
uint32_t QJS_JitFuncVarRefsOffset(void)
{
    return (uint32_t)offsetof(JSObject, u.func.var_refs);
}

uint32_t QJS_JitVarRefValueOffset(void)
{
    return (uint32_t)offsetof(JSVarRef, pvalue);
}


/*
 * The property helpers compiled code calls. They consume what the instruction pops: a read's
 * result replaces the object in its slot when `out` is that slot (get_field, get_array_el) and
 * the key slot is released; writes release the object, key and value slots. On failure the
 * slots are left for the frame's cleanup.
 */
int QJS_JitGetField(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *out)
{
    JSValue o = *obj, v;
    if (jit_get_field(ctx, &o, atom, &v))
        return 1;
    if (out == obj)
        JS_FreeValue(ctx, o);
    *out = v;
    return 0;
}

int QJS_JitGetFieldCached(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *out,
                          QJSJitPropCache *cache)
{
    JSValue o = *obj, v;
    if (jit_get_field_cached(ctx, &o, atom, &v, cache))
        return 1;
    if (out == obj)
        JS_FreeValue(ctx, o);
    *out = v;
    return 0;
}

int QJS_JitGetArrayEl(JSContext *ctx, JSValue *obj, JSValue *idx, JSValue *out)
{
    JSValue o = *obj, k = *idx, v;
    if (jit_get_array_el(ctx, &o, &k, &v))
        return 1;
    *idx = JS_UNDEFINED;
    JS_FreeValue(ctx, k);
    if (out == obj)
        JS_FreeValue(ctx, o);
    *out = v;
    return 0;
}

int QJS_JitPutField(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *val)
{
    int r = jit_put_field(ctx, obj, atom, val);
    JSValue o = *obj, v = *val;
    *obj = JS_UNDEFINED;
    *val = JS_UNDEFINED;
    JS_FreeValue(ctx, v);
    JS_FreeValue(ctx, o);
    return r;
}

int QJS_JitPutFieldCached(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *val,
                          QJSJitPropCache *cache)
{
    int r = jit_put_field_cached(ctx, obj, atom, val, cache);
    JSValue o = *obj, v = *val;
    *obj = JS_UNDEFINED;
    *val = JS_UNDEFINED;
    JS_FreeValue(ctx, v);
    JS_FreeValue(ctx, o);
    return r;
}

int QJS_JitGetVarCached(JSContext *ctx, uint32_t atom, JSValue *out, QJSJitPropCache *cache,
                        int throw_ref_error)
{
    JSObject *p_var = JS_VALUE_GET_OBJ(ctx->global_var_obj);
    JSProperty *pr;
    JSShapeProperty *prs = find_own_property(&pr, p_var, (JSAtom)atom);
    if (prs) {
        if (unlikely(prs->flags & JS_PROP_TMASK))
            goto generic;
        if (unlikely(JS_IsUninitialized(pr->u.value))) {
            *out = JS_ThrowReferenceErrorUninitialized(ctx, prs->atom);
            return 1;
        }
        /* p_var->shape is unhashed (add_property asserts ref_count == 1), so never dup it. */
        uint32_t slot_idx = (uint32_t)(pr - p_var->prop);
        if (cache->kind != JIT_CACHE_GLOBAL_VAR || cache->idx != slot_idx) {
            jit_cache_set(ctx->rt, cache, JIT_CACHE_GLOBAL_VAR, NULL, slot_idx);
        }
        *out = js_dup(pr->u.value);
        return 0;
    }

    if (likely(!__JS_AtomIsTaggedInt((JSAtom)atom))) {
        JSObject *p_glob = JS_VALUE_GET_OBJ(ctx->global_obj);
        prs = find_own_property(&pr, p_glob, (JSAtom)atom);
        if (prs && likely(!(prs->flags & JS_PROP_TMASK) && !p_glob->is_exotic)) {
            uint32_t slot_idx = (uint32_t)(pr - p_glob->prop);
            uint32_t var_cnt = (uint32_t)p_var->shape->prop_count;
            if (cache->kind == JIT_CACHE_GLOBAL_OBJ && cache->idx == slot_idx) {
                cache->var_prop_count = var_cnt;
            } else if (cache->fills < JIT_CACHE_MAX_FILLS) {
                jit_cache_set(ctx->rt, cache, JIT_CACHE_GLOBAL_OBJ, NULL, slot_idx);
                cache->var_prop_count = var_cnt;
            }
            *out = js_dup(pr->u.value);
            return 0;
        }
    }

generic:
    *out = JS_GetGlobalVar(ctx, (JSAtom)atom, throw_ref_error != 0);
    return JS_IsException(*out) ? 1 : 0;
}

int QJS_JitPutArrayEl(JSContext *ctx, JSValue *obj, JSValue *idx, JSValue *val)
{
    int r = jit_put_array_el(ctx, obj, idx, val);
    JSValue o = *obj, k = *idx, v = *val;
    *obj = JS_UNDEFINED;
    *idx = JS_UNDEFINED;
    *val = JS_UNDEFINED;
    JS_FreeValue(ctx, v);
    JS_FreeValue(ctx, k);
    JS_FreeValue(ctx, o);
    return r;
}

int QJS_JitDefineField(JSContext *ctx, JSValue *obj, uint32_t atom, JSValue *val)
{
    int r = jit_define_field(ctx, obj, atom, val);
    JSValue v = *val;
    *val = JS_UNDEFINED;
    JS_FreeValue(ctx, v);
    return r;
}

#endif /* CONFIG_RONG_JIT */
