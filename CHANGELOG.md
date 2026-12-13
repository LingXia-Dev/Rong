# Changelog

All notable changes to this project will be documented in this file.

The format is based on Keep a Changelog, and this project adheres to Semantic Versioning.

## [Unreleased]

## [0.9.0] - 2026-12-13

Crate releases: `rong_core`, `rong`, `rong_quickjs`, `rong_jscore`,
`rong_modules`, `rong_cli` and every module crate at 0.9.0; new crates
`rong_jsvm` and `rong_jsvm_sys` (replacing `rong_arkjs` and
`rong_arkjs_sys`), `rong_intl`, `rong_intl_tz` and `rong_quickjs_jit`, first
published at 0.9.0; `rong_macro` and `rong_typegen` at 0.8.0; `rong_rt` at
0.7.0; `rong_quickjs_sys` 0.7.1; `rong_jscore_sys` 0.6.2; npm `@rongjs/rong`
0.6.2. Host-held values move to `Held<T>`, host functions take `Fn`, and the
HarmonyOS backend is renamed `jsvm`, so `rong_core` leaves the `^0.8` range
and each crate depending on it moves with it. `rong_rt` changes its SSE API.
The release adds an engine-neutral ECMA-402 `Intl`, a baseline JIT for
QuickJS, an HTML-conformant timer queue a host can drive, full Encoding
standard support in `TextDecoder`, and many lifetime fixes for JSVM and
JavaScriptCore.

### Timers

- `rong_timer` keeps one queue per context, ordered by due time then
  creation. `setTimeout` and `setInterval` share one id space of positive
  ids that wraps past the largest `long` and skips live ids.
- HTML timer semantics: extra arguments reach the callback, delays convert
  as WebIDL `long`, delays are clamped to 4 ms past five nested levels, an
  interval survives a throw (the error is reported), and a callback may
  clear its own timer. A batch never runs a timer an earlier callback
  cleared, and a timer created by a callback waits for the next batch even
  when already due.
- An interval's next run is `max(now, due + period)`: no drift and no
  catch-up after a stall. HTML measures from the callback's end; this
  deviation is documented.
- A host can drive the queue: `init_with(ctx, TimerOptions { host, tasks })`
  takes a `TimerHost` that supplies the clock, hears `wake_at`, names each
  timer's owner and may defer an owner's timers (`earliest`, asked again
  after `policy_changed`); the host calls `TimerRegistry::run_due`. Rong's
  own driver is such a host on the context's task executor.
- `TimerClass::Host` timers are scheduled from Rust with their own ids and
  are never clamped or throttled; `clear_owner` and `cancel` end them.
- `queueMicrotask` on every engine; a throw is reported, not a rejection.
- `rong_core` gains `MonotonicTime` / `TimeOrigin` (`JSRuntime::now`, the
  origin for `performance.now`) and the `TaskHost` trait: how a host runs a
  task Rong schedules and where its errors go.
- A context's timer queue is emptied at shutdown, before its values, so
  pending callbacks never keep the context alive.

### Encoding

- Behaviour change: `btoa` and `atob` work on binary strings, one code unit
  per byte. `btoa("é")` is `"6Q=="` (it was the base64 of UTF-8), a code
  unit above 0xFF throws `InvalidCharacterError`, and `atob` returns bytes
  as Latin-1 code units instead of decoding UTF-8. `atob` is forgiving:
  ASCII whitespace and missing padding are accepted; malformed input throws
  `InvalidCharacterError` (it threw `TypeError`).
- `TextDecoder.decode(input, { stream: true })` holds an incomplete trailing
  UTF-8 sequence for the next call; a call without `stream` flushes it as
  U+FFFD (`TypeError` when `fatal`). The BOM is skipped only at the start of
  a stream: behaviour change for a decoder reused across calls. `decode`
  also accepts a `DataView`.
- `TextDecoder` decodes every encoding of the Encoding standard (GBK,
  gb18030, Big5, Shift_JIS, EUC-KR, EUC-JP, ISO-2022-JP, the single-byte
  encodings, UTF-16LE/BE, x-user-defined) through `encoding_rs`; labels and
  `encoding` names follow the standard. Size: `encoding_rs` brings its CJK
  decode tables, a few hundred KB of binary, in every build with
  `rong_encoding`.
- `TextDecoder` accepts every UTF-8 label after trimming whitespace and
  throws `RangeError` for any other label, including `""` (it threw
  `TypeError` and accepted `""`). `fatal`, `ignoreBOM` and `stream` are
  converted with ToBoolean, and `null` options are an empty dictionary.
  `TextEncoder.encode(null)` encodes `"null"`.
- Behaviour change: `Blob` and `File` `text()` decode like the Encoding
  standard: a leading BOM is dropped and invalid UTF-8 becomes U+FFFD; they
  rejected with `E_INVALID_DATA`.
- `Request` and `Response` `text()` and `json()` drop a leading UTF-8 BOM.
- A JS string converted to a Rust `String` is a USVString on every engine:
  each lone surrogate becomes one U+FFFD and pairs are kept. QuickJS gave
  three U+FFFD, JavaScriptCore could fail the conversion, and JSVM depended
  on the engine's UTF-8 output; `TextEncoder`, `btoa` and every host API
  taking a string see the fixed value. JavaScriptCore and JSVM now read
  UTF-16 code units.
- New `install_data_view_access(ctx)` and `data_view_bytes(&object)`: the
  bytes a `DataView` covers, read through `DataView.prototype` getters
  captured at module init. `rong_encoding` and `rong_crypto` share it instead
  of keeping their own copies.
- `rong_crypto`: a `DataView` whose `buffer` getter does not give an
  `ArrayBuffer` now throws the generic "must be an ArrayBuffer or an
  ArrayBufferView" `TypeError` instead of a DataView-specific one.

### Blob reads

- `Blob` and `File` `text()`, `arrayBuffer()` and `bytes()` return an
  already-settled Promise instead of spawning a task, so they work in a host
  without a task executor; reactions still run as microtasks, now in the
  current microtask checkpoint rather than after the next task.
- New `Promise::settled(ctx, result)`: a Promise fulfilled or rejected with a
  result already in hand, spawning nothing.

### Host-held values

- A JS value a host object kept from Rust (a listener, a signal's reason, a
  body, a sink, a cached getter result) rooted that value. A value that led
  back to its holder was never collected, and on JavaScriptCore any held
  value, even a number, kept its whole context alive: AbortController,
  EventTarget listeners, CustomEvent, Request/Response bodies and signals,
  WritableStream, (De)CompressionStream, CryptoKey, `Rong.spawn` and Worker
  handlers all pinned their context.
- New `Held<T>`: the value lives in a runtime-wide JS `WeakMap` keyed by an
  owner object, so the engine sees it exactly while the owner is reachable
  and collects cycles through it. Rust keeps only a slot id: no JS value, and
  the store does not keep its runtime alive.
  `Held::new(owner, v)`, `Held::unowned(ctx, v)` + `adopt(owner)`,
  `get(ctx) -> Option<T>` (`None` once the owner is gone), `set(ctx, v)`.
- Breaking: `JSClass::gc_mark_with` and `#[js_method(gc_mark)]` are removed.
  Classes implement `JSClass::adopt(&self, owner)` / `#[js_method(adopt)]`,
  called once when the instance object is created, to hand unowned `Held`
  values to it. QuickJS classes no longer register a mark function.
- Breaking, module APIs that now take the context because values are read
  through `Held`: `AbortSignal::new()` (no context), `AbortSignal::reason(ctx)`,
  `AbortReceiver::recv(ctx)` (new `aborted()` when no reason is needed),
  `AbortReceiver::keep_signal(&object)` for a receiver that reports the reason
  after its caller let go of the signal (`adopt(owner)`, `detached(ctx)`),
  `EventEmitter::has_listeners(ctx, key)` / `get_listener(ctx, key)`,
  `WritableStream::get_writer(ctx)`, `Request::new(ctx, ..)`.
- Closures that need their own object take `This<JSObject>` instead of
  capturing it; `Rong.spawn` tasks use `ctx.spawn_task` and stop with the
  context.

### HTTP

- `Rong.SSE` takes `method` and `body` (string, ArrayBuffer or Uint8Array), and
  `idleTimeoutMs`: an open stream that sends no bytes for that long counts as
  dropped. A caller header replaces the default of the same name, so `Accept:
  text/event-stream` is sent only when the caller sets no `Accept`.
- `Rong.SSE` errors carry `code` and a stable `reason` (`http_status`,
  `content_type`, `connection_failed`, `stream_failed`, `request_timeout`,
  `idle_timeout`, `access_denied`). A refused response is kept on `error.data`
  as `{ status, statusText, headers, body, bodyTruncated }`, the body capped at
  64 KiB. Timeouts are `E_TIMEOUT`; network failures `E_NETWORK` (was `E_IO`).
- An SSE status other than 2xx, or a wrong content-type, fails at once and is
  never retried, also on a reconnect; any 2xx opens the stream, and a 204 ends
  it. A server `retry:` value now outlives the stream it came on.
- `requestTimeoutMs` bounds only the wait for the response head: an open SSE
  stream used to be cut after 60 s by default, and after 120 s of silence.
- `rong_rt::sse`: `SseConnectOptions::with_method`, `with_body`,
  `with_idle_timeout`; errors are `SseError { kind, message, response }`
  instead of `String`.

### Storage

- A storage I/O failure caused by a full device carries
  `reason: "storage_full"` (`StorageFull`, `QuotaExceeded` or a zero-byte
  write), so a host can free space and retry. After any I/O failure the store
  reopens on the next call; it used to refuse every write until the process
  restarted.

### JavaScriptCore

- Fixed (source builds): a context dropped after a full collection that freed
  nothing kept its heap in a runtime that only runs its engine timers.
  JavaScriptCore sizes the full-collection timer by what the last full
  collection freed, and left it unarmed. Releasing a context now arms it.
- JSC artifacts are moved by a pull request that changes
  `javascriptcore/sys/webkit-ref` (WebKit commit and revision). "Build JSC
  artifacts" then builds the stale targets, uploads them to the release
  `jsc-artifacts-webkit-<commit[:12]>-<revision>` without ever replacing an
  asset, commits the `webkit-artifacts.tsv` rows to the pull request and runs
  CI on it. CI's `jsc-pins` job fails while the pins and `webkit-ref`
  disagree. The manual inputs (`webkit_ref`, `release_tag`, `target`) are gone.
- The source backend keeps each downloaded JSC artifact under
  `<cache>/<target>/<sha256 prefix>/`, so changing the pin in
  `webkit-artifacts.tsv` downloads the new artifact instead of building against
  the one already cached. A tree installed straight into `<cache>/<target>/` is
  used when nothing is pinned or `RONG_JSC_DOWNLOAD=0`.
- JavaScriptCore artifacts move to WebKit a6331649580b. JSC no longer detects
  cycles when converting arrays to strings: an array that contains itself throws
  a RangeError from `toString`, `join` and `toLocaleString` instead of printing
  the cycle as empty.
- The bytecode bridge is compiled the way WebKit compiled the library: as the
  JSCOnly port, with the build's `cmakeconfig.h` read first, which source JSC
  artifacts now ship. It used to see WebKit's defaults instead (the Mac or
  Windows port, the JIT on a C-loop Linux library, no `HAVE(MMAP)`); on Linux
  that laid `CachePayload` out 8 bytes smaller than the library, and running
  bytecode smashed the stack. An artifact without `cmakeconfig.h` builds the
  bytecode stub (or fails under `RONG_JSC_REQUIRE_BYTECODE=1`).
- `JSRuntime::run_gc` on source-built JavaScriptCore (Windows, Linux) runs a
  synchronous full collection and sweep; it did nothing. It clears stale stack
  words first, so a context dropped just before the call is not kept alive by
  them.
- Source-built JavaScriptCore runs JSC's collection timers and incremental
  sweeper: `run_engine_timers` cycles WTF's run loop of the VM's thread, which
  nothing drove before. Collections there used to mark only, never handing
  blocks back, and a dropped context waited for allocation pressure; Rong's
  workers now reclaim it on their own.
- Source-built JavaScriptCore holds the VM's API lock for a
  `JSContext::handle_scope`, so the engine calls Rust makes inside one are a
  single VM entry. On Windows each outermost entry and exit touches every
  page of the thread's stack (JSC's `preCommitStackMemory`), so a host that
  read thousands of values back after a call spent seconds there: 40,000
  values on an 8 MiB thread took 2.6 s, and take 50 ms in a scope. Promise
  jobs queued inside a scope run when it closes, as after an outermost call.
- A `handle_scope` of one runtime opened inside a scope of another, on one
  thread, no longer aborts the process when the outer runtime is used inside
  it: the inner scope now releases the outer runtime's lock until it closes,
  as a native call does, so only one VM's lock is held at a time.
- `jscore-rejection` on `rong` (`rejection-spi` on `rong_jscore`) reports
  unhandled promise rejections on Apple's system framework too, through the
  private `JSGlobalContextSetUnhandledRejectionCallback`. Off by default: App
  Store review can reject private API, so enable it in builds that are not
  shipped there (development, test).
- A promise Rust awaits as the result of its own call is handled by that
  await, on every engine: `eval_async`, `JSFunc::call_async` and the
  `enqueue_js_invoke` queue attach their handlers before the rejections of
  the call are delivered, so an async function that throws reaches the
  caller alone, not the rejection tracker too. Before, `call_async` and the
  queue reported it unhandled on every engine (then handled later where the
  engine says so), and `eval_async` did on JavaScriptCore. A promise Rust
  takes from `call` or `eval` and awaits only after a drain is still a late
  handler. Pending reports match their promise across the contexts of a
  runtime.

### Functions

- **Breaking:** a host function can be called again while a call of it is
  still running, by itself or by script it calls (a callback that uses the
  same API, a visitor, an emitter emitting from a handler). Before, the nested
  call threw `TypeError: Not JS Function`. To make that sound, `JSFunc::new`,
  `ClassSetup::method`, `static_method`, `new_func` and `Constructor::new`
  take an `Fn` instead of an `FnMut`: the function is stored shared, and each
  call holds it without borrowing the function object.
  - What stops compiling: a closure that changes one of its captures
    (`error[E0525]: expected a closure that implements the Fn trait, but this
    closure only implements FnMut`; the note names the variable). Functions,
    methods of `#[js_class]`, and closures that only read or call what they
    capture are unaffected.
  - The rewrite: a captured number or flag becomes a `Cell`
    (`let mut n = 0` → `let n = Cell::new(0)`, `n += 1` →
    `n.set(n.get() + 1)`, reads → `n.get()`); a captured collection or struct
    becomes a `RefCell` (`let mut v = Vec::new()` →
    `let v = RefCell::new(Vec::new())`, each use → `v.borrow_mut()`), with
    every borrow ended before the function calls into script.
  - `Constructor::call` takes `&self`. The hidden marker types `KFnMut` and
    `KAsyncFnMut` are now `KFn` and `KAsyncFn`.
- A function made by `JSFunc::new_once` that is called from inside its own
  call throws `OnceFn had been called`, as a later second call does, instead
  of `TypeError: Not JS Function`.
- The rule and its compile-time checks are documented, and tested, on
  `rong::function`.
- A host function or constructor called after its context closed throws
  `the context this function belongs to has closed` instead of aborting the
  process. JavaScriptCore can run a `FinalizationRegistry` cleanup from a
  run-loop timer after the context is gone.

### Intl

- `rong::intl::install(ctx, data, settings)` installs `Intl` on the primary
  engine, whichever it is: an engine with its own `Intl` (JavaScriptCore)
  keeps it and `data` is not called. A host no longer picks
  `rong::quickjs::intl::init` or `rong::jsvm::intl::init` per platform. The
  `intl` feature now also builds with only `jscore`.
- **Breaking:** `Intl` and its time zones are engine-neutral crates,
  `rong_intl` (was `rong_quickjs_intl`, under `quickjs/intl`) and
  `rong_intl_tz` under `intl/tz` (was `rong_quickjs_tz`), for any engine
  without an `Intl` of its own.
  - One `rong` feature, `intl` (was `quickjs-intl-system-tzdb`); the tz copy
    for Android and HarmonyOS is `intl-bundled-tzdb` (was part of
    `quickjs-intl`, which is gone).
  - Data and settings come from `rong::intl` (`configure`, `set_settings`,
    `settings`, `set_reporter`, `IntlData`, `IntlSettings`, `HourCycle`,
    `ICU4X_VERSION`); `rong::quickjs::intl` keeps only `init`. No old paths
    are kept: `rong::quickjs::intl::configure(..)` becomes
    `rong::intl::configure(..)`.
  - `rong_quickjs`'s `intl-bundled-tzdb` is gone; ask `rong` for it.
- On HarmonyOS, zones come from the system ICU (the NDK's `libicu.so`) when
  the app sandbox hides `/system/etc/zoneinfo`; before, every named zone,
  the host's own included, threw `no time zone database` unless the tz copy
  was bundled. The host's zone follows the device setting through ICU.
- HarmonyOS's JSVM gets the same `Intl` with `rong::jsvm::intl::init` under
  `intl`. Its V8 is built without ICU: no `Intl`, `toLocaleString` ignores
  the locale, `localeCompare` compares code units. `init` leaves a JSVM with
  its own `Intl` alone.
- On HarmonyOS, the zone `Intl` defaults to is the device setting, read from
  the system ICU first. Before, the process environment won: a bare `CST`
  resolved to US Central, so 02:05 UTC printed as 20:05 on a device set to
  Asia/Shanghai.
- `Intl.DateTimeFormat` writes each date component in the style asked for.
  Before, the widest text field sized the whole pattern: `{weekday: 'short',
  month: 'numeric', …}` wrote `Thu, Dec 3, 2026` (a month part of `Dec`,
  `NaN` to `Number`), a 2-digit year wrote 2026, a narrow month or a weekday
  of another width than the month took the month's width, and one 2-digit
  field padded the others. Now the month's kind picks the pattern, as in
  ICU's, and the weekday, era, month and 2-digit fields take their own
  widths, in `format`, the parts, the ranges and `resolvedOptions()`.
- `Intl.DateTimeFormat` in the Gregorian calendar picks its pattern for a
  set of components from CLDR's availableFormats, as ICU's pattern generator
  does for V8 and JavaScriptCore: de `{year, month: '2-digit', day:
  '2-digit'}` writes `05.01.2026` and `{year, month, day}` `5.1.2026`, a long
  month with a time takes the locale's "at" glue, and a field the locale
  lists no pattern for is appended as CLDR says. Before, ICU4X sized its own
  patterns by length (de wrote `05.01.26` for both).
- `dateStyle` and `timeStyle` in the Gregorian calendar write CLDR's style
  patterns and glue, as ICU: ko `2026. 7. 4.` (was `2026/7/4`), ja
  `8時00分00秒`, pt-BR `4 de jul. de 2026, 14:00`; an `hourCycle` other than
  the pattern's regenerates it from its skeleton, as V8 (ja long with h12
  writes `2026/1/5 午前11:02`).
- The flexible day period (`dayPeriod`, CLDR's `B`) writes no "midnight",
  names noon by the hour and minutes the pattern shows (es `{dayPeriod}` at
  12:46 is `del mediodía`), and zh-Hant uses zh's rules: zh-TW wrote am/pm
  (`上午`, `下午`) in place of `凌晨`, `中午` and `晚上`.

### JSVM

- `run_engine_timers` pumps the VM's task queue (`OH_JSVM_PumpMessageLoop`),
  running the heap work V8 posts there: the memory reducer, incremental
  marking steps and FinalizationRegistry callbacks. It is polled every second.
- **Breaking:** the HarmonyOS backend is named for what it binds, the
  `OH_JSVM_*` API (`libjsvm`, a V8), not ArkJS, ArkTS's own runtime, whose
  name stays free for real bindings. No aliases are kept:
  - crates `rong_arkjs` → `rong_jsvm`, `rong_arkjs_sys` → `rong_jsvm_sys`
    (directory `arkjs/` → `jsvm/`);
  - features `arkjs` → `jsvm` and `primary-arkjs` → `primary-jsvm`, in `rong`,
    `rong_test` and every module crate, and `rong::arkjs` → `rong::jsvm`;
  - types `HarmonyArkJS` → `JSVM`, `ArkJSRuntime` → `JSVMRuntime`,
    `ArkJSContext` → `JSVMContext`, `ArkJSValue` → `JSVMValue`,
    `ArkJSValueType` → `JSVMValueType`;
  - `cargo make check-arkjs-ohos` / `clippy-arkjs-ohos` → `check-jsvm-ohos` /
    `clippy-jsvm-ohos`, `ENGINE=arkjs` → `ENGINE=jsvm`.

- A value Rust keeps past the native call that created it keeps naming the
  same value. Values the backend created itself (every `JSFunc::new`
  function, eval and call results, new objects, class constructors) held only
  a handle scoped to that call; once it returned the slot was reused, so a
  kept handler could call a different, older function. Every value now takes
  a persistent reference when it is created, and clones and reads go through
  it; undefined, null, booleans and numbers are kept by value instead.
- Classes are told apart by an id kept on the constructor. The class table
  was keyed by a handle address that is reused, and type tags came from the
  finalizer's address, which release builds share between classes whose drop
  code compiles identically; instances of such classes passed `instance_of`
  for each other.
- A function made by `JSFunc::new` is freed once nothing holds it; it kept a
  strong reference to itself and leaked with its closure.
- Work Rust drives outside a native call no longer piles up handles. Each
  backend operation runs in its own handle scope; before, the handles it made
  stayed in the context's base scope for the context's life and kept what
  they named alive, so a loop of Rust-driven calls grew the heap without
  bound.
- Contexts of one runtime can end in any order, and a context can end while
  the engine runs. Each context stayed entered, with a handle scope open, for
  its whole life; V8 keeps both as a stack, so a context dropped while a later
  one lived aborted the process (`v8::Context::Exit(): Cannot exit non-entered
  context`). The outermost operation on a context now enters it and leaves it
  again. A context whose last value goes inside a finalizer or a call is
  destroyed once the thread leaves the engine: destroying it inside a
  collection freed what the collection still walked.
- `JSRuntime::run_gc` runs a full collection.
- Fatal, out-of-memory and refused-reference reports go to HiLog under the
  tag `Rong` instead of stderr, which a device does not collect.
- `Hash` for a value covers only its context: equality is StrictEquals and
  JSVM has no identity hash.
- A closed env's late work reaches no host function. V8 can run an env's
  `FinalizationRegistry` cleanups and `Atomics.waitAsync` settlements after
  JSVM freed its host callbacks, which crashed in
  `FunctionCallbackWrapper::Invoke`. Each env seals both at creation and they
  check the env is open; the sealed `FinalizationRegistry` keeps the
  standard's shape. A host function passed to another env still dies with
  its own env.
- No `FinalizationRegistry` cleanup can enter a destroyed env. Closing an env
  cancels every registration it holds and refuses new ones, cleanups already
  due run before `OH_JSVM_DestroyEnv`, and an env that could not be sealed or
  drained in time is kept (and logged) instead of destroyed. On HarmonyOS a
  dev bundle reload that tore down a page's envs could crash the app.

### Console

- Circular references are found by comparing values along the current path,
  not by hashing them.

### QuickJS

- Opt-in Cranelift baseline JIT compiler behind `rong`'s `quickjs-jit` feature
  (`rong_quickjs`'s `jit`), exposed at `rong::quickjs::jit` (`init`,
  `set_enabled`, `stats`, `is_supported`, `JitConfig`, `JitStats`). Hot normal
  bytecode functions are compiled to native code on `x86_64` and `aarch64`
  (Windows, macOS, Linux, Android, HarmonyOS); unsupported targets such as iOS
  report `is_supported() == false` and keep running in the interpreter. Builds
  without `quickjs-jit` compile QuickJS without JIT hooks or Cranelift.

### Runtime

- `JSRuntime::run_engine_timers` is public, for a thread that owns a runtime
  outside Rong's workers: call it on that thread, outside any `JSContext` call,
  and again within the delay it returns. Without it, JavaScriptCore never
  collects on its own schedule there.
- `rong_rt` HTTP: a connection reset or aborted while it is being opened (TCP
  or the TLS handshake) is tried again, twice, after 150 ms and 400 ms. No
  request byte has been sent then, so every method retries. A refusal, a
  timeout or a certificate error still fails at once, and the request's
  timeout and abort bound every attempt.
- Added cross-engine heap and allocator memory statistics via `MemoryUsage` and
  `JSRuntime::memory_usage(&self) -> Option<MemoryUsage>`, plus worker-pool
  sampling on `Worker::memory_usage`, `Rong::memory_usage`,
  `PinnedWorker::memory_usage`, and `PinnedRong::memory_usage` (with
  `*_blocking` counterparts, and `PinnedRong::{worker, workers}` /
  `rong::PinnedWorker`). Pool sampling returns one `JSResult` per worker in
  worker-ID order, so one failing worker does not hide the others. Sampling
  can walk the whole heap (QuickJS is O(heap)): use it for tests, diagnostics
  or a periodic gauge, not per frame or per call.
  - **QuickJS**: backed by `JS_ComputeMemoryUsage` (`used_bytes`,
    `allocated_bytes`, optional `limit_bytes` from `JS_SetMemoryLimit`, and
    `object_count`).
  - **JavaScriptCore (`jscore-source` / non-Apple `jscore`)**: backed by
    `JSGetMemoryUsageStatistics` (`used_bytes`, `allocated_bytes`,
    `external_bytes`, and `object_count`); `external_bytes` is already inside
    `used_bytes`, so do not add them. Apple's system
    `JavaScriptCore.framework` has no public heap-statistics C API and returns
    `None`.
  - **ArkJS**: backed by `OH_JSVM_GetHeapStatistics` (`used_bytes`,
    `allocated_bytes`, `limit_bytes`, and `external_bytes`); `external_bytes`
    is outside `used_bytes`.

### Types

- A `rong-typegen` downstream config takes `"namespaces": "module"` to emit
  each `js_api!` namespace interface as `export interface X` in the generated
  module instead of inside `declare global`. The default, `"global"`, leaves
  output unchanged. In module mode third parties augment an interface with
  `declare module "<pkg>" { interface Lx { … } }`, not `declare global`.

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
