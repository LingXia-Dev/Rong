# rong_timer

Timer APIs including standard callback timers plus Bun-aligned sleep helpers on `Rong`.

## JS APIs

- `setTimeout(callback, delay?, ...args)` — run a callback once after a delay; returns a positive id
- `setInterval(callback, delay?, ...args)` — run a callback every `delay` ms; returns a positive id
- `clearTimeout(id)` / `clearInterval(id)` — cancel either kind (one id space)
- `queueMicrotask(callback)` — run a callback as a microtask; a throw is reported, not a rejection
- `Rong.sleep(delay?)` — Bun-style async sleep; accepts milliseconds or a `Date`
- `Rong.sleepSync(delay?)` — Bun-style synchronous sleep; blocks the current thread

## Semantics

As HTML: timers run by due time, then creation order; delays convert as WebIDL `long`; past five
nested levels a timer waits at least 4 ms where the host opts in (`TimerHost::nesting_clamp`; off
for rong's own driver, so `await` loops on `setTimeout(r, 0)` stay fast, as in Node and Bun); an
interval runs again a period after its callback ends (no catch-up; at least 1 ms where the clamp
is off) and survives a throw. One
deviation: a string handler is a `TypeError`.

## Hosts

`init` drives timers on the context's task executor. A host with its own event loop calls
`init_with(ctx, TimerOptions { host, tasks })`: its `TimerHost` supplies the clock, hears when to
wake (`wake_at`) and then calls `TimerRegistry::run_due`; it names each timer's owner at creation
(`clear_owner` clears them together), may defer an owner's timers (`earliest`, asked again after
`policy_changed`) and turns on HTML's nesting clamp (`nesting_clamp`). A `TaskHost` runs each callback as one of the host's tasks and hears what it
throws. `TimerClass::Host` timers, scheduled from Rust, have ids script cannot reach and are never
clamped or throttled.

Hooks must not call back into the registry. A host-driven context has no `Rong.sleep`: it waits on
the task executor.
