# Timer

Timer functions for callback-style scheduling.

## Callback Style

### setTimeout / clearTimeout

```javascript
const id = setTimeout(() => {
  console.log("runs after 1 second");
}, 1000);

clearTimeout(id); // cancel
```

### setInterval / clearInterval

```javascript
const id = setInterval(() => {
  console.log("runs every second");
}, 1000);

clearInterval(id); // stop
```

Both take extra arguments for the callback (`setTimeout(fn, ms, a, b)`) and share one id space of
positive integers. Timers run by due time, then in creation order. As in Node and Bun there is no
nesting clamp, so an `await` loop on `setTimeout(r, 0)` stays fast; an embedding host may turn on
the browser's (past five nested levels a timer waits at least 4 ms). A string handler throws a
`TypeError`.

### queueMicrotask

```javascript
queueMicrotask(() => console.log("before the next timer"));
```

A throw from the callback is reported as an uncaught exception, not a rejected promise.

### Embedding

A host with its own event loop drives the queue itself: `rong_timer::init_with` takes a
`TimerHost` (clock, wake-up, owners, throttling, the opt-in nesting clamp) and a `TaskHost` (how each callback runs); see the
crate README.

Known gap: the default task discipline drains microtasks with no budget, so a callback that
re-queues itself with `queueMicrotask` forever never yields. A host's `TaskHost` can bound it;
a budgeted default is a follow-up.

## Async / Sync Waiting

### `Rong.sleep(delay?)`

Asynchronously waits for a number of milliseconds or until a target `Date`.

```javascript
await Rong.sleep(100);
await Rong.sleep(new Date(Date.now() + 500));
```

Use this on hot runtime paths, in request handling, and anywhere blocking the current JS thread would be undesirable.

### `Rong.sleepSync(delay?)`

Synchronously blocks the current JS thread for the given number of milliseconds.

```javascript
Rong.sleepSync(25);
```

Use this only in tests, short scripts, startup-time work, or other paths where blocking is acceptable.
