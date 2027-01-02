# Changelog

All notable changes to this project will be documented in this file.

The format is based on Keep a Changelog, and this project adheres to Semantic Versioning.

## [Unreleased]

## [0.9.11] - 2027-01-02

Rong 0.9.11 keeps an open `Rong.SSE` stream alive when its name briefly resolves
to an address the host's network guard refuses. Hosts without a guard need no
change. **A host that refuses an address to stop a stream from reconnecting must
refuse its URL instead**, in the `check_access` of the guard `runtime_guard`
returns. An open stream is judged only when it reconnects.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_rt` | 0.7.3 | The fix below |
| `rong` | 0.9.2 | Requires `rong_rt` 0.7.3; documents the rule above on `runtime_guard` |

Every other package keeps its 0.9.10-release version. `cargo update` brings both
in.

### Fixed

- An SSE stream that had opened no longer ends for good when its name resolves to
  a refused address while it reconnects, as behind a captive portal. It retries
  with the usual back-off and never connects to that address. A refused URL still
  ends it at once.

## [0.9.10] - 2027-01-02

Rong 0.9.10 makes a host's network guard cover everything a script can connect
with: the addresses a name resolves to, S3, Redis and workers. Hosts without a
guard need no change. **A host with a guard must implement `worker_guard` to keep
network access in its workers**, and `runtime_guard` to have `fetch`, `Rong.SSE`,
S3 and Redis judge addresses. The S3 and Redis servers that scripts use must now
pass the guard's `check_access`.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_rt` | 0.7.2 | The guard judges resolved addresses again; `resolve_guarded` |
| `rong` | 0.9.1 | `rong::network`, with `runtime_guard` and `worker_guard` |
| `rong_http` | 0.9.3 | `fetch` and `Rong.SSE` ask the runtime guard |
| `rong_redis` | 0.9.1 | Asks the guard |
| `rong_s3` | 0.9.2 | Asks the guard; a host-made client keeps its endpoint |
| `rong_worker` | 0.9.1 | Workers run under `worker_guard` |
| `rong_modules` | 0.9.2 | Requires the modules above |

Every other package keeps its 0.9.9-release version. **Update all seven
together**, as `cargo update` does: an older `rong_http`, `rong_redis`, `rong_s3`
or `rong_worker` still compiles with `rong` 0.9.1, but does not ask the guard set
through `rong::network`. `rong_modules` 0.9.2 requires those whose features are
enabled.

### Added

- `NetworkAccessGuard::runtime_guard`: the part of a host's policy that judges
  URLs and the addresses an allowed domain resolves to. Until a host implements
  it, domains alone are checked.
- `rong::network` holds the guard of a JS thread, for every module that connects
  for a script. `rong_http` still exports the same names.
- `NetworkAccessGuard::worker_guard`: the guard of the workers a script starts.
- `rong_rt::http::resolve_guarded`, for clients that open their own connections.
- `rong_rt::http::sync_scope_network_access_guard`, for `sse::connect_sse`.

### Changed

- Under a guard, workers have no network access until the guard's `worker_guard`
  or the worker initializer gives them some. They had all of it.
- Under a `runtime_guard`, `Rong.SSE` and S3 requests do not use the process-wide
  proxy.

### Fixed

- `Rong.S3Client` and `Rong.RedisClient` never asked the host's guard, so a
  script could connect anywhere through them. A client the host made and
  injected stays unjudged.
- A script could point a host-made `S3Client` at another server, and have it
  send requests signed with the host's credentials, by passing options with an
  accessor or a proxy.
- `NetworkAccessGuard::check_resolved_address` is asked again. The request had
  moved to another task, away from the guard, so a name that resolved into the
  local network was connected to, by requests, downloads, uploads and SSE.
- An address in a URL, such as `http://127.0.0.1/`, meets
  `check_resolved_address` too, and an IPv4 address mapped into IPv6 is judged
  as IPv4.
- A request to a refused address fails as `HttpErrorKind::AccessDenied` with the
  guard's message, whatever error the guard returned; downloads and uploads
  report the message alone. It ends an SSE connection instead of being retried,
  and the network observer reports it as `Blocked`.
- `fetch` rejects with `E_PERMISSION_DENIED` when the guard refuses the request
  after it was sent off; it was a `TypeError` with `E_IO`.

## [0.9.9] - 2026-12-31

Rong 0.9.9 fixes bytecode on HarmonyOS: compiling it leaked memory, and running
it lost the script's name and hid its errors.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_core` | 0.9.2 | Passes a bytecode `Source`'s name to the engine |
| `rong_jsvm` | 0.9.2 | Bytecode leak, script name and errors |

Every other package keeps its 0.9.8-release version; `cargo update` brings
both in.

### Fixed

- HarmonyOS: `JSContext::compile_to_bytecode` releases the engine's code cache.
  Every compilation leaked one.
- HarmonyOS: bytecode runs under its `Source`'s name, so stack traces show it.
  Name what `compile_to_bytecode` returns with `Source::with_name`; a `.rong`
  file has its path.
- HarmonyOS: bytecode that does not compile, or is cut short, throws. It
  returned `undefined`, also when an earlier exception was still pending.
- HarmonyOS: compiling source with a NUL byte to bytecode no longer panics.

## [0.9.8] - 2026-12-30

Rong 0.9.8 fixes source-built JavaScriptCore on Apple Silicon, where macOS killed
every process that loaded it.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_jscore_sys` | 0.6.3 | The build signs the JavaScriptCore framework |

Every other package keeps its 0.9.7-release version; `cargo update` brings it
in.

### Fixed

- macOS, source-built JavaScriptCore: the build signs the framework after it
  sets the install name. Apple Silicon killed every process that loaded it
  (`SIGKILL`, exit 137). A build now fails when it cannot prepare the framework,
  instead of only warning.

## [0.9.7] - 2026-12-29

Rong 0.9.7 fixes a crash on HarmonyOS when an app keeps several runtimes on one
thread and ends an older one first.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_jsvm` | 0.9.1 | Runtimes on one thread end in any order |

Every other package keeps its 0.9.6-release version; `cargo update` brings it
in.

### Fixed

- HarmonyOS: ending the older of two runtimes on a thread no longer crashes the
  younger one. A raw JSVM-API call outside a native callback belongs in
  `JSContext::handle_scope`, which enters the right VM.

## [0.9.6] - 2026-12-25

Rong 0.9.6 pulls a script's `ReadableStream` source as its stream is read, with
a queuing strategy and `controller.desiredSize`, and adds `Response.json(data,
init?)`. The new APIs are additive.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_stream` | 0.9.2 | `pull`, queuing strategy, `desiredSize`, async `start` errors |
| `rong_http` | 0.9.2 | `Response.json(data, init?)` |
| `rong_typegen` | 0.8.2 | Stream strategy, controller and `Response.json` in the web profile |

Every other package keeps its 0.9.5-release version; `cargo update` brings
all three in.

### Added

- `ReadableStream` takes a queuing strategy, `{ highWaterMark, size }`, and its
  controller has `desiredSize`.
- `Response.json(data, init?)`.

### Fixed

- `ReadableStream` calls its source's `pull`, as the stream is read. It was
  never called, so a stream made with only `pull` never gave a chunk.
- An async `start` that rejects fails the stream.
- The error of a failed stream carries the text of the reason that `pull`,
  `start` or `controller.error` was given.

## [0.9.5] - 2026-12-23

Rong 0.9.5 makes streams stop when nobody reads them: a `ReadableStream` tells
its source, and the body of a `Response` made from a stream is that stream, so
its chunks arrive as they are produced. Code that cancels a locked stream, or
reads on after leaving a `for await` loop early, should read "Changed" below.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_stream` | 0.9.1 | Sources learn of a cancel; pipes, readers and `locked` |
| `rong_http` | 0.9.1 | `Response.body` is the stream it was given |
| `rong_fs` | 0.9.1 | `FileHandle.close()` ends the streams still open |
| `rong_typegen` | 0.8.1 | `ReadableStream.locked` in the web profile |

Every other package keeps its 0.9.4-release version; `cargo update` brings
all four in.

### Fixed

- `Response.body` of a response made from a `ReadableStream` is that stream.
  It was a new stream that delivered everything as one chunk once the source
  had closed, so a reader saw nothing of a stream that stays open.
  `Response.bodyUsed` is true while that stream is locked.
- A `ReadableStream` calls its source's `cancel(reason)`, once, when nobody
  reads it any more: after `cancel` on the stream or its reader, an early exit
  from `for await`, a pipe that is aborted or whose destination fails, and
  `cancel` on both branches of `tee()` or on what `pipeThrough` returned. A
  consumer in the host that stops early, such as an aborted upload, calls it
  without a reason, or through a transform with an error. A source that has
  closed is not told then. The source was never told.
- `reader.cancel()` and `reader.releaseLock()` end a read in flight, which
  waited for the next chunk; the latter rejects it with a `TypeError`. Reads
  started together get the chunks in turn, where all but the first said the
  stream had ended.
- `pipeTo` rejects when the destination stops taking chunks or fails to close,
  instead of reporting success; hears an abort while a native destination is
  full; stops both ends when the signal is already aborted; and leaves both as
  they were when it cannot start. `preventCancel`, `preventClose` and
  `preventAbort` keep the stream and a native destination usable.
- `FileHandle.close()` ends the handle's streams that are still open, after
  what was written to them. It waited for them for ever.
- `ReadableStream.locked`, which the documentation listed, exists.

### Changed

- `cancel` on a stream returns a promise. It rejects with a `TypeError` while
  the stream is locked, and so does `cancel` on a released reader; both did
  nothing before.
- Leaving a `for await` loop over a stream early cancels the stream, as the
  standard says. To keep reading later, use `getReader()`.
- `controller.enqueue` throws as soon as the stream is canceled.
- `getReader()` on a stream that was canceled or read to its end returns a
  reader that says so, or repeats its error, instead of throwing. `read()` on a
  released reader rejects, instead of saying the stream has ended.
- Rust: `ReadableStreamDefaultReader` and `ReadableStreamDefaultController` are
  no longer `Send` or `Sync`.

## [0.9.4] - 2026-12-22

Rong 0.9.4 makes interrupting QuickJS reliable: a script that keeps queuing
promise jobs can no longer hold its thread after an interruption or a task
timeout. No API changes for applications.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_core` | 0.9.1 | Interruption also drops queued promise jobs |
| `rong_quickjs` | 0.9.2 | Endless promise-job chain fix |
| `rong_quickjs_sys` | 0.7.4 | Lets the engine drop its queued jobs |

Every other package keeps its 0.9.3-release version; `cargo update` brings
all three in.

### Fixed

- `rong_quickjs`: an interruption or task timeout ends an endless chain of promise jobs. The abort
  could land after a job had queued the next one, and running the queue never read the request, so
  the thread could spin forever, during the request or once it was cleared. An interruption now
  also drops the jobs still queued. Rust futures waiting for a promise then end with
  `E_INTERRUPTED`, and rejections those jobs might have handled are not reported.

## [0.9.3] - 2026-12-22

Rong 0.9.3 lets a network observer show where a request spent its time:
DNS, connect, TLS and sending, and which connection carried it. The new
fields are additive.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_rt` | 0.7.1 | Connection timings for the network observer |

Every other package keeps its 0.9.2-release version; `cargo update` brings
it in.

### Added

- `rong_rt` (`network-observer`): `NetworkResponseHead` reports `request_sent`, `dns`,
  `connect`, `tls`, `connection_reused` and `remote_addr`. A request served by a pooled
  connection reports `connection_reused` and no `dns`, `connect` or `tls`.

## [0.9.2] - 2026-12-21

Rong 0.9.2 fixes a rare crash on iOS and macOS when several threads start
JavaScriptCore at once, and makes QuickJS faster on Windows. Building
QuickJS for x86_64 Windows now needs clang-cl (see Changed). No API changes.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_jscore` | 0.9.1 | First-VM crash fix |
| `rong_quickjs_sys` | 0.7.3 | Built with clang-cl on x86_64 Windows |

Every other package keeps its 0.9.1-release version; `cargo update` brings
both in.

### Fixed

- JavaScriptCore: threads that made the process's first runtimes at the same time could crash
  inside JSC. The first VM is now made alone; later ones still in parallel.

### Performance

- On Windows (x86_64, MSVC ABI), `rong_quickjs_sys` compiles QuickJS with clang-cl and lets
  it dispatch bytecode with computed goto, as GCC and clang do on other platforms. cl.exe has
  no computed goto and gives a slower interpreter: on 15 real UI pages, steady frames take
  14-15% less time and first frames 15-17% less. clang-cl uses the same headers, C runtime
  and ABI as cl.exe.

### Changed

- Building `rong_quickjs_sys` for x86_64 Windows (MSVC ABI) needs clang-cl: LLVM
  (`winget install LLVM.LLVM`) or Visual Studio's "C++ Clang tools for Windows" component.
  The build script finds it on `PATH`, in `%ProgramFiles%\LLVM\bin` or through `vswhere`,
  and fails with instructions when it is missing. `RONG_QUICKJS_CC=msvc` builds with cl.exe
  instead, `RONG_QUICKJS_CC=auto` uses clang-cl only when it is found.

## [0.9.1] - 2026-12-18

Rong 0.9.1 fixes `Map` and `Set` in QuickJS, which could miss keys that
were present, and makes their lookups much faster. It also replaces
`rong_s3`'s `rust-s3` dependency with a native client, which changes some
S3 behaviour (see below), and makes the opt-in QuickJS JIT faster and safer.
No Rust API is removed; S3 users should read the `rong_s3` changes,
especially `acl`.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_quickjs_sys` | 0.7.2 | `Map`/`Set` fixes, `QJS_GetMallocSize` |
| `rong_quickjs` | 0.9.1 | `jit::compile_stats` |
| `rong_quickjs_jit` | 0.9.1 | |
| `rong_s3` | 0.9.1 | Native client; behaviour changes |
| `rong_modules` | 0.9.1 | Forwards TLS and `network-observer` features to `rong_s3` |

Every other package keeps its 0.9.0-release version. `rong_quickjs` 0.9.1
requires `rong_quickjs_sys` 0.7.2, so `cargo update` brings in the `Map`
fix.

### Fixed

- QuickJS `Map` and `Set` could fail to find a key that was present:
  - A string key built by concatenation (a rope, made when one side of `+`
    or a template literal is longer than 512 characters, or the left side
    longer than 8192) hashed differently from the same text as a flat
    string. `m.get(a + b)` returned `undefined` after `m.set(ab, v)`, and
    `Set` could hold the same string twice.
  - The hash seed was per context, so a map method taken from another
    context (realm), e.g. `Map.prototype.has.call(m, k)` across contexts,
    missed every key. The seed is now per runtime.
  These are fixed in quickjs-ng upstream after its 0.18 release; Rong
  carries the fix in its patch until the next quickjs-ng release.
- QuickJS JIT: the borrowed-value rules are enforced in release builds, so
  a lowering that would free a reference it does not own is refused and the
  function stays in the interpreter.
- QuickJS JIT: a compiled self-call checks `JSStackFrame`'s layout, so a
  quickjs-ng upgrade that adds a field disables the JIT instead of leaving
  the field uninitialised.
- QuickJS JIT: builds on 32-bit (NaN-boxing) targets, and reads
  `jit_enabled` as one byte.

### Performance

- QuickJS `Map`/`Set` lookups are faster: number and object keys hashed
  only into high bits, so many fell into the same bucket (about 18x faster
  for integer keys and 5x for object keys in a lookup benchmark). String
  keys hash eight characters per step and keep their hash on the string,
  and string literals reuse their atom hash (about 1.5x for long keys).
  On real UI pages that key memo tables by strings, steady frames take
  about 30% less time.
- The opt-in QuickJS JIT (`rong_quickjs_jit`, feature `quickjs-jit`):
  - SSA lowering for simple functions, two-stage shape-keyed inline caches,
    borrowed receivers and TypedArray fast paths.
  - Calls from C (array callbacks, sort comparators, accessors, proxy
    traps, host calls) enter compiled code directly from `JS_Call`.
  - Loops count toward `hot_threshold` once per 16 iterations, so a short
    loop no longer compiles its function in a UI's first render, and
    Cranelift compiles with `opt_level=none`, which compiles faster with no
    steady-state loss.
  - Frame-mode code reads properties and globals through the inline cache
    and runs operators in place.

### Added

- `QJS_GetMallocSize(rt)` in `rong_quickjs_sys`: the bytes a QuickJS
  runtime has allocated, in O(1). `JS_ComputeMemoryUsage` walks the whole
  heap; this is cheap enough to call every frame, for example to set a GC
  threshold relative to the live heap.
- `rong::quickjs::jit::compile_stats`: how many functions and bytecode
  bytes each JIT lowering took, how many were refused, how much machine
  code was produced and how long compiling took. With `RONG_JIT_PERF_MAP`
  set, the JIT writes `/tmp/perf-<pid>.map` so a sampling profiler can name
  compiled JavaScript functions.

### Changed

- `rong_s3` no longer depends on `rust-s3`: it signs requests (SigV4) and parses
  S3's XML itself, and sends them through `rong_rt`. Behaviour that changes:
  - The `acl` option is now sent as `x-amz-acl` on writes. Before, it was
    accepted but ignored. Buckets with ACLs disabled (the AWS default for new
    buckets) reject writes that set it, so drop `acl` there.
  - `slice()` on a sliced `S3File` is relative to the parent slice (as
    `Blob.slice()`), and ranged reads send a `Range` header instead of
    downloading the whole object.
  - An empty key, and in a namespace a key with `.` or `..` segments, throw a
    `TypeError`.
  - Requests are retried up to twice on a transport error or an HTTP
    500/502/503/504 response, with 200 ms and 400 ms backoff.
  - `HTTPS_PROXY` and similar environment variables are no longer read; S3
    uses `rong_rt`'s proxy setting, as `fetch` does.
  - Errors carry S3's error code and message, e.g. `HTTP 404 (NoSuchKey: ...)`.
- An empty S3 `PUT` always sends `Content-Length`, which S3 requires.
- Listing fails when S3 repeats a continuation token or keeps returning
  empty truncated pages, instead of looping forever.

## [0.9.0] - 2026-12-13

Rong 0.9.0 is a large release with breaking changes. It adds an
engine-neutral ECMA-402 `Intl`, an opt-in baseline JIT for QuickJS, an
HTML-conformant timer queue that a host can drive, the full Encoding standard
in `TextDecoder`, and memory-usage statistics on every engine. Values held by
host objects no longer leak their context, and many lifetime bugs in the
HarmonyOS (JSVM) and JavaScriptCore backends are fixed.

The HarmonyOS backend is renamed from `arkjs` to `jsvm`, host functions take
`Fn` instead of `FnMut`, and `gc_mark` gives way to `Held<T>`. Embedders
upgrading from 0.8 should read [Upgrading from 0.8](#upgrading-from-08) first.

### Package versions

| Package | Version | Notes |
|---|---|---|
| `rong_core`, `rong`, `rong_quickjs`, `rong_jscore`, `rong_modules`, `rong_cli`, all module crates | 0.9.0 | Breaking changes in `rong_core` |
| `rong_jsvm`, `rong_jsvm_sys` | 0.9.0 | New; replace `rong_arkjs` and `rong_arkjs_sys` |
| `rong_intl`, `rong_intl_tz` | 0.9.0 | New; replace the QuickJS-only `Intl` crates |
| `rong_quickjs_jit` | 0.9.0 | New |
| `rong_macro`, `rong_typegen` | 0.8.0 | |
| `rong_rt` | 0.7.0 | Breaking SSE API |
| `rong_quickjs_sys` | 0.7.1 | |
| `rong_jscore_sys` | 0.6.2 | |
| npm `@rongjs/rong` | 0.6.2 | SSE types |

### Upgrading from 0.8

#### HarmonyOS backend renamed to `jsvm`

The backend binds HarmonyOS's `OH_JSVM_*` API (`libjsvm`, a V8), not ArkJS.
The `arkjs` name is left for real ArkTS bindings. No aliases are kept:

| 0.8 | 0.9 |
|---|---|
| crates `rong_arkjs`, `rong_arkjs_sys` | `rong_jsvm`, `rong_jsvm_sys` |
| features `arkjs`, `primary-arkjs` (in `rong`, `rong_test`, every module crate) | `jsvm`, `primary-jsvm` |
| `rong::arkjs` | `rong::jsvm` |
| `HarmonyArkJS`, `ArkJSRuntime`, `ArkJSContext`, `ArkJSValue`, `ArkJSValueType` | `JSVM`, `JSVMRuntime`, `JSVMContext`, `JSVMValue`, `JSVMValueType` |
| `cargo make check-arkjs-ohos` / `clippy-arkjs-ohos`, `ENGINE=arkjs` | `check-jsvm-ohos` / `clippy-jsvm-ohos`, `ENGINE=jsvm` |

#### Host functions take `Fn`

A host function can now be called again while a call of it is still
running: by itself, or by script it calls (a callback that uses the same
API, a visitor, an emitter emitting from a handler). In 0.8 the nested call
threw `TypeError: Not JS Function`. To make this sound, `JSFunc::new`,
`ClassSetup::method`, `static_method`, `new_func` and `Constructor::new`
take an `Fn` instead of an `FnMut`.

- Only closures that mutate a capture stop compiling, with
  `error[E0525]: expected a closure that implements the Fn trait`. Plain
  functions, `#[js_class]` methods and closures that only read their
  captures are unaffected.
- To fix it, wrap a captured number or flag in a `Cell`
  (`let n = Cell::new(0)`, `n.set(n.get() + 1)`), and a captured collection
  or struct in a `RefCell` (`v.borrow_mut()`). End every borrow before the
  function calls into script.
- `Constructor::call` takes `&self`. The hidden marker types `KFnMut` and
  `KAsyncFnMut` are renamed `KFn` and `KAsyncFn`.

#### `Held<T>` replaces `gc_mark`

A JS value that a host object kept from Rust (a listener, a signal's reason,
a body, a cached getter result) used to be rooted, so a value that led back
to its holder was never collected. On JavaScriptCore any held value kept its
whole context alive. This affected `AbortController`, `EventTarget`
listeners, `CustomEvent`, `Request`/`Response` bodies and signals,
`WritableStream`, `(De)CompressionStream`, `CryptoKey`, `Rong.spawn` and
Worker handlers.

- New `Held<T>` stores the value in a runtime-wide JS `WeakMap` keyed by an
  owner object, so the engine keeps it exactly as long as the owner is
  reachable and can collect cycles through it. API: `Held::new(owner, v)`,
  `Held::unowned(ctx, v)` then `adopt(owner)`, `get(ctx) -> Option<T>`
  (`None` once the owner is gone) and `set(ctx, v)`.
- `JSClass::gc_mark_with` and `#[js_method(gc_mark)]` are removed. Implement
  `JSClass::adopt(&self, owner)` / `#[js_method(adopt)]` instead; it is
  called once when the instance object is created, to hand unowned `Held`
  values to it.
- Module APIs that now take the context or changed shape:
  `AbortSignal::new()` (no context), `AbortSignal::reason(ctx)`,
  `AbortReceiver::recv(ctx)` (plus `aborted()` when the reason is not
  needed, and `keep_signal(&object)` for a receiver that outlives its
  signal), `EventEmitter::has_listeners(ctx, key)` /
  `get_listener(ctx, key)`, `WritableStream::get_writer(ctx)` and
  `Request::new(ctx, ..)`.
- A closure that needs its own object takes `This<JSObject>` instead of
  capturing it. `Rong.spawn` tasks use `ctx.spawn_task` and stop with the
  context.

#### `Intl` crates and features

`Intl` and its time zone data moved out of QuickJS into engine-neutral
crates, so any engine without its own `Intl` can use them.

- `rong_quickjs_intl` → `rong_intl` (`intl/`), `rong_quickjs_tz` →
  `rong_intl_tz` (`intl/tz/`).
- `rong` features: `quickjs-intl-system-tzdb` → `intl`; the bundled tz
  database for Android and HarmonyOS is `intl-bundled-tzdb` (`quickjs-intl`
  is gone). `rong_quickjs`'s own `intl-bundled-tzdb` is removed.
- Configuration moves from `rong::quickjs::intl` to `rong::intl`
  (`configure`, `set_settings`, `settings`, `set_reporter`, `IntlData`,
  `IntlSettings`, `HourCycle`, `ICU4X_VERSION`). `rong::quickjs::intl` keeps
  only `init`. Prefer the new `rong::intl::install` (see below).

#### `rong_rt` SSE API

`rong_rt::sse` errors are `SseError { kind, message, response }` instead of
`String`, and connections take `SseConnectOptions::with_method`,
`with_body` and `with_idle_timeout`.

### New features

#### Intl

- `rong::intl::install(ctx, data, settings)` installs `Intl` on whichever
  engine is primary. An engine with its own `Intl` (JavaScriptCore) keeps it
  and `data` is never called, so a host no longer picks an `init` per
  platform. The `intl` feature also builds with only `jscore`.
- HarmonyOS's JSVM, whose V8 is built without ICU, gets the same `Intl` via
  `rong::jsvm::intl::init`. Without it there is no `Intl`,
  `toLocaleString` ignores the locale and `localeCompare` compares code
  units.

#### QuickJS baseline JIT

- An opt-in Cranelift baseline JIT, enabled with `rong`'s `quickjs-jit`
  feature and controlled through `rong::quickjs::jit` (`init`,
  `set_enabled`, `stats`, `is_supported`, `JitConfig`, `JitStats`). Hot
  functions are compiled to native code on `x86_64` and `aarch64` (Windows,
  macOS, Linux, Android, HarmonyOS). Elsewhere, including iOS,
  `is_supported()` is `false` and code keeps running in the interpreter.
  Builds without the feature contain no JIT hooks and no Cranelift.

#### Timers

- `rong_timer` keeps one queue per context, ordered by due time and then by
  creation, and follows the HTML timer rules: extra arguments reach the
  callback, delays convert as WebIDL `long`, delays are clamped to 4 ms
  beyond five nested levels, an interval survives a throw (the error is
  reported), and a callback may clear its own timer. A batch never runs a
  timer cleared by an earlier callback, and a timer created by a callback
  waits for the next batch.
- One deviation, documented: an interval's next run is
  `max(now, due + period)`, so it neither drifts nor catches up after a
  stall. HTML measures from the end of the callback.
- A host can drive the queue itself. `init_with(ctx, TimerOptions { host,
  tasks })` takes a `TimerHost` that supplies the clock, is told when to
  wake (`wake_at`), names each timer's owner and may defer an owner's timers
  (`earliest`, asked again after `policy_changed`). The host then calls
  `TimerRegistry::run_due`. Rong's own driver uses the same interface.
- `TimerClass::Host` timers are scheduled from Rust with their own ids and
  are never clamped or throttled; `clear_owner` and `cancel` end them.
- `queueMicrotask` is available on every engine; a throw is reported, not
  turned into a rejection.
- `rong_core` adds `MonotonicTime` and `TimeOrigin` (`JSRuntime::now`, the
  origin of `performance.now`) and the `TaskHost` trait, which tells Rong how
  a host runs the tasks it schedules and where their errors go.

#### Encoding

- `TextDecoder` supports every encoding in the Encoding standard (GBK,
  gb18030, Big5, Shift_JIS, EUC-KR, EUC-JP, ISO-2022-JP, the single-byte
  encodings, UTF-16LE/BE, x-user-defined) through `encoding_rs`. Labels and
  `encoding` names follow the standard. Note: this adds a few hundred KB of
  CJK tables to every build that includes `rong_encoding`.
- `TextDecoder.decode(input, { stream: true })` keeps an incomplete trailing
  UTF-8 sequence for the next call; a call without `stream` flushes it as
  U+FFFD, or throws `TypeError` when `fatal`. `decode` also accepts a
  `DataView`.
- New `install_data_view_access(ctx)` and `data_view_bytes(&object)` read
  the bytes a `DataView` covers. `rong_encoding` and `rong_crypto` now share
  them.

#### Memory usage statistics

- `JSRuntime::memory_usage()` returns a `MemoryUsage` with heap and
  allocator figures. Worker pools can be sampled with
  `Worker::memory_usage`, `Rong::memory_usage`,
  `PinnedWorker::memory_usage` and `PinnedRong::memory_usage` (plus
  `*_blocking` variants and `PinnedRong::{worker, workers}`). A pool returns
  one `JSResult` per worker, in worker-id order.
- Sampling can walk the whole heap, so use it for tests, diagnostics or a
  periodic gauge, not on every frame or call.
  - QuickJS: `used_bytes`, `allocated_bytes`, `object_count`, and
    `limit_bytes` when a memory limit is set.
  - JavaScriptCore built from source: `used_bytes`, `allocated_bytes`,
    `external_bytes` (already included in `used_bytes`) and `object_count`.
    Apple's system framework has no public API for this and returns `None`.
  - JSVM: `used_bytes`, `allocated_bytes`, `limit_bytes` and
    `external_bytes` (not included in `used_bytes`).

#### HTTP and SSE

- `Rong.SSE` accepts `method`, `body` (string, `ArrayBuffer` or
  `Uint8Array`) and `idleTimeoutMs`, after which a silent stream counts as
  dropped. A caller's header replaces the default of the same name, so
  `Accept: text/event-stream` is sent only when the caller sets no
  `Accept`.
- `Rong.SSE` errors carry `code` and a stable `reason` (`http_status`,
  `content_type`, `connection_failed`, `stream_failed`, `request_timeout`,
  `idle_timeout`, `access_denied`). A refused response is available on
  `error.data` as `{ status, statusText, headers, body, bodyTruncated }`,
  with the body capped at 64 KiB.
- `rong_rt` retries a connection that is reset or aborted while it is
  opening (TCP or TLS handshake) twice, after 150 ms and 400 ms. No request
  bytes have been sent at that point, so every method is retried. Refusals,
  timeouts and certificate errors still fail immediately, and the request's
  timeout and abort apply to all attempts.

#### Other additions

- `JSRuntime::run_engine_timers` is public, for threads that own a runtime
  outside Rong's workers. Call it on that thread, outside any `JSContext`
  call, and again within the delay it returns; without it JavaScriptCore
  never collects on its own schedule there.
- `JSRuntime::run_gc` runs a full collection on JSVM and on source-built
  JavaScriptCore (Windows, Linux), where it used to do nothing.
- `jscore-rejection` on `rong` (`rejection-spi` on `rong_jscore`) reports
  unhandled promise rejections on Apple's system framework through a private
  API. It is off by default because App Store review can reject private API;
  enable it only in builds that are not shipped there.
- New `Promise::settled(ctx, result)` creates an already fulfilled or
  rejected Promise without spawning a task.
- A storage I/O failure caused by a full device carries
  `reason: "storage_full"`, so a host can free space and retry.
- `rong-typegen` accepts `"namespaces": "module"` to emit each `js_api!`
  namespace as `export interface X` in the generated module instead of in
  `declare global`. The default, `"global"`, is unchanged. In module mode,
  third parties augment an interface with
  `declare module "<pkg>" { interface Lx { … } }`.

### Behaviour changes

These change what existing JavaScript observes.

- `btoa` and `atob` work on binary strings, one code unit per byte, as in
  browsers. `btoa("é")` is now `"6Q=="` (it was the base64 of UTF-8), and a
  code unit above 0xFF throws `InvalidCharacterError`. `atob` returns bytes
  as Latin-1 code units instead of decoding UTF-8, accepts ASCII whitespace
  and missing padding, and throws `InvalidCharacterError` (was `TypeError`)
  for malformed input.
- `TextDecoder` throws `RangeError` (was `TypeError`) for an unknown label,
  including `""`, which used to be accepted. Labels are trimmed; `fatal`,
  `ignoreBOM` and `stream` are converted with ToBoolean; `null` options mean
  defaults. A BOM is skipped only at the start of a stream, which matters
  for a decoder reused across calls. `TextEncoder.encode(null)` encodes
  `"null"`.
- `Blob` and `File` `text()` drop a leading BOM and replace invalid UTF-8
  with U+FFFD; they used to reject with `E_INVALID_DATA`. `Request` and
  `Response` `text()` and `json()` also drop a leading UTF-8 BOM.
- `Blob` and `File` `text()`, `arrayBuffer()` and `bytes()` return an
  already-settled Promise, so they work in hosts without a task executor.
  Reactions now run in the current microtask checkpoint instead of after the
  next task.
- Converting a JS string to a Rust `String` follows USVString rules on every
  engine: each lone surrogate becomes one U+FFFD, and surrogate pairs are
  kept. QuickJS produced three U+FFFD, and JavaScriptCore could fail. This
  affects `TextEncoder`, `btoa` and every host API that takes a string.
- `Rong.SSE`: network failures use `E_NETWORK` (was `E_IO`) and timeouts
  `E_TIMEOUT`. A non-2xx status or a wrong content type fails at once and is
  never retried, including on reconnect; any 2xx opens the stream and 204
  ends it. A server's `retry:` value now outlives the stream it came on.
  `requestTimeoutMs` bounds only the wait for the response head; an open
  stream used to be cut after 60 s by default, and after 120 s of
  silence.
- `Intl.DateTimeFormat` output now matches V8 and JavaScriptCore much more
  closely. Each date component is written in the requested style (in 0.8,
  `{weekday: 'short', month: 'numeric'}` wrote `Thu, Dec 3, 2026` and a
  2-digit year wrote 2026). Gregorian patterns come from CLDR's
  availableFormats, as with ICU (German `{year, month: '2-digit', day:
  '2-digit'}` is `05.01.2026`, not `05.01.26`). `dateStyle` / `timeStyle`
  use CLDR's style patterns (Korean `2026. 7. 4.`, Japanese `8時00分00秒`,
  pt-BR `4 de jul. de 2026, 14:00`). The flexible day period writes no
  "midnight", and zh-Hant uses zh's day periods.
- JavaScriptCore moves to WebKit a6331649580b, which no longer detects
  cycles when converting arrays to strings: an array that contains itself
  throws `RangeError` from `toString`, `join` and `toLocaleString` instead
  of printing the cycle as empty.
- A promise that Rust awaits as the result of its own call (`eval_async`,
  `JSFunc::call_async`, `enqueue_js_invoke`) is no longer also reported as
  an unhandled rejection: an async function that throws reaches the caller
  only.

### Fixes

#### JSVM (HarmonyOS)

- Values kept by Rust past the native call that created them now keep
  pointing at the same value. Before, a kept handler could end up calling a
  different, older function after its handle slot was reused.
- Instances of different classes no longer pass `instance_of` for each
  other; classes are identified by an id on the constructor.
- Functions created with `JSFunc::new` are freed once unreachable; they
  leaked with their closure.
- Rust-driven work outside a native call no longer accumulates handles, so a
  loop of Rust-driven calls no longer grows the heap without bound.
- Contexts of one runtime can be dropped in any order, and while the engine
  runs. Dropping a context while a later one lived aborted the process
  (`v8::Context::Exit(): Cannot exit non-entered context`).
- A closed env's late work can no longer reach freed host functions, and no
  `FinalizationRegistry` cleanup can enter a destroyed env. Both crashed the
  app (SIGSEGV), for example when a dev bundle reload tore down a page. A
  host function passed to another env still dies with its own env.
- `run_engine_timers` pumps V8's task queue, which runs the memory reducer,
  incremental marking and `FinalizationRegistry` callbacks.
- Fatal, out-of-memory and refused-reference reports go to HiLog under the
  tag `Rong` instead of stderr.
- `Hash` for a value covers only its context, since JSVM has no identity
  hash and equality is StrictEquals.
- On HarmonyOS, time zones come from the system ICU when the app sandbox
  hides `/system/etc/zoneinfo`; every named zone used to throw
  `no time zone database` unless the tz copy was bundled. The default zone is
  the device setting: a bare `CST` used to resolve to US Central, so a device
  set to Asia/Shanghai printed 02:05 UTC as 20:05 instead of 10:05.

#### JavaScriptCore

- Source builds run JSC's collection timers and incremental sweeper, so
  collections hand memory back and Rong's workers reclaim dropped contexts on
  their own. A context dropped after a collection that freed nothing could
  keep its heap indefinitely.
- On Linux, the bytecode bridge is compiled with the same configuration as
  the JSC library (source artifacts now ship `cmakeconfig.h`). A layout
  mismatch made running cached bytecode smash the stack.
- On source builds, a `JSContext::handle_scope` holds the VM's API lock, so
  calls made inside it are a single VM entry. On Windows, reading 40,000
  values back after a call took 2.6 s and now takes 50 ms in a scope. Promise
  jobs queued inside a scope run when it closes.
- A `handle_scope` of one runtime opened inside a scope of another runtime
  on the same thread no longer aborts the process.

#### Other fixes

- A host function or constructor called after its context closed throws
  `the context this function belongs to has closed` instead of aborting the
  process.
- A function created with `JSFunc::new_once` that is called from inside its
  own call throws `OnceFn had been called`.
- After a storage I/O failure the store reopens on the next call; it used to
  refuse every write until the process restarted.
- `console` detects circular references by comparing values along the
  current path instead of hashing them.
- A context's timer queue is emptied at shutdown, before its values, so
  pending callbacks never keep the context alive.
- `rong_crypto` reports a `DataView` whose `buffer` is not an
  `ArrayBuffer` with the generic "must be an ArrayBuffer or an
  ArrayBufferView" `TypeError`.

### Build and tooling

- JSC artifacts are updated by a pull request that changes
  `javascriptcore/sys/webkit-ref`. The "Build JSC artifacts" workflow builds
  the stale targets, uploads them to a release named
  `jsc-artifacts-webkit-<commit>-<revision>` without replacing existing
  assets, and commits the `webkit-artifacts.tsv` rows back to the pull
  request. CI's `jsc-pins` job fails while the two disagree. The manual
  workflow inputs are removed.
- Downloaded JSC artifacts are cached per checksum under
  `<cache>/<target>/<sha256 prefix>/`, so changing a pin downloads the new
  artifact instead of reusing the cached one.
- The QuickJS build finds the Android NDK toolchain on Apple Silicon hosts.

## [0.8.0] - 2026-11-22

Crate releases: `rong_core`, `rong`, `rong_quickjs`, `rong_jscore`,
`rong_arkjs`, `rong_modules`, `rong_cli` and every module crate at 0.8.0;
`rong_macro` and `rong_typegen` at 0.7.0. Argument conversion becomes strict,
which changes behaviour for existing embedders, so `rong_core` leaves the
`^0.7` range and each crate depending on it moves with it; `rong_macro` moves
because its derived code needs the new `rong_core`. `rong_rt` and the `*_sys`
crates are unchanged. Host errors can be instances of an embedder-registered
class and carry `reason` and `detail`.

### Errors

- `JSContext::register_error_class(name, constructor)` makes host errors with
  that `name` instances of an embedder class on every engine: the error is
  built as `new constructor(message)`, so `instanceof` holds and the engine
  records a stack, and `code`, `reason`, `detail` and `data` are set on it.
  Registering `"Error"` covers every `HostError::new`. The constructor is held
  by the context, so replacing the global does not change it; a constructor
  that throws falls back to the built-in error.
- JavaScriptCore no longer builds a host error from an arbitrary global
  constructor of the error's name; like QuickJS and ArkJS it uses only the
  built-in error types (`Error`, `TypeError`, `RangeError`, `ReferenceError`,
  `SyntaxError`, `EvalError`, `URIError`). Use `register_error_class` for
  anything else. QuickJS gains `EvalError` and `URIError`.
- `HostError` has optional `reason` (a short stable string) and `detail`
  (free-form text), set with `with_reason` and `with_detail` and read with
  `reason()` and `detail()`. They become own, non-enumerable `reason` and
  `detail` properties of the JS error, absent when unset, and survive a JS
  rethrow converted back with `into_host_in`.
- `RongJSError` boxes its `HostError`, so `JSResult` stays small.

### Strict conversion

- Converting a JS value to `String`, `bool`, `f64` or an integer type through
  `FromJSValue` (host-function parameters, `JSObject::get`, `eval`, call
  results, `#[derive(FromJSObject)]` fields) accepts only that JS type. A
  string no longer comes from `undefined` or `42`, an integer no longer comes
  from `1.5`, `NaN` or a value out of range (no truncation, no wrapping), and
  an `i64`/`u64` takes a safe integer or a BigInt that fits.
- A refusal is a `TypeError` (`RangeError` for an integer out of range).
  For a host-function argument the code is `E_INVALID_ARG` and the message
  names the position and the field: `argument 1 must be a string, got
  undefined`, `` argument 2: `url` must be a string, got number ``,
  `` argument 2: `url` is required ``. `data` carries `argument`, `path`,
  `expected` and `got`. Outside arguments the codes are `E_TYPE`,
  `E_OUT_OF_RANGE` and `E_MISSING_PROPERTY`.
- `Coerced<T>` opts back into JavaScript conversion: `Coerced<String>` runs
  `ToString`, `Coerced<i32>`/`Coerced<u32>` truncate and wrap like `ToInt32`/
  `ToUint32`. `JSValue::to_string_coerced()` formats any value.
  `RongJSError::at_argument`, `at_field`, `at_index` and `is_value_mismatch`
  let custom `FromJSValue` impls locate a refusal the same way.
- Web APIs whose parameters are `DOMString`, `USVString` or `ByteString` keep
  their standard conversion through `Coerced<String>`: `URL`,
  `URLSearchParams`, `Headers` (including init records), `FormData`, `atob`,
  `btoa`, `TextEncoder`, `TextDecoder`, `Event`, `CustomEvent`,
  `DOMException`, `File`, `Blob` parts, `Request` input and body, `Response.redirect`
  and the `console` labels. Rong's own APIs (`Rong.*`, storage, file system,
  commands, Redis, S3, SQLite) are strict.
- `Vec<T>`, `JSObject`, `JSArray`, `JSFunc`, `JSArrayBuffer`, `AnyJSTypedArray`,
  `JSTypedArray<T>`, `JSSymbol` and `JSDate` refuse the wrong kind of value as
  a type mismatch too: `argument 1 must be an array, got object`
  (`E_INVALID_ARG`, `data.argument`) instead of `E_NOT_ARRAY` "Not JS Array",
  `E_NOT_FUNCTION`, `E_NOT_TYPED_ARRAY` or `E_TYPE` "Not JS Object"; fields
  and array elements name their path (`` `items[2]` ``).
- `#[derive(FromJSObject)]` decides a field is absent from the property
  lookup itself, so a nested object missing a required field is reported with
  its full path (`` `inner.url` is required ``) instead of being taken as an
  absent `Option` or `#[js_default]` field, or reported as `` `inner` is
  required ``. `RongJSError::is_property_not_found` no longer matches a
  nested missing-field refusal.
- `Coerced<f64>` and `Coerced<bool>` use the strict conversion of the plain
  type, with the same error and location; `Coerced<i32>`/`Coerced<u32>`
  refuse a non-number and `Coerced<i64>`/`Coerced<u64>` a value that is
  neither a number nor a BigInt the same way (`must be a number, got string`).
- `undefined` means omitted everywhere: an own property whose value is
  `undefined` takes the `#[js_default]` default, as an absent one does and as
  `Optional<T>` and `Option<T>` already treat it. `null` is a value except for
  `Option<T>` (where it is `None`), so `#[js_default]` and `Optional<T>`
  refuse it for a non-nullable type.
- `JSTypedArray<T>` given a non-typed-array names its kind (`must be a
  Uint8Array, got number`); `JSClassRef<T>` and `#[js_class(clone)]` types
  report `must be a Foo instance`; `JSBytes`/`Bytes` report `must be a JSBytes
  instance`; `#[js_union]` lists its alternatives (`must be a string or a
  number`); `#[js_numeric_enum]` lists its values (`must be one of Read (0),
  Write (1), got 7`). All are type mismatches with the argument position or
  field path.
- `JSContext::new_error_value` and `throw_named_error` (and `throw_type_error`
  and the other `throw_*` helpers) build an instance of the class registered
  for the name, like host errors. `JSErrorFactory::new_error` still builds the
  engine's built-in error.
- ArkJS: `Coerced<String>` fails when `ToString` throws (a Symbol, a throwing
  `toString`) instead of returning `""`, as on QuickJS and JavaScriptCore.
- `assert.ok(0.5)` passes; it truncated the number before.

### Types

- The `logic-web` typegen profile declares `Rong.SSE` (`RongSSE`,
  `RongSSEOptions`, `RongSSEEvent`), so Logic code can use it without a cast.
  `RongSSE` is an `AsyncIterableIterator<RongSSEEvent>` with `next()`,
  `return()` and `[Symbol.asyncIterator](): this`.
- `rong_typegen` maps `Coerced<T>` to the type of `T`.

## [0.7.1] - 2026-11-18

Crate releases: `rong_quickjs_sys` 0.7.0 and `rong_quickjs` 0.7.1. QuickJS
moves to QuickJS-NG v0.18.0, and a dropped QuickJS runtime is now freed.
`rong` and the module crates pick this up through their `^0.7` requirement on
`rong_quickjs`.

### QuickJS

- Upgraded the bundled QuickJS-NG runtime from v0.15.1 to v0.18.0.
  `rong_quickjs_sys` moves to 0.7.0 because the raw bindings changed: the
  interrupt handler receives the `JSContext`, and `JS_NewArrayBuffer` takes
  `max_len` and a realloc callback instead of a free callback.
- An ArrayBuffer made from a `Vec<u8>` can be resized by
  `ArrayBuffer.prototype.transfer(newLength)`.
- A runtime that had a context is freed once its contexts and values are
  dropped; it used to leak until the process exited.
- Dropping a value from a thread-local destructor at thread exit no longer
  aborts the process.

## [0.7.0] - 2026-11-13

Crate releases: `rong_core`, `rong`, `rong_quickjs`, `rong_jscore`,
`rong_arkjs`, `rong_modules`, `rong_cli` and every module crate at 0.7.0.
`rong_core` changes the engine trait (`JSRuntimeImpl::install_interrupt`), so
it leaves the `^0.6` range and each crate depending on it moves with it;
`rong_rt`, `rong_macro`, `rong_typegen` and the `*_sys` crates are unchanged.
An evaluation is reported as interrupted only when the engine aborted it or a
request ended its wait, a thrown value prints what was thrown, read without
running script, and host calls into JavaScript run their promise jobs right
away. Module crates also pick up fixes merged since their last release (the
`Optional<JSValue>` `undefined` handling and docs.rs metadata).

### Engines

- `JSRuntimeImpl::install_interrupt` takes the new `rong_core::InterruptSignal`
  instead of the bare flag, and a preempting engine asks
  `InterruptSignal::should_abort` from its hook. An engine crate implementing
  the trait must be built against this `rong_core`.
- `RongJSError::from_thrown_value`, `JSProxy::new` and `JSProxy::target`
  require `JSObjectOps` on the value type. Every engine value implements it.
- JavaScriptCore: `Object.getPrototypeOf(Proxy)` is `Function.prototype`, as
  the language specifies. It was the engine's untracked `Proxy` constructor,
  whose proxies `JSProxy` and `is_proxy` did not recognise.

### Fixed

- `rong_core`: a `JSFunc` called from Rust runs the promise jobs it queued
  when the outermost host call returns, like a browser's microtask checkpoint
  after a callback. They waited for the worker's 50 ms fallback drain, which
  capped an awaited host-callback loop at 20 rounds per second.
- `rong_arkjs`: the checkpoint after a function call is left to core. ArkJS
  ran one after every call, including calls made from inside a native
  function, so continuations ran while JavaScript was on the stack.
- `rong_core`: `eval`, `eval_async` and `compile_to_bytecode` report
  `E_INTERRUPTED` only when the engine aborted the JavaScript. A script that
  threw or returned as an interrupt request arrived keeps its own error or
  value; the next evaluation is still rejected while the request holds. On
  cooperative engines (ArkJS, system JavaScriptCore without `interrupt-spi`)
  an evaluation in flight when a request arrives therefore no longer returns
  `E_INTERRUPTED`.
- `rong_core`: an abort whose request was cleared before the evaluation
  returned is reported as `E_INTERRUPTED` instead of the engine's raw
  termination error.
- `rong_core`: while `eval_async` waits on its promise, an interruption
  request ends it with `E_INTERRUPTED`, on every engine, and a promise that
  settles first gives its own outcome. It used to wait on: a promise whose
  continuation the engine aborted never settles, so the evaluation never
  returned. JavaScript the engine aborts meanwhile does not by itself change
  the result.
- `rong_core`: a thrown value prints what was thrown instead of "JavaScript
  threw a value": `TypeError: bad input` for an `Error`, the value for a
  non-empty string, a number or a boolean. Any other thrown value keeps the
  placeholder.
- `rong_core`: describing a thrown value runs no script. `name` and `message`
  are read through built-ins captured when the context is created, only as
  data properties holding a string; an accessor is not called, and a Proxy
  thrown or on the prototype chain is not looked into. An object inheriting
  from `Error.prototype` counts as an `Error` on every engine.

### Testing

- The on-device test generator registers a test under its `#[cfg]` gates, so
  the OHOS device crate builds again.
- The `worker_stack` tests that call JavaScript deeper than the engine default
  are not run on HarmonyOS, where the JSVM stack limit is fixed.
- `cargo make clippy-arkjs-ohos` passes again.

## [0.6.12] - 2026-10-29

Crate releases: `rong_core` 0.6.5, `rong_rt` 0.6.4, `rong_quickjs` 0.6.3 and
`rong` 0.6.4. Async host functions no longer overflow the engine's stack
limit on HarmonyOS, engine features become additive so one binary can run
QuickJS beside its platform engine, and a failed HTTP request names its cause.
`rong` 0.6.4 requires `rong_core` 0.6.5, `rong_rt` 0.6.4 and `rong_quickjs`
0.6.3; other crates pick up the fixes through their existing `^0.6`
requirements.

### Engines

- `rong` engine features are additive: `quickjs`, `jscore` and `arkjs` can be
  linked into one binary. Each enabled engine has a typed module,
  `rong::quickjs`, `rong::jscore` and `rong::arkjs`, with the full alias set
  (`RongJS`, `JSRuntime`, `JSContext`, `JSValue`, `JSObject`, `JSArray`, ...).
- The root aliases, `#[js_class]` and module crates bind one primary engine:
  `jscore`, else `arkjs`, else `quickjs`. New mutually exclusive
  `primary-quickjs`, `primary-jscore` and `primary-arkjs` features pin it.
  Single-engine builds are unchanged.
- A secondary engine is bare: `#[js_class]`, the `FromJSValue`/`IntoJSObject`
  derives and the module crates (console, timers, http, worker, ...) are
  implemented for the primary engine only. Drive a secondary engine through
  its own module, e.g. `rong::quickjs::JSContext`.
- `rong_quickjs` exports its raw bindings as `rong_quickjs::sys`.

### Fixed

- `rong_core`: `Promise::from_future` boxes the host future before it holds
  it. A large async host future was stored inline in its task, so polling it
  ran far below where the engine was created, and JS calls it made back into
  the engine (`JSON.stringify` on a payload) hit the engine's stack limit.
  On HarmonyOS the JSVM limit is fixed about 984 KiB below where the VM was
  created, whatever stack the thread has, and a 119 KB `lx.cloud.invoke`
  future failed every object payload with `RangeError: Maximum call stack
  size exceeded`.
- `rong_rt`: a failed request reports the error's cause chain, so a refused
  connection says whether DNS, the address guard, the socket or TLS refused
  it, e.g. `request failed: client error (Connect): Connection reset by peer`.

## [0.6.11] - 2026-10-24

Crate releases: `rong_core` 0.6.4, `rong_quickjs` 0.6.2, `rong_worker` 0.6.1,
`rong_command` 0.6.2, and `rong_stream` 0.6.1. QuickJS sizes its stack limit
from the thread it runs on and asks for 8 MiB worker threads, and spawning
many tasks at once is no longer quadratic. `rong_quickjs` and `rong_worker`
need `rong_core` 0.6.4 for the new `JSRuntimeImpl::THREAD_STACK_SIZE`. Other
crates pick up the changes through their existing `^0.6` requirements.

### Runtime

- A QuickJS runtime sizes its stack limit from the thread it is created on:
  half of the stack left below that point, instead of QuickJS's fixed 1 MiB.
  In debug builds an async host function's future is polled hundreds of KiB
  below its JS caller, so a host function that called back into JavaScript
  there (`JSON.stringify` on a payload, say) failed with `RangeError: Maximum
  call stack size exceeded` while the thread had stack to spare. On threads
  smaller than about 2 MiB the limit is now lower than before, so runaway
  recursion throws instead of overflowing the thread. The default stays where
  the platform cannot report the thread's stack, and on the main thread under
  musl and OHOS, whose libc reports only the part mapped so far. The limit is
  capped at 256 MiB, so an unlimited stack rlimit still ends runaway
  recursion with `RangeError`.
- New `JSRuntimeImpl::THREAD_STACK_SIZE` (defaults to `None`): the stack for
  the threads rong spawns to run an engine. Shared and pinned pool workers
  and the JS `Worker` module's threads use it. QuickJS asks for 8 MiB, so JS
  recursion on its workers runs about 4× deeper before `RangeError`; other
  engines keep Rust's 2 MiB default, because an 8 MiB thread made
  JavaScriptCore on Windows about 100× slower per call.
- `new Worker(...)` throws instead of panicking when its thread cannot be
  started.
- Spawning context-owned work (async host functions, `setTimeout`, ...) no
  longer rescans the context's whole task list on every spawn to drop
  finished tasks; it sweeps once the list has doubled. A burst of spawns that
  have not run yet was quadratic: 10 000 `setTimeout` calls in one script
  took 1.2 s to register on macOS and long enough on Windows debug builds to
  fail the timer tests. Now 0.15 s. The child-process and readable-stream
  task lists got the same change.

## [0.6.10] - 2026-10-17

Independent crate releases: `rong_core` 0.6.3, `rong_event` 0.6.1, and
`rong_abort` 0.6.3. An explicit `undefined` passed to an optional host API
parameter now behaves like an omitted argument. Other crates pick up the
`rong_core` change through their existing `^0.6` requirement.

### Functions

- `Optional<T>` parameters treat an explicit `undefined` as an omitted
  argument, as JS default parameters do: `f(undefined)` now yields
  `Optional(None)` instead of converting `undefined` to `T` (which failed with
  `Not JS Object` for object parameters such as options bags). `null` is
  unchanged and still goes through `T`'s conversion. This applies to every
  host API with an `Optional` parameter; for example `Rong.sleep(undefined)`
  now resolves immediately like `Rong.sleep()` instead of throwing. The
  `GetParam` impl for `Optional<T>` now requires `V: JSTypeOf`, which every
  bundled engine already satisfies.
- `AbortSignal.prototype.reason`'s setter stores the assigned value even when
  it is `undefined`.
- `EventEmitter.prototype.removeAllListeners(undefined)` keeps removing only
  the listeners of the event named `"undefined"`, as in Node; only a call
  with no arguments clears every listener.

## [0.6.9] - 2026-10-13

Independent crate releases: `rong_rt` 0.6.3, `rong_http` 0.6.4, and
`rong_modules` 0.6.2.

### HTTP

- New opt-in `network-observer` feature on `rong_rt`, `rong_http`, and
  `rong_modules`: `rong_rt::http::set_network_observer` receives every
  request sent through the shared client (`fetch`, `Rong.SSE`, download,
  upload, and direct `rong_rt::http` calls) as start, request-body chunk,
  response head, response-body chunk, and exactly one end event under one
  request id. A redirect hop links to the previous one through
  `redirected_from`; the previous hop's head carries the status and
  `Location`. Body chunks are the bytes off the connection, teed without
  buffering, so what the app receives is unchanged.
- A request denied by a network access guard reports a start and an end with
  `NetworkOutcome::Blocked`, including `fetch` redirects the guard rejects.
- One request's events may arrive on different threads: the start on the
  sender's thread (the JS thread for `fetch`), the rest on executor threads.
  Callbacks must hand off and never block.
- Each request carries an owner: `rong_rt::http::scope_network_owner` (or
  `sync_scope_network_owner`) for Rust callers, `rong_http::set_network_owner`
  for a JS context's `fetch` and `Rong.SSE`. It is captured when the request
  starts, so it survives the hop to the I/O executor and every redirect.
- Without the feature nothing is compiled in; with it and no observer
  installed, a request pays one atomic load.
- Body chunks arrive as `NetworkBodyChunk { id, chunk, at }`, where `at` is
  the monotonic instant the chunk was observed.
- `NetworkRequestTag::insert_into` attaches a kind and owner to a request
  sent with `rong_rt::http::send*`, which otherwise reports kind `Other`.
- Observers can be unit-tested with synthetic events:
  `NetworkRequestStart::new`, `NetworkResponseHead::new`,
  `NetworkBodyChunk::new`, `NetworkRequestEnd::new`, and
  `NetworkRequestId::from_u64` build every event; `NetworkEvent::id` returns
  the request an event belongs to.

## [0.6.8] - 2026-09-29

Independent crate release: `rong_arkjs` 0.6.2.

### ArkJS

- A class instance that Rust keeps stays the same object. Instances built
  from Rust came back as bare local handles, so once the creating call
  returned, a kept one pointed at whatever reused its slot:
  `controller.signal` returned an unrelated object with no
  `addEventListener`, and cloning it could crash. Instances now hold a
  reference like every other value Rust keeps.

## [0.6.7] - 2026-09-29

Independent crate release: `rong_arkjs` 0.6.1.

### ArkJS

- `new AbortController()` no longer crashes HarmonyOS. Inside a JS
  constructor, every class instance built from Rust reused the constructor's
  `this`, so the AbortSignal that the controller's constructor creates took
  over the controller's object, and the controller's own data went to an
  orphan object the GC freed. Reading `controller.signal` then used freed
  memory. An instance of another class built inside a constructor now gets
  its own object.

## [0.6.6] - 2026-09-24

Independent crate releases: `rong_core` 0.6.2, `rong_jscore` 0.6.1, and
`rong` 0.6.3.

### JavaScriptCore

- Workers now reclaim dropped contexts and idle garbage on Apple's system
  framework. JavaScriptCore runs its full collections, its heap sweeping and
  its other deferred work from timers on the thread's CFRunLoop, which Rong's
  workers never ran, so a dropped context stayed allocated, along with most
  garbage that allocation-driven eden collections do not free. Shared and
  pinned workers now service those timers while idle and right after each
  task, using public CoreFoundation API only. A retired context goes within
  seconds instead of never.
- Source/JSCOnly builds are unchanged: their timers run on WebKit's own run
  loop, which Rong cannot drive, so dropped contexts there still wait for
  allocation to trigger a full collection. The `rong_jscore` README says so.
- An embedder that runs a JavaScriptCore runtime on its own thread, outside
  Rong's workers, must run that thread's CFRunLoop to get the same effect.
- `JSRuntime::run_gc` documents that it does nothing on JavaScriptCore and
  ArkJS.

### Engine interface

- `JSRuntimeImpl` gains `run_engine_timers`, defaulting to `None` (no
  deferred work), so existing engine implementations are unaffected.

### Testing

- `tests/gc.rs` checks that shared and pinned workers reclaim dropped
  contexts, counting host-object drops, and that an idle worker collects
  garbage in a live context, watching WeakRefs (`tests/unit/gc.js`). Both run
  on QuickJS and on Apple's JavaScriptCore.
- The test scripts also run `rong_core`'s unit tests.

## [0.6.5] - 2026-09-24

Independent crate release: `rong_timer` 0.6.1.

### Timer

- `setTimeout` no longer drops callbacks. When a one-shot timer expired, its
  expiry was queued for the context thread, but the task that started the
  timer could unregister it first, so the callback was skipped without a
  trace. It happened most with a zero delay (an
  `await new Promise((r) => setTimeout(r, 0))` loop hung within a few
  thousand iterations) and when many timers were due together. Once the
  expiry is queued, only the callback dispatcher removes the entry, after it
  runs the callback. `clearTimeout` still wins over a queued expiry.
- Jobs queued by a `setTimeout` or `setInterval` callback, such as the
  reactions to a promise it resolves, now run right after the callback. On
  QuickJS they waited for the worker's periodic job pump (up to 50 ms), so
  each `await` on a timer took that long.

## [0.6.4] - 2026-09-24

Independent crate releases: `rong_abort` 0.6.2, `rong_http` 0.6.3, and
`rong_quickjs` 0.6.1.

### Abort

- A used `AbortSignal` no longer crashes QuickJS at the next GC. Every JS
  object of a signal marked the signal's shared reason and listeners, and a
  signal had several — `controller.signal` built one per read, `abort()`
  another — so a cycle pass freed them early and the process aborted on
  `p->ref_count > 0`. `AbortController` now creates its signal object once;
  `controller.signal` returns that same object every time, as the platform
  requires.
- `AbortReceiver::gc_mark_with` is deprecated: the watch channel owns the
  reason, and marking it per receiver freed it early.

### HTTP

- A `Request` keeps the caller's `AbortSignal` object (`request.signal` is
  `init.signal`) and marks only it, instead of marking the signal's shared
  state again through a copy. A `Response` no longer marks the abort reason
  its watch channel owns, which a cloned `Response` shares.
- `fetch` rejects with a `TypeError` when a request's signal cannot be read,
  instead of running without its abort wiring.

### QuickJS

- `run_gc` no longer prints `run gc` in debug builds.

### Testing

- The test host can provide `gc`, which the runtime exposes as `test.gc()`
  beside `test.args` and `test.attach`. `UnitJSRunner` provides it, so a case
  can collect while it still holds the objects it checks — the only moment a
  QuickJS cycle pass traverses them.

## [0.6.3] - 2026-09-23

Independent crate releases of the dependency refresh below.

### Dependencies

- Refresh direct Rust dependencies across the workspace and the standalone
  Harmony smoke test, including `syn` 3, `redb` 4.3, `redis` 1.7, `zstd` 0.14,
  `base64` 0.23, and `dirs` 7. Adapt the macro and type generator to the
  `syn` 3 receiver API.
- Bump the affected Rust crates independently: `rong`, `rong_rt`,
  `rong_typegen`, `rong_http`, and `rong_storage` to 0.6.2; and `rong_macro`,
  `rong_quickjs_sys`, `rong_jscore_sys`, `rong_arkjs_sys`, `rong_cli`,
  `rong_compression`, `rong_encoding`, `rong_s3`, and `rong_url` to 0.6.1.
- Keep the S3 test fixtures on `s3s` 0.14.1, the newest release compatible
  with the workspace's Rust 1.95 minimum.

### Docs

- Every crate whose public API needs a JS engine now tells docs.rs to build
  with `quickjs`. Without one, rustdoc cannot see `rong::JSContext` and the
  build fails — which is why 14 of the module crates have a red docs.rs page
  today. `rong_crypto` 0.6.0 → 0.6.1 so its page rebuilds; the other twelve
  carry the metadata from their next publish onward, since docs.rs cannot
  rebuild a version in place.

### CI

- Host verification batches `cargo test` (core integration tests, module
  crates, then isolated `rong_timer`) instead of one invocation per file or
  crate, and Unix core tests reuse the clippy dev profile instead of a
  second `--release` compile.
- Pull requests skip the macOS Intel `jscore-source` consumer; `master` and
  manual dispatch still run it. macOS jobs prefer Xcode libclang over
  Homebrew LLVM when present.

### Core

- `rong` re-exports `TaskScope`. The scope methods reached embedders already,
  being inherent on `JSContext`, but the type did not, so a scope could only
  be opened and cancelled inside one function — never stored, which is what
  one scope per request needs.

## [0.6.2] - 2026-09-11

Independent crate and npm releases: first publish of `rong_crypto` 0.6.0,
plus `rong_core` 0.6.1, `rong_abort` 0.6.1, `rong_http` 0.6.1,
`rong_modules` 0.6.1, `rong_typegen` 0.6.1, and `@rongjs/rong` 0.6.1.

### Crypto

- First public `rong_crypto` module. `rong_crypto::init` installs
  `globalThis.crypto` with a Web Crypto subset: `getRandomValues`,
  `randomUUID`, SHA-1/256/384/512 digest, HMAC sign/verify, AES-GCM
  (96-bit IV, 128-bit tag) and AES-CBC encrypt/decrypt, PBKDF2 and HKDF
  derivation, and `raw` / oct JWK import/export. Asymmetric algorithms and
  AES-CTR/AES-KW are recognized and rejected with `NotSupportedError`.
- `rong_modules` adds an optional `crypto` feature, also included in `all`.

### Core

- Embedders can open a `TaskScope` on a context (`begin_task_scope`,
  `enter_task_scope`, `cancel_task_scope`). Host promises created while a
  scope is current can be abandoned as a group: their tasks abort, held
  resources drop, and unsettled promises never run their continuations.

### Abort

- A dropped `AbortSignal` parks its receivers instead of spinning. Fetch
  abort bridges no longer pin a JS worker at full CPU after the signal is
  gone.

### HTTP

- Fetch's abort bridge ends when the transport drops its receiver (response
  done or gone), instead of outliving every request that carried a signal.

### npm

- `@rongjs/rong` 0.6.1 documents the crypto subset and `Storage.has`.
  `rong_typegen` 0.6.1 ships Crypto ambient types in the `logic-web`
  profile.

## [0.6.1] - 2026-09-09

Independent crate releases: `rong_rt` 0.6.1, `rong_command` 0.6.1, and
`rong_storage` 0.6.1.

### Runtime

- `rong_rt` validates resolved socket addresses before connect, so a hostname
  cannot pass the URI policy and then resolve to a forbidden IP when the
  connector opens the socket.

### Command

- `rong_command` can seal a per-context `ProcessAuthority`. Embedders bind
  `Rong.spawn` / `spawnSync` / `$` to a live host grant through
  `init_with_authority`. The authority is checked before parameters are decoded,
  on every retained child or shell handle, and while children run. Revocation
  terminates the process tree. `init()` stays unrestricted for simple embeddings
  and `rong_modules`. A second `init_with_authority` on the same context is
  rejected.

### Storage

- `Storage.has(key)` reports whether an exact key exists without reading or
  deserializing the stored value. Prefix neighbors such as `foo` and `foobar`
  are distinct.

## [0.6.0] - 2026-07-19

Rong 0.6.0 adds bounded JavaScript execution, cross-engine interruption
capability reporting, and the first public release of `@rongjs/test`. It also
hardens worker termination, upgrades QuickJS-NG, and adds dedicated guidance
for runtime embedders. All publishable Rong Rust crates and all repo-maintained
`@rongjs` npm packages are aligned at version 0.6.0 for this release.

### Execution deadlines and interruption

- Added `call_with_timeout` for shared and pinned Rong pools, plus
  `TaskHandle::join_with_timeout` for previously spawned tasks. Blocking hosts
  can use the corresponding `call_blocking_with_timeout` methods.
- Deadlines cover worker selection, queueing, and execution. Queued timeouts do
  not interrupt the task ahead of them; running timeouts interrupt JavaScript,
  return `E_TIMEOUT`, and clear only their own request before worker reuse.
- Added thread-safe `InterruptHandle` access from runtimes and workers, stable
  `E_INTERRUPTED` errors, and typed `InterruptMode::{Cooperative, Preemptive}`
  capability reporting. QuickJS and source-built JavaScriptCore can preempt
  non-yielding code. Apple system JavaScriptCore opts in with
  `jscore-interrupt`, while ArkJS reports cooperative interruption.

Use a task-scoped timeout when an entire Rong call must be bounded:

```rust
use std::time::Duration;
use rong::{Rong, RongJS, Source};

let rong = Rong::<RongJS>::builder().shared().build()?;
let value: i32 = rong
    .call_with_timeout(Duration::from_secs(1), |runtime, _receiver| async move {
        runtime.context().eval(Source::from_bytes("21 * 2"))
    })
    .await?;
```

Use `Worker::interrupt_mode()` before promising hard preemption to callers,
and use `interrupt_handle()` only for host-managed cancellation that cannot be
expressed as a task deadline.

### Worker termination

- Made JavaScript `Worker.terminate()` interrupt non-yielding code on
  preemptive engines and return promptly on every engine.
- Worker threads that outlive the bounded shutdown grace are detached and
  reported through termination statistics instead of occupying the host
  blocking pool indefinitely. Graceful completion remains separate from forced
  termination.

### JavaScript testing

- Added the zero-dependency `@rongjs/test` package with sequential async cases,
  nested suites and hooks, strict matchers, skipped cases, structured reports,
  and optional host lifecycle events.
- The author-facing API is `describe`, `test`, `test.skip`, `beforeEach`,
  `afterEach`, and `expect`. The package deliberately does not provide `it`, a
  callback-style `done`, timers, file discovery, mocks, or snapshots.
- Rong's JavaScript unit suites now use the same framework across QuickJS,
  JavaScriptCore, and the ArkJS device path.

Install and register tests as an ECMAScript module:

```bash
npm install --save-dev @rongjs/test@0.6.0
```

```js
import { describe, expect, test } from "@rongjs/test";

describe("URL", () => {
  test("parses the host", () => {
    expect(new URL("https://example.com/path").host).toBe("example.com");
  });
});
```

Loading test source only registers cases. After evaluation, the embedding host
must execute the registry and consume its JSON-compatible report:

```js
const report = await globalThis.__RONG_TEST__.run();
if (report.failed > 0) {
  // Convert failed cases into the host's process or protocol status.
}
```

Classic-script embedders can resolve `@rongjs/test/runtime`, evaluate it before
test source, and then call the same controller. Hosts remain responsible for
source loading, TypeScript transformation, overall deadlines, interruption,
console capture, and context teardown.

### Engines, tooling, and documentation

- Upgraded the bundled QuickJS-NG runtime from v0.13.0 to v0.15.1.
- Kept engine resources alive until retained JavaScript values release their
  native handles, so values can be dropped safely after their originating
  context and runtime handles are released.
- Added the `rong-runtime-embedder` agent skill for runtime setup, module
  capability selection, worker pools, timeouts, interruption, and teardown.
  `@rongjs/rong-skill` now ships three installable skills.
- Added a user-facing JavaScript testing guide and refreshed the project website
  with the new package, current MSRV, runtime capabilities, keyboard-accessible
  code tabs, metadata, and a custom 404 page.

## [0.5.2] - 2026-07-17

Rong 0.5.2 is a correctness and lifecycle patch release across the shared
runtime, all three JavaScript engine adapters, and built-in modules. It also
hardens CLI and example behavior and improves release automation.

### Runtime and I/O reliability

- Bound context-owned async work—including Rust-backed promises, cron and timer
  callbacks, `Rong.sleep()`, iterator jobs, invoke queues,
  `AbortSignal.timeout()`, and workers—to explicit cancellation and drain during
  context shutdown. Lifecycle ownership no longer depends on temporary callback
  handles, and iterator and `AbortSignal.any()` context cycles are removed.
- Made context and runtime services safe to replace and shut down exactly once
  without invalidating live references or overlapping service and plain-state
  type namespaces.
- Enforced response deadlines and hardened resumed downloads by validating
  partial-content metadata and ensuring destination writes complete.

### Engine and binding consistency

- Preserved source metadata and thrown JavaScript errors across evaluation and
  compilation paths, and aligned array, object, property, deletion, and symbol
  behavior across the QuickJS, JavaScriptCore, and ArkJS adapters.
- Rejected out-of-range narrow integer conversions and preserved signed
  millisecond timestamps when converting dates before the Unix epoch.
- Made optional fields generated by the binding macros accept JavaScript
  `null` and `undefined` consistently.

### Built-in module reliability

- Fixed text encoding into sliced destination views and character boundaries,
  lazy native stream receivers, signed filesystem timestamps, and URL query
  normalization for empty and prefixed inputs.
- Tightened Fetch-compatible validation and state handling for headers,
  request and response bodies, methods, redirects, status metadata,
  `FormData`, cloning, and consumed-body tracking.
- Validated S3 expiration, list, range, and existence behavior without hiding
  transport failures; preserved large SQLite numeric parameters instead of
  saturating them.
- Preserved `BigInt`, non-finite numbers, negative zero, and `undefined` in
  storage and worker message flows where JSON-only transport previously lost
  their type or value.

### CLI and examples

- Fixed CLI script execution when top-level `await` appears alongside async
  declarations, restored class-instance round trips in the Point example, and
  dispatched example worker tasks to every intended worker exactly once.

### Release automation

- Rust publishing now paces uploads and retries transient crates.io rate-limit,
  server, and network failures with bounded exponential backoff.
- Coordinated product releases now create only the product `vX.Y.Z` tag by
  default; package-level tags are reserved for standalone package releases.

## [0.5.1] - 2026-07-12

### S3

- Added dynamically resolved namespaces to host-injected S3 clients. Resolvers
  run before every network-capable operation, including operations on lazy
  `S3File` references, and fail closed on empty prefixes, resolver errors, or
  out-of-namespace list responses.

## [0.5.0] - 2026-07-11

Rong 0.5.0 is a forward-only release focused on generated TypeScript quality,
explicit per-context module capabilities, and secure host-managed Redis and S3
clients. It also raises the Rust MSRV to 1.95 and refreshes the supported
dependency stack.

### Module registry

- Added a static, dependency-aware `rong_modules` registry for selecting a
  validated module subset per JavaScript context. Module requests fail before
  initialization when unavailable, runtime dependencies are explicit Cargo
  feature dependencies, `init(ctx, names)` is the least-privilege default, and
  `init_all(ctx)` explicitly opts into the full compiled surface. Repeated
  registry calls skip modules already initialized in that context. Existing
  `init(ctx)` callers must use `init_all(ctx)` to preserve the previous full
  initialization behavior, or pass an explicit module set to `init(ctx, names)`.

### Host-injected Redis and S3 clients

- Added host-managed Redis client injection with fixed or dynamically resolved
  namespaces. Namespaced clients reject empty prefixes and raw commands, and
  subscriptions retain the namespace resolved when they are created.
- Added host-managed S3 client injection with fixed namespaces. Host-provided
  credentials, endpoints, regions, buckets, and addressing settings are locked
  against JavaScript overrides.

### Type generation and binding macros

- Added the published `rong_typegen` package, combining the shared binding
  metadata library with the `rong-typegen` CLI for generating TypeScript
  declarations directly from Rust source. The same tooling supports independent
  downstream runtimes and includes a versioned, DOM-free `logic-web` profile
  with standard runtime APIs such as
  `fetch`, URL, events, buffers, streams, timers, and console.
- Made the published `fs`, `s3`, `sqlite`, `storage`, and `url` declarations
  canonical generated outputs, with CI drift checks and explicit
  canonical/curated policy. Removed unverified generated snapshots that were
  not compared with the published type surface.
- Removed SQLite's hand-authored type prelude. SQLite parameter, value, and row
  aliases now live in the Rust `js_api!` declaration and are generated into the
  published package without weakening the previous types.
- Added `js_api!` as the single source for namespace runtime registration,
  namespace TypeScript augmentation, and TypeScript-only aliases. Downstream
  runtimes can target their own namespace interface and global object without
  depending on `@rongjs/rong`.
- Redesigned the binding macro surface without compatibility aliases, with one
  consistent class model, explicit untagged and numeric enum bindings,
  namespaced field metadata, and precise TypeScript signature overrides.
- Added generated TypeScript aliases for untagged Rust value unions.
- Made binding metadata fail closed for unknown or incompatible options,
  duplicate exports, unsupported generic bindings, unresolved namespace
  functions, malformed CLI configuration, and stale generated outputs.

### CI and toolchain

- Raised the workspace MSRV to Rust 1.95 to match the current SQLite and S3
  dependency floors, while validating both MSRV and latest-stable Rust in CI.
- Hardened CI with read-only permissions, commit-pinned actions, deterministic
  TypeScript 7 installs, fixed runner images, explicit timeouts, and consolidated
  host jobs that reuse setup and build artifacts without reducing coverage.
- Restored `rong_sqlite` to workspace release validation and made npm version
  bumps update package lockfiles together with their package manifests.

## [0.4.1] - 2026-06-10

Rong 0.4.1 is a focused patch release for the timer module and the
JavaScriptCore engine path. It publishes `rong_timer`, `rong_jscore`, and
`rong_jscore_sys` at 0.4.1; other crates are unchanged and continue to resolve
through their `0.4` requirements. The release also lands the repo-level
release tooling and website automation used to ship it.

### Timer

- Fixed an internal `rong_timer` interval scheduler bug that could run delayed
  `setInterval` ticks back-to-back instead of coalescing them.
- Reduced timing sensitivity in timer module tests.

### JavaScriptCore

- Rebuilt and repinned JavaScriptCore source artifacts for macOS, Linux, and
  Windows, including macOS linkage changes that avoid downstream rpath
  workarounds.
- Added runtime reporting for the source-built JavaScriptCore artifact revision
  so the active JSC source build can be identified at runtime.

### Release tooling

- Added independent Rust crate and npm package publishing controls for selecting
  releases by crate, package group, package family, or changed files.
- Added optional package-level git tags for independently published crates and
  npm packages.
- Added `--changed` selection to the publish script: crates are compared
  against their own latest package tags with internal version churn ignored,
  so partial-release plans reflect real code changes.
- Added publish drift detection (`--dry-run` warnings and `--check-drift`) for
  selected crates whose current version is already on crates.io, plus an
  informational pending-release-plan summary on `master` CI runs.
- Added an optional `product_release` input to the publish workflow that
  creates the repo-level product tag and a GitHub Release from the matching
  changelog entry after a successful publish.
- Added crates.io Trusted Publishing (GitHub OIDC) support to the publish
  workflow, with `CARGO_REGISTRY_TOKEN` as the fallback.
- Changed the release workflow from a monolithic product release flow to package
  publishing, with explicit `all`, `rust`, and `npm` scopes and
  maintainer-selected Rust package arguments, split into validation, Rust
  (macOS), npm (Linux), and product-release jobs.
- Changed Rust workspace manifests to use explicit per-crate versions, so
  package updates no longer force a full workspace version bump.
- Changed published-version checks in the publish script to query the crates.io
  sparse index for exact version matches instead of `cargo search`.
- The publish script now validates its crate list against the workspace's
  publishable members and fails fast on drift, and no longer treats files of
  nested crates (such as `quickjs/sys` under `quickjs`) as changes to the
  enclosing crate.
- Removed the final `NPM_TOKEN` release workflow path; npm publishing now relies
  only on npm Trusted Publishing.

### CI & website

- Updated CI maintenance settings to use Node 24-compatible GitHub Actions, pin
  Windows jobs to the `windows-2025-vs2026` runner image, and make Cargo
  registry downloads more resilient.
- Added the project website (Astro, GitHub Pages) with module API pages
  generated from `docs/api`, deployed automatically on doc changes and product
  releases, with the site version resolved from release tags.

## [0.4.0] - 2026-06-09

Rong 0.4.0 is the first official release. Compared with the 0.3.0 development
release, it adds the cross-platform JavaScriptCore source artifact path,
production release automation, `@rongjs` npm packages, agent skill packaging,
and the final pre-release runtime fixes.

### Highlights

- Unified Rust runtime API across QuickJS, JavaScriptCore, and ArkJS.
- Worker-pool execution model for shared runtimes and keyed long-lived runtimes.
- Built-in modules for timers, HTTP/fetch, filesystem, buffer, URL, events,
  storage, streams, command execution, compression, Redis, SQLite, S3, workers,
  cron, and related runtime APIs.
- JavaScriptCore can use the system framework on Apple platforms or pinned
  source-built JSCOnly artifacts on macOS, Linux, and Windows.
- Release automation publishes crates.io packages and repo-maintained npm
  packages under the `@rongjs` scope.

### Added

- Added source-built JavaScriptCore support with pinned WebKit/JSCOnly artifact
  metadata in `javascriptcore/sys/webkit-artifacts.tsv`.
- Added the manual `Build JSC artifacts` workflow to produce macOS, Linux, and
  Windows JSC artifacts and validate normal CI consumption.
- Added CI coverage for source-built JavaScriptCore consumers on macOS, Linux,
  and Windows.
- Added the in-process `rong_cron` module.
- Added HTTP download resume support through `DownloadOptions`.
- Added TypeScript package publishing for `@rongjs/rong`.
- Added installable agent skill packaging through `@rongjs/rong-skill`, with
  self-contained skill documents and generated API references.
- Added release automation for publishing crates, npm packages, repository tags,
  and GitHub Releases from a single maintainer-run workflow.
- Added npm Trusted Publishing support for GitHub Actions OIDC; npm publishing
  no longer uses token-based credentials in the release workflow.
- Added selectable release scopes for maintainer runs: `all`, `rust`, and `npm`.
- Added path-aware npm package validation for TypeScript types and skill assets.

### Changed

- Moved repo-maintained npm publishing from the previous owner scope to the
  `@rongjs` scope.
- Moved npm package sources from root-level `rong_types` and `skill` directories
  to `packages/rong_types` and `packages/skill`.
- Split CI into scoped jobs so docs-only changes avoid the Rust/JSC host matrix,
  while npm package changes still validate package generation.
- Expanded host CI coverage to QuickJS on Windows, Linux, and macOS; system
  JavaScriptCore on macOS; and source-built JavaScriptCore consumers on macOS,
  Linux, and Windows.
- Improved release scripts to publish packages in dependency order, tolerate
  crates.io index propagation delays, skip already-published package versions
  during recovery, and resume interrupted publish runs.
- Updated CI, release scripts, version bumping, contributor docs, and PR
  templates for the `packages/` layout and release scopes.
- Removed the filesystem access guard from the filesystem module API.

### Fixed

- Fixed HTTP download redirect, timeout, abort, resume, and network-access guard
  behavior in `rong_rt`.
- Fixed `AbortSignal.timeout()` so Rust subscribers are notified correctly.
- Fixed ArkJS property value protection.
- Fixed array and object operation normalization across engines.
- Fixed package publish manifests and release verification for workspace crates,
  including `rong_rt` and `rong_cron`.
- Fixed version bump automation so internal crate names containing digits, such
  as `rong_s3`, are included in workspace dependency version sync.
- Removed the obsolete standalone `JSC Windows (source)` workflow path from the
  contributor and CI documentation.
- Resolved clippy warnings across the workspace and relaxed timing-sensitive
  timer tests.

## [0.3.0] - 2026-04-07

Initial development release of Rong.

- Unified multi-engine runtime surface across QuickJS, JavaScriptCore, and ArkJS.
- Worker-pool execution model for shared and pinned long-lived runtimes.
- Built-in runtime modules covering timers, HTTP, filesystem, buffer, URL, events,
  storage, streams, command execution, compression, Redis, SQLite, S3, and related
  host integration APIs.
- Runtime proxy APIs, including `JSProxy` support and cross-runtime proxy behavior.
- `rong_cli` for local runtime execution and REPL workflows.
