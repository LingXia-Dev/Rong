//! Differential (JIT ON vs JIT OFF) and production-hardening test suite.
//!
//! Every differential case runs the exact same JavaScript program once in the
//! pure QuickJS interpreter (JIT disabled) and once with the Cranelift JIT
//! (`hot_threshold = 1`), asserting identical serialized outputs and exception
//! behavior.

use rong::quickjs::jit::{self, JitConfig};
use rong::{JSEngine, Source};

fn eval_with_jit(script: &str, enable_jit: bool) -> (String, Option<jit::JitStats>) {
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();
    if enable_jit {
        jit::init(
            &ctx,
            JitConfig {
                hot_threshold: 1,
                ..JitConfig::default()
            },
        )
        .expect("jit::init should succeed");
    }
    let out: String = ctx
        .eval(Source::from_bytes(script))
        .expect("script should evaluate without uncaught exception");
    let stats = jit::stats(&ctx);
    (out, stats)
}

fn assert_jit_matches_interpreter(name: &str, script: &str) {
    let (interp_out, _) = eval_with_jit(script, false);
    let (jit_out, stats) = eval_with_jit(script, true);
    assert_eq!(
        jit_out, interp_out,
        "JIT diverged from interpreter in `{name}`"
    );
    if jit::is_supported() {
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(
            stats.compiled_functions >= 1 && stats.jit_calls >= 1,
            "expected `{name}` to actually execute JIT code, got {stats:?}"
        );
    }
}

#[test]
fn differential_numeric_boundaries_and_special_values() {
    assert_jit_matches_interpreter(
        "numeric_boundaries",
        r#"
        function fmt(v) {
            if (Object.is(v, -0)) return "-0";
            if (Number.isNaN(v)) return "NaN";
            return String(v);
        }
        function opAdd(a, b) { return a + b; }
        function opSub(a, b) { return a - b; }
        function opMul(a, b) { return a * b; }
        function opDiv(a, b) { return a / b; }
        function opMod(a, b) { return a % b; }
        function opNeg(a) { return -a; }
        function opPlus(a) { return +a; }
        function opNot(a) { return ~a; }
        function opAnd(a, b) { return a & b; }
        function opOr(a, b) { return a | b; }
        function opXor(a, b) { return a ^ b; }
        function opShl(a, b) { return a << b; }
        function opSar(a, b) { return a >> b; }
        function opShr(a, b) { return a >>> b; }
        function opLt(a, b) { return a < b; }
        function opLte(a, b) { return a <= b; }
        function opGt(a, b) { return a > b; }
        function opGte(a, b) { return a >= b; }
        function opEq(a, b) { return a == b; }
        function opNeq(a, b) { return a != b; }
        function opSeq(a, b) { return a === b; }
        function opSneq(a, b) { return a !== b; }
        function opLnot(a) { return !a; }

        const pairs = [
            [0, 0],
            [0, -1],
            [-1, 0],
            [2147483647, 1],
            [-2147483648, 1],
            [-2147483648, -1],
            [100000, 100000],
            [1.5, -2.5],
            [NaN, 1],
            [NaN, NaN],
            [Infinity, -Infinity],
            [Infinity, 0],
            [17, -5],
            [-17, -5],
            [null, undefined],
            ["42", 42],
            [true, false],
        ];
        pairs.map(([a, b]) => [
            fmt(opAdd(a, b)), fmt(opSub(a, b)), fmt(opMul(a, b)),
            fmt(opDiv(a, b)), fmt(opMod(a, b)), fmt(opNeg(a)),
            fmt(opPlus(a)), fmt(opNot(a)), fmt(opAnd(a, b)),
            fmt(opOr(a, b)), fmt(opXor(a, b)), fmt(opShl(a, b)),
            fmt(opSar(a, b)), fmt(opShr(a, b)), fmt(opLt(a, b)),
            fmt(opLte(a, b)), fmt(opGt(a, b)), fmt(opGte(a, b)),
            fmt(opEq(a, b)), fmt(opNeq(a, b)), fmt(opSeq(a, b)),
            fmt(opSneq(a, b)), fmt(opLnot(a)),
        ].join(",")).join("|");
        "#,
    );
}

#[test]
fn differential_short_circuit_ternary_and_control_flow() {
    assert_jit_matches_interpreter(
        "control_flow",
        r#"
        function classify(n) {
            let acc = 0;
            for (let i = 0; i < n; i++) {
                if (i % 7 === 0) continue;
                if (i > 25) break;
                acc += (i % 2 === 0) ? i : -i;
            }
            const a = (acc > 0 && n > 5) ? acc : (acc || 99);
            const b = (n === 0 ? null : n) ?? 777;
            return a * 1000 + b;
        }
        function doWhileTest(limit) {
            let x = 0;
            let i = 0;
            do {
                x += ++i;
            } while (i < limit);
            return x;
        }
        [0, 1, 5, 10, 30].map(n => classify(n) + ":" + doWhileTest(n)).join("|");
        "#,
    );
}

#[test]
fn differential_valueof_coercion_and_exceptions() {
    assert_jit_matches_interpreter(
        "valueof_coercion",
        r#"
        function addPair(a, b) { return a + b; }
        function subPair(a, b) { return a - b; }
        function ltPair(a, b) { return a < b; }
        function postIncVal(x) {
            let v = x;
            let old = v++;
            return old + ":" + v;
        }
        const good = { valueOf() { return 10; } };
        const strObj = { toString() { return "hi"; } };
        const bad = { valueOf() { throw new RangeError("bad valueOf"); } };

        const res = [
            addPair(good, 5),
            addPair(strObj, "!"),
            subPair(good, 3),
            ltPair(good, 20),
            postIncVal(2147483647),
            postIncVal("9"),
        ];
        for (const fn of [addPair, subPair, ltPair]) {
            try {
                fn(bad, 1);
                res.push("no-throw");
            } catch (e) {
                res.push(e.name + ":" + e.message);
            }
        }
        res.join("|");
        "#,
    );
}

#[test]
fn differential_getters_setters_and_side_effects() {
    assert_jit_matches_interpreter(
        "getters_setters",
        r#"
        function step(o, arr, idx) {
            const v = o.x + arr[idx];
            o.x = v;
            arr[idx] = v + 1;
            return o.x + arr.length;
        }
        let log = [];
        let backing = 3;
        const o = {
            get x() { log.push("g:" + backing); return backing; },
            set x(v) { log.push("s:" + v); backing = v * 2; },
        };
        const arr = [10, 20, 30];
        const r1 = step(o, arr, 1);
        const r2 = step(o, arr, 2);
        [r1, r2, backing, arr.join(","), log.join(",")].join("|");
        "#,
    );
}

#[test]
fn differential_tdz_reference_error_in_jit() {
    assert_jit_matches_interpreter(
        "tdz_reference_error",
        r#"
        function hitTdz(flag) {
            if (flag) {
                return x;
            }
            let x = 42;
            return x;
        }
        const ok = hitTdz(false);
        let err = "none";
        try {
            hitTdz(true);
        } catch (e) {
            err = e.name;
        }
        ok + "|" + err;
        "#,
    );
}

#[test]
fn differential_mutual_recursion_this_and_builtins() {
    assert_jit_matches_interpreter(
        "mutual_recursion_and_builtins",
        r#"
        function isEven(n) {
            if (n === 0) return true;
            return isOdd(n - 1);
        }
        function isOdd(n) {
            if (n === 0) return false;
            return isEven(n - 1);
        }
        function scaled(x) {
            return this.factor * Math.floor(Math.sqrt(x));
        }
        function double(x) { return x * 2; }
        function sum(acc, x) { return acc + x; }

        const mapped = [1, 2, 3, 4, 5].map(double).reduce(sum, 0);
        const s1 = scaled.call({ factor: 3 }, 20);
        const s2 = scaled.apply({ factor: 5 }, [100]);
        [isEven(20), isOdd(20), isEven(19), s1, s2, mapped].join("|");
        "#,
    );
}

#[test]
fn max_bytecode_bytes_and_reinit_config() {
    if !jit::is_supported() {
        return;
    }
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();

    // Reject everything by setting max_bytecode_bytes = 1.
    jit::init(
        &ctx,
        JitConfig {
            hot_threshold: 1,
            max_bytecode_bytes: 1,
            ..JitConfig::default()
        },
    )
    .unwrap();

    let v: i32 = ctx
        .eval(Source::from_bytes(
            "function f1(x) { return x + 1; } f1(41);",
        ))
        .unwrap();
    assert_eq!(v, 42);
    assert_eq!(jit::stats(&ctx).unwrap().compiled_functions, 0);
    assert!(jit::stats(&ctx).unwrap().rejected_functions >= 1);

    // Re-init with normal bytecode limit; a newly defined function should now compile.
    jit::init(
        &ctx,
        JitConfig {
            hot_threshold: 1,
            max_bytecode_bytes: 16 * 1024,
            ..JitConfig::default()
        },
    )
    .unwrap();
    let v2: i32 = ctx
        .eval(Source::from_bytes(
            "function f2(x) { return x * 2; } f2(21);",
        ))
        .unwrap();
    assert_eq!(v2, 42);
    // f2, and the script that defines it: global definitions compile too.
    assert_eq!(jit::stats(&ctx).unwrap().compiled_functions, 2);
}

#[test]
fn multithreaded_concurrent_jit_runtimes_and_gc_stress() {
    let mut handles = Vec::new();
    for tid in 0..4 {
        handles.push(std::thread::spawn(move || {
            for round in 0..5 {
                let rt = rong::quickjs::RongJS::runtime();
                let ctx = rt.context();
                jit::init(
                    &ctx,
                    JitConfig {
                        hot_threshold: 1,
                        ..JitConfig::default()
                    },
                )
                .unwrap();
                let res: i32 = ctx
                    .eval(Source::from_bytes(
                        r#"
                        function work(seed) {
                            let acc = 0;
                            let s = "p";
                            for (let i = 1; i <= 100; i++) {
                                acc += (i ^ seed);
                                if (i % 25 === 0) s = s + i;
                            }
                            return acc + s.length;
                        }
                        work(17) + work(31);
                        "#,
                    ))
                    .unwrap();
                assert_eq!(res, 10288, "thread {tid} round {round}");
                rt.run_gc();
            }
        }));
    }
    for h in handles {
        h.join().expect("worker thread panicked");
    }
}

#[test]
fn differential_tail_calls_and_branching_returns() {
    assert_jit_matches_interpreter(
        "tail_calls",
        r#"
        function leaf(x, y) {
            return x * 3 + y;
        }
        function tailHelper(a, b) {
            if (a < 0) {
                return leaf(-a, b + 1);
            }
            return leaf(a, b);
        }
        const calculator = {
            factor: 7,
            compute(a, b) {
                return (a + b) * this.factor;
            },
        };
        function tailMethod(o, x) {
            let tag = "prefix-" + x;
            if (x % 2 === 0) {
                return o.compute(tag.length, x);
            }
            return Math.round(x * 1.5);
        }
        function tailThrow(o) {
            let tmp = "alloc-" + "val";
            return o.missingMethod(tmp);
        }

        const out = [
            tailHelper(-4, 5),
            tailHelper(4, 5),
            tailMethod(calculator, 10),
            tailMethod(calculator, 9),
        ];
        try {
            tailThrow({});
            out.push("no-throw");
        } catch (e) {
            out.push(e.name);
        }
        out.join("|");
        "#,
    );
}

#[test]
fn differential_strict_vs_sloppy_mode_semantics() {
    assert_jit_matches_interpreter(
        "strict_vs_sloppy",
        r#"
        const sloppyThis = new Function("return this;");
        function strictThis() {
            "use strict";
            return this;
        }
        const sloppyWriteProp = new Function("o", "v", "o.x = v; return o.x;");
        function strictWriteProp(o, v) {
            "use strict";
            o.x = v;
            return o.x;
        }
        const sloppyWriteArr = new Function("a", "v", "a[0] = v; return a[0];");
        function strictWriteArr(a, v) {
            "use strict";
            a[0] = v;
            return a[0];
        }
        const sloppyWriteGlobal = new Function("jitTestSloppyGlobal = 77; return jitTestSloppyGlobal;");
        function strictWriteGlobal() {
            "use strict";
            jitTestStrictGlobal = 88;
            return jitTestStrictGlobal;
        }
        function callFromStrict(fn, a, b) {
            "use strict";
            return b === undefined ? fn(a) : fn(a, b);
        }
        const callFromSloppy = new Function("fn", "a", "b", "return b === undefined ? fn(a) : fn(a, b);");

        const frozenObj = Object.freeze({ x: 10 });
        const frozenArr = Object.freeze([20]);

        function catchName(fn) {
            try {
                return String(fn());
            } catch (e) {
                return e.name;
            }
        }

        const res = [
            sloppyThis() === globalThis,
            sloppyThis.call(null) === globalThis,
            typeof sloppyThis.call(42),
            sloppyThis.call(42) instanceof Number,
            Number(sloppyThis.call(42)),
            strictThis() === undefined,
            strictThis.call(null) === null,
            typeof strictThis.call(42),
            strictThis.call(42),
            // Sloppy callee invoked from strict caller must NOT throw:
            callFromStrict(sloppyWriteProp, frozenObj, 99),
            callFromStrict(sloppyWriteArr, frozenArr, 99),
            callFromStrict(sloppyWriteGlobal, undefined, undefined),
            globalThis.jitTestSloppyGlobal,
            // Strict callee invoked from sloppy caller MUST throw:
            catchName(() => callFromSloppy(strictWriteProp, frozenObj, 99)),
            catchName(() => callFromSloppy(strictWriteArr, frozenArr, 99)),
            catchName(() => callFromSloppy(strictWriteGlobal, undefined, undefined)),
        ];
        delete globalThis.jitTestSloppyGlobal;
        res.join("|");
        "#,
    );
}

#[test]
fn differential_bigint_float_and_post_inc_dec() {
    assert_jit_matches_interpreter(
        "bigint_float_post_inc_dec",
        r#"
        function postInc(x) {
            let v = x;
            let old = v++;
            return typeof old + ":" + String(old) + ":" + String(v);
        }
        function postDec(x) {
            let v = x;
            let old = v--;
            return typeof old + ":" + String(old) + ":" + String(v);
        }
        function unaryPlus(x) {
            return +x;
        }
        function floatLoop(n) {
            let s = 0;
            for (let i = 0.5; i < n; i++) {
                s += i;
            }
            return s;
        }
        function floatEq(a, b) {
            return [a === b, a !== b, a == b, a != b].join(",");
        }

        const big = 1n << 80n;
        const boxBig = { valueOf() { return 5n; } };
        const res = [
            postInc(1n),
            postDec(1n),
            postInc(big),
            postDec(big),
            postInc(boxBig),
            postInc(1.5),
            postDec(-2.5),
            postInc("not-a-num"),
            floatLoop(5.5),
            floatEq(NaN, NaN),
            floatEq(0, -0),
            floatEq(4 / 2, 2),
            floatEq(1.5, 1.5),
            floatEq(1.5, 2.5),
        ];
        for (const bad of [1n, Symbol("s")]) {
            try {
                unaryPlus(bad);
                res.push("no-throw");
            } catch (e) {
                res.push("plus:" + e.name);
            }
        }
        try {
            postInc(Symbol("s"));
            res.push("no-throw");
        } catch (e) {
            res.push("postinc:" + e.name);
        }
        res.join("|");
        "#,
    );
}

#[test]
fn differential_stack_trace_and_tdz_messages() {
    assert_jit_matches_interpreter(
        "stack_trace_and_tdz",
        r#"
        function jitInnerThrow() {
            let o = null;
            return o.prop;
        }
        function jitMiddleThrow() {
            return jitInnerThrow();
        }
        function jitInnerErrorStack() {
            return new Error("probe").stack;
        }
        function jitOuterErrorStack() {
            return jitInnerErrorStack();
        }
        function tdzGet(flag) {
            if (flag) return myLexVar;
            let myLexVar = 1;
            return myLexVar;
        }
        function tdzPut(flag) {
            if (flag) myLexWrite = 2;
            let myLexWrite = 1;
            return myLexWrite;
        }

        let errStack = "";
        try {
            jitMiddleThrow();
        } catch (e) {
            errStack = e.name + "|" + e.stack.includes("jitInnerThrow") + "|" + e.stack.includes("jitMiddleThrow");
        }

        const probe = jitOuterErrorStack();
        const probeOk = probe.includes("jitInnerErrorStack") + "|" + probe.includes("jitOuterErrorStack");

        const tdzMsgs = [];
        for (const fn of [tdzGet, tdzPut]) {
            try {
                fn(true);
                tdzMsgs.push("no-throw");
            } catch (e) {
                tdzMsgs.push(e.name + ":" + e.message);
            }
        }

        function selfRecProbe(n) {
            if (n <= 0) return new Error("rec").stack;
            return selfRecProbe(n - 1);
        }
        function selfRecThrow(n) {
            if (n <= 0) {
                let nul = null;
                return nul.boom;
            }
            return selfRecThrow(n - 1);
        }
        const recProbeCount = (selfRecProbe(4).match(/selfRecProbe/g) || []).length;
        let recThrowCount = 0;
        try {
            selfRecThrow(3);
        } catch (e) {
            recThrowCount = (e.stack.match(/selfRecThrow/g) || []).length;
        }

        [errStack, probeOk, tdzMsgs.join(","), recProbeCount, recThrowCount].join("||");
        "#,
    );
}

#[test]
fn differential_string_literals_and_typeof_compile() {
    let script = r#"
        function label(kind) { return kind === 1 ? "one" : kind === 2 ? "" : "many"; }
        function kindOf(v) { return typeof v; }
        function described(v) { return typeof v === "string" ? "s:" + v : "other"; }
        var out = "";
        var values = [1, "x", undefined, null, {}, [], function () {}, 2n, Symbol.iterator, true, 1.5];
        for (var i = 0; i < values.length; i++) {
            out += label(i % 3) + "|" + kindOf(values[i]) + "|" + described(values[i]) + ";";
        }
        out;
    "#;
    assert_jit_matches_interpreter("string_literals_and_typeof", script);
    if jit::is_supported() {
        // Each function above is made of string literals, `typeof` and comparisons only: all compile.
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(stats.compiled_functions >= 3, "{stats:?}");
    }
}

#[test]
fn differential_literals_in_throw_and_computed_keys_compile() {
    let script = r#"
        function has(key, obj) { return key in obj; }
        function pair(a, b) { return [a, b, [a], {}]; }
        function keyed(obj, key, value) { obj[key] = value; return obj; }
        function check(v) { if (v < 0) throw "negative " + v; return v * 2; }
        function emptyArray() { return []; }
        var out = [];
        var o = { a: 1 };
        var sym = Symbol("s");
        var bad = { toString: function () { throw new Error("no key"); } };
        for (var i = 0; i < 4; i++) {
            out.push(has("a", o), has("b", o), has(0, [7]));
            try { has("a", 1); } catch (e) { out.push(e.name); }
            var p = pair(o, i);
            out.push(p.length, p[0] === o, p[2][0] === o, typeof p[3], emptyArray().length);
            keyed(o, "k" + i, i);
            keyed(o, sym, i);
            keyed(o, 1.5, i);
            try { keyed(o, bad, i); } catch (e) { out.push(e.message); }
            try { out.push(check(i)); out.push(check(-i - 1)); } catch (e) { out.push(e); }
        }
        out.push(Object.keys(o).join(","), o[sym]);
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("literals_in_throw_keys", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        // has, pair, keyed, check and emptyArray use only the new opcodes and ones already supported.
        assert!(stats.compiled_functions >= 5, "{stats:?}");
    }
}

#[test]
fn differential_object_fields_array_spread_and_holes_compile() {
    let script = r#"
        function point(x, y) { return { x: x, y: y, label: "p" + x, nested: { y: y } }; }
        function spread(a, b) { return [0, ...a, 1, ...b]; }
        function holes(v) { return [v, , v, ...[v]]; }
        function spreadBad(v) { return [...v]; }
        var out = [];
        var set = new Set([3, 4]);
        for (var i = 0; i < 4; i++) {
            var p = point(i, i * 2);
            out.push(JSON.stringify(p), Object.keys(p).join(","));
            out.push(JSON.stringify(spread([i, i + 1], set)), JSON.stringify(spread("ab", [])));
            var h = holes(i);
            out.push(h.length, 1 in h, h[3]);
            try { spreadBad(i); } catch (e) { out.push(e.name); }
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("object_fields_array_spread", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        // point, spread, holes and spreadBad all compile now.
        assert!(stats.compiled_functions >= 4, "{stats:?}");
    }
}

#[test]
fn differential_stack_shuffles_from_compound_and_member_assignment() {
    // Compound and kept-value assignments to properties and elements, and postfix updates on
    // them, are where QuickJS emits dup2, insert2/3, perm3/4 and the rot family.
    let script = r#"
        function bumpEl(a, i, v) { a[i] += v; return a[i]; }
        function keepField(o, v) { return (o.x = v); }
        function keepEl(a, i, v) { return (a[i] = v); }
        function postField(o) { var old = o.n++; return old * 10 + o.n; }
        function postEl(a, i) { var old = a[i]++; return old * 10 + a[i]; }
        function chain(o, a, i) { o.x = a[i] = o.y = i; return o.x + a[i] + o.y; }
        function destructure(o, a, src) { ({ p: o.a, q: a[0] } = src); return o.a + a[0]; }
        var out = [];
        for (var i = 0; i < 5; i++) {
            var o = { x: 0, n: i, y: 1 }, a = [i, i + 1, { v: i }];
            out.push(bumpEl(a, 1, 3), keepField(o, i * 2), keepEl(a, 0, "s" + i));
            out.push(postField(o), postEl(a, 1), chain(o, a, i));
            out.push(destructure(o, a, { p: i, q: i * 3 }));
            out.push(JSON.stringify(o), JSON.stringify(a));
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("stack_shuffles", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(stats.compiled_functions >= 7, "{stats:?}");
    }
}

#[test]
fn differential_try_catch_finally_compile_and_unwind() {
    let script = r#"
        var log = [];
        function plain(v) { try { if (v) throw "t" + v; return "ok"; } catch (e) { return "caught " + e; } }
        function nested(v) {
            try {
                try { if (v > 1) throw new RangeError("inner " + v); return "none"; }
                catch (e) { if (v > 2) throw e; return "inner caught " + e.message; }
            } catch (e) { return "outer caught " + e.name; }
        }
        function bindingless(v) { try { null.x; } catch { return "no binding " + v; } }
        function fin(v) {
            try { if (v === 1) throw "x"; log.push("try " + v); }
            catch (e) { log.push("catch " + v); }
            finally { log.push("finally " + v); }
            return v;
        }
        function override(v) { try { return "try"; } finally { if (v) return "finally"; } }
        function loopFinally(n) {
            var r = [];
            for (var i = 0; i < n; i++) {
                try { if (i === 1) continue; if (i === 3) break; r.push(i); }
                finally { r.push("f" + i); }
            }
            return r;
        }
        function helperThrows(v) {
            var o = { get bad() { throw new TypeError("getter " + v); } };
            try { return o.bad; } catch (e) { return e.message; }
        }
        function callNonFunction(v) { try { v(); } catch (e) { return e.name; } }
        function escapes(v) { try { throw "escape " + v; } finally { log.push("cleanup " + v); } }
        var out = [];
        for (var i = 0; i < 5; i++) {
            out.push(plain(i % 2), nested(i), bindingless(i), fin(i % 3), override(i % 2));
            out.push(loopFinally(i + 2), helperThrows(i), callNonFunction(i));
            try { escapes(i); } catch (e) { out.push(e); }
        }
        out.push(log);
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("try_catch_finally", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(stats.compiled_functions >= 10, "{stats:?}");
    }
}

#[test]
fn differential_for_in_for_of_and_iterator_close() {
    let script = r#"
        var closed = [];
        function iterable(n, tag) {
            return {
                [Symbol.iterator]() {
                    var i = 0;
                    return { next: () => ({ value: i, done: i++ >= n }), return: () => { closed.push(tag); return {}; } };
                },
            };
        }
        function keys(o) { var r = []; for (var k in o) r.push(k); return r; }
        function values(a) { var r = 0; for (var v of a) r += v; return r; }
        function early(it) { for (var v of it) { if (v === 2) return "early " + v; } return "full"; }
        function breaks(it) { var r = []; for (var v of it) { if (v === 1) break; r.push(v); } return r; }
        function throws(it) { for (var v of it) { if (v === 1) throw "thrown " + v; } return "none"; }
        function caughtInside(it) { var r = []; for (var v of it) { try { if (v === 1) throw v; r.push(v); } catch (e) { r.push("c" + e); } } return r; }
        function destructure(pairs) { var r = []; for (var [a, b] of pairs) r.push(a + b); var [x, , ...rest] = [1, 2, 3, 4]; r.push(x, rest); return r; }
        function spreadIt(it) { return [...it]; }
        var out = [];
        for (var i = 0; i < 4; i++) {
            out.push(keys({ a: 1, b: 2, [i]: 3 }), values([1, 2, i]), values(new Set([i, i + 1])), values("ab"));
            out.push(early(iterable(4, "e" + i)), breaks(iterable(3, "b" + i)), caughtInside(iterable(3, "c" + i)));
            try { throws(iterable(3, "t" + i)); } catch (e) { out.push(e); }
            out.push(destructure([[1, 2], [i, i]]), spreadIt(iterable(2, "s" + i)));
        }
        out.push(closed);
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("for_in_for_of", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(stats.compiled_functions >= 8, "{stats:?}");
    }
}

#[test]
fn differential_captured_locals_and_closures() {
    let script = r#"
        function counter(start) {
            var n = start;
            return { inc() { return ++n; }, get() { return n; }, set(v) { n = v; } };
        }
        function capturedArg(a) { var f = () => a * 2; a += 1; return f(); }
        function perIteration(n) {
            var fs = [];
            for (let i = 0; i < n; i++) fs.push(() => i);
            return fs.map(f => f());
        }
        function sharedAfterReturn(v) {
            let x = v;
            const read = () => x;
            x = x + 10;
            return read;
        }
        function mapped(a, b) { arguments[0] = "m"; b = "b2"; return [a, arguments[1], arguments.length]; }
        function mappedShort(a, b) { arguments[1] = "late"; return [a, b, arguments.length]; }
        function throwsWithClosure(v) {
            let kept = v;
            const f = () => kept;
            if (v % 2) throw f;
            return f();
        }
        function tdz(v) {
            const g = () => later;
            try { g(); } catch (e) { return e.name + ":" + v; }
            let later = v;
            return later;
        }
        function recurse(n) { let k = n; const f = () => k; return n === 0 ? [f()] : recurse(n - 1).concat(f()); }
        function deriv(v) {
            class A { constructor() { this.v = v; } }
            class B extends A { constructor() { super(); this.w = this.v + 1; } }
            return new B().w;
        }
        var out = [];
        for (var i = 0; i < 5; i++) {
            var c = counter(i); c.inc(); c.set(c.get() * 3); c.inc();
            out.push(c.get(), capturedArg(i), perIteration(i), sharedAfterReturn(i)());
            out.push(mapped(i, i + 1), mappedShort(i), tdz(i), recurse(i), deriv(i));
            try { out.push(throwsWithClosure(i)); } catch (f) { out.push("thrown " + f()); }
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("captured_locals", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(stats.compiled_functions >= 10, "{stats:?}");
    }
}

#[test]
fn differential_constructors() {
    let script = r#"
        function Point(x, y) { this.x = x; this.y = y; }
        Point.prototype.sum = function () { return this.x + this.y; };
        function Factory(v) { if (!new.target) return new Factory(v); this.v = v; this.t = typeof new.target; }
        function ReturnsObject(v) { this.ignored = true; return { v }; }
        function ReturnsPrimitive(v) { this.v = v; return 7; }
        class Base { constructor(v) { this.v = v; this.kind = new.target.name; } get twice() { return this.v * 2; } }
        class Derived extends Base { constructor(v) { super(v + 1); this.d = this.v * 10; } }
        class Implicit extends Base {}
        class Spread extends Base { constructor(...args) { super(...args); } }
        class ReturnsOther extends Base { constructor(v) { super(v); return { other: v }; } }
        class BadReturn extends Base { constructor(v) { super(v); return 1; } }
        class NoSuper extends Base { constructor() { } }
        class TwiceSuper extends Base { constructor(v) { super(v); super(v); } }
        function plainCallOfClass() { try { Base(1); } catch (e) { return e.message; } }
        function tryNew(C, v) { try { return JSON.stringify(new C(v)); } catch (e) { return e.constructor.name + ": " + e.message; } }
        var out = [];
        for (var i = 0; i < 5; i++) {
            var p = new Point(i, i + 1);
            out.push(p.sum(), JSON.stringify(Factory(i)), JSON.stringify(new Factory(i)));
            out.push(JSON.stringify(new ReturnsObject(i)), JSON.stringify(new ReturnsPrimitive(i)));
            var d = new Derived(i);
            out.push(JSON.stringify(d), d.twice, d instanceof Base, JSON.stringify(new Implicit(i)), JSON.stringify(new Spread(i)));
            out.push(tryNew(ReturnsOther, i), tryNew(BadReturn, i), tryNew(NoSuper, i), tryNew(TwiceSuper, i), plainCallOfClass());
            out.push(Reflect.construct(Base, [i], Derived).kind);
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("constructors", script);
    if jit::is_supported() {
        let (_, stats) = eval_with_jit(script, true);
        let stats = stats.expect("stats must exist when JIT is enabled");
        assert!(stats.compiled_functions >= 12, "{stats:?}");
    }
}

#[test]
fn differential_dynamic_import() {
    let script = r#"
        function load(s) { var p = import(s); return [typeof p, p instanceof Promise]; }
        function withOptions(s) { return typeof import(s, { with: { type: "json" } }); }
        function badOptions(s) { try { return typeof import(s, 1); } catch (e) { return e.name; } }
        var out = [];
        for (var i = 0; i < 4; i++) out.push(load("./m" + i + ".js"), withOptions("x"), badOptions("y"));
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("dynamic_import", script);
}

#[test]
fn differential_cached_property_reads_follow_shape_changes() {
    let script = r#"
        function read(o) { return o.x; }
        function readTwo(o) { var a = o.x; return [a, o.y]; }
        function Ctor(v) { this.x = v; this.y = v + 1; }
        Ctor.prototype.z = "proto";
        function readZ(o) { return o.z; }
        var out = [];
        for (var i = 0; i < 6; i++) {
            var a = { x: i, y: 1 }, b = { y: 2, x: i };
            out.push(read(a), read(b), readTwo(a), readTwo(new Ctor(i)), readZ(new Ctor(i)));
            var c = { x: 1, y: 2 };
            read(c);
            delete c.x;
            out.push(read(c));
            c.x = "back";
            out.push(read(c));
            var d = { x: 1, y: 2 };
            Object.defineProperty(d, "x", { get() { return "getter " + i; } });
            out.push(read(d), read({ x: 1, y: 2 }));
            var e = { x: 1, y: 2 };
            read(e);
            e.w = 3;
            e.x = "changed";
            out.push(read(e), read([1, 2]), read("str"), read(Object.create({ x: "inherited" })));
            var f = new Ctor(i);
            f.z = "own";
            out.push(readZ(f), readZ(new Ctor(i)));
        }
        // Cycles through cached shapes are still collected: a function caching its own
        // object's shape, whose prototype holds the function.
        for (var k = 0; k < 50; k++) {
            var proto = {};
            proto.get = new Function("o", "return o.v;");
            var obj = Object.create(proto);
            obj.v = k;
            for (var j = 0; j < 3; j++) proto.get(obj);
        }
        out.push(read({ x: Symbol.iterator }) === Symbol.iterator);
        // Reads cached on a prototype see the prototype change, and an own property shadow it.
        function len(a) { return a.push; }
        function method(o) { return o.m; }
        class K { m() { return 1; } }
        for (var r = 0; r < 4; r++) {
            var k = new K();
            out.push(typeof len([r]), typeof method(k), method(Object.create(null)));
            if (r === 1) K.prototype.m = function () { return 2; };
            if (r === 2) k.m = "own";
            out.push(method(k) === "own" ? "own" : method(k)(), typeof len("str"), method(new String("s")));
            if (r === 3) delete K.prototype.m;
            out.push(typeof method(new K()));
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("cached_property_reads", script);
}

#[test]
fn differential_strict_equality_conversions_and_argument_writes() {
    let script = r#"
        var o = {}, p = {}, s = Symbol("s");
        var values = [o, p, s, Symbol("s"), null, undefined, true, false, 0, -0, 1, 1.5, NaN,
                      "a", "a" + "", "ab".slice(0, 1), "", 1n, 2n ** 70n, 2n ** 70n, [o]];
        function eq(a, b) { return [a === b, a !== b]; }
        function keys(o, k) { o[k] = 1; return Object.keys(o).join(); }
        function objs(v) { var r = 0; with0: for (var k in v) r++; return r; }
        function* gen(a) { yield a; }
        function rewrites(a, b) { a = a + 1; b = "x"; return [a, b, arguments.length]; }
        function passes(x, y) { var r = rewrites(x, y); return [r, x, y]; }
        var out = [];
        for (var i = 0; i < values.length; i++)
            for (var j = 0; j < values.length; j++) out.push(eq(values[i], values[j]));
        var ks = [1, "k", s, 1.5, null, undefined, true, { toString() { return "obj"; } }];
        for (var i = 0; i < ks.length; i++) out.push(keys({}, ks[i]));
        out.push(objs("str"), objs([1, 2]), objs(5), [...gen(3)], passes(1, 2), passes({}, []));
        JSON.stringify(out, (k, v) => typeof v === "bigint" ? v.toString() : typeof v === "symbol" ? v.toString() : v);
    "#;
    assert_jit_matches_interpreter("strict_equality", script);
}
