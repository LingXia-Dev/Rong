//! Opcode coverage: every QuickJS opcode is either compiled by the JIT in this corpus, or listed in
//! `INTERPRETED` with the reason it stays in the interpreter. A new opcode, or one the JIT claims
//! but no test compiles, fails here instead of slipping through.
//!
//! Each corpus program also runs on the interpreter, and the two outputs must match.

use rong::quickjs::jit::{self, JitConfig};
use rong::{JSEngine, Source};

/// Opcodes that stay in the interpreter by design. A function holding one is not compiled.
const INTERPRETED: &[(&str, &str)] = &[
    ("invalid", NEVER_EMITTED),
    ("nip1", NEVER_EMITTED),
    ("nop", "erased code, removed before the bytecode is final"),
    ("return_async", SUSPENDS),
    ("initial_yield", SUSPENDS),
    ("yield", SUSPENDS),
    ("yield_star", SUSPENDS),
    ("async_yield_star", SUSPENDS),
    ("await", SUSPENDS),
    ("for_await_of_start", SUSPENDS),
    ("iterator_get_value_done", SUSPENDS),
    ("iterator_next", SUSPENDS),
    ("iterator_call", SUSPENDS),
    ("check_object", SUSPENDS),
    ("eval", DIRECT_EVAL),
    ("apply_eval", DIRECT_EVAL),
    ("with_get_var", WITH_SCOPE),
    ("with_put_var", WITH_SCOPE),
    ("with_delete_var", WITH_SCOPE),
    ("with_make_ref", WITH_SCOPE),
    ("with_get_ref", WITH_SCOPE),
    ("with_get_ref_undef", WITH_SCOPE),
    ("get_ref_value", WITH_SCOPE),
    ("put_ref_value", WITH_SCOPE),
    ("make_loc_ref", WITH_SCOPE),
    ("make_arg_ref", WITH_SCOPE),
    ("make_var_ref_ref", WITH_SCOPE),
    ("make_var_ref", WITH_SCOPE),
    ("using_dispose_init", USING),
    ("using_dispose", USING),
    ("using_dispose_async", USING),
    ("using_dispose_merge", USING),
    ("using_dispose_end", USING),
    ("using_check", USING),
];

const NEVER_EMITTED: &str = "never emitted: only the bytecode optimizer names it";
const SUSPENDS: &str = "only in generators and async functions, whose frames suspend and resume";
const DIRECT_EVAL: &str =
    "direct eval reads and defines the caller's variables by scope at run time";
const WITH_SCOPE: &str = "only for names resolved through a with scope, looked up at run time";
const USING: &str = "using declarations: disposal at scope exit keeps its own stack of resources";

const CORPUS: &[(&str, &str)] = &[
    (
        "arithmetic, bitwise, comparison and constants",
        r#"
        function arith(a, b) {
            var r = [a + b, a - b, a * b, a / b, a % b, a ** 2, -a, +b, ~a, a & b, a | b, a ^ b,
                     a << 2, a >> 1, a >>> 1, a < b, a <= b, a > b, a >= b, a == b, a != b,
                     a === b, a !== b, !a, 0, 1, 2, 3, 4, 5, 6, 7, -1, 100, 30000, 3000000, 1.5,
                     true, false, null, undefined];
            var x = a; x++; x--; ++x; --x; x += b; x -= b; x *= 2;
            r.push(x);
            return r;
        }
        function big(a, b) { return [a + b, a - b, a * b, a / b, a % b, -a, a & b, a | b, a ^ b, a << 2n, a >> 1n, a < b, 1n]; }
        var out = [];
        for (var i = -2; i < 3; i++) out.push(arith(i, 7), arith(i + 0.5, "s"), big(2n ** 70n + BigInt(i), 3n));
        JSON.stringify(out, (k, v) => typeof v === "bigint" ? v.toString() : v);
        "#,
    ),
    (
        "locals, arguments, branches and loops",
        r#"
        function locals(a, b, c, d, e) {
            var l0 = a, l1 = b, l2 = c, l3 = d, l4 = e, total = 0;
            for (var i = 0; i < 4; i++) {
                if (i & 1) total += l0; else total -= l1;
                while (l2 > 0) { l2--; if (l2 === 2) continue; total += l3; }
                do { l4++; } while (l4 < 3);
                switch (i) { case 0: total += 1; break; case 1: total += 2; break; default: total += 3; }
            }
            let t = total; const k = 5;
            a = b; b = c; c = d; d = e;
            return [t + k, l4, a, b, c, d, arguments.length];
        }
        var out = [];
        for (var i = 0; i < 5; i++) out.push(locals(i, i + 1, i + 2, i + 3, i + 4));
        JSON.stringify(out);
        "#,
    ),
    (
        "calls, methods, this and globals",
        r#"
        var counter = 0;
        function inc() { counter++; return counter; }
        function add(a, b) { return a + b; }
        function three(a, b, c) { return a + b + c; }
        function callAll(o) {
            return [inc(), add(1, 2), three(1, 2, 3), o.m(4), o.n(), Math.max(1, 9, 3), add.call(o, 2, 3)];
        }
        function tail(n) { return n <= 0 ? 0 : add(n, 1); }
        var obj = { k: 2, m: function (v) { return this.k * v; }, n: function () { return this.k; } };
        var out = [];
        for (var i = 0; i < 4; i++) out.push(callAll(obj), tail(i));
        JSON.stringify(out);
        "#,
    ),
    (
        "objects, arrays, literals and properties",
        r#"
        function build(i, k) {
            var o = { a: i, b: "s" + i, c: [i, i + 1], d: {} };
            o[k] = i; o.e = o.a + 1;
            var a = [1, 2, , 4, ...o.c];
            a[0] = a.length;
            return [o.a, o[k], "a" in o, k in o, typeof o, typeof i, typeof undefined, typeof add, a, a.length, o.c[1]];
        }
        function add(a, b) { return a + b; }
        var out = [];
        for (var i = 0; i < 4; i++) out.push(build(i, "k" + i));
        JSON.stringify(out);
        "#,
    ),
    (
        "compound and kept-value assignments",
        r#"
        function compound(o, a, i, v) {
            a[i] += v; o.x -= v; o.y = a[i] = o.z = v;
            var p = o.n++, q = a[i]++, r = (o.w = v), s = (a[1] = v);
            ({ p: o.a, q: a[0] } = { p: v, q: v * 2 });
            return [a[i], o.x, o.y, p, q, r, s, o.a, a[0]];
        }
        var out = [];
        for (var i = 0; i < 4; i++) out.push(compound({ x: 1, n: i, y: 0, z: 0 }, [i, i, i], 2, i + 1));
        JSON.stringify(out);
        "#,
    ),
    (
        "throwing and failing operations",
        r#"
        function check(v) { if (v < 0) throw "negative " + v; return v; }
        function has(k, o) { return k in o; }
        function key(o, k, v) { o[k] = v; return o; }
        var out = [];
        var bad = { toString: function () { throw "no key"; } };
        for (var i = -1; i < 2; i++) {
            try { out.push(check(i)); } catch (e) { out.push(e); }
            try { out.push(has("a", i)); } catch (e) { out.push(e.name); }
            try { key({}, bad, i); } catch (e) { out.push(e); }
        }
        JSON.stringify(out);
        "#,
    ),
    (
        "regexp, bigint, delete, instanceof and typeof tests",
        r#"
        var gone = 1;
        function misc(o, v) {
            var r = [/a+b/g.test("xaab"), 5n * 3n, delete o.x, "x" in o, v instanceof Array,
                     typeof v === "undefined", typeof v === "function", typeof misc === "function"];
            return r;
        }
        // Scripts here are strict; a Function body is sloppy, where `delete name` is allowed.
        var sloppyDelete = new Function("return delete gone;");
        var out = [];
        for (var i = 0; i < 3; i++) out.push(misc({ x: 1, y: 2 }, i ? [i] : undefined), misc({}, misc));
        out.push(sloppyDelete(), typeof gone);
        JSON.stringify(out, (k, v) => typeof v === "bigint" ? v.toString() : v);
        "#,
    ),
    (
        "object literal methods, accessors, computed keys, prototypes, super and spread",
        r#"
        var base = { greet() { return "base"; } };
        function literal(k, extra) {
            var o = {
                __proto__: base,
                m() { return 1; },
                get g() { return this.m() + 1; },
                set s(v) { this.v = v; },
                [k]() { return k; },
                ["c" + k]: 3,
                greet() { return "child+" + super.greet(); },
                ...extra,
            };
            o.s = 5;
            var { m, ...rest } = o;
            var nameless = function () {};
            var named = { [k]: function () {} };
            return [o.g, o[k](), o["c" + k], o.greet(), o.v, Object.keys(rest).length,
                    typeof m, nameless.name, named[k].name, Object.getPrototypeOf(o) === base,
                    Object.getPrototypeOf({ __proto__: null })];
        }
        var out = [];
        for (var i = 0; i < 3; i++) out.push(literal("k" + i, { e: i }));
        JSON.stringify(out);
        "#,
    ),
    (
        "classes, private members, new, spread calls and function objects",
        r#"
        "use strict";
        function classes(v) {
            class Point {
                #x; static count = 0;
                constructor(x) { this.#x = x; Point.count++; }
                get x() { return this.#x; }
                #secret() { return this.#x * 2; }
                twice() { return this.#secret(); }
                static has(o) { return #x in o; }
            }
            class Point3 extends Point { z() { return super.twice() + 1; } }
            var p = new Point3(v);
            return [p.x, p.twice(), p.z(), Point.has(p), Point.has({}), Point.count, p instanceof Point];
        }
        function spreadCall(...args) { return Math.max(...args, 0) + args.length; }
        function argsObj() { return arguments.length + arguments[0]; }
        function target() { return new.target === undefined; }
        var selfName = function self(n) { return n ? self(n - 1) + 1 : 0; };
        var out = [];
        for (var i = 0; i < 3; i++) {
            out.push(classes(i), spreadCall(i, 2, 3), argsObj(i, 5), target(), selfName(i));
            out.push([1, 2, 3].map(function (x) { return x * i; }));
        }
        JSON.stringify(out);
        "#,
    ),
    (
        "constants and global definitions",
        r#"
        var g1 = 1;
        let g2 = 2;
        function g3() { return g1 + g2; }
        function assignConst() { const c = 1; try { c = 2; } catch (e) { return e.name; } return "no"; }
        function bump() { g1++; g2++; return g3(); }
        var out = [];
        for (var i = 0; i < 3; i++) out.push(bump(), assignConst());
        JSON.stringify(out);
        "#,
    ),
    (
        "try, catch, finally, for-in, for-of and destructuring",
        r#"
        function guarded(v) {
            var log = [];
            try { if (v) throw v; log.push("try"); } catch (e) { log.push("catch " + e); } finally { log.push("finally"); }
            try { return log; } finally { log.push("late"); }
        }
        function loops(o, a) {
            var r = [];
            for (var k in o) r.push(k);
            for (var v of a) { if (v === 3) break; r.push(v); }
            for (const [x, y] of [[1, 2], [3, 4]]) r.push(x + y);
            var [p, , ...q] = a;
            r.push(p, q);
            return r;
        }
        var out = [];
        for (var i = 0; i < 3; i++) out.push(guarded(i), loops({ a: 1, [i]: 2 }, [i, 2, 3, 4]));
        JSON.stringify(out);
        "#,
    ),
    (
        "optional chaining, nullish, null tests, kept decrements and empty strings",
        r#"
        function nullish(o, v) {
            var x = v, y = x--;
            return [o?.a, o?.[v], o?.f?.(), o ?? "d", v === null, v !== null ? 1 : 2, y, x, "", typeof import("m" + v),
                    o == null, (o?.a)?.b];
        }
        var out = [];
        for (var i = 0; i < 3; i++) out.push(nullish(i ? { a: i, f() { return i; } } : null, i ? i : null));
        JSON.stringify(out);
        "#,
    ),
    (
        "derived classes, super properties and destructuring into members",
        r#"
        var k = "dyn";
        class Base { constructor(v) { this.v = v; } get g() { return this.v; } set g(x) { this.v = x; } m() { return 1; } }
        class Derived extends Base {
            #p = 0;
            constructor(v) { const init = () => super(v); init(); this.#p = v; if (v > 5) return undefined; }
            #hidden() { return this.#p; }
            peek() { const m = this.#hidden; return m.call(this); }
            bump() { this.#p = this.#p + 1; return this.#p; }
            supers(key) {
                var a = super[key];
                super.g = 9;
                var b = super.g++;
                var c = (super[key] = 4);
                super[key] += 1;
                ({ x: super.w } = { x: 7 });
                ({ [key]: super[key] } = { [key]: 8 });
                return [a, b, c, this.v, this.w];
            }
        }
        var Named = class { [k]() { return k; } };
        var holder = { [k]: class {} };
        function tdz(v) { const set = () => { late = v; }; let late = 0; set(); return late; }
        function caseTdz(v) {
            switch (v) { case 0: let z; break; default: try { z = v; } catch (e) { return e.name; } }
            return "none";
        }
        function members(src, o, key) {
            ({ [key]: o.a } = src);
            ({ [key]: o[key] } = src);
            ({ a: o[key] } = src);
            return o;
        }
        var out = [];
        for (var i = 0; i < 3; i++) {
            var d = new Derived(i);
            out.push(d.bump(), d.peek(), d.supers("g"), new Named().dyn(), holder.dyn.name, tdz(i), caseTdz(i));
            out.push(members({ a: i, z: i + 1 }, {}, "z"));
        }
        JSON.stringify(out);
        "#,
    ),
    (
        "captured arguments, locals and closure variables",
        r#"
        function captured(a0, a1, a2, a3) {
            var l0 = 0, l1 = 1, l2 = 2, l3 = 3;
            var f = () => [a0, a1, a2, a3, l0, l1, l2, l3];
            var g = () => { a0 = 10; a1 = 11; a2 = 12; a3 = 13; return (l1 = (l2 = (l3 = 5))); };
            var h = () => [(a1 = 1), (a2 = 2), (a3 = 3), (l1 = 4), (l2 = 6), (l3 = 7)];
            return [f(), g(), f(), h(), (a0 = 20), (a1 = 21), (a2 = 22), (a3 = 23), f()];
        }
        function plain(a0, a1, a2, a3) {
            var l0, l1, l2, l3;
            return [(a0 = 1), (a1 = 2), (a2 = 3), (a3 = 4), (l2 = 5), (l3 = 6)];
        }
        var out = [];
        for (var i = 0; i < 3; i++) out.push(captured(i, i, i, i), plain(i));
        JSON.stringify(out);
        "#,
    ),
    (
        "wide operand forms",
        r#"
        // Indices past the short forms: 260 locals, a fifth argument and closure variable, 260
        // constants and functions, and branches longer than the short jumps reach.
        var n = 260, names = [];
        for (var i = 0; i < n; i++) names.push("v" + i);
        var locals = new Function("x", "var " + names.join(", ") + ";\n" +
            "v259 = x; var kept = (v258 = x + 1); v257 = v259 + v258;\n" +
            "return [v257, v258, v259, kept];");
        var consts = new Function("x",
            "var c = [" + names.map((_, i) => i + ".25").join(", ") + "];\n" +
            "var f = [" + names.map((_, i) => "function () { return " + i + "; }").join(", ") + "];\n" +
            "return c[x] + f[x]();");
        var jumps = new Function("flag",
            "var a = 0, b = 1;\n" +
            "if (!flag) { " + "a = a + b; ".repeat(100) + "}\n" +
            // A loop body past the 16-bit jumps, built from instructions cheap to compile.
            "while (b < 3) { b++; if (flag) { " + "a = 100000; ".repeat(5600) + "} }\n" +
            "return a;");
        function args(a0, a1, a2, a3, a4, a5) { a5 = a0; return [(a4 = a1), a4, a5]; }
        function vars(c0, c1, c2, c3, c4, c5) {
            var f = function () { var s = c0 + c1 + c2 + c3 + c4; c5 = s; return 1; };
            return [f(), c4, c5];
        }
        var out = [];
        for (var i = 0; i < 3; i++) {
            out.push(locals(i), consts(i), jumps(i > 0), args(i, i + 1), vars(i, i + 1, 0, 0, 0, 0));
        }
        JSON.stringify(out);
        "#,
    ),
    (
        "interpreted by design: generators, async functions, eval, with and using",
        r#"
        var log = [];
        function* gen(n) { for (let i = 0; i < n; i++) yield i; yield* [n, n + 1]; return n; }
        async function later(v) { log.push("before " + v); await null; log.push("after " + v); }
        async function* agen() { yield 1; }
        async function eachAsync(it) { for await (const v of it) log.push(v); }
        var sloppy = new Function("o", "v", "with (o) { x = v; y += v; delete z; return [x, typeof w]; }");
        var direct = new Function("v", "var local = v; return eval('local + 1');");
        var indirectApply = new Function("v", "return eval(...['v * 2']);");
        function disposes(v) {
            using r = { [Symbol.dispose]() { log.push("dispose " + v); } };
            using q = null;
            log.push("body " + v);
            return v;
        }
        var out = [];
        for (var i = 0; i < 3; i++) {
            out.push([...gen(i)], typeof later(i), typeof agen().next(), typeof eachAsync([i]));
            out.push(sloppy({ x: 0, y: i, z: 1 }, i), direct(i), indirectApply(i), disposes(i));
        }
        out.push(log);
        JSON.stringify(out);
        "#,
    ),
];

fn run(script: &str, enable_jit: bool) -> String {
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();
    if enable_jit {
        jit::init(
            &ctx,
            JitConfig {
                hot_threshold: 1,
                // The wide-form corpus needs jumps past the 16-bit forms.
                max_bytecode_bytes: 1 << 20,
                deferred: false,
            },
        )
        .expect("jit::init should succeed");
    }
    ctx.eval(Source::from_bytes(script))
        .unwrap_or_else(|error| {
            panic!(
                "script threw with the JIT {}: {error:?}",
                if enable_jit { "on" } else { "off" }
            )
        })
}

/// `DEF(name, …)` opcodes in numbering order; `def` ones are compile-time only.
fn opcode_names() -> Vec<&'static str> {
    include_str!("../../sys/quickjs-ng/quickjs-opcode.h")
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("DEF("))
        .map(|rest| rest.split(',').next().unwrap().trim())
        .collect()
}

#[test]
fn every_opcode_is_compiled_or_interpreted_by_design() {
    if !jit::is_supported() {
        return;
    }
    for (name, script) in CORPUS {
        assert_eq!(
            run(script, true),
            run(script, false),
            "JIT diverged from interpreter in `{name}`"
        );
    }
    let counts = jit::compiled_opcode_counts();
    let names = opcode_names();
    let mut missing = Vec::new();
    let mut wrongly_interpreted = Vec::new();
    for (op, name) in names.iter().enumerate() {
        let compiled = counts[op] > 0;
        let interpreted = INTERPRETED.iter().any(|(n, _)| n == name);
        if !compiled && !interpreted {
            missing.push(*name);
        }
        if compiled && interpreted {
            wrongly_interpreted.push(*name);
        }
    }
    assert!(
        wrongly_interpreted.is_empty(),
        "listed as interpreted but compiled: {wrongly_interpreted:?}"
    );
    assert!(
        missing.is_empty(),
        "{} opcodes are neither compiled by this corpus nor listed as interpreted: {missing:?}",
        missing.len()
    );
}
