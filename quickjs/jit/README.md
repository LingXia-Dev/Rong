# rong_quickjs_jit

Cranelift-backed baseline JIT compiler for RongJS on QuickJS-NG.

This crate is internal to `rong_quickjs`. Enable the `quickjs-jit` feature on
`rong` (or `jit` on `rong_quickjs`) and use `rong::quickjs::jit`.

## Design

- **Zero overhead when disabled**: `rong_quickjs_sys` only injects its minimal
  `#ifdef CONFIG_RONG_JIT` hooks into the build-time merged `quickjs.c` when the
  `jit` feature is enabled. The vendored `quickjs-ng` submodule is untouched.
- **Hot-function compilation**: Normal JS bytecode functions are profiled on
  entry and compiled with Cranelift once their hotness reaches
  `JitConfig::hot_threshold` (1000 by default: a compile costs about as much as
  thousands of interpreted runs of the same function). Each call counts one, and
  so do every 16 loop iterations the interpreter runs in the function.
- **Interpreter fallback**: Generators, `async` functions, `with` scopes, direct
  `eval` and `using` declarations stay in QuickJS's interpreter, as do frames
  exceeding 512 slots; `tests/coverage.rs` lists every opcode and why. Such a
  function is marked and never retried.
- **Platform support**: Enabled on `x86_64` and `aarch64` (Windows, macOS,
  Linux, Android, HarmonyOS). On iOS and other targets, the crate compiles as a
  graceful no-op (`is_supported() == false`).
- **macOS hardened runtime**: code lives in `MAP_JIT` pages, so a signed app
  needs only the `com.apple.security.cs.allow-jit` entitlement. Without it
  `init` returns an error and the runtime stays on the interpreter.
- **Operational notes**:
  - Compiled machine code lives in the runtime's `JITModule` arena and is
    released when the `JSRuntime` is dropped; avoid `hot_threshold = 1` on
    workloads that continuously evaluate and discard one-shot `new Function`
    closures.
  - Stack traces preserve JIT call frames and report the function's entry line
    number.

## Measuring

`tests/logic_bundles.rs` and `tests/view_bundles.rs` benchmark real application bundles and
UI pages, read from paths in the environment. [`scripts/perf`](../../scripts/perf/README.md)
compares builds on them (`ab.mjs`) and profiles them with compiled JavaScript functions
named through the JIT's perf map (`profile.mjs`).
