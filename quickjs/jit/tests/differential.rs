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

#[test]
fn differential_to_int32_float_bitwise_and_div_demotion() {
    let script = r#"
        function fmt(v) {
            if (Object.is(v, -0)) return "-0";
            if (Number.isNaN(v)) return "NaN";
            return String(v);
        }
        function bitSuite(a, b) {
            return [
                a & b,
                a | b,
                a ^ b,
                ~a,
                a << b,
                a >> b,
                fmt(a >>> b),
                fmt((a / b) | 0),
                fmt(a / b),
            ];
        }
        function typedFloatOps(x, i) {
            const f = x + 0.25;
            return [
                fmt(f + i),
                fmt(i - f),
                fmt(f * i),
                fmt(f / (i || 1)),
                (f * 1103.5) ^ (f >> 2),
                fmt((f * -3.5) >>> 1),
                ~f,
                f < i,
                f <= i,
                f > i,
                f >= i,
                f === i,
                f !== i,
            ];
        }
        const vals = [
            0, -0, 0.5, -0.5, 0.9, -0.9, -3.9, 1, -1, 31, 32, -32,
            2147483647, 2147483647.9, 2147483648.0, -2147483648.0, -2147483649.7,
            4294967295.9, 4294967296.0, -4294967296.0,
            1.1e12, -1.1e12,
            2 ** 52 + 13, -(2 ** 52 + 13),
            2 ** 63 - 1024, 2 ** 63, 2 ** 63 + 2 ** 31, -(2 ** 63 + 2 ** 30),
            2 ** 83 + 2 ** 31, -(2 ** 83 + 2 ** 31),
            2 ** 84, -(2 ** 84), 2 ** 85, -(2 ** 85),
            Number.MAX_VALUE, -Number.MAX_VALUE, Number.MIN_VALUE,
            Infinity, -Infinity, NaN
        ];
        const shifts = [0, 1, 7, 31, 32, -1, 1.9, 2 ** 64 + 3, NaN, Infinity];
        const out = [];
        for (let r = 0; r < 3; r++) {
            for (const a of vals) {
                for (const b of shifts) {
                    out.push(bitSuite(a, b));
                }
                out.push(typedFloatOps(a, (r * 7) - 3));
            }
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("to_int32_float_bitwise_and_div_demotion", script);
}

#[test]
fn differential_global_var_ic_transitions_and_shadowing() {
    let script = r#"
        globalThis.gProp = "init_0";
        globalThis.gShadow = "from_global_obj";
        let topLex = 100;
        const topConst = { tag: "const_obj" };

        function readGProp() { return gProp; }
        function typeofGProp() { return typeof gProp; }
        function readGShadow() { return gShadow; }
        function readTopLex() { return [topLex, topConst.tag]; }

        const out = [];
        for (let i = 0; i < 5; i++) {
            globalThis.gProp = "val_" + i;
            topLex += i;
            out.push(readGProp(), typeofGProp(), readGShadow(), readTopLex());
        }

        // Adding an unrelated top-level lexical binding via global indirect eval changes
        // `ctx->global_var_obj->shape->prop_count` and must cleanly invalidate & refill IC.
        (0, eval)("let unrelatedLexBinding = 777;");
        for (let i = 0; i < 4; i++) {
            out.push(readGProp(), readGShadow());
        }

        // Redefining `gProp` as an accessor getter must bypass `JIT_CACHE_GLOBAL_OBJ`.
        let getterHits = 0;
        Object.defineProperty(globalThis, "gProp", {
            get() { getterHits++; return "getter_" + getterHits; },
            configurable: true
        });
        for (let i = 0; i < 4; i++) {
            out.push(readGProp(), typeofGProp());
        }

        // Deleting `gProp` makes `typeof gProp === "undefined"` and `readGProp()` throw ReferenceError.
        delete globalThis.gProp;
        for (let i = 0; i < 3; i++) {
            out.push(typeofGProp());
            try {
                out.push(readGProp());
            } catch (e) {
                out.push(e.name);
            }
        }

        // Shadowing `globalThis.gShadow` with a top-level lexical `let` transitions the IC
        // from `JIT_CACHE_GLOBAL_OBJ` to `JIT_CACHE_GLOBAL_VAR`.
        (0, eval)("let gShadow = 'lex_shadow_0';");
        for (let i = 0; i < 4; i++) {
            if (i === 2) (0, eval)("gShadow = { nested: 'lex_obj' };");
            const v = readGShadow();
            out.push(typeof v === "object" ? v.nested : v, globalThis.gShadow);
        }

        // TDZ ReferenceError on uninitialized top-level lexical variable.
        (0, eval)(`
            function readBeforeInit() { return tdzGlobalLex; }
            for (let k = 0; k < 3; k++) {
                try { out.push(readBeforeInit()); } catch (e) { out.push("tdz:" + e.name); }
            }
            let tdzGlobalLex = "now_initialized";
            for (let k = 0; k < 3; k++) {
                out.push(readBeforeInit());
            }
        `);

        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("global_var_ic_transitions_and_shadowing", script);
}

#[test]
fn differential_property_write_ic_dense_array_and_last_ref_receivers() {
    let script = r#"
        const writeSloppy = new Function("o", "v", "o.x = v; return o.x;");
        function writeStrict(o, v) { "use strict"; o.x = v; return o.x; }
        function lastRefProp(i) { return ({ a: { b: "prop_" + i } }).a.b; }
        function lastRefMethod(i) {
            return ({ tag: "m_" + i, f(s) { return this.tag + ":" + s; } }).f("ok");
        }
        function lastRefArr(i) { return ([{ v: "el_" + i }])[0].v; }
        function arrRead(a, idx) { return a[idx]; }
        function arrWrite(a, idx, v) { a[idx] = v; return a[idx]; }
        function arrCallEl(a, idx, arg) { return a[idx](arg); }

        const out = [];
        for (let i = 0; i < 8; i++) {
            const o = { x: i, y: "keep_" + i };
            out.push(writeSloppy(o, { payload: "s_" + i }).payload);
            out.push(writeStrict(o, "strict_" + i));
            out.push(lastRefProp(i), lastRefMethod(i), lastRefArr(i));
        }

        // Transition `x` to `writable: false`: sloppy ignores, strict throws TypeError.
        const ro = { x: "locked", y: 2 };
        Object.defineProperty(ro, "x", { writable: false });
        for (let i = 0; i < 4; i++) {
            out.push(writeSloppy(ro, "attempt_" + i));
            try {
                out.push(writeStrict(ro, "attempt_" + i));
            } catch (e) {
                out.push("ro:" + e.name);
            }
        }

        // Transition `x` to an own or inherited setter.
        const setterLog = [];
        const protoWithSetter = {};
        Object.defineProperty(protoWithSetter, "x", {
            get() { return this._x; },
            set(v) { setterLog.push(v); this._x = "set_" + v; }
        });
        for (let i = 0; i < 4; i++) {
            const sub = Object.create(protoWithSetter);
            out.push(writeStrict(sub, i), sub.x);
        }
        out.push(setterLog);

        // Dense array read/write fast path + fallback transitions (OOB, negative, holes, frozen).
        const dense = [10, 20, 30, 40];
        const fns = [(x) => "fn0:" + x, (x) => "fn1:" + x];
        for (let i = 0; i < 6; i++) {
            out.push(arrRead(dense, i % 4), arrWrite(dense, i % 4, "v" + i));
            out.push(arrCallEl(fns, i & 1, i));
            out.push(arrRead(dense, -1), arrRead(dense, 99));
        }
        // Extending length via `a[a.length] = ...`
        out.push(arrWrite(dense, dense.length, "appended"), dense.length);

        // Sparse hole lookup inheriting from Array.prototype briefly
        const holey = [1, , 3];
        Array.prototype[1] = "proto_hole";
        try {
            for (let i = 0; i < 4; i++) {
                out.push(arrRead(holey, 0), arrRead(holey, 1), arrRead(holey, 2));
            }
        } finally {
            delete Array.prototype[1];
        }

        // Frozen array write throws in strict helper / fails on non-writable element
        const frozen = Object.freeze(["a", "b"]);
        for (let i = 0; i < 3; i++) {
            try {
                (function () { "use strict"; frozen[0] = "mutate"; })();
            } catch (e) {
                out.push("frozen:" + e.name);
            }
            out.push(arrRead(frozen, 0));
        }

        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter(
        "property_write_ic_dense_array_and_last_ref_receivers",
        script,
    );
}

#[test]
fn differential_non_empty_vstack_cleanup_and_in_place_loc_mutations() {
    let script = r#"
        function tailTarget(v) { return "tail:" + v; }

        function switchReturnAndTail(tag, n) {
            switch ("key_" + tag) {
                case "key_ret":
                    return { msg: "hit_" + n };
                case "key_undef":
                    return;
                case "key_tail":
                    return tailTarget("t_" + n);
                default:
                    return "def_" + n;
            }
        }

        function forInEarlyExit(obj, stopKey) {
            for (const k in obj) {
                if (k === stopKey) {
                    switch ("inner_" + k) {
                        case "inner_b":
                            return "stopped_at_" + obj[k];
                        default:
                            return;
                    }
                }
            }
            return "completed";
        }

        // Tests `lower_frame_mode` `IncLoc` and `AddLoc` when `valueOf()` throws inside `try/catch`
        // OR mutates the captured local variable via closure before returning.
        function incLocCatchPreservesOriginal(mode) {
            let x = mode === 0
                ? { tag: "orig_obj", valueOf() { throw new Error("inc_boom"); } }
                : "orig_str";
            try {
                if (mode === 0) {
                    x++;
                } else {
                    x += { toString() { throw new Error("add_boom"); } };
                }
            } catch (e) {
                return [e.message, typeof x === "object" ? x.tag : x];
            }
            return ["no_err", x];
        }

        function incLocClosureMutation(step) {
            let x = {
                valueOf() {
                    x = { leakProbe: "reassigned_" + step };
                    return 10 + step;
                }
            };
            const observe = () => x;
            x++;
            return [x, observe()];
        }

        const out = [];
        for (let i = 0; i < 6; i++) {
            out.push(
                switchReturnAndTail("ret", i),
                switchReturnAndTail("undef", i) === undefined,
                switchReturnAndTail("tail", i),
                switchReturnAndTail("other", i),
                forInEarlyExit({ a: "1", b: "2_" + i, c: "3" }, "b"),
                forInEarlyExit({ a: "1", c: "3" }, "c") === undefined,
                incLocCatchPreservesOriginal(0),
                incLocCatchPreservesOriginal(1),
                incLocClosureMutation(i)
            );
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter(
        "non_empty_vstack_cleanup_and_in_place_loc_mutations",
        script,
    );
}

#[test]
fn differential_self_recursion_tail_calls_and_c_to_jit_callbacks() {
    let script = r#"
        // Self-recursion with optional/default-like missing args, extra args, and mutated args (`PutArg`).
        function recArity(n, acc, extra) {
            if (acc === undefined) acc = 1;
            if (n <= 0) return acc + ":" + (extra === undefined ? "none" : extra);
            n = n - 1; // mutates formal arg (`PutArg`)
            if ((n & 1) === 0) {
                return recArity(n, acc + 2); // fewer args than `arg_count`
            } else {
                return recArity(n, acc + 3, "e" + n, "ignored_extra"); // more args than `arg_count`
            }
        }

        // Deep self-recursion throwing an Error must preserve recursive stack trace frames.
        function recThrow(depth) {
            if (depth <= 0) {
                throw new Error("boom_at_bottom");
            }
            return 1 + recThrow(depth - 1);
        }

        // C-to-JIT direct callback invocations (`Array.prototype.sort`, `map`, `String.prototype.replace`).
        function cmpDesc(a, b) {
            return b - a;
        }
        function cmpThrowing(a, b) {
            if (a === -999 || b === -999) throw new RangeError("bad_elem");
            return a - b;
        }

        const out = [];
        for (let i = 0; i < 6; i++) {
            out.push(recArity(5 + i));
        }

        for (let i = 0; i < 3; i++) {
            try {
                recThrow(6);
            } catch (e) {
                const frames = String(e.stack || "")
                    .split("\n")
                    .filter((line) => line.includes("recThrow")).length;
                out.push(e.message, frames >= 6);
            }
        }

        for (let i = 0; i < 4; i++) {
            const arr = [5, 1.5, -3, 12, 0, 8, 4.25, -0.5];
            arr.sort(cmpDesc);
            const mapped = arr.map(function scale(v, idx) { return v * 2 + idx; });
            const rep = "a1b22c333".replace(/\d+/g, function repl(m) { return "[" + (Number(m) * 3) + "]"; });
            out.push(arr, mapped, rep);
        }

        for (let i = 0; i < 3; i++) {
            try {
                [4, 2, -999, 1].sort(cmpThrowing);
            } catch (e) {
                out.push(e.name + ":" + e.message);
            }
        }

        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("self_recursion_tail_calls_and_c_to_jit_callbacks", script);
}

#[test]
fn jit_mid_recursion_disable_toggle_falls_back_cleanly() {
    use rong::JSFunc;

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

    let disable_midway = JSFunc::new(&ctx, |ctx: rong::quickjs::JSContext, n: i32| {
        if n == 5 {
            jit::set_enabled(&ctx, false);
        }
        Ok::<i32, rong::RongJSError>(n)
    })
    .unwrap();
    ctx.global().set("hostHook", disable_midway).unwrap();

    let sum: i32 = ctx
        .eval(Source::from_bytes(
            r#"
            function recToggle(n) {
                hostHook(n);
                if (n <= 0) return 0;
                return n + recToggle(n - 1);
            }
            // First call compiles & runs in JIT; midway at n == 5 disables JIT so remaining
            // recursive self-calls dynamically branch from `check_en_blk` to `general_blk` -> interpreter!
            const a = recToggle(10);
            const b = recToggle(4);
            a * 100 + b;
            "#,
        ))
        .unwrap();
    assert_eq!(sum, 55 * 100 + 10);
    if jit::is_supported() {
        let stats = jit::stats(&ctx).unwrap();
        assert!(stats.compiled_functions >= 1, "stats={stats:?}");
        assert!(stats.interpreter_fallbacks >= 1, "stats={stats:?}");
    }
}

#[test]
fn differential_hashed_shape_ic_transitions_and_borrowed_receivers() {
    let script = r#"
        function rwProp(o, v) {
            const before = o.x;
            o.x = before + v;
            return o.x;
        }

        function midReassignProp() {
            let a = { x: 10 };
            let b = { x: 20 };
            // Must write into original `a`, not reassigned `b`!
            a.x = (a = b, 99);
            return [a.x, b.x];
        }

        function midReassignArray() {
            let a = [1, 2, 3];
            let b = [4, 5, 6];
            a[(a = b, 1)] = 77;
            return [a[1], b[1]];
        }

        function borrowAcrossThrowingRhs(o, bad) {
            o.x = bad.boom + 1;
            return o.x;
        }

        function pairLoc01(arr, idx) {
            var a = arr;
            var i = idx;
            return a[i] + (i + 1);
        }

        const out = [];
        // 1. Monomorphic hashed shape warm-up -> polymorphic same-slot -> different-slot -> freeze/getter
        const m1 = { x: 1, y: 2 };
        const m2 = { x: 5, z: 9 };
        const m3 = { pad: 0, x: 100 };
        for (let i = 0; i < 6; i++) {
            out.push(rwProp(m1, i));
        }
        for (let i = 0; i < 4; i++) {
            out.push(rwProp(m2, 10), rwProp(m1, 1), rwProp(m3, 2));
        }
        // Convert m1.x to read-only (throws TypeError in strict mode), then getter/setter
        Object.defineProperty(m1, "x", { writable: false });
        try {
            out.push(rwProp(m1, 50));
        } catch (e) {
            out.push(e.name, m1.x);
        }

        let backing = 7;
        const gsObj = {};
        Object.defineProperty(gsObj, "x", {
            get() { return backing * 2; },
            set(v) { backing = v + 1; },
            configurable: true,
        });
        out.push(rwProp(gsObj, 3), backing);

        // Unhashed dictionary object (>70 properties + delete)
        const dict = {};
        for (let k = 0; k < 80; k++) dict["p" + k] = k;
        dict.x = 300;
        delete dict.p10;
        for (let i = 0; i < 4; i++) {
            out.push(rwProp(dict, 5));
        }

        // 2. Borrowed receiver mid-expression reassignment & throwing RHS unwinding
        for (let i = 0; i < 4; i++) {
            out.push(midReassignProp(), midReassignArray(), pairLoc01([10, 20, 30], i % 3));
        }
        const surv = { x: 42, payload: { nested: "alive" } };
        const thrower = { get boom() { throw new Error("rhs-boom"); } };
        for (let i = 0; i < 4; i++) {
            try {
                borrowAcrossThrowingRhs(surv, thrower);
            } catch (e) {
                out.push(e.message, surv.x, surv.payload.nested);
            }
        }

        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("hashed_shape_ic_transitions_and_borrowed_receivers", script);
}

#[test]
fn differential_typed_array_inline_read_write_and_edge_cases() {
    let script = r#"
        function stepTyped(i8, u8, u8c, i32, f64, idx, vi, vf) {
            i8[idx] = vi;
            u8[idx] = vi;
            u8c[idx] = vi;
            i32[idx] = vi;
            f64[idx] = vf;
            return [
                i8[idx],
                u8[idx],
                u8c[idx],
                i32[idx],
                Object.is(f64[idx], -0) ? "-0" : (Number.isNaN(f64[idx]) ? "NaN" : f64[idx]),
            ];
        }

        const i8 = new Int8Array(4);
        const u8 = new Uint8Array(4);
        const u8c = new Uint8ClampedArray(4);
        const i32 = new Int32Array(4);
        const f64 = new Float64Array(4);

        const inputs = [
            [0, -1, -0.0],
            [1, -128, NaN],
            [2, 300, 42],
            [3, -2147483648, 3.141592653589793],
            [0, 2147483647, -1e100],
            // Out-of-bounds & negative indices
            [4, 99, 1.5],
            [-1, 77, 2.5],
        ];
        const out = [];
        for (let r = 0; r < 3; r++) {
            for (const [idx, vi, vf] of inputs) {
                out.push(stepTyped(i8, u8, u8c, i32, f64, idx, vi, vf));
            }
        }

        // Detached ArrayBuffer via transfer() if supported
        if (typeof ArrayBuffer.prototype.transfer === "function") {
            const ab = new ArrayBuffer(16);
            const view = new Int32Array(ab);
            view[0] = 1234;
            const readView = (a, k) => a[k];
            const writeView = (a, k, v) => { a[k] = v; return a[k]; };
            out.push(readView(view, 0), writeView(view, 1, 5678));
            ab.transfer();
            out.push(readView(view, 0), writeView(view, 1, 9999), view.length);
        }

        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("typed_array_inline_read_write_and_edge_cases", script);
}

#[test]
fn differential_array_elements_with_a_loop_counter_index() {
    // `i++` types the index as "int or float", which used to send every element access of a
    // counted loop to the C helper; it now takes the inline path and must leave it correctly
    // when the counter stops being an in-range int.
    let script = r#"
        function sum(a) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; return s; }
        function fill(a, n) { for (let i = 0; i < n; i++) a[i] = i * 2; return a.length; }
        function grow(a, to) { for (let i = a.length; i < to; i++) a[i] = i; return a.length; }
        function halves(a) {
            let s = "";
            for (let i = 0; i < 3; i += 0.5) s += String(a[i]) + ",";
            return s;
        }
        function down(a) {
            let s = "";
            for (let i = 2; i > -3; i--) s += String(a[i]) + ",";
            return s;
        }
        function holes() {
            const a = [1, , 3];
            let s = "";
            for (let i = 0; i < 5; i++) s += String(a[i]) + ",";
            return s;
        }
        function writeHalves(a) {
            for (let i = 0; i < 2; i += 0.5) a[i] = i;
            return Object.keys(a).join() + "|" + a.length;
        }
        function pastInt32(a) {
            const seen = [];
            let i = 2147483646;
            for (let k = 0; k < 3; k++) { seen.push(String(a[i])); a[i] = k; i++; }
            return seen.join() + "|" + a.length + "|" + Object.keys(a).slice(-3).join();
        }
        function typed(t) {
            let s = 0;
            for (let i = -1; i < t.length + 2; i++) {
                const v = t[i];
                s += v === undefined ? 1000 : v;
                t[i] = i * 3;
            }
            for (let i = 0; i < 2; i += 0.25) t[i] = 7;
            return s + "|" + Array.from(t).join();
        }
        function chars(str) { let s = ""; for (let i = 0; i < str.length + 1; i++) s += str[i] + "."; return s; }
        function keyed(o) { let s = 0; for (let i = 0; i < 4; i++) { o[i] = (o[i] || 0) + i; s += o[i]; } return s; }
        function nested(rows) {
            let s = 0;
            for (let r = 0; r < rows.length; r++) for (let c = 0; c < rows[r].length; c++) s += rows[r][c] * (c + 1);
            return s;
        }

        const out = [];
        for (let round = 0; round < 3; round++) {
            const a = [5, 6, 7, 8];
            out.push(sum(a), fill(a, 6), sum(a), grow(a, 9), a.join(), halves(a), down(a), holes());
            out.push(writeHalves([9, 9]), pastInt32([1, 2]));
            out.push(typed(new Int32Array(3)), typed(new Float64Array(2)), typed(new Uint8Array(3)));
            out.push(chars("héy"), keyed({ 1: 10 }), keyed([1, 2]), nested([[1, 2], [3], [], [4, 5, 6]]));
            out.push(sum([1.5, 2.5, "x"]), sum({ length: 2, 0: 4, 1: 5 }));
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("array_elements_with_a_loop_counter_index", script);
}

#[test]
fn differential_calls_from_c_enter_compiled_code() {
    // Builtins and accessors call back through JS_Call, which enters a compiled callee
    // directly. Every callback below is compiled on its first call and entered that way after.
    let script = r#"
        "use strict";
        function twice(x, i) { return x * 2 + i; }
        function byValue(a, b) { return a < b ? -1 : a > b ? 1 : 0; }
        function add(acc, x) { return acc + x; }
        function argCount() { return arguments.length; }
        function third(a, b, c) { return c === undefined ? "none" : c; }
        function self() { return this === undefined ? "undefined" : typeof this; }
        const out = [];
        const data = [5, 3, 9, 1, 7, 2];
        for (let round = 0; round < 3; round++) {
            out.push(data.map(twice).join(), data.slice().sort(byValue).join(), data.reduce(add, round));
            out.push(data.filter((x) => x > 2 + round).length, data.find((x) => x > 6), data.every((x) => x > 0));
            let seen = 0;
            data.forEach((x) => { seen += x; });
            out.push(seen, Array.from({ length: 3 }, (_, i) => i * round).join());
            out.push("a-b-c".replace(/[a-c]/g, (m) => m.toUpperCase() + round));
            out.push(JSON.stringify({ a: 1, b: [2, 3] }, (k, v) => (typeof v === "number" ? v + round : v)));
            out.push(JSON.parse("[1,2,{\"c\":3}]", (k, v) => (typeof v === "number" ? v * 2 : v))[2].c);
            const m = new Map([[1, 2], [3, 4]]);
            let ms = 0;
            m.forEach((v, k) => { ms += v * k; });
            out.push(ms, [...new Set(data)].length);
            // Fewer and more arguments than parameters, and `this` as given.
            out.push(argCount.call(null), argCount.apply(null, [1, 2, 3]), Reflect.apply(third, null, [1]));
            out.push(Reflect.apply(third, null, [1, 2, 3, 4]), self.call(undefined), self.call(5), self.bind("s")());
        }
        // Accessors, conversion hooks and proxy traps are called from C too.
        const box = {
            n: 1,
            get twice() { return this.n * 2; },
            set twice(v) { this.n = v / 2; },
            valueOf() { return this.n + 100; },
            toString() { return "box" + this.n; },
            toJSON() { return { n: this.n }; },
        };
        const proxy = new Proxy({ v: 1 }, {
            get(t, k) { return k === "v" ? t.v + 1 : undefined; },
            set(t, k, v) { t[k] = v * 2; return true; },
            has(t, k) { return k === "v"; },
        });
        for (let round = 0; round < 3; round++) {
            box.twice = 10 + round;
            proxy.v = round;
            out.push(box.twice, box + 1, `${box}`, JSON.stringify(box), proxy.v, "v" in proxy, "w" in proxy);
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("calls_from_c_enter_compiled_code", script);
}

#[test]
fn differential_calls_from_c_that_throw_or_reenter() {
    let script = r#"
        function failAt(n) {
            let calls = 0;
            return function (x) {
                if (++calls === n) throw new RangeError("call " + calls + " of " + x);
                return x + 1;
            };
        }
        function thrower(x) { if (x === 3) throw { plain: x }; return x; }
        function compareOrThrow(a, b) { if (a === 4 || b === 4) throw new TypeError("no fours"); return a - b; }
        function describe(run) {
            try { return "ok:" + JSON.stringify(run()); }
            catch (e) { return "threw:" + (e instanceof Error ? e.name + ":" + e.message : JSON.stringify(e)); }
        }
        // A callback that runs the same builtin again, and one that calls itself through C.
        function nest(depth) { return depth === 0 ? [0] : [depth].map((d) => nest(d - 1).length + d); }
        function sortInside(a, b) { return [b, a].sort((x, y) => x - y)[0] === a ? -1 : 1; }
        function viaCall(n) { return n === 0 ? 0 : 1 + viaCall.call(null, n - 1); }
        function overflow(n) { return 1 + overflow.call(null, n + 1); }
        function cleanup(log) {
            return [1, 2, 3].map((x) => {
                try { if (x === 2) throw new Error("two"); return x; }
                finally { log.push("f" + x); }
            });
        }
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(describe(() => [1, 2, 3, 4].map(failAt(3 + (round % 2)))));
            out.push(describe(() => [1, 2, 3].forEach(thrower)), describe(() => [1, 2].forEach(thrower)));
            out.push(describe(() => [5, 4, 3, 2, 1].sort(compareOrThrow)), describe(() => [3, 2, 1].sort(compareOrThrow)));
            out.push(describe(() => [1, 2, 3].reduce((acc, x) => { if (x === 3) throw "str"; return acc + x; })));
            out.push(describe(() => nest(6)), describe(() => [3, 1, 2].sort(sortInside)), describe(() => viaCall(200)));
            const log = [];
            out.push(describe(() => cleanup(log)), log.join());
            let kind = "none";
            try { overflow(0); } catch (e) { kind = e instanceof RangeError ? "RangeError" : String(e); }
            out.push(kind);
            // The runtime is usable after the overflow unwound through C and compiled frames.
            out.push(describe(() => [1, 2, 3].map((x) => x * round)));
            const getter = { get bad() { throw new Error("getter " + round); }, get good() { return round; } };
            out.push(describe(() => getter.bad), describe(() => getter.good));
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("calls_from_c_that_throw_or_reenter", script);
}

#[test]
fn differential_frame_mode_property_element_and_global_reads() {
    // `try` keeps every function here in frame mode, where a read or a write is one helper
    // call on the operand slots.
    let script = r#"
        var gCount = 0;
        let lexical = 10;
        function Box(v) { this.v = v; }
        Box.prototype.twice = function () { return this.v * 2; };
        Object.defineProperty(Box.prototype, "boom", { get() { throw new RangeError("boom " + this.v); } });
        Object.defineProperty(Box.prototype, "locked", {
            get() { return 1; },
            set(x) { throw new TypeError("locked " + x); },
        });
        function show(e) { return e instanceof Error ? e.name + ":" + e.message : "plain:" + JSON.stringify(e); }
        function read(o, k) {
            try { gCount++; return [o.v, o.length, o[k], lexical, typeof missingGlobal].join("|"); }
            catch (e) { return show(e); }
        }
        function write(o, k, x) {
            try { o.v = x; o[k] = x; o.locked = x; return "ok"; }
            catch (e) { return show(e) + ":" + JSON.stringify(o); }
        }
        function method(o) { try { return o.twice() + o.boom; } catch (e) { return show(e); } }
        function keep(o) { try { return o.v + ":" + o.v.length + ":" + o.twice; } catch (e) { return show(e); } }
        function undefinedGlobal() { try { return notDefinedAnywhere + 1; } catch (e) { return show(e); } }
        function tdz() { try { return laterLexical; } catch (e) { return e.name; } }
        function deleted() { try { return goesAway; } catch (e) { return e.name; } }
        function accessor() { try { return viaGetter; } catch (e) { return show(e); } }
        function captured(n) {
            const acc = [];
            const push = (x) => { acc.push(x + n); return acc.length; };
            try { for (let i = 0; i < 3; i++) push(i); const o = { acc, n }; return o.acc.length + o.n + acc[1]; }
            catch (e) { return show(e); }
        }
        function frozenWrite(o) { "use strict"; try { o.v = 1; return "wrote"; } catch (e) { return e.name; } }
        globalThis.goesAway = "here";
        let getterCalls = 0;
        Object.defineProperty(globalThis, "viaGetter", {
            configurable: true,
            get() { if (++getterCalls % 3 === 0) throw new EvalError("getter " + getterCalls); return getterCalls; },
        });
        const proxy = new Proxy({ v: "p" }, {
            get(t, k) { if (k === "length") throw { thrown: "proxy" }; return t[k]; },
            set(t, k, x) { if (x === 2) throw new SyntaxError("proxy set"); t[k] = x; return true; },
        });
        const receivers = [
            new Box(1), new Box("s"), [7, 8, 9], "text", 5, null, undefined, { v: 3, k: 4 },
            Object.create(new Box(6)), proxy, new Uint8Array([1, 2]), Object.freeze({ v: 0 }),
        ];
        const out = [];
        for (let round = 0; round < 4; round++) {
            for (const o of receivers) {
                out.push(read(o, round % 2 ? "v" : 1), method(o), keep(o));
                out.push(write(o, round % 2 ? "k" : 0, round), frozenWrite(o));
            }
            out.push(undefinedGlobal(), tdz(), deleted(), accessor(), captured(round), gCount);
            if (round === 1) delete globalThis.goesAway;
            if (round === 2) globalThis.goesAway = "back";
        }
        let laterLexical = 5;
        out.push(tdz());
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("frame_mode_property_element_and_global_reads", script);
}

#[test]
fn differential_calls_to_the_function_itself_and_to_its_namesakes() {
    // A call gets the inline path to the compiled entry only where the callee is read by the
    // function's own name; these are the ways that name can be, and can fail to be, the
    // function.
    let script = r#"
        function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
        const fact = function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); };
        function outer(k) { function inner(n) { return n === 0 ? k : 2 + inner(n - 1); } return inner(20); }
        // The name is a local holding something else, an argument, or an alias.
        function shadow(n) { var shadow = function (x) { return x * 3; }; return shadow(n); }
        function param(f, n) { return n === 0 ? 0 : 1 + f(f, n - 1); }
        function alias(n) { var again = alias; return n === 0 ? 0 : 1 + again(n - 1); }
        // The same name as a global function, which is what the call reaches.
        const namesake = { fib(n) { return n < 2 ? 100 : fib(n - 1) + 1; } };
        function rebound(n) { return n === 0 ? "base" : rebound(n - 1); }
        function nest(n) { return n <= 0 ? 0 : nest(nest(n - 2) - 1) + 1; }
        function branchy(n) { return n === 0 ? 0 : branchy(n > 5 ? n - 2 : n - 1) + 1; }
        function throwsDeep(n) { if (n === 0) throw new Error("bottom"); return 1 + throwsDeep(n - 1); }
        function catchSelf(n) {
            try { return n === 0 ? (() => { throw new RangeError("r"); })() : catchSelf(n - 1) + 1; }
            catch (e) { return n; }
            finally { cleanups++; }
        }
        function overflow(n) { return overflow(n + 1) + 1; }
        function overflowInTry(n) { try { return overflowInTry(n + 1) + 1; } finally { cleanups++; } }
        function tail(n, acc) { "use strict"; return n === 0 ? acc : tail(n - 1, acc + n); }
        function even(n) { return n === 0 ? true : odd(n - 1); }
        function odd(n) { return n === 0 ? false : even(n - 1); }
        function sloppyThis(n) { return n === 0 ? typeof this : sloppyThis(n - 1); }
        function strictThis(n) { "use strict"; return n === 0 ? typeof this : strictThis(n - 1); }
        function more(n) { return n === 0 ? arguments.length : more(n - 1, 1, 2); }
        function fewer(a, b, c) { return a === 0 ? String(b) + String(c) : fewer(a - 1); }
        function capture(n) { const here = n; return n === 0 ? [() => here] : [() => here].concat(capture(n - 1)); }
        function viaObjects(n) { return n === 0 ? [] : [{ n }].concat(viaObjects(n - 1)); }
        let cleanups = 0;
        function describe(run) {
            try { return "ok:" + JSON.stringify(run()); }
            catch (e) { return "threw:" + (e instanceof Error ? e.name + ":" + e.message.slice(0, 12) : String(e)); }
        }
        const out = [];
        for (let round = 0; round < 4; round++) {
            out.push(fib(15), fact(10), outer(round), shadow(round), param(param, 10), alias(12));
            out.push(namesake.fib(8), namesake.fib(1), nest(9), branchy(20));
            out.push(describe(() => throwsDeep(30)), catchSelf(10), cleanups);
            let kind = "none";
            try { overflow(0); } catch (e) { kind = e instanceof RangeError ? "RangeError" : String(e); }
            out.push(kind);
            kind = "none";
            try { overflowInTry(0); } catch (e) { kind = e instanceof RangeError ? "RangeError" : String(e); }
            out.push(kind, cleanups > 0);
            cleanups = 0;
            // Shallow on purpose: the interpreter run is the reference, and an unoptimized build
            // of it recurses only about 100 deep before the stack limit.
            out.push(tail(40, 0), even(41), sloppyThis(3), strictThis(3), more(3), fewer(2, "b", "c"));
            out.push(capture(5).map((f) => f()).join(), viaObjects(4).length, rebound(5));
            if (round === 1) {
                // The running function is no longer what its name reads.
                const original = rebound;
                rebound = (n) => "replaced:" + n;
                out.push(original(3), original(0), rebound(2));
                rebound = original;
            }
            if (round === 2) {
                const original = fib;
                fib = (n) => -n;
                out.push(original(10), namesake.fib(5));
                fib = original;
            }
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("calls_to_the_function_itself_and_to_its_namesakes", script);
}

#[test]
fn differential_code_outside_loops_matches_code_inside_them() {
    // Outside a loop an operator, a truth test, a property read and a global read are the small
    // sequence that calls a helper; inside one they are the inline fast paths. The same
    // operation is run both ways, in frame mode (`try`) and in SSA mode, over every kind of
    // operand, and the answers are also compared with each other.
    let script = r#"
        function show(x) {
            if (Object.is(x, -0)) return "-0";
            if (typeof x === "object" && x !== null) return "object:" + JSON.stringify(x);
            return typeof x + ":" + String(x);
        }
        const OPS = ["+", "-", "*", "/", "%", "**", "<<", ">>", ">>>", "&", "|", "^", "<", "<=", ">", ">=",
            "==", "!=", "===", "!==", "in", "instanceof", "&&", "||", "??"];
        const caught = " } catch (e) { return 'threw:' + e.name; }";
        const framed = OPS.map((op) => new Function("a", "b", "try { return a " + op + " b;" + caught));
        const framedLoop = OPS.map((op) => new Function("a", "b",
            "let r; try { for (let i = 0; i < 2; i++) r = a " + op + " b; return r;" + caught));
        const plain = OPS.map((op) => new Function("a", "b", "return a " + op + " b;"));
        const plainLoop = OPS.map((op) => new Function("a", "b",
            "let r; for (let i = 0; i < 2; i++) r = a " + op + " b; return r;"));
        const truthy = new Function("x", "try { if (x) return 'T'; return !x ? 'F' : '?';" + caught);
        const truthyLoop = new Function("x",
            "let r = ''; try { for (let i = 0; i < 2; i++) { if (x) r += 'T'; else r += 'F'; } return r[0];" + caught);
        const calls = [];
        const values = [
            0, -0, 1, -1, 7, 2147483647, -2147483648, 0.5, -2.5, 1e21, NaN, Infinity, "", "7", "abc",
            null, undefined, true, false, {}, [], [3], 10n, Symbol.iterator, Array,
            { valueOf() { calls.push("v"); return 4; } },
            { valueOf() { throw new URIError("no value"); } },
        ];
        function run(f, a, b) {
            try { const r = f(a, b); return typeof r === "string" && r.startsWith("threw:") ? r : show(r); }
            catch (e) { return "threw:" + e.name; }
        }
        const out = [];
        let disagreements = 0;
        for (let round = 0; round < 2; round++) {
            for (const a of values) {
                const t = [truthy(a), truthyLoop(a)];
                if (t[0] !== t[1]) disagreements++;
                out.push(t[0]);
                for (const b of values) {
                    for (let i = 0; i < OPS.length; i++) {
                        const r = [run(framed[i], a, b), run(framedLoop[i], a, b), run(plain[i], a, b), run(plainLoop[i], a, b)];
                        if (r[0] !== r[1] || r[0] !== r[2] || r[2] !== r[3]) disagreements++;
                        out.push(r[0]);
                    }
                }
            }
        }

        // Global and property reads in straight-line SSA code, and in a loop.
        var gVar = 1;
        let gLet = 2;
        const gConst = 3;
        let budget = 0, refills = 0;
        const refill = () => { budget = 3; refills++; return false; };
        function checkpointed(x) { if (--budget < 0 && refill()) throw new Error("abort"); return x + budget; }
        function globals() { return [typeof neverDeclared, gVar, gLet, gConst, globalThis.gVar, Math.PI > 3].join(); }
        function globalsLoop() { let s; for (let i = 0; i < 2; i++) s = [typeof neverDeclared, gVar, gLet, gConst, globalThis.gVar, Math.PI > 3].join(); return s; }
        function missing() { return neverDeclared; }
        function early() { return declaredLater; }
        function fields(o) { return o.a + ":" + o.b + ":" + o.length; }
        function fieldsLoop(o) { let s = ""; for (let i = 0; i < 2; i++) s = o.a + ":" + o.b + ":" + o.length; return s; }
        const base = { a: "proto-a", get b() { if (this.fail) throw new RangeError("getter b"); return "proto-b"; } };
        const objects = [
            { a: 1, b: 2 }, { b: 2, a: 1, length: 9 }, Object.create(base), Object.assign(Object.create(base), { fail: true }),
            [1, 2, 3], "str", 42, null, undefined, new Proxy({}, { get(t, k) { return "px-" + String(k); } }), function named(x, y) {},
        ];
        const changing = { a: 1, b: 2 };
        for (let round = 0; round < 4; round++) {
            out.push(globals(), globalsLoop(), run(missing), run(early), checkpointed(round), refills);
            if (globals() !== globalsLoop()) disagreements++;
            for (const o of objects) {
                const r = [run(fields, o), run(fieldsLoop, o)];
                if (r[0] !== r[1]) disagreements++;
                out.push(r[0]);
            }
            out.push(run(fields, changing), run(fieldsLoop, changing));
            if (round === 0) delete changing.a;
            if (round === 1) changing.a = "again";
            if (round === 2) Object.defineProperty(changing, "b", { get() { return "now a getter"; } });
            gVar += 10; gLet += 10;
            if (round === 1) Object.defineProperty(globalThis, "gVar", { value: "redefined", writable: true });
        }
        let declaredLater = "late";
        out.push(run(early), calls.length, "disagreements:" + disagreements);
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("code_outside_loops_matches_code_inside_them", script);
    let (out, _) = eval_with_jit(script, true);
    assert!(
        out.ends_with("\"disagreements:0\"]"),
        "the two forms of an operation disagree: {}",
        &out[out.len().saturating_sub(80)..]
    );
}

#[test]
fn differential_frame_mode_loops_on_ints_and_floats() {
    // `try` keeps these loops in frame mode, where an operator works on its slots in place:
    // ints inline (a product too, unless it is zero or leaves the int range), two numbers as
    // floats, and the rest through the helper.
    let script = r#"
        function show(x) { return Object.is(x, -0) ? "-0" : typeof x + ":" + String(x); }
        function products(a, b, n) {
            const out = [];
            try { for (let i = 0; i < n; i++) { out.push(show(a * b)); a = a * 3; b = b - 1; } }
            catch (e) { return e.name; }
            return out.join();
        }
        function mixed(n, step) {
            let x = 0, s = 1;
            try {
                for (let i = 0; i < n; i++) {
                    x = x + step; s = s * 1.5 - i;
                    if (x > s) s = s + x;
                    if (!(s >= x)) x = x - 0.25;
                }
            } catch (e) { return e.name; }
            return show(x) + "|" + show(s);
        }
        function overflow(n) {
            let a = 2147483600, b = -2147483600, m = 46340;
            try { for (let i = 0; i < n; i++) { a = a + 7; b = b - 7; m = m * 2; } }
            catch (e) { return e.name; }
            return [a, b, m].map(show).join();
        }
        function unordered(n) {
            let c = 0, v = 0.5;
            try {
                for (let i = 0; i < n; i++) {
                    if (v < i) c += 1;
                    if (v >= i) c += 10;
                    if (v > i) c += 100;
                    if (v <= i) c += 1000;
                    if (i === 5) v = NaN;
                    if (i === 8) v = Infinity;
                    if (i === 11) v = -Infinity;
                }
            } catch (e) { return e.name; }
            return c;
        }
        function strings(n) {
            let s = "", k = 0;
            try { for (let i = 0; i < n; i++) { s = s + i; k = k + (s < "5") + (s * 1 > 100); } }
            catch (e) { return e.name; }
            return s + ":" + k;
        }
        function throws(n) {
            let x = 1;
            const bad = { valueOf() { throw new RangeError("bad " + x); } };
            try { for (let i = 0; i < n; i++) { x = x * 2; if (i === 6) x = x + bad; } }
            catch (e) { return e.message; }
            return x;
        }
        function truths(list) {
            let t = 0;
            try { for (let i = 0; i < list.length; i++) { if (list[i]) t += 1 << i; while (list[i] && t < 0) t = 0; } }
            catch (e) { return e.name; }
            return t;
        }
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(products(-1, 0, 4), products(0, -3, 3), products(65536, 65536, 3), products(1.5, 2, 3));
            out.push(products(-0, 5, 2), products("3", 4, 2), products(46341, 46341, 2), products(10n, 2n, 2));
            out.push(mixed(40, 1), mixed(40, 0.1), mixed(5, 2147483647), overflow(10), unordered(14));
            out.push(strings(12), throws(10));
            out.push(truths([0, 1, -0, 0.5, NaN, "", "a", null, undefined, {}, [], true, false, 10n, 0n]));
        }
        JSON.stringify(out);
    "#;
    assert_jit_matches_interpreter("frame_mode_loops_on_ints_and_floats", script);
}
