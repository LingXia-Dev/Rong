//! Performance calibration and benchmark suite for `rong_quickjs_jit`.
//!
//! Measures execution latency and speedup ratios between the QuickJS bytecode
//! interpreter and the Cranelift JIT across representative compute, object IC,
//! dense array, call/recursion, tail-call, C-to-JIT callback, TypedArray, and
//! default hot-loop backedge compilation workloads.

use rong::quickjs::jit;
use rong::{JSEngine, Source};
use std::time::{Duration, Instant};

struct BenchCase {
    name: &'static str,
    setup: &'static str,
    run: &'static str,
    expected: &'static str,
    hot_threshold: u32,
    #[cfg_attr(debug_assertions, allow(dead_code))]
    min_release_speedup: f64,
}

const CASES: &[BenchCase] = &[
    BenchCase {
        name: "int_arith_bitwise",
        setup: r#"
            function intKernel(n, seed) {
                let acc = seed | 0;
                for (let i = 1; i <= n; i++) {
                    acc = ((acc * 1103 + i * 17) ^ (acc >> 3)) - (i & 63);
                    acc = acc & 0x3fffffff;
                }
                return acc;
            }
            function runBench() {
                let total = 0;
                for (let r = 0; r < 500; r++) {
                    total = (total + intKernel(2000, r)) & 0x3fffffff;
                }
                return String(total);
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 2.50,
    },
    BenchCase {
        name: "float_mandelbrot",
        setup: r#"
            function mandelbrotPoint(cr, ci, maxIter) {
                let zr = 0.0;
                let zi = 0.0;
                for (let i = 0; i < maxIter; i++) {
                    const zr2 = zr * zr;
                    const zi2 = zi * zi;
                    if (zr2 + zi2 > 4.0) {
                        return i;
                    }
                    zi = 2.0 * zr * zi + ci;
                    zr = zr2 - zi2 + cr;
                }
                return maxIter;
            }
            function runBench() {
                let sum = 0;
                const size = 90;
                for (let y = 0; y < size; y++) {
                    const ci = (y / size) * 2.0 - 1.0;
                    for (let x = 0; x < size; x++) {
                        const cr = (x / size) * 2.5 - 1.8;
                        sum += mandelbrotPoint(cr, ci, 80);
                    }
                }
                return String(sum);
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 1.80,
    },
    BenchCase {
        name: "prop_ic_read_write",
        setup: r#"
            function Vec3(x, y, z) {
                this.x = x;
                this.y = y;
                this.z = z;
            }
            Vec3.prototype.scale = 2;
            function stepVec(v, n) {
                for (let i = 0; i < n; i++) {
                    const nx = (v.x * v.scale + v.y - i) & 0xffff;
                    const ny = (v.y + v.z * 3 + 1) & 0xffff;
                    const nz = (v.z ^ nx) & 0xffff;
                    v.x = nx;
                    v.y = ny;
                    v.z = nz;
                }
                return v.x + v.y + v.z;
            }
            function runBench() {
                const v = new Vec3(3, 7, 11);
                let total = 0;
                for (let r = 0; r < 500; r++) {
                    total = (total + stepVec(v, 1000)) & 0x3fffffff;
                }
                return String(total);
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 1.80,
    },
    BenchCase {
        name: "dense_array_div_rw",
        setup: r#"
            const sharedArr = [];
            for (let i = 0; i < 1000; i++) sharedArr.push(i + 1);
            function passArray(arr) {
                const len = arr.length;
                let sum = 0;
                for (let i = 0; i < len; i++) {
                    const v = ((arr[i] * 3 + i) / 2) | 0;
                    arr[i] = (v & 0x7fff) + 1;
                    sum += arr[i];
                }
                return sum;
            }
            function runBench() {
                for (let i = 0; i < 1000; i++) sharedArr[i] = i + 1;
                let total = 0;
                for (let r = 0; r < 500; r++) {
                    total = (total + passArray(sharedArr)) & 0x3fffffff;
                }
                return String(total);
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 1.80,
    },
    BenchCase {
        name: "self_recursion_fib",
        setup: r#"
            function fib(n) {
                if (n < 2) return n;
                return fib(n - 1) + fib(n - 2);
            }
            function runBench() {
                return String(fib(29));
            }
        "#,
        run: "runBench()",
        expected: "514229",
        hot_threshold: 1,
        min_release_speedup: 1.50,
    },
    BenchCase {
        name: "tail_recursion_sum",
        setup: r#"
            function tailSum(n, acc) {
                if (n <= 0) return acc;
                return tailSum(n - 1, (acc + n * 3) & 0x3fffffff);
            }
            function runBench() {
                let total = 0;
                for (let r = 0; r < 2800; r++) {
                    total = (total + tailSum(350, r)) & 0x3fffffff;
                }
                return String(total);
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 1.30,
    },
    BenchCase {
        name: "c_to_jit_array_sort",
        setup: r#"
            const baseArr = [];
            let s = 1234567;
            for (let i = 0; i < 4000; i++) {
                s = (s * 1103515245 + 12345) & 0x7fffffff;
                baseArr.push((s % 100000) - 50000 + i * 0.25);
            }
            function cmpNum(a, b) {
                return a < b ? -1 : (a > b ? 1 : 0);
            }
            function runBench() {
                let sum = 0;
                for (let r = 0; r < 15; r++) {
                    const copy = baseArr.slice();
                    copy.sort(cmpNum);
                    sum += copy[0] + copy[copy.length - 1];
                }
                return String(Math.round(sum * 100));
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 1.15,
    },
    BenchCase {
        name: "typed_array_kernel",
        setup: r#"
            const ta32 = new Int32Array(512);
            const ta64 = new Float64Array(512);
            const ta8 = new Uint8Array(512);
            function runTyped(steps) {
                for (let k = 0; k < 512; k++) {
                    ta32[k] = k * 3 - 700;
                    ta64[k] = k * 0.125;
                    ta8[k] = k & 255;
                }
                let acc = 0.0;
                for (let i = 0; i < steps; i++) {
                    const idx = i & 511;
                    const v32 = (ta32[idx] + (ta8[(idx + 7) & 511] ^ 0x5a)) | 0;
                    ta32[idx] = v32;
                    ta8[idx] = (v32 + i) & 255;
                    const vf = ta64[idx] + v32 * 0.0009765625;
                    ta64[idx] = vf;
                    acc += vf;
                }
                return String(Math.round(acc * 1000));
            }
        "#,
        run: "runTyped(600000)",
        expected: "",
        hot_threshold: 1,
        min_release_speedup: 2.20,
    },
    BenchCase {
        name: "default_threshold_hot_loop",
        setup: r#"
            function loopHeavy(n) {
                let s = 0;
                for (let i = 1; i <= n; i++) {
                    s = (s + i * 7) & 0x3fffffff;
                }
                return s;
            }
            function runBench() {
                let total = 0;
                for (let c = 0; c < 10; c++) {
                    total = (total + loopHeavy(200000)) & 0x3fffffff;
                }
                return String(total);
            }
        "#,
        run: "runBench()",
        expected: "",
        hot_threshold: 1000,
        min_release_speedup: 2.50,
    },
];

fn measure_case(
    case: &BenchCase,
    enable_jit: bool,
    rounds: usize,
) -> (String, Duration, Option<jit::JitStats>) {
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();
    if enable_jit {
        jit::init(
            &ctx,
            jit::JitConfig {
                hot_threshold: case.hot_threshold,
                ..jit::JitConfig::default()
            },
        )
        .unwrap();
    }
    ctx.eval::<()>(Source::from_bytes(case.setup)).unwrap();

    let warm_out: String = ctx.eval(Source::from_bytes(case.run)).unwrap();

    let mut best = Duration::MAX;
    let mut last_out = warm_out;
    for _ in 0..rounds {
        let t0 = Instant::now();
        let out: String = ctx.eval(Source::from_bytes(case.run)).unwrap();
        let dt = t0.elapsed();
        if dt < best {
            best = dt;
        }
        last_out = out;
    }
    let stats = jit::stats(&ctx);
    (last_out, best, stats)
}

// Timing assertions are noisy on shared CI runners and the workloads are heavy,
// so run on demand: `cargo test -p rong_quickjs_jit --release -- --ignored`.
#[test]
#[ignore = "benchmark: run on demand with --release -- --ignored"]
fn calibrate_jit_performance_suite() {
    if !jit::is_supported() {
        return;
    }
    let rounds = if cfg!(debug_assertions) { 1 } else { 5 };
    println!(
        "\n{:<28} | {:>10} | {:>10} | {:>9} | {:>10}",
        "Workload", "Interp(ms)", "JIT(ms)", "Speedup", "JIT Calls"
    );
    println!("{}", "-".repeat(78));
    for case in CASES {
        let (interp_out, interp_dt, _) = measure_case(case, false, rounds);
        let (jit_out, jit_dt, stats) = measure_case(case, true, rounds);
        assert_eq!(
            jit_out, interp_out,
            "differential mismatch on benchmark {}",
            case.name
        );
        if !case.expected.is_empty() {
            assert_eq!(jit_out, case.expected, "unexpected output on {}", case.name);
        }
        let interp_ms = interp_dt.as_secs_f64() * 1000.0;
        let jit_ms = jit_dt.as_secs_f64() * 1000.0;
        let speedup = interp_ms / jit_ms.max(0.001);
        let calls = stats.map(|s| s.jit_calls).unwrap_or(0);
        println!(
            "{:<28} | {:>10.2} | {:>10.2} | {:>8.2}x | {:>10}",
            case.name, interp_ms, jit_ms, speedup, calls
        );
        assert!(
            calls > 0,
            "expected native JIT execution on workload {} (jit_calls = 0)",
            case.name
        );
        #[cfg(not(debug_assertions))]
        assert!(
            speedup >= case.min_release_speedup,
            "release speedup regression on {}: got {:.2}x, expected >= {:.2}x (interp {:.2}ms vs jit {:.2}ms)",
            case.name,
            speedup,
            case.min_release_speedup,
            interp_ms,
            jit_ms
        );
    }
}
