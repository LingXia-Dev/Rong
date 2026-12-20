use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn checkout_submodule() {
    let output = Command::new("git")
        .args(["submodule", "status"])
        .output()
        .expect("Failed to exec `git submodule status`");

    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    if stdout.lines().any(|line| line.starts_with('-')) {
        Command::new("git")
            .args(["submodule", "update", "--init"])
            .output()
            .expect("Failed to checkout quickjs-ng");
    }
}

fn harmony_setup(build: &mut cc::Build) {
    let ndk = env::var("OHOS_NDK_HOME").expect("OHOS_NDK_HOME is not set!");

    build.compiler(format!(
        "{ndk}/native/llvm/bin/aarch64-unknown-linux-ohos-clang"
    ));
    build.archiver(format!("{ndk}/native/llvm/bin/llvm-ar"));

    unsafe {
        env::set_var(
            "BINDGEN_EXTRA_CLANG_ARGS",
            format!("--sysroot {ndk}/native/sysroot"),
        );
    }
}

fn android_setup(build: &mut cc::Build) {
    let ndk = env::var("ANDROID_NDK_ROOT").expect("ANDROID_NDK_ROOT is not set!");
    let host = ndk_host_tag();
    let api = env::var("ANDROID_API_LEVEL").unwrap_or("33".to_string());

    let target = env::var("TARGET").unwrap_or_default();
    let cc_target = if target.contains("armv7") {
        "armv7a-linux-androideabi"
    } else {
        "aarch64-linux-android"
    };

    build.compiler(format!("{ndk}/toolchains/llvm/prebuilt/{host}/bin/clang"));
    build.archiver(format!("{ndk}/toolchains/llvm/prebuilt/{host}/bin/llvm-ar"));
    build.flag("-target");
    build.flag(format!("{cc_target}{api}"));

    unsafe {
        env::set_var(
            "BINDGEN_EXTRA_CLANG_ARGS",
            format!("--sysroot {ndk}/toolchains/llvm/prebuilt/{host}/sysroot"),
        );
    }
}

// The NDK ships one x86_64 toolchain per OS; on macOS it is universal, so Apple
// Silicon hosts use it too.
fn ndk_host_tag() -> &'static str {
    match env::consts::OS {
        "macos" => "darwin-x86_64",
        "windows" => "windows-x86_64",
        _ => "linux-x86_64",
    }
}

fn ios_setup(build: &mut cc::Build) {
    let sdk = Command::new("xcrun")
        .args(["--show-sdk-path", "--sdk", "iphoneos"])
        .output()
        .expect("failed to execute xcrun")
        .stdout;
    let sdk_path = String::from_utf8_lossy(&sdk).trim().to_string();

    let clang = Command::new("xcrun")
        .args(["--find", "clang"])
        .output()
        .expect("failed to find clang")
        .stdout;
    let clang_path = String::from_utf8_lossy(&clang).trim().to_string();

    build.compiler(&clang_path);
    build.flag("-isysroot");
    build.flag(&sdk_path);
    build.flag("-arch");
    build.flag("arm64");
    build.flag("-mios-version-min=11.0");

    let ar = Command::new("xcrun")
        .args(["--find", "ar"])
        .output()
        .expect("failed to find ar")
        .stdout;
    let ar_path = String::from_utf8_lossy(&ar).trim().to_string();
    build.archiver(&ar_path);

    unsafe {
        env::set_var(
            "BINDGEN_EXTRA_CLANG_ARGS",
            format!("-isysroot {}", sdk_path),
        );
    }
}

fn inject_once(src: &mut String, anchor: &str, replacement: &str, label: &str) {
    assert!(
        src.contains(anchor),
        "Failed to locate JIT hook anchor `{label}` in quickjs-ng/quickjs.c"
    );
    *src = src.replacen(anchor, replacement, 1);
}

/// Inject minimal `#ifdef CONFIG_RONG_JIT` hooks into the build-time merged
/// `quickjs.c` so the vendored `quickjs-ng` submodule stays untouched.
fn apply_jit_hooks(src: &mut String) {
    // 1. Include qjs.h right after quickjs.h so hook typedefs are visible in struct JSRuntime.
    inject_once(
        src,
        "#include \"quickjs.h\"",
        "#include \"quickjs.h\"\n#include \"qjs.h\"",
        "include qjs.h",
    );

    // 2. Add JIT hook fields to struct JSRuntime.
    inject_once(
        src,
        "    JSRuntimeFinalizerState *finalizers;\n};",
        "    JSRuntimeFinalizerState *finalizers;\n#ifdef CONFIG_RONG_JIT\n    void *jit_opaque;\n    QJSJitCallHook jit_call;\n    QJSJitFreeBytecodeHook jit_free_bytecode;\n    QJSJitFreeRuntimeHook jit_free_runtime;\n    uint8_t jit_enabled;\n    uint64_t jit_direct_calls;\n#endif\n};",
        "JSRuntime jit fields",
    );

    // 3. Add JIT metadata fields to struct JSFunctionBytecode.
    inject_once(
        src,
        "    char *source;\n} JSFunctionBytecode;",
        "    char *source;\n#ifdef CONFIG_RONG_JIT\n    void *jit_data;\n    QJSJitNativeFn jit_entry;\n    uint32_t jit_call_count;\n    uint32_t jit_loop_count;\n    void *jit_caches;\n#endif\n} JSFunctionBytecode;",
        "JSFunctionBytecode jit fields",
    );

    // 4. Intercept normal bytecode function calls in JS_CallInternal.
    // Fast-path already-compiled functions directly in C (bypassing Rust FFI hook overhead
    // on C-to-JS callbacks like Array.prototype.sort / map / replace) when JIT is enabled.
    inject_once(
        src,
        "    b = p->u.func.function_bytecode;\n\n    if (unlikely(argc < b->arg_count || (flags & JS_CALL_FLAG_COPY_ARGV))) {",
        "    b = p->u.func.function_bytecode;\n\n#ifdef CONFIG_RONG_JIT\n    if (unlikely(rt->jit_call != NULL) && b->func_kind == JS_FUNC_NORMAL) {\n        JSValue jit_ret;\n        if (likely(b->jit_entry != NULL && rt->jit_enabled)) {\n            if (likely(QJS_JitInvokeDirect(caller_ctx, b, &func_obj, &this_obj, &new_target, argc, argv, &jit_ret))) {\n                return jit_ret;\n            }\n        } else if (rt->jit_call(caller_ctx, rt->jit_opaque, b, &func_obj, &this_obj, &new_target, argc, argv, flags, &jit_ret)) {\n            return jit_ret;\n        }\n    }\n#endif\n\n    if (unlikely(argc < b->arg_count || (flags & JS_CALL_FLAG_COPY_ARGV))) {",
        "JS_CallInternal jit hook",
    );

    // 4a. Calls from C (array callbacks, sort comparators, accessors, the host) come through
    // JS_Call. A compiled callee needs none of JS_CallInternal's interpreter frame, whose
    // prologue costs more than a short callback, so it is entered from here. The check lives
    // in JS_Call and not at the top of JS_CallInternal, where it would also sit in front of
    // every interpreted call. A callee without an entry (not hot yet, or not compilable) goes
    // on to JS_CallInternal and its hook as before.
    inject_once(
        src,
        "JSValue JS_Call(JSContext *ctx, JSValueConst func_obj, JSValueConst this_obj,\n                int argc, JSValueConst *argv)\n{\n",
        "JSValue JS_Call(JSContext *ctx, JSValueConst func_obj, JSValueConst this_obj,\n                int argc, JSValueConst *argv)\n{\n#ifdef CONFIG_RONG_JIT\n    if (JS_VALUE_GET_TAG(func_obj) == JS_TAG_OBJECT) {\n        JSObject *p = JS_VALUE_GET_OBJ(func_obj);\n        if (p->class_id == JS_CLASS_BYTECODE_FUNCTION) {\n            JSFunctionBytecode *b = p->u.func.function_bytecode;\n            if (b->jit_entry != NULL && ctx->rt->jit_enabled && b->func_kind == JS_FUNC_NORMAL) {\n                JSValue jit_ret, jit_new_target = JS_UNDEFINED;\n                if (unlikely(js_poll_interrupts(ctx)))\n                    return JS_EXCEPTION;\n                if (likely(QJS_JitInvokeDirect(ctx, b, &func_obj, &this_obj, &jit_new_target, argc, argv, &jit_ret)))\n                    return jit_ret;\n            }\n        }\n    }\n#endif\n",
        "JS_Call jit entry",
    );

    // 4b. The shapes a compiled function's caches hold are children of its bytecode: a shape
    // holds its prototype, which can lead back to the function.
    inject_once(
        src,
        "            if (b->realm)\n                mark_func(rt, &b->realm->header);\n        }\n        break;\n    case JS_GC_OBJ_TYPE_VAR_REF:",
        "            if (b->realm)\n                mark_func(rt, &b->realm->header);\n#ifdef CONFIG_RONG_JIT\n            QJS_JitMarkCaches(rt, b, mark_func);\n#endif\n        }\n        break;\n    case JS_GC_OBJ_TYPE_VAR_REF:",
        "mark_children jit caches",
    );

    // 4c. Count backward loop backedges toward JIT hotness in the interpreter so loop-heavy
    // functions reach `hot_threshold` without requiring 1000+ outer calls, while non-looping
    // functions preserve exact per-call threshold counting. Every QJS_JIT_LOOP_WEIGHT
    // backedges count as one call, so the short loops of a UI's first render do not trigger
    // a compile inside that render.
    inject_once(
        src,
        "        CASE(OP_goto):\n            pc += (int32_t)get_u32(pc);\n            if (unlikely(js_poll_interrupts(ctx)))\n                goto exception;\n            BREAK;\n        CASE(OP_goto16):\n            pc += (int16_t)get_u16(pc);\n            if (unlikely(js_poll_interrupts(ctx)))\n                goto exception;\n            BREAK;\n        CASE(OP_goto8):\n            pc += (int8_t)pc[0];\n            if (unlikely(js_poll_interrupts(ctx)))\n                goto exception;\n            BREAK;",
        "#ifdef CONFIG_RONG_JIT\n#define QJS_JIT_LOOP_WEIGHT 16\n#define QJS_JIT_BACKEDGE(rt, b, diff) \\\n    do { \\\n        if ((diff) < 0 && unlikely((rt)->jit_enabled) && (b)->jit_data == NULL && \\\n            (b)->jit_call_count < 0x7fffffffU && \\\n            ++(b)->jit_loop_count >= QJS_JIT_LOOP_WEIGHT) { \\\n            (b)->jit_loop_count = 0; \\\n            (b)->jit_call_count++; \\\n        } \\\n    } while (0)\n#else\n#define QJS_JIT_BACKEDGE(rt, b, diff) do { (void)(diff); } while (0)\n#endif\n        CASE(OP_goto):\n            {\n                int32_t jit_diff = (int32_t)get_u32(pc);\n                QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                pc += jit_diff;\n            }\n            if (unlikely(js_poll_interrupts(ctx)))\n                goto exception;\n            BREAK;\n        CASE(OP_goto16):\n            {\n                int32_t jit_diff = (int16_t)get_u16(pc);\n                QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                pc += jit_diff;\n            }\n            if (unlikely(js_poll_interrupts(ctx)))\n                goto exception;\n            BREAK;\n        CASE(OP_goto8):\n            {\n                int32_t jit_diff = (int8_t)pc[0];\n                QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                pc += jit_diff;\n            }\n            if (unlikely(js_poll_interrupts(ctx)))\n                goto exception;\n            BREAK;",
        "OP_goto loop backedge hotness",
    );

    inject_once(
        src,
        "                if (res) {\n                    pc += (int32_t)get_u32(pc - 4) - 4;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_if_false):",
        "                if (res) {\n                    int32_t jit_diff = (int32_t)get_u32(pc - 4) - 4;\n                    QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                    pc += jit_diff;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_if_false):",
        "OP_if_true loop backedge hotness",
    );

    inject_once(
        src,
        "                if (!res) {\n                    pc += (int32_t)get_u32(pc - 4) - 4;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_if_true8):",
        "                if (!res) {\n                    int32_t jit_diff = (int32_t)get_u32(pc - 4) - 4;\n                    QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                    pc += jit_diff;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_if_true8):",
        "OP_if_false loop backedge hotness",
    );

    inject_once(
        src,
        "                if (res) {\n                    pc += (int8_t)pc[-1] - 1;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_if_false8):",
        "                if (res) {\n                    int32_t jit_diff = (int8_t)pc[-1] - 1;\n                    QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                    pc += jit_diff;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_if_false8):",
        "OP_if_true8 loop backedge hotness",
    );

    inject_once(
        src,
        "                if (!res) {\n                    pc += (int8_t)pc[-1] - 1;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n        CASE(OP_catch):",
        "                if (!res) {\n                    int32_t jit_diff = (int8_t)pc[-1] - 1;\n                    QJS_JIT_BACKEDGE(rt, b, jit_diff);\n                    pc += jit_diff;\n                }\n                if (unlikely(js_poll_interrupts(ctx)))\n                    goto exception;\n            }\n            BREAK;\n#undef QJS_JIT_BACKEDGE\n        CASE(OP_catch):",
        "OP_if_false8 loop backedge hotness",
    );

    // 5. Notify JIT when a JSFunctionBytecode is freed.
    inject_once(
        src,
        "static void free_function_bytecode(JSRuntime *rt, JSFunctionBytecode *b)\n{\n    int i;",
        "static void free_function_bytecode(JSRuntime *rt, JSFunctionBytecode *b)\n{\n    int i;\n#ifdef CONFIG_RONG_JIT\n    b->jit_entry = NULL;\n    QJS_JitFreeCaches(rt, b);\n    if (b->jit_data != NULL && rt->jit_free_bytecode != NULL) {\n        rt->jit_free_bytecode(rt->jit_opaque, b, b->jit_data);\n        b->jit_data = NULL;\n    }\n#endif",
        "free_function_bytecode jit hook",
    );

    // 6. Notify JIT when the runtime is freed (after JS_RunGC frees all bytecodes).
    inject_once(
        src,
        "    init_list_head(&rt->job_list);\n\n    JS_RunGC(rt);",
        "    init_list_head(&rt->job_list);\n\n    JS_RunGC(rt);\n#ifdef CONFIG_RONG_JIT\n    rt->jit_enabled = 0;\n    if (rt->jit_free_runtime != NULL) {\n        QJSJitFreeRuntimeHook free_rt = rt->jit_free_runtime;\n        void *opaque = rt->jit_opaque;\n        rt->jit_call = NULL;\n        rt->jit_free_bytecode = NULL;\n        rt->jit_free_runtime = NULL;\n        rt->jit_opaque = NULL;\n        free_rt(opaque);\n    }\n#endif",
        "JS_FreeRuntime jit hook",
    );
}

/// Replace text that must occur exactly once in quickjs.c.
fn patch_once(src: &mut String, anchor: &str, replacement: &str, label: &str) {
    let count = src.matches(anchor).count();
    assert!(
        count == 1,
        "patch `{label}`: anchor found {count} times in quickjs-ng/quickjs.c, expected once"
    );
    *src = src.replacen(anchor, replacement, 1);
}

/// Fix and speed up the hash of Map and Set keys, in every build (quickjs-ng 0.18 has these
/// bugs; upstream fixed them after 0.18):
///
/// - A rope key got another hash than the flat string with the same text, so a lookup with one
///   missed a record keyed by the other once the table had more than one bucket.
/// - The seed was per context, so a Map used from another context of the same runtime (a
///   method of one realm on a map of another) found none of its keys.
/// - String keys were hashed one character per multiply, and again for every record whenever
///   the table grew. Records now keep their key's hash, string lookups skip records with
///   another hash before comparing the text, and `set` hashes its key once. A string key hashes
///   as it does in the atom table: atoms carry that hash, and other strings keep it in their
///   header once computed, so the same string is not hashed again.
/// - A number's or an object's hash varied in too few low bits, the bits that pick the bucket.
fn apply_map_hash_fixes(src: &mut String, map_hash_c: &str) {
    // A record keeps the hash of its key. ref_count and empty share a word, so the record does
    // not grow.
    patch_once(
        src,
        "typedef struct JSMapRecord {\n    int ref_count; /* used during enumeration to avoid freeing the record */\n    bool empty; /* true if the record is deleted */\n",
        "typedef struct JSMapRecord {\n    uint32_t ref_count : 31; /* used during enumeration to avoid freeing the record */\n    uint32_t empty : 1; /* true if the record is deleted */\n    uint32_t hash; /* of the key, see map_hash_key() */\n",
        "JSMapRecord hash",
    );

    // The seed belongs to the runtime: every context must find the same keys.
    patch_once(
        src,
        "    int class_count;    /* size of class_array */\n",
        "    int class_count;    /* size of class_array */\n    uint32_t map_hash_seed; /* of Map and Set; they are used from any context */\n",
        "JSRuntime map_hash_seed",
    );
    patch_once(
        src,
        "    init_list_head(&rt->job_list);\n\n    if (JS_InitAtoms(rt))",
        "    init_list_head(&rt->job_list);\n    rt->map_hash_seed = hash64(js__gettimeofday_us()) >> 32;\n\n    if (JS_InitAtoms(rt))",
        "JS_NewRuntime2 map_hash_seed",
    );
    patch_once(
        src,
        "    return h ^ ctx->hash_seed ^ hash32(tag);\n",
        "    h ^= ctx->rt->map_hash_seed ^ hash32(tag);\n    /* a string's polynomial already varies in its low bits */\n    return tag == JS_TAG_STRING ? h : rong_map_hash_mix(h);\n",
        "map_hash_key seed",
    );

    // String keys, flat or rope, hash by their text.
    patch_once(
        src,
        "/* XXX: better hash ? */\nstatic uint32_t map_hash_key(",
        &format!("{map_hash_c}\n/* XXX: better hash ? */\nstatic uint32_t map_hash_key("),
        "map_hash.c",
    );
    patch_once(
        src,
        "    case JS_TAG_STRING:\n        h = hash_string(JS_VALUE_GET_STRING(key), 0);\n        break;\n    case JS_TAG_STRING_ROPE:\n        h = hash_string_rope(key, 0);\n        break;\n",
        "    case JS_TAG_STRING:\n    case JS_TAG_STRING_ROPE:\n        h = rong_map_hash_string(key);\n        /* the tag goes into the hash: a rope is a string */\n        tag = JS_TAG_STRING;\n        break;\n",
        "map_hash_key strings",
    );
    patch_once(
        src,
        "static uint32_t hash_string_rope(JSValueConst val, uint32_t h)\n",
        "static __maybe_unused uint32_t hash_string_rope(JSValueConst val, uint32_t h)\n",
        "hash_string_rope unused",
    );

    // A string that is not an atom keeps its Map hash in its header (see
    // patch/map_hash.c): appending in place changes its text, so forget it. An
    // atom must not change at all: the atom table finds it by its characters.
    patch_once(
        src,
        "    if (JS_REF_COUNT(p1) == 1 && p1->is_wide_char == p2->is_wide_char\n    &&  js_malloc_usable_size(ctx, p1) >= sizeof(*p1) + ((p1->len + p2->len) << p2->is_wide_char) + 1 - p1->is_wide_char) {\n        /* Concatenate in place in available space at the end of p1 */\n",
        "    if (JS_REF_COUNT(p1) == 1 && p1->atom_type == 0 && p1->is_wide_char == p2->is_wide_char\n    &&  js_malloc_usable_size(ctx, p1) >= sizeof(*p1) + ((p1->len + p2->len) << p2->is_wide_char) + 1 - p1->is_wide_char) {\n        /* Concatenate in place in available space at the end of p1 */\n        p1->hash = 0;\n",
        "JS_ConcatString2 in place",
    );

    // Lookups take the hash; records with another hash are skipped for keys that are compared
    // by their content.
    patch_once(
        src,
        "static JSMapRecord *map_find_record(JSContext *ctx, JSMapState *s,\n                                    JSValueConst key)\n{\n    struct list_head *el;\n    JSMapRecord *mr;\n    uint32_t h;\n    h = map_hash_key(ctx, key) & (s->hash_size - 1);\n    list_for_each(el, &s->hash_table[h]) {\n        mr = list_entry(el, JSMapRecord, hash_link);\n        if (js_same_value_zero(ctx, mr->key, key))\n            return mr;\n    }\n    return NULL;\n}\n",
        "/* h is the hash of key */\nstatic JSMapRecord *map_find_record_hash(JSContext *ctx, JSMapState *s,\n                                         JSValueConst key, uint32_t h)\n{\n    struct list_head *el;\n    JSMapRecord *mr;\n    uint32_t tag = JS_VALUE_GET_TAG(key);\n    /* Comparing strings or big integers reads them; numbers and objects\n       compare as fast as the hash does. */\n    bool by_content = (tag == JS_TAG_STRING || tag == JS_TAG_STRING_ROPE ||\n                       tag == JS_TAG_BIG_INT);\n    list_for_each(el, &s->hash_table[h & (s->hash_size - 1)]) {\n        mr = list_entry(el, JSMapRecord, hash_link);\n        if (by_content && mr->hash != h)\n            continue;\n        if (js_same_value_zero(ctx, mr->key, key))\n            return mr;\n    }\n    return NULL;\n}\n\nstatic JSMapRecord *map_find_record(JSContext *ctx, JSMapState *s,\n                                    JSValueConst key)\n{\n    return map_find_record_hash(ctx, s, key, map_hash_key(ctx, key));\n}\n",
        "map_find_record",
    );

    // Growing the table reuses the hashes.
    patch_once(
        src,
        "            h = map_hash_key(ctx, mr->key) & (new_hash_size - 1);\n",
        "            h = mr->hash & (new_hash_size - 1);\n",
        "map_hash_resize",
    );

    // Adding a record takes the hash, so a lookup and an insert hash the key once.
    patch_once(
        src,
        "static JSMapRecord *map_add_record(JSContext *ctx, JSMapState *s,\n                                   JSValueConst key)\n{\n    uint32_t h;\n    JSMapRecord *mr;\n",
        "static JSMapRecord *map_add_record_hash(JSContext *ctx, JSMapState *s,\n                                        JSValueConst key, uint32_t h);\n\nstatic JSMapRecord *map_add_record(JSContext *ctx, JSMapState *s,\n                                   JSValueConst key)\n{\n    return map_add_record_hash(ctx, s, key, map_hash_key(ctx, key));\n}\n\n/* h is the hash of key */\nstatic JSMapRecord *map_add_record_hash(JSContext *ctx, JSMapState *s,\n                                        JSValueConst key, uint32_t h)\n{\n    JSMapRecord *mr;\n",
        "map_add_record",
    );
    patch_once(
        src,
        "    mr->empty = false;\n",
        "    mr->empty = false;\n    mr->hash = h;\n",
        "map_add_record hash",
    );
    patch_once(
        src,
        "    h = map_hash_key(ctx, key) & (s->hash_size - 1);\n    list_add_tail(&mr->hash_link, &s->hash_table[h]);\n",
        "    list_add_tail(&mr->hash_link, &s->hash_table[h & (s->hash_size - 1)]);\n",
        "map_add_record bucket",
    );
    patch_once(
        src,
        "    JSValueConst key, value;\n    int is_set;\n",
        "    JSValueConst key, value;\n    int is_set;\n    uint32_t h;\n",
        "js_map_set locals",
    );
    patch_once(
        src,
        "    mr = map_find_record(ctx, s, key);\n    if (mr) {\n        JS_FreeValue(ctx, mr->value);\n    } else {\n        mr = map_add_record(ctx, s, key);\n",
        "    h = map_hash_key(ctx, key);\n    mr = map_find_record_hash(ctx, s, key, h);\n    if (mr) {\n        JS_FreeValue(ctx, mr->value);\n    } else {\n        mr = map_add_record_hash(ctx, s, key, h);\n",
        "js_map_set",
    );
}

/// Merge quickjs.c + extra.c into a single file
/// extra.c accesses quickjs internals so it must be compiled in the same translation unit.
fn merge_quickjs_source(out_dir: &Path, jit_enabled: bool) -> PathBuf {
    let mut quickjs_c = std::fs::read_to_string("quickjs-ng/quickjs.c")
        .expect("Failed to read quickjs-ng/quickjs.c")
        .replace("\r\n", "\n");
    let extra_c = std::fs::read_to_string("patch/extra.c").expect("Failed to read patch/extra.c");
    let map_hash_c =
        std::fs::read_to_string("patch/map_hash.c").expect("Failed to read patch/map_hash.c");

    apply_map_hash_fixes(&mut quickjs_c, &map_hash_c.replace("\r\n", "\n"));
    // clang-cl defines _MSC_VER too, but takes GCC's computed goto: let it dispatch bytecode
    // through a jump table, as GCC and clang do everywhere else. Only cl.exe needs the switch.
    patch_once(
        &mut quickjs_c,
        "#if defined(EMSCRIPTEN) || defined(_MSC_VER)\n#define DIRECT_DISPATCH  0",
        "#if defined(EMSCRIPTEN) || (defined(_MSC_VER) && !defined(__clang__))\n#define DIRECT_DISPATCH  0",
        "computed goto under clang-cl",
    );
    if jit_enabled {
        apply_jit_hooks(&mut quickjs_c);
    }

    let merged_path = out_dir.join("new_quickjs.c");
    std::fs::write(&merged_path, format!("{quickjs_c}\n{extra_c}"))
        .expect("Failed to write merged quickjs source");
    merged_path
}

fn build_quickjs(out_dir: &Path, jit_enabled: bool) {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let profile = env::var("PROFILE").unwrap();

    let mut build = cc::Build::new();

    // Platform-specific setup
    match target_os.as_str() {
        "linux" if target_env == "ohos" => harmony_setup(&mut build),
        "android" => android_setup(&mut build),
        "ios" => ios_setup(&mut build),
        "windows" if target_env == "msvc" => msvc_setup(&mut build),
        _ => {} // macOS, Linux, etc. — cc crate auto-detects
    }

    // Include paths
    build.include("quickjs-ng");
    build.include("patch");
    build.define("QUICKJS_NG_BUILD", None);
    build.define("_GNU_SOURCE", None);
    if jit_enabled {
        build.define("CONFIG_RONG_JIT", None);
    }

    // Optimization
    if profile == "release" {
        build.opt_level(2);
        build.define("NDEBUG", None);
    } else {
        build.opt_level(0);
        build.debug(true);
    }

    // Warnings
    build.warnings(true);

    if target_os == "windows" {
        build.define("WIN32_LEAN_AND_MEAN", None);
        build.define("NOMINMAX", None);
    }
    if target_os == "windows" && target_env == "msvc" {
        build.flag_if_supported("/std:c11");
        build.flag_if_supported("/experimental:c11atomics");
        build.flag_if_supported("/J");
    }

    // Merge quickjs.c + extra.c (extra.c accesses quickjs internals)
    let merged = merge_quickjs_source(out_dir, jit_enabled);

    // Source files
    build.file(&merged); // quickjs.c + extra.c merged
    build.file("quickjs-ng/libregexp.c");
    build.file("quickjs-ng/libunicode.c");
    build.file("quickjs-ng/dtoa.c");
    build.file("patch/qjs.c");
    build.file("patch/inline.c");

    // Build static library named "quickjs"
    build.compile("quickjs");
}

/// Compile QuickJS with clang-cl on Windows (MSVC ABI).
///
/// cl.exe gives a markedly slower interpreter: it has no computed goto, so bytecode is
/// dispatched through a `switch`, and its code for the interpreter loop is slower. On real UI
/// pages, frames take about 15% less time with clang-cl. clang-cl uses the same headers, C
/// runtime and ABI as cl.exe, so nothing else about the build changes.
///
/// clang-cl is required on x86_64 by default: Cargo does not show the build warnings of a
/// crates.io dependency, so a fallback to cl.exe would cost every downstream user the speed
/// without telling them. `RONG_QUICKJS_CC` overrides that: `msvc` keeps cl.exe, `auto` uses
/// clang-cl when it is found and cl.exe otherwise, `clang-cl` requires it on any target. A
/// compiler set through cc's own variables (`CC_<target>`, `TARGET_CC`, `CC`) wins over all.
fn msvc_setup(build: &mut cc::Build) {
    println!("cargo:rerun-if-env-changed=RONG_QUICKJS_CC");
    let choice = env::var("RONG_QUICKJS_CC").unwrap_or_default();
    let target = env::var("TARGET").unwrap();
    let measured = target.starts_with("x86_64-");
    let required = match choice.as_str() {
        "msvc" => return,
        "auto" => false,
        "clang-cl" => true,
        // Only x86_64 is measured and tested in CI; other targets opt in with `clang-cl`.
        "" => measured,
        other => panic!("RONG_QUICKJS_CC must be `clang-cl`, `auto` or `msvc`, not `{other}`"),
    };
    let explicit = [
        format!("CC_{target}"),
        format!("CC_{}", target.replace('-', "_")),
        "TARGET_CC".to_owned(),
        "CC".to_owned(),
    ];
    if explicit.iter().any(|name| env::var_os(name).is_some()) {
        return;
    }
    if !measured && !required {
        return;
    }
    match find_clang_cl() {
        Some(path) => {
            build.compiler(path);
        }
        None if required => panic!(
            "QuickJS is compiled with clang-cl on Windows, which makes its interpreter about 15% \
             faster than with cl.exe, but clang-cl was not found on PATH, in \
             %ProgramFiles%\\LLVM\\bin or in Visual Studio's C++ Clang tools. Install LLVM \
             (`winget install LLVM.LLVM`) or Visual Studio's \"C++ Clang tools for Windows\" \
             component, or set RONG_QUICKJS_CC=msvc to build with cl.exe."
        ),
        None => println!(
            "cargo:warning=QuickJS is compiled with cl.exe because clang-cl was not found; its \
             interpreter is about 15% slower. Install LLVM (`winget install LLVM.LLVM`)."
        ),
    }
}

/// clang-cl on PATH, from an LLVM install, or from Visual Studio's C++ Clang tools.
fn find_clang_cl() -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed=PATH");
    let on_path = env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join("clang-cl.exe"));
    let program_files = ["ProgramFiles", "ProgramW6432"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|dir| {
            Path::new(&dir)
                .join("LLVM")
                .join("bin")
                .join("clang-cl.exe")
        });
    let host_dir = if env::var("HOST").unwrap_or_default().starts_with("aarch64") {
        "ARM64"
    } else {
        "x64"
    };
    let visual_studio = env::var_os("ProgramFiles(x86)")
        .map(|dir| {
            Path::new(&dir)
                .join("Microsoft Visual Studio")
                .join("Installer")
                .join("vswhere.exe")
        })
        .and_then(|vswhere| {
            Command::new(vswhere)
                .args([
                    "-latest",
                    "-products",
                    "*",
                    "-requires",
                    "Microsoft.VisualStudio.Component.VC.Llvm.Clang",
                    "-property",
                    "installationPath",
                ])
                .output()
                .ok()
        })
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|out| out.lines().next().map(str::trim).map(PathBuf::from))
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| {
            dir.join("VC")
                .join("Tools")
                .join("Llvm")
                .join(host_dir)
                .join("bin")
                .join("clang-cl.exe")
        });
    on_path
        .chain(program_files)
        .chain(visual_studio)
        .find(|path| path.is_file())
}

fn generate_binding(out_dir: &str, jit_enabled: bool) {
    let mut builder = bindgen::Builder::default()
        .header("quickjs.wrapper.h")
        .clang_arg("-I./quickjs-ng")
        .clang_arg("-I./patch")
        .allowlist_var("JS_.*")
        .blocklist_type("JSClassID")
        .blocklist_type("JSClass")
        .blocklist_type("JSClassDef")
        .blocklist_type("JSCFunctionListEntry.*")
        .blocklist_type("JSClassExoticMethods")
        .opaque_type("FILE")
        .blocklist_type("FILE")
        .allowlist_function("[Q]*JS_.*")
        .blocklist_function("JS_.*Class.*")
        .blocklist_function("JS_GetOpaque")
        .blocklist_function("JS_SetOpaque")
        .blocklist_function("JS_GetOpaque2")
        .blocklist_function("JS_GetAnyOpaque")
        .blocklist_function("JS_NewCFunc.*")
        .blocklist_function("JS_.*List")
        .blocklist_function("JS_DumpMemoryUsage")
        .blocklist_item("JSCFunctionEnum.*")
        .blocklist_item("JSCFunctionType");

    if jit_enabled {
        builder = builder
            .clang_arg("-DCONFIG_RONG_JIT")
            .allowlist_type("QJSJit.*")
            .allowlist_var("QJS_OP_.*");
    }

    let bindings = builder
        .generate()
        .expect("Unable to generating bingdings for quickjs");

    bindings
        .write_to_file(Path::new(out_dir).join("quickjs.bindings.rs"))
        .expect("Failed to write bindings!");
}

fn main() {
    let out_dir = env::var("OUT_DIR").unwrap();
    let jit_enabled = env::var_os("CARGO_FEATURE_JIT").is_some();

    checkout_submodule();
    build_quickjs(Path::new(&out_dir), jit_enabled);
    generate_binding(&out_dir, jit_enabled);

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=quickjs.wrapper.h");
    // Watch directories so edits/additions don't require updating this list.
    println!("cargo:rerun-if-changed=patch");
    println!("cargo:rerun-if-changed=quickjs-ng");
    println!("cargo:rerun-if-env-changed=NUM_JOBS");
    println!("cargo:rerun-if-env-changed=OHOS_NDK_HOME");
    println!("cargo:rerun-if-env-changed=ANDROID_NDK_ROOT");
    println!("cargo:rerun-if-env-changed=ANDROID_API_LEVEL");
}
