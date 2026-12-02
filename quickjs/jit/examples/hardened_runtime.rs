//! Runs a hot function and checks whether the JIT compiled it. CI signs this binary ad hoc with
//! the macOS hardened runtime and `com.apple.security.cs.allow-jit`. An ad-hoc signature does not
//! enforce the entitlement, so check the refusal with a Developer ID signature that lacks it:
//!
//! ```sh
//! hardened_runtime jit           # init succeeds and the function runs compiled
//! hardened_runtime interpreter   # init is refused and the function runs interpreted
//! ```

use rong::quickjs::jit::{self, JitConfig};
use rong::{JSEngine, Source};

fn main() {
    let expect = std::env::args().nth(1).unwrap_or_else(|| "jit".to_owned());
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();
    let init = jit::init(
        &ctx,
        JitConfig {
            hot_threshold: 1,
            ..JitConfig::default()
        },
    );
    let correct: bool = ctx
        .eval(Source::from_bytes(
            "function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }
             let t = 0; for (let k = 0; k < 100; k++) t += f(1000); t === 49950000",
        ))
        .expect("eval");
    assert!(correct, "wrong result");
    let compiled = jit::stats(&ctx).map_or(0, |stats| stats.compiled_functions);
    println!("init: {init:?}, compiled functions: {compiled}");
    match expect.as_str() {
        "jit" => assert!(
            init.is_ok() && compiled > 0,
            "expected compiled code (supported: {})",
            jit::is_supported()
        ),
        "interpreter" => assert!(init.is_err() && compiled == 0, "expected the interpreter"),
        other => panic!("unknown expectation {other:?}"),
    }
}
