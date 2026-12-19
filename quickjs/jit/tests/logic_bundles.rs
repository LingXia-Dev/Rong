//! Real-workload benchmark: application logic bundles under the interpreter and the JIT.
//!
//! Micro-benchmarks say what compiled code can do; this says what an application gets. It
//! loads each logic bundle named by `RONG_LOGIC_BUNDLES` (paths separated by `:`) into a fresh
//! runtime with stubbed host globals and drives the lifecycle a host would:
//!
//! 1. load: evaluate the host scripts and the bundle (module bodies, page registration);
//! 2. first run: launch the app, create every registered page, run `onLoad`/`onShow`/`onReady`,
//!    then call every action of every page once with an event-like payload;
//! 3. warm rounds: unload the pages, create them again and call every action several times.
//!
//! `load` + `first` is the cold number a user waits for; the median of the last third of the
//! rounds is the steady state. Each mode (`interp`, `jit`, `jit-deferred`) runs in its own
//! runtime; `jit-deferred` compiles its queue between rounds, as a host would when idle.
//!
//! The page and app registration the bundle calls (`__registerDefinedPage`, `__LX_CREATE_PAGE__`
//! and so on) comes from the host's own scripts when `RONG_LOGIC_HOST` names them (paths
//! separated by `:`, evaluated in order before the bundle): the benchmark then runs the same
//! data-update path a device does. Without it a minimal stand-in defined here is used. Timers
//! and the clock are virtual and `Math.random` is seeded, so every mode runs the same work and
//! prints the same `check`.
//!
//! Each JIT line ends with what compiling cost and how the hot functions were lowered
//! (`ssa` with values in registers, `frame` onto a frame in memory). Nothing is asserted
//! about time. To compare with a checkout from before `jit::compile_stats` existed, take
//! this file as first committed.
//!
//! ```text
//! RONG_LOGIC_BUNDLES=/path/a/logic.js:/path/b/logic.js \
//!   cargo test -p rong_quickjs_jit --release --test logic_bundles -- --ignored --nocapture
//! ```
//!
//! `LOGIC_ROUNDS` (default 40) and `LOGIC_REPEAT` (default 3, calls of each action per round)
//! size the warm phase, `LOGIC_MODES` (default `interp,jit,jit-deferred`) picks the modes and
//! `LOGIC_PASSES` (default 3) how many times each runs; the medians are printed.
//! `LOGIC_PAYLOAD` is a JSON object merged into the value every action is called with, to
//! steer a bundle's handlers (`{"count":200}`, say, for a longer list). `LOGIC_VERBOSE=1` adds every round's time and the most frequent failures of the page code,
//! which show what the stand-ins leave unanswered.

use rong::quickjs::jit;
use rong::{JSEngine, JSFunc, Source};
use std::time::{Duration, Instant};

/// Host globals a logic bundle expects, as stand-ins that do no I/O.
const HOST_JS: &str = r#"
(function () {
  const g = globalThis;
  const H = {
    app: null, pages: [], live: [], ids: 0,
    called: 0, threw: 0, resolved: 0, rejected: 0, pending: 0,
    created: 0, failed: 0, batches: 0, sum: 0, hostCalls: 0, logs: 0, payload: {},
  };
  g.__bench = H;

  // A virtual clock: reading it moves it, so a loop that waits for a deadline ends.
  let now = 1700000000000;
  let reads = 0;
  const RealDate = Date;
  class VirtualDate extends RealDate {
    constructor(...args) {
      if (args.length === 0) super(VirtualDate.now());
      else super(...args);
    }
    static now() {
      if ((++reads & 3) === 0) now += 1;
      return now;
    }
  }
  g.Date = VirtualDate;
  if (typeof g.performance === "undefined") g.performance = { now: () => VirtualDate.now() - 1700000000000 };

  let seed = 0x2545f491;
  Math.random = () => {
    seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
    return seed / 0x80000000;
  };

  // Pending timers, latest first, so the next one due is at the end. Finding it must cost
  // next to nothing: a scan in script here would be time the benchmark charges to the bundle.
  const timers = [];
  const live = new Map();
  let timerIds = 0;
  const queue = (timer) => {
    let lo = 0;
    let hi = timers.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      const other = timers[mid];
      if (other.at > timer.at || (other.at === timer.at && other.id > timer.id)) lo = mid + 1;
      else hi = mid;
    }
    timers.splice(lo, 0, timer);
  };
  const addTimer = (fn, ms, args, every) => {
    const delay = Number(ms) > 0 ? Number(ms) : 0;
    const timer = { id: ++timerIds, at: now + delay, fn, args, every: every ? Math.max(1, delay) : 0 };
    live.set(timer.id, timer);
    queue(timer);
    return timer.id;
  };
  // A cleared timer stays queued and is skipped when its turn comes.
  const dropTimer = (id) => {
    const timer = live.get(id);
    if (timer) {
      timer.fn = null;
      live.delete(id);
    }
  };
  g.setTimeout = (fn, ms, ...args) => addTimer(fn, ms, args, false);
  g.setInterval = (fn, ms, ...args) => addTimer(fn, ms, args, true);
  g.clearTimeout = dropTimer;
  g.clearInterval = dropTimer;
  if (typeof g.queueMicrotask === "undefined") g.queueMicrotask = (fn) => { Promise.resolve().then(fn); };
  if (typeof g.crypto === "undefined") {
    let uuids = 0;
    g.crypto = { randomUUID: () => `00000000-0000-4000-8000-${String(++uuids).padStart(12, "0")}` };
  }
  if (typeof g.structuredClone === "undefined") g.structuredClone = (v) => (v === undefined ? v : JSON.parse(JSON.stringify(v)));

  let horizon = now;
  // Runs the earliest timer due before the horizon; false when there is none.
  H.step = () => {
    for (;;) {
      const timer = timers[timers.length - 1];
      if (!timer || timer.at > horizon) return false;
      timers.pop();
      const fn = timer.fn;
      if (fn === null) continue;
      if (timer.at > now) now = timer.at;
      if (timer.every) {
        timer.at += timer.every;
        queue(timer);
      } else {
        live.delete(timer.id);
      }
      try {
        if (typeof fn === "function") fn(...timer.args);
      } catch (error) {
        note(error);
      }
      return true;
    }
  };
  // Timers due within `ms` of virtual time from now may run until the next call.
  H.extend = (ms) => { horizon = now + ms; };
  H.dropTimers = () => { timers.length = 0; live.clear(); };

  const failures = new Map();
  const tally = (error) => {
    const text = String(error && error.message ? error.message : error).slice(0, 100);
    failures.set(text, (failures.get(text) || 0) + 1);
  };
  const note = (error) => {
    H.threw++;
    tally(error);
  };
  // The most frequent failures, for `LOGIC_VERBOSE`: what the stand-ins do not satisfy.
  H.failures = () =>
    [...failures].sort((a, b) => b[1] - a[1]).slice(0, 12).map(([text, n]) => `${n}x ${text}`).join("\n");

  if (typeof g.console === "undefined") {
    const log = () => { H.logs++; };
    g.console = { log, info: log, warn: log, error: log, debug: log, trace: log, group: log, groupEnd: log, time: log, timeEnd: log };
  }

  if (typeof g.AbortController === "undefined") {
    class AbortSignal {
      constructor() { this.aborted = false; this.reason = undefined; this.onabort = null; this._listeners = []; }
      addEventListener(type, fn, options) {
        if (type === "abort" && typeof fn === "function") this._listeners.push({ fn, once: Boolean(options && options.once) });
      }
      removeEventListener(type, fn) {
        const at = this._listeners.findIndex((l) => l.fn === fn);
        if (at >= 0) this._listeners.splice(at, 1);
      }
      dispatchEvent() { return true; }
      throwIfAborted() { if (this.aborted) throw this.reason; }
    }
    class AbortController {
      constructor() { this.signal = new AbortSignal(); }
      abort(reason) {
        const signal = this.signal;
        if (signal.aborted) return;
        signal.aborted = true;
        signal.reason = reason === undefined ? new Error("This operation was aborted") : reason;
        const listeners = signal._listeners;
        signal._listeners = listeners.filter((l) => !l.once);
        for (const l of listeners) {
          try { l.fn.call(signal, { type: "abort", target: signal }); } catch (error) { note(error); }
        }
      }
    }
    g.AbortSignal = AbortSignal;
    g.AbortController = AbortController;
  }

  // A host namespace: every member exists, and calling one answers. What a call answers is
  // plain data a page can store (an empty object to `Object.keys` and `JSON.stringify`) whose
  // members exist in the same way, and which can be awaited; awaiting a lookup (`get`) finds
  // nothing stored. Chains end at a depth no real API reaches, so a loop that follows one stops.
  const stubs = new Map();
  const member = (path, key, depth) => (depth < 12 ? stub(`${path}.${key}`, key, depth + 1) : undefined);
  const answer = (path, depth, found, awaited) => {
    const out = {};
    if (!awaited) {
      const settled = () => Promise.resolve(found ? answer(path, depth, true, true) : undefined);
      Object.defineProperty(out, "then", { value: (ok, fail) => settled().then(ok, fail) });
      Object.defineProperty(out, "catch", { value: (fail) => settled().catch(fail) });
      Object.defineProperty(out, "finally", { value: (fn) => settled().finally(fn) });
    }
    return new Proxy(out, {
      get(target, key) {
        if (typeof key === "symbol" || key in target) return target[key];
        return key === "toJSON" || key === "then" ? undefined : member(path, key, depth);
      },
    });
  };
  const stub = (path, name, depth) => {
    let made = stubs.get(path);
    if (made) return made;
    made = new Proxy(() => {}, {
      get(_, key) {
        if (typeof key === "symbol") return key === Symbol.toPrimitive ? () => path : undefined;
        if (key === "then" || key === "toJSON") return undefined;
        return member(path, key, depth);
      },
      apply(_, self, args) {
        H.hostCalls++;
        // A translation answers its key; a capability check says yes.
        if (name === "t") return String(args[0]);
        if (name === "supports") return true;
        return answer(`${path}()`, depth, name !== "get");
      },
    });
    stubs.set(path, made);
    return made;
  };
  if (typeof g.lx === "undefined") g.lx = stub("lx", "lx", 0);
  g.__LX_PAGE_NATIVE__ = {
    env: () => ({ sizeClass: "regular", canDock: false }),
    envWatch: () => () => {},
    navigationBarUpdate() {}, orientationLock() {}, startRefresh() {}, stopRefresh() {},
    videoStream: () => answer("videoStream()", 0, true),
  };
  g.__lingxiaNative = {
    invoke: () => Promise.resolve({}), invokeSync: () => ({}), stream: () => answer("stream()", 0, true), clearPageState() {},
  };
  class LxError extends Error {}
  Object.defineProperty(LxError.prototype, "name", { value: "LxError", writable: true, configurable: true });
  Object.defineProperty(g, Symbol.for("lingxia.LxError"), { value: LxError, configurable: true });

  // The native half of a page: it only receives the batches its script half sends.
  g.PageSvc = class PageSvc {
    constructor(config, path, id) { this._config = config; this._path = path; this._id = id; }
    _setData(ops, done) {
      H.batches++;
      const n = ops.length;
      H.sum = (Math.imul(H.sum, 31) + n + (typeof ops === "string" && n > 0 ? ops.charCodeAt(n >> 1) : 0)) | 0;
      if (typeof done === "function") done("acked");
    }
  };
  g.LxAppSvc = class LxAppSvc { constructor(app) { H.app = app; } };

  // Called once the host's own scripts, if any, have run and before the bundle does.
  H.ready = () => {
    if (typeof g.__lxCaptureTimers === "function") g.__lxCaptureTimers();
    if (typeof g.__registerDefinedPage !== "function") standIn();
    const register = g.__registerDefinedPage;
    g.__registerDefinedPage = (path, definition) => {
      H.pages.push(path);
      return register(path, definition);
    };
  };

  // Used when no host script is given: a page whose updates apply at once and go out whole.
  function standIn() {
    const definitions = new Map();
    g.__registerDefinedPage = (path, definition) => { definitions.set(path, definition); };
    g.__registerDefinedApp = (definition) => { H.app = definition; };
    g.__LX_CREATE_PAGE__ = (path, _definitionPath, id) => {
      const def = definitions.get(path);
      const data = JSON.parse(JSON.stringify(def.data || {}));
      const svc = new g.PageSvc(null, path, id);
      const lifetime = new g.AbortController();
      const send = () => svc._setData(JSON.stringify(data), null);
      const own = {
        get data() { return data; },
        update(recipe) { recipe(data); send(); },
        set(patch) { Object.assign(data, patch); send(); },
        flush: () => Promise.resolve(),
        params: {}, name: path, signal: lifetime.signal,
        after(ms, fn) { const t = g.setTimeout(fn, ms); return { cancel: () => g.clearTimeout(t) }; },
        every(ms, fn) { const t = g.setInterval(fn, ms); return { cancel: () => g.clearInterval(t) }; },
      };
      const rest = stub("page", "page", 0);
      const page = new Proxy(own, { get: (target, key) => (key in target ? target[key] : rest[key]) });
      const made = def.setup ? def.setup(page) || {} : { actions: typeof def.actions === "function" ? def.actions(page) : def.actions };
      svc._config = { ...made, actions: made.actions || {} };
      svc._cancelPendingSetData = () => lifetime.abort();
      return svc;
    };
  }

  const track = (call) => {
    try {
      const result = call();
      H.called++;
      if (result && typeof result.then === "function") {
        H.pending++;
        result.then(() => { H.pending--; H.resolved++; }, (error) => { H.pending--; H.rejected++; tally(error); });
      }
    } catch (error) {
      note(error);
    }
  };
  const hook = (svc, name, arg) => {
    const fn = svc._config && svc._config[name];
    if (typeof fn === "function") track(() => fn.call(svc, arg));
  };

  H.launch = () => {
    const app = H.app;
    if (!app) return;
    if (typeof app.onLaunch === "function") track(() => app.onLaunch({ scene: 1001, launchDeadline: 0 }));
    if (typeof app.onShow === "function") track(() => app.onShow({}));
  };
  H.open = () => {
    for (const path of H.pages) {
      try {
        const name = path.replace(/\.[^./]+$/, "");
        const identity = JSON.stringify({ name, params: {}, visible: true });
        const svc = g.__LX_CREATE_PAGE__(path, null, `page-${++H.ids}`, false, identity);
        H.live.push(svc);
        H.created++;
        hook(svc, "onLoad", {});
        hook(svc, "onShow", {});
        hook(svc, "onReady");
      } catch (error) {
        H.failed++;
        note(error);
      }
    }
  };
  // Every action of every live page, as the View calls one: by name, with an event-like value.
  H.interact = (round) => {
    let n = 0;
    for (const svc of H.live) {
      const actions = (svc._config && svc._config.actions) || {};
      for (const name of Object.keys(actions)) {
        const i = round * 7 + n++;
        const value = `value ${i}`;
        const payload = {
          id: i % 5, index: i % 5, value, text: value, title: value, name: value, key: `k${i % 5}`,
          checked: (i & 1) === 0, count: 8, ms: 4, detail: { value }, ...H.payload,
        };
        track(() => actions[name](payload));
      }
    }
  };
  H.close = () => {
    for (const svc of H.live) {
      hook(svc, "onHide");
      hook(svc, "onUnload");
      if (typeof svc._cancelPendingSetData === "function") {
        try { svc._cancelPendingSetData(); } catch (error) { note(error); }
      }
    }
    H.live.length = 0;
  };
  H.report = () =>
    `pages=${H.pages.length} created=${H.created} failed=${H.failed} called=${H.called} threw=${H.threw} ` +
    `resolved=${H.resolved} rejected=${H.rejected} pending=${H.pending} batches=${H.batches} ` +
    `hostCalls=${H.hostCalls} check=${H.sum >>> 0}`;
})();
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Interp,
    Jit,
    JitDeferred,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Interp => "interp",
            Mode::Jit => "jit",
            Mode::JitDeferred => "jit-deferred",
        }
    }
}

struct Sample {
    load: Duration,
    first: Duration,
    warm: Duration,
    report: String,
    stats: String,
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn run(bundle: &[u8], host: &[Vec<u8>], mode: Mode, rounds: usize, repeat: usize) -> Sample {
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();
    if mode != Mode::Interp {
        let config = jit::JitConfig {
            deferred: mode == Mode::JitDeferred,
            ..jit::JitConfig::default()
        };
        jit::init(&ctx, config).expect("jit::init");
    }
    let eval = |code: &[u8], what: &str| {
        if let Err(error) = ctx.eval::<()>(Source::from_bytes(code)) {
            panic!("{what} failed to evaluate: {error}");
        }
    };
    let func = |name: &str| -> JSFunc {
        ctx.eval(Source::from_bytes(format!("__bench.{name}").as_bytes()))
            .expect("driver function")
    };
    // Promise reactions, then one due timer, until neither is left.
    let settle = |step: &JSFunc, extend: &JSFunc| {
        extend.call::<_, ()>(None, (2000,)).expect("extend");
        for _ in 0..200_000 {
            rt.run_pending_jobs();
            if !step.call::<_, bool>(None, ()).expect("step") {
                break;
            }
        }
        rt.run_pending_jobs();
    };

    let started = Instant::now();
    eval(HOST_JS.as_bytes(), "host stand-ins");
    for script in host {
        eval(script, "a RONG_LOGIC_HOST script");
    }
    if let Ok(payload) = std::env::var("LOGIC_PAYLOAD") {
        let assign = format!("__bench.payload = JSON.parse({payload:?})");
        eval(assign.as_bytes(), "LOGIC_PAYLOAD");
    }
    eval(b"__bench.ready()", "host setup");
    eval(bundle, "the bundle");
    let load = started.elapsed();

    let step = func("step");
    let extend = func("extend");
    let launch = func("launch");
    let open = func("open");
    let interact = func("interact");
    let close = func("close");
    let drop_timers = func("dropTimers");

    let started = Instant::now();
    launch.call::<_, ()>(None, ()).expect("launch");
    settle(&step, &extend);
    open.call::<_, ()>(None, ()).expect("open");
    settle(&step, &extend);
    interact.call::<_, ()>(None, (0,)).expect("interact");
    settle(&step, &extend);
    let first = started.elapsed();

    let mut times = Vec::with_capacity(rounds);
    for round in 0..rounds {
        if mode == Mode::JitDeferred {
            jit::compile_pending(&ctx, Duration::from_millis(50));
        }
        let started = Instant::now();
        close.call::<_, ()>(None, ()).expect("close");
        settle(&step, &extend);
        drop_timers.call::<_, ()>(None, ()).expect("dropTimers");
        open.call::<_, ()>(None, ()).expect("open");
        settle(&step, &extend);
        for turn in 0..repeat {
            let n = (1 + round * repeat + turn) as i32;
            interact.call::<_, ()>(None, (n,)).expect("interact");
            settle(&step, &extend);
        }
        times.push(started.elapsed());
    }
    let round_ms = times
        .iter()
        .map(|t| format!("{:.2}", ms(*t)))
        .collect::<Vec<_>>()
        .join(" ");
    let warm = if times.is_empty() {
        Duration::ZERO
    } else {
        median(times.split_off(times.len() - times.len().div_ceil(3)))
    };
    let report: String = ctx
        .eval(Source::from_bytes("__bench.report()"))
        .expect("report");
    let stats = match (jit::stats(&ctx), jit::compile_stats(&ctx)) {
        (Some(stats), Some(cost)) => format!(
            "{stats:?} compile_ms={:.2} ssa={}fn/{}B frame={}fn/{}B rejected={}fn/{}B code_bytes={}",
            ms(cost.compile_time),
            cost.ssa_functions,
            cost.ssa_bytecode_bytes,
            cost.frame_functions,
            cost.frame_bytecode_bytes,
            cost.rejected_functions,
            cost.rejected_bytecode_bytes,
            cost.code_bytes,
        ),
        (Some(stats), None) => format!("{stats:?}"),
        _ => String::from("-"),
    };
    if std::env::var_os("LOGIC_VERBOSE").is_some() {
        let failures: String = ctx
            .eval(Source::from_bytes("__bench.failures()"))
            .expect("failures");
        println!("{} round times (ms): {round_ms}\n{failures}", mode.name());
    }
    Sample {
        load,
        first,
        warm,
        report,
        stats,
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

#[test]
#[ignore = "benchmark; needs RONG_LOGIC_BUNDLES"]
fn logic_bundles() {
    let Ok(bundles) = std::env::var("RONG_LOGIC_BUNDLES") else {
        println!("RONG_LOGIC_BUNDLES is not set; nothing to run");
        return;
    };
    let read = |path: &str| std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let host: Vec<Vec<u8>> = std::env::var("RONG_LOGIC_HOST")
        .map(|paths| {
            paths
                .split(':')
                .filter(|p| !p.is_empty())
                .map(read)
                .collect()
        })
        .unwrap_or_default();
    let rounds = env_usize("LOGIC_ROUNDS", 40);
    let repeat = env_usize("LOGIC_REPEAT", 3);
    let passes = env_usize("LOGIC_PASSES", 3).max(1);
    let wanted = std::env::var("LOGIC_MODES").unwrap_or_else(|_| "interp,jit,jit-deferred".into());
    let modes: Vec<Mode> = [Mode::Interp, Mode::Jit, Mode::JitDeferred]
        .into_iter()
        .filter(|m| wanted.split(',').any(|w| w == m.name()))
        .filter(|m| *m == Mode::Interp || jit::is_supported())
        .collect();

    for (index, path) in bundles.split(':').filter(|p| !p.is_empty()).enumerate() {
        let bundle = read(path);
        // The modes take turns in each pass, so drift in the machine's load hits all alike.
        let mut samples: Vec<Vec<Sample>> = modes.iter().map(|_| Vec::new()).collect();
        for _ in 0..passes {
            for (slot, mode) in modes.iter().enumerate() {
                samples[slot].push(run(&bundle, &host, *mode, rounds, repeat));
            }
        }
        for (slot, mode) in modes.iter().enumerate() {
            let of =
                |pick: fn(&Sample) -> Duration| median(samples[slot].iter().map(pick).collect());
            let last = samples[slot].last().expect("a pass");
            println!(
                "LOGIC bundle={index} bytes={} mode={} load_ms={:.2} first_ms={:.2} cold_ms={:.2} warm_round_ms={:.3} {} stats={}",
                bundle.len(),
                mode.name(),
                ms(of(|s| s.load)),
                ms(of(|s| s.first)),
                ms(of(|s| s.load + s.first)),
                ms(of(|s| s.warm)),
                last.report,
                last.stats,
            );
        }
    }
}
