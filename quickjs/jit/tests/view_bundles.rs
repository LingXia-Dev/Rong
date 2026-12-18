//! Frame times of compiled UI page modules under the interpreter and the JIT.
//!
//! The micro-benchmarks in `bench_compare.rs` say how fast compiled code is; this says what a
//! UI host gets. A View page is a classic script whose completion value is
//! `function (require, module, exports, abort)`: it publishes `__lingxiaRender`,
//! `__lingxiaPrepare`, `__lingxiaDispatch` and their kin on the global object, and a host then asks it
//! for one frame after another, each a flat array of records it serializes with
//! `JSON.stringify`. The harness is that host with nothing behind it: no layout, no pixels. It
//! declares the checkpoint countdown the page's compiler wrote into every function and loop
//! (`if (--__lx_b < 0 && __lx_cp()) throw abort`), loads `lx:view/*` chunks from the `_view`
//! directory beside the pages, and drives frames the way a device does: the first render, then
//! a state tick each frame and a press on one of the frame's `onClick` handlers every other
//! frame. Between frames it does what the device host does when idle: drain jobs, compile what
//! the JIT queued within `VIEW_IDLE_MS`, collect every eighth frame. None of that is timed
//! into a frame.
//!
//! Three configurations: `interp`, `device` (threshold 3000, deferred, compiled between
//! frames: what a View host on a phone runs) and `cli` (threshold 100, compiled on the call).
//! For each page it prints the first frame, the mean and the worst of the next ten, the
//! median of the last third, the longest idle point, and the JIT's counters. Every mode must
//! print the same `check`, a checksum over the frames' serialized records.
//!
//! The pages are not in this repository:
//!
//!   RONG_VIEW_PAGES=/app/dist/pages/a/index.js:/app/dist/pages/b/index.js \
//!     cargo test -p rong_quickjs_jit --release --test view_bundles -- --ignored --nocapture
//!
//! `VIEW_FRAMES` (600), `VIEW_PASSES` (1) and `VIEW_MODES` (`interp,device,cli`) size the run;
//! `VIEW_IDLE_MS` (4) is the compile budget of an idle point; `VIEW_CLICK_FIELD` (8) is the
//! record field that carries a press handler.

use rong::quickjs::jit;
use rong::{JSContext, JSEngine, JSFunc, JSResult, Source};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The host half, as a View host boots a context. `__bench.frame` is the only timed call.
const HOST_JS: &str = r#"
let __lx_b = 0, __lx_cp;
globalThis.__bench = (function (read, header, clickField) {
  const abort = new Int32Array(1), check = Atomics.load, cache = new Map();
  __lx_cp = () => { if (check(abort, 0) !== 0) { __lx_b = 0; return true; } __lx_b = 1000; return false; };
  const run = (fn) => { const module = { exports: {} }; fn(require, module, module.exports, abort); return module.exports; };
  const load = (id) => {
    const source = read(id);
    if (typeof source !== 'string') throw Error('no chunk ' + id);
    return (0, eval)(source);
  };
  function require(id) {
    id = String(id);
    if (!cache.has(id)) cache.set(id, run(load(id)));
    return cache.get(id);
  }
  Object.defineProperty(globalThis, '__lingxiaRequire', { value: require });
  globalThis.__lingxiaViewHost = { viewAbi: header.viewAbi, contract: header.contract };

  // Virtual timers: a frame is 16.667 ms apart, and what is due runs before it renders.
  let now = 0, seq = 0;
  const timers = new Map();
  const set = (repeat) => (fn, delay, ...args) => {
    const id = ++seq;
    timers.set(id, { at: now + Math.max(0, +delay || 0), every: repeat ? Math.max(1, +delay || 0) : 0, fn, args });
    return id;
  };
  const clear = (id) => { timers.delete(id); };
  Object.assign(globalThis, {
    setTimeout: set(false), setInterval: set(true), clearTimeout: clear, clearInterval: clear,
    queueMicrotask: (fn) => { Promise.resolve().then(fn); },
    console: { log() {}, info() {}, warn() {}, error() {}, debug() {} },
  });
  // Pages format numbers, dates and lists; a context without `Intl` gets a plain stand-in.
  if (typeof globalThis.Intl === 'undefined') {
    const two = (n) => String(n).padStart(2, '0');
    const base = (extra) => class {
      constructor(locale, options) { this.locale = typeof locale === 'string' ? locale : 'en'; this.options = options || {}; Object.assign(this, extra(this)); }
      resolvedOptions() { return { locale: this.locale, timeZone: 'UTC', calendar: 'gregory', numberingSystem: 'latn', hourCycle: 'h12', ...this.options }; }
      static supportedLocalesOf(locales) { return [].concat(locales || []); }
    };
    const number = (self) => (value) => {
      const digits = self.options.maximumFractionDigits ?? (self.options.style === 'percent' ? 0 : 3);
      const scaled = self.options.style === 'percent' ? value * 100 : Number(value);
      const text = scaled.toFixed(Math.min(20, digits)).replace(/\.?0+$/, (m) => (m.includes('.') && digits ? '' : m.replace('.', '')));
      return self.options.style === 'percent' ? text + '%' : text;
    };
    const date = (value) => {
      const d = value instanceof Date ? value : new Date(value ?? 0);
      return `${d.getUTCFullYear()}-${two(d.getUTCMonth() + 1)}-${two(d.getUTCDate())} ${two(d.getUTCHours())}:${two(d.getUTCMinutes())}`;
    };
    const parts = (format) => (value) => [{ type: 'literal', value: format(value) }];
    globalThis.Intl = {
      NumberFormat: base((self) => ({ format: number(self), formatToParts: parts(number(self)) })),
      DateTimeFormat: base(() => ({ format: date, formatToParts: parts(date), formatRange: (a, b) => date(a) + ' - ' + date(b) })),
      RelativeTimeFormat: base(() => ({ format: (value, unit) => `${value} ${unit}`, formatToParts: (value, unit) => [{ type: 'literal', value: `${value} ${unit}` }] })),
      ListFormat: base(() => ({ format: (list) => [...list].join(', '), formatToParts: (list) => [...list].map((value) => ({ type: 'element', value })) })),
      PluralRules: base(() => ({ select: (n) => (n === 1 ? 'one' : 'other') })),
      Collator: base(() => ({ compare: (a, b) => (a < b ? -1 : a > b ? 1 : 0) })),
      DisplayNames: base(() => ({ of: (code) => String(code) })),
      Segmenter: base(() => ({ segment: (text) => Array.from(String(text), (segment, index) => ({ segment, index, input: text, isWordLike: /\w/.test(segment) })) })),
      Locale: class { constructor(tag) { this.baseName = String(tag); this.language = this.baseName.split('-')[0]; } toString() { return this.baseName; } maximize() { return this; } },
      getCanonicalLocales: (locales) => [].concat(locales || []),
      supportedValuesOf: () => [],
    };
  }
  const turn = () => {
    let ran = 0;
    for (const [id, timer] of [...timers]) {
      if (timer.at > now || !timers.has(id) || ran >= 64) continue;
      if (timer.every) timer.at = now + timer.every; else timers.delete(id);
      ran++;
      try { timer.fn(...timer.args); } catch (error) { failures.push('timer: ' + error); }
    }
  };

  // What a phone-sized host tells a page about its device.
  const env = {
    appearance: 'light', canDock: false, capsule: null, firstWeekday: 7, highContrast: false,
    hinge: null, hourCycle: 'h12', insets: { top: 0, right: 0, bottom: 0, left: 0 },
    keyboard: { height: 0 }, language: 'en', motionScale: 1, os: 'android', pointer: 'coarse',
    reducedMotion: false, renderer: { fallback: null }, direction: 'ltr',
    safeArea: { top: 0, right: 0, bottom: 0, left: 0 }, sizeClass: 'compact', textScale: 1,
    timeZone: 'UTC', viewport: { width: 414, height: 896 },
  };
  const failures = [];
  let handles = [], clicks = 0, refused = new Set(), check32 = 0, values = 0;
  // A record is six values, then its fields as (id, value) pairs.
  const scan = (wire) => {
    handles = [];
    for (let at = 0; at + 6 <= wire.length;) {
      const count = wire[at + 5];
      if (typeof count !== 'number') break;
      for (let i = 0; i < count; i++) {
        if (wire[at + 6 + i * 2] === clickField && typeof wire[at + 7 + i * 2] === 'number') handles.push(wire[at + 7 + i * 2]);
      }
      at += 6 + count * 2;
    }
  };
  return {
    open(page) {
      run((0, eval)(page));
      if (typeof globalThis.__lingxiaRender !== 'function') throw Error('not a compiled View page');
      // Split message catalogues: the source language loads before the first frame.
      if (header.catalogueChunk && header.catalogueSource) require(header.catalogueChunk + '/' + header.catalogueSource);
    },
    // One frame: timers, an input, the render, and the records as the host takes them.
    frame(tick) {
      now = tick * 16.667;
      if (tick > 0) {
        turn();
        if (handles.length > 0 && tick % 2 === 0) {
          const pick = (tick * 7) % handles.length;
          if (!refused.has(pick)) {
            try { if (__lingxiaDispatch(handles[pick], undefined, now) === true) clicks++; }
            catch (error) { refused.add(pick); failures.push('press: ' + error); }
          }
        }
      }
      // As the host's frame entry: the state Logic sent, the device, no list windows yet.
      __lingxiaSetNow(1.7e12 + now);
      const wire = __lingxiaPrepare(__lingxiaRender, __lingxiaCreateView({ tick }, env, tick + 1), {}, true);
      const json = JSON.stringify(wire);
      __lingxiaCommit();
      this.wire = wire;
      return json;
    },
    // Untimed: what the host learns from the frame it decoded.
    seen(json) {
      scan(this.wire);
      values = this.wire.length;
      this.wire = undefined;
      // The tick itself shows on some pages, so the checksum takes sizes, not bytes.
      check32 = (Math.imul(check32, 31) + values) | 0;
    },
    report() { return `values=${values} handlers=${handles.length} clicks=${clicks} failures=${failures.length} check=${(check32 >>> 0).toString(16)}`; },
    failures() { return failures.slice(0, 5).join(' | '); },
  };
})
"#;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Interp,
    Device,
    Cli,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Interp => "interp",
            Mode::Device => "device",
            Mode::Cli => "cli",
        }
    }
}

struct Sample {
    /// Evaluating the module, chunks included.
    open: Duration,
    frames: Vec<Duration>,
    idle_max: Duration,
    report: String,
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// The `{"viewAbi":…,"contract":…}` a module's first line declares.
fn header(source: &str) -> String {
    let line = source.lines().next().unwrap_or_default();
    match (line.find('{'), line.rfind('}')) {
        (Some(open), Some(close)) if line.starts_with("//") && open < close => {
            line[open..=close].to_owned()
        }
        _ => "{}".to_owned(),
    }
}

/// The directory that holds `_view`, searched upwards from the page.
fn dist(page: &Path) -> Option<PathBuf> {
    page.ancestors()
        .find(|dir| dir.join("_view").is_dir())
        .map(Path::to_path_buf)
}

/// The JIT's counters and what it compiled, split by lowering.
fn compiled(ctx: &JSContext) -> String {
    match (jit::stats(ctx), jit::compile_stats(ctx)) {
        (Some(s), Some(c)) => format!(
            "compiled={} rejected={} jit_calls={} interp_calls={} compile_ms={:.1} ssa={}fn/{}B frame={}fn/{}B code_bytes={}",
            s.compiled_functions,
            s.rejected_functions,
            s.jit_calls,
            s.interpreter_fallbacks,
            ms(c.compile_time),
            c.ssa_functions,
            c.ssa_bytecode_bytes,
            c.frame_functions,
            c.frame_bytecode_bytes,
            c.code_bytes,
        ),
        _ => "interpreter".to_owned(),
    }
}

fn run(page: &Path, source: &str, mode: Mode, frames: usize, idle: Duration, field: u32) -> Sample {
    let rt = rong::quickjs::RongJS::runtime();
    let ctx = rt.context();
    let config = match mode {
        Mode::Interp => None,
        Mode::Device => Some(jit::JitConfig {
            hot_threshold: 3000,
            deferred: true,
            ..jit::JitConfig::default()
        }),
        Mode::Cli => Some(jit::JitConfig {
            hot_threshold: 100,
            deferred: false,
            max_bytecode_bytes: 64 * 1024,
        }),
    };
    if let Some(config) = config {
        jit::init(&ctx, config).expect("jit::init");
    }
    let root = dist(page);
    let read = JSFunc::new(&ctx, move |id: String| -> JSResult<Option<String>> {
        // `lx:view/<name>` is `_view/<name>.js`; nothing outside `_view` is served.
        let name = id.strip_prefix("lx:view/").unwrap_or_default();
        let inside =
            !name.is_empty() && name.split('/').all(|part| !part.is_empty() && part != "..");
        Ok(root.as_ref().filter(|_| inside).and_then(|root| {
            std::fs::read_to_string(root.join("_view").join(format!("{name}.js"))).ok()
        }))
    })
    .expect("host function");
    let boot: JSFunc = ctx
        .eval(Source::from_bytes(HOST_JS.as_bytes()))
        .expect("host script");
    let header: rong::JSValue = ctx
        .eval(Source::from_bytes(
            format!("({})", header(source)).as_bytes(),
        ))
        .expect("module header");
    let bench: rong::JSObject = boot.call(None, (read, header, field)).expect("host boot");
    let call = |name: &str| -> JSFunc { bench.get(name).expect("bench function") };

    let started = Instant::now();
    if let Err(error) = call("open").call::<_, ()>(Some(bench.clone()), (source.to_owned(),)) {
        panic!("{}: {error}", page.display());
    }
    rt.run_pending_jobs();
    let open = started.elapsed();

    let (frame, seen) = (call("frame"), call("seen"));
    let mut times = Vec::with_capacity(frames);
    let mut idle_max = Duration::ZERO;
    for tick in 0..frames {
        let started = Instant::now();
        let json: JSResult<String> = frame.call(Some(bench.clone()), (tick as u32,));
        rt.run_pending_jobs();
        times.push(started.elapsed());
        match json {
            Ok(json) => seen
                .call::<_, ()>(Some(bench.clone()), (json,))
                .expect("seen"),
            Err(error) => panic!("{}: frame {tick}: {error}", page.display()),
        }
        // The idle point between two frames.
        let started = Instant::now();
        if mode == Mode::Device {
            jit::compile_pending(&ctx, idle);
        }
        if tick % 8 == 7 {
            rt.run_gc();
        }
        idle_max = idle_max.max(started.elapsed());
    }
    let report: String = call("report")
        .call(Some(bench.clone()), ())
        .expect("report");
    let failures: String = call("failures")
        .call(Some(bench.clone()), ())
        .expect("failures");
    if !failures.is_empty() && std::env::var_os("VIEW_VERBOSE").is_some() {
        eprintln!("{}: {failures}", page.display());
    }
    Sample {
        open,
        frames: times,
        idle_max,
        report: format!("{report} {}", compiled(&ctx)),
    }
}

#[test]
#[ignore = "benchmark; needs RONG_VIEW_PAGES"]
fn view_bundles() {
    let Ok(pages) = std::env::var("RONG_VIEW_PAGES") else {
        println!("RONG_VIEW_PAGES is not set; nothing to run");
        return;
    };
    let frames = env_usize("VIEW_FRAMES", 600).max(12);
    let passes = env_usize("VIEW_PASSES", 1).max(1);
    let idle = Duration::from_millis(env_usize("VIEW_IDLE_MS", 4) as u64);
    let field = env_usize("VIEW_CLICK_FIELD", 8) as u32;
    let wanted = std::env::var("VIEW_MODES").unwrap_or_else(|_| "interp,device,cli".into());
    let modes: Vec<Mode> = [Mode::Interp, Mode::Device, Mode::Cli]
        .into_iter()
        .filter(|m| wanted.split(',').any(|w| w == m.name()))
        .filter(|m| *m == Mode::Interp || jit::is_supported())
        .collect();

    for (index, path) in pages.split(':').filter(|p| !p.is_empty()).enumerate() {
        let page = Path::new(path);
        let source = std::fs::read_to_string(page).unwrap_or_else(|e| panic!("{path}: {e}"));
        let name = page
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The modes take turns in each pass, so drift in the machine's load hits all alike.
        let mut samples: Vec<Vec<Sample>> = modes.iter().map(|_| Vec::new()).collect();
        for _ in 0..passes {
            for (slot, mode) in modes.iter().enumerate() {
                samples[slot].push(run(page, &source, *mode, frames, idle, field));
            }
        }
        for (slot, mode) in modes.iter().enumerate() {
            let median = |pick: &dyn Fn(&Sample) -> Duration| {
                let mut all: Vec<Duration> = samples[slot].iter().map(pick).collect();
                all.sort();
                all[all.len() / 2]
            };
            let cold = |s: &Sample| s.frames[1..11].iter().sum::<Duration>() / 10;
            let cold_max = |s: &Sample| s.frames[1..11].iter().copied().max().unwrap_or_default();
            let steady = |s: &Sample| {
                let mut tail = s.frames[s.frames.len() - s.frames.len() / 3..].to_vec();
                tail.sort();
                tail[tail.len() / 2]
            };
            let last = samples[slot].last().expect("a pass");
            println!(
                "VIEW page={index}:{name} bytes={} mode={} open_ms={:.2} first_ms={:.3} cold10_ms={:.3} cold10_max_ms={:.3} steady_ms={:.3} idle_max_ms={:.2} {}",
                source.len(),
                mode.name(),
                ms(median(&|s| s.open)),
                ms(median(&|s| s.frames[0])),
                ms(median(&cold)),
                ms(median(&cold_max)),
                ms(median(&steady)),
                ms(median(&|s| s.idle_max)),
                last.report,
            );
        }
    }
}
