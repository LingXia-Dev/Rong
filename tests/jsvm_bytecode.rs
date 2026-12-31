//! JSVM's bytecode is the source with V8's code cache behind it. Making it must not keep the
//! engine's copy, and running it must act like evaluating the source: under the source's name,
//! whatever was thrown before, and with an exception when it cannot run.
#![cfg(all(target_env = "ohos", feature = "jsvm"))]

use rong_core::{JSContextImpl, JSValueMapper};
use rong_test::*;

const STACK: &str = "(() => new Error('named bytecode').stack)()";

/// Memory of this process in RAM: the engine's copy lives in the native heap, which
/// `memory_usage` does not count.
fn resident_bytes() -> usize {
    let statm = std::fs::read_to_string("/proc/self/statm").expect("statm is readable");
    let pages: usize = statm
        .split_whitespace()
        .nth(1)
        .and_then(|pages| pages.parse().ok())
        .expect("statm has the resident pages");
    pages * 4096
}

/// Packs `source` as `compile_to_bytecode` does, with the code cache of `cached`.
fn pack(source: &str, cached: &Source) -> Vec<u8> {
    let packed = cached.code();
    let cached_source = u32::from_le_bytes(packed[..4].try_into().unwrap()) as usize;
    let mut bytes = (source.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(source.as_bytes());
    bytes.extend_from_slice(&packed[4 + cached_source..]);
    bytes
}

#[test]
fn compiling_releases_the_engines_code_cache() -> JSResult<()> {
    const TOTAL: usize = 64 * 1024 * 1024;

    let rt = RongJS::runtime();
    let ctx = rt.context();
    let code: String = (0..1000)
        .map(|i| format!("function f{i}(a, b) {{ return a * {i} + b.p{i} + 'text {i}'; }}\n"))
        .collect();
    let cache = ctx.compile_to_bytecode(&code)?.len() - code.len();
    assert!(cache > 16 * 1024, "a small code cache: {cache} bytes");

    // The heaps reach their working size first.
    for _ in 0..50 {
        ctx.compile_to_bytecode(&code)?;
    }
    rt.run_gc();
    let before = resident_bytes();
    let rounds = TOTAL / cache;
    for round in 0..rounds {
        ctx.compile_to_bytecode(&code)?;
        if round % 50 == 0 {
            rt.run_gc();
        }
    }
    rt.run_gc();
    let grown = resident_bytes().saturating_sub(before);
    assert!(
        grown < TOTAL / 2,
        "{rounds} compilations with a {cache}-byte code cache kept {grown} bytes"
    );
    Ok(())
}

#[test]
fn bytecode_runs_under_its_sources_name() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let compiled = ctx.compile_to_bytecode(STACK)?;
    let stack: String = ctx.eval(compiled.clone().with_name("same-runtime.js"))?;
    assert!(
        stack.contains("same-runtime.js"),
        "unexpected stack: {stack}"
    );

    // As from a cache on disk: this VM never compiled the script.
    let other = RongJS::runtime();
    let ctx = other.context();
    let stack: String = ctx.eval(compiled.with_name("other-runtime.js"))?;
    assert!(
        stack.contains("other-runtime.js"),
        "unexpected stack: {stack}"
    );
    Ok(())
}

#[test]
fn bytecode_runs_after_a_failed_compile() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let compiled = ctx.compile_to_bytecode("(4 + 8) * 3")?;
    assert!(ctx.compile_to_bytecode("let = ;").is_err());
    let result: i32 = ctx.eval(compiled)?;
    assert_eq!(result, 36);
    Ok(())
}

#[test]
fn bytecode_compiles_and_runs_with_an_exception_pending() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let _ = ctx.throw_type_error("left pending");
    let compiled = ctx.compile_to_bytecode("(4 + 8) * 3")?;
    let _ = ctx.throw_type_error("left pending");
    let result: i32 = ctx.eval(compiled)?;
    assert_eq!(result, 36);
    Ok(())
}

#[test]
fn bytecode_that_does_not_compile_throws() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let compiled = ctx.compile_to_bytecode("1 + 1")?;
    let error = ctx
        .as_ref()
        .run_bytecode(&pack("let = broken source;", &compiled))
        .try_convert::<JSValue>()
        .expect_err("a script that does not compile must throw");
    let name: String = thrown_object_prop(&ctx, &error, "name")?;
    assert_eq!(name, "SyntaxError");
    // The exception is delivered, not left behind.
    assert_eq!(ctx.eval::<i32>(compiled)?, 2);
    Ok(())
}

#[test]
fn malformed_bytecode_throws() -> JSResult<()> {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let compiled = ctx.compile_to_bytecode("1 + 1")?;
    // Cut in the length, and in the source.
    for cut in [0, 3, 6] {
        let result = ctx.as_ref().run_bytecode(&compiled.code()[..cut]);
        assert!(
            result.try_convert::<JSValue>().is_err(),
            "bytecode cut to {cut} bytes ran"
        );
    }
    Ok(())
}
