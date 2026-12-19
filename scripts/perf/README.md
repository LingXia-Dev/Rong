# Performance tools

Two Node scripts (Node 18 or later, no dependencies) for measuring Rong on real workloads.
They take every workload as a path or an environment variable, so application code never
needs to be in this repository.

| Script | Question it answers |
|---|---|
| `ab.mjs` | Is build B faster than build A on the same workload, and by how much? |
| `profile.mjs` | Where does the time go, including inside JIT-compiled JavaScript? |

## Workloads

The `rong_quickjs_jit` crate has two real-workload benchmarks that read their inputs from
the environment (see the doc comment at the top of each file for every knob):

- `quickjs/jit/tests/logic_bundles.rs`: application logic bundles (`RONG_LOGIC_BUNDLES`)
  through load, first run and warm rounds. Prints `LOGIC ...` lines.
- `quickjs/jit/tests/view_bundles.rs`: compiled UI page modules (`RONG_VIEW_PAGES`) frame by
  frame. Prints `VIEW ...` lines.

Both scripts run a benchmark binary directly, not `cargo test`. Build it and take the path
cargo prints:

```bash
cargo test -p rong_quickjs_jit --release --test view_bundles --no-run
#   Executable tests/view_bundles.rs (target/release/deps/view_bundles-1a2b3c4d)
```

Any program that prints `TAG key=value ...` result lines works with `ab.mjs`, and any
program that runs JavaScript on Rong works with `profile.mjs`.

## A/B: `ab.mjs`

Build the benchmark in each checkout you want to compare (for example `master` and your
branch), then:

```bash
RONG_VIEW_PAGES=/path/a/index.js:/path/b/index.js VIEW_MODES=interp \
  node scripts/perf/ab.mjs --reps 5 \
    master=../rong-master/target/release/deps/view_bundles-1a2b3c4d \
    branch=target/release/deps/view_bundles-5e6f7a8b \
    -- --ignored --nocapture
```

```text
medians of 5 runs
row                            metric        master   branch  branch/master
VIEW page=0:table mode=interp  first_ms     138.586  116.441        0.840x
VIEW page=0:table mode=interp  steady_ms     21.294   11.688        0.549x
```

Each repetition runs every build once, in turn, so a machine that heats up or gets busy
affects all of them alike. Rows are keyed by `page`, `bundle`, `case` and `mode` (`--id`
changes that), and every numeric key ending in `_ms`, `_us`, `_ns` or `_bytes` is a metric
(`--metrics` changes that). The first build is the baseline of the ratio columns.

Medians of a few runs still move by a few percent on a laptop. Treat a difference smaller
than the spread between repetitions as noise, and keep the machine otherwise idle.

## Profile: `profile.mjs` (macOS)

```bash
RONG_VIEW_PAGES=/path/table/index.js VIEW_MODES=device VIEW_FRAMES=20000 \
  node scripts/perf/profile.mjs --skip 5 --secs 4 --callers js_map_get,js_map_set \
    -- target/release/deps/view_bundles-1a2b3c4d --ignored --nocapture
```

It starts the binary with `RONG_JIT_PERF_MAP=1`, waits `--skip` seconds so sampling misses
startup, samples for `--secs` seconds with macOS `sample`, stops the binary and prints:

- time by category: interpreter loop, JIT code by lowering (`ssa` or `frame`), JIT helpers,
  the JIT compiler, GC, `Map`/`Set`, malloc, QuickJS's C runtime, Rust (the host);
- the top functions by self time, Rust symbols demangled if `rustfilt` is on PATH;
- compiled JavaScript functions by inclusive time, named as
  `js:<lowering>:<bytecode bytes> <function> <file>:<line>`;
- with `--callers`, which compiled JavaScript functions call the given C functions.

Compiled JavaScript has no native symbols; the JIT writes `/tmp/perf-<pid>.map` (one
`start size name` line per compiled function) and the script maps sampled addresses through
it. Interpreted JavaScript is not split by function: it shows as the interpreter loop
(`JS_CallInternal`). To see which JavaScript functions are hot, profile with the JIT on.

`--sample <file> [--map <file>]` analyses an earlier `sample` output again; `--keep` keeps
the sample and the perf map of a run.

On Linux, run the binary with `RONG_JIT_PERF_MAP=1` under `perf record -g`: `perf report`
reads `/tmp/perf-<pid>.map` itself.
