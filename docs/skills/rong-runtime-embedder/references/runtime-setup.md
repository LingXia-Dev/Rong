# Runtime and host setup

Use this reference when configuring a Rust binary that embeds Rong directly.

## Select the engine

`rong` has no default engine; name it in the host crate:

```toml
[dependencies]
rong = { version = "0.9", default-features = false, features = ["quickjs"] }
```

Engine features:

- `quickjs`: bundled QuickJS engine with native hard interruption.
- `intl`: opt-in ECMA-402 `Intl` for engines without one, QuickJS and
  HarmonyOS's JSVM. `rong::intl::install(ctx, || data, settings)` installs it
  on the primary engine; an engine with its own `Intl` keeps it and the data
  is never loaded.
  `intl-bundled-tzdb` adds a tz database copy on Android and HarmonyOS.
- `quickjs-jit`: opt-in Cranelift baseline JIT for QuickJS (`rong::quickjs::jit`,
  supported on `x86_64` and `aarch64` excluding iOS; activate per runtime via
  `rong::quickjs::jit::init(&ctx, Default::default())?`).
- `jscore`: Apple system JavaScriptCore on macOS/iOS; other supported targets
  resolve a source/JSCOnly backend.
- `jscore-source`: force the source/JSCOnly backend, including mandatory hard
  interruption support.
- `jscore-interrupt`: opt into the private execution-time-limit SPI when using
  Apple's system framework.
- `jsvm`: HarmonyOS/OpenHarmony JSVM; interruption is cooperative-only.

Select `tls-aws-lc` for the usual desktop host or `tls-ring` for HarmonyOS when
network-capable Rong services are compiled; enabling both does not compile.
Engine features are additive: with several on, the root types and the modules use
`jscore`, else `jsvm`, else `quickjs`, unless one `primary-*` feature pins it.

## Create a raw runtime

Use a raw runtime when all JavaScript work belongs to the current thread:

```rust
use rong::{JSEngine, RongJS, Source};

let runtime = RongJS::runtime();
let ctx = runtime.context();
let value: i32 = ctx.eval(Source::from_bytes("20 + 22"))?;
```

Keep the runtime and every context created from it on the owning thread. Share
only explicitly thread-safe handles such as `InterruptHandle` across threads.
Use a worker pool instead of wrapping runtime/context values in ad-hoc locking.
Sample heap and allocator metrics with `runtime.memory_usage()` (or
`rong.memory_usage().await` on shared/pinned worker pools, one `JSResult` per
worker); handle `None` on backends without a public heap-statistics API (such
as Apple's system `JavaScriptCore.framework`). Sampling walks the heap, so do it
periodically, never per call. `external_bytes` is inside `used_bytes` on JSC but
outside it on JSVM.

## Install an explicit module surface

Compile the required `rong_modules` features with the same engine family as the
host, then initialize the smallest dependency-closed set:

```toml
[dependencies]
rong_modules = { version = "0.9", default-features = false, features = [
  "quickjs",
  "console",
  "timer",
] }
```

For a JSC source build, select `jscore-source` on `rong` and `jscore` on
`rong_modules`; source selection and `jscore-interrupt` are engine-level
features on `rong`. Forward the same TLS backend through `rong_modules` when
network-capable modules are enabled. Add `network-observer` to receive every
HTTP request's events through `rong_rt::http::set_network_observer`, with
`rong_http::set_network_owner` attributing a context's `fetch`/`Rong.SSE`; keep
it out of release builds unless needed.

```rust
rong_modules::init(&ctx, ["console", "timer"])?;
```

Use `rong_modules::resolve_modules` to inspect the dependency closure before
initialization. Repeated registry initialization skips modules already installed
through the registry in that context. Use `init_all` only when the host policy
intentionally exposes every compiled module.

When the host must gate `Rong.spawn` / `spawnSync` / `$` on a live session
grant, do not rely on `rong_modules`'s `"command"` entry (`rong_command::init`
is unrestricted). Initialize the rest of the module set without `"command"`,
then call `rong_command::init_with_authority` with a `ProcessAuthority` that
rechecks the grant on every operation. A second installer on the same context
is rejected; revocation terminates in-flight children.

## Configure the host executor only when needed

Rong services and worker pools use the process-global `RongExecutor`, creating a
default executor on first use. Install a custom executor before that first use
only when the host needs specific thread counts or names:

```rust
let executor = rong::RongExecutor::builder()
    .threads(2)
    .thread_name("my-rong-host")
    .build()?;
executor.install_global()?;
```

Do not call blocking bridge APIs from inside an active Tokio runtime or Rong
worker thread. Prefer `.await` APIs in asynchronous hosts.

## Preserve lifecycle ownership

- Drop contexts before their runtime when controlling teardown manually.
- Attach context-owned host work through context services/tasks so shutdown can
  cancel and drain it.
- Keep capability and module policy in the host; JavaScript should not be able
  to widen its own surface.
- Use worker pools for long-lived concurrent execution and explicit shutdown.

## Verify host configurations

Run a no-engine library check and the selected engine's focused tests. For
target-specific engines, compile or test on that target rather than inferring
support from a desktop build.
