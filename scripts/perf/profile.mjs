#!/usr/bin/env node
// Where a Rong process spends its time, with JIT code named.
//
//   node scripts/perf/profile.mjs [options] -- <binary> [args...]
//   node scripts/perf/profile.mjs [options] --sample <file> [--map <file>]
//
// Runs the binary with RONG_JIT_PERF_MAP=1, waits --skip seconds for it to warm up, samples it
// for --secs seconds with macOS `sample`, then stops it. Compiled JavaScript has no symbols, so
// its frames are put back on a function through /tmp/perf-<pid>.map, which the JIT writes.
// Interpreted JavaScript shows as the interpreter loop (JS_CallInternal).
//
// Options:
//   --skip <s>        seconds before sampling starts (default 4)
//   --secs <s>        seconds to sample (default 5)
//   --top <n>         rows in each list (default 15)
//   --callers <syms>  comma-separated C functions (e.g. js_map_get,js_map_set): which compiled
//                     JS functions call them, by samples spent inside them
//   --sample <file>   analyse an existing `sample` output instead of running a binary
//   --map <file>      perf map for --sample
//   --keep            keep the sample file and the perf map
//
// Run the binary itself, not `cargo test`/`cargo run`: the sampled pid must be the process
// that runs JavaScript. Rust symbols are demangled when `rustfilt` is on PATH.

import { spawn, spawnSync } from "node:child_process";
import { existsSync, openSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const usage = () => {
  const text = readFileSync(new URL(import.meta.url), "utf8");
  const head = text.split("\n").slice(1).filter((l) => l.startsWith("//"));
  console.error(head.map((l) => l.slice(3)).join("\n"));
  process.exit(2);
};

const argv = process.argv.slice(2);
const opts = { skip: 4, secs: 5, top: 15, callers: [], sample: null, map: null, keep: false };
let command = [];
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  const value = () => {
    if (i + 1 >= argv.length) usage();
    return argv[++i];
  };
  if (a === "--") {
    command = argv.slice(i + 1);
    break;
  } else if (a === "--skip") opts.skip = Number(value());
  else if (a === "--secs") opts.secs = Number(value());
  else if (a === "--top") opts.top = Number(value());
  else if (a === "--callers") opts.callers = value().split(",").filter(Boolean);
  else if (a === "--sample") opts.sample = value();
  else if (a === "--map") opts.map = value();
  else if (a === "--keep") opts.keep = true;
  else usage();
}
if (!opts.sample && command.length === 0) usage();

const sleep = (s) => new Promise((resolve) => setTimeout(resolve, s * 1000));

async function record() {
  if (process.platform !== "darwin") {
    console.error("profile.mjs samples with macOS `sample`. On Linux, `perf record -g` reads");
    console.error("/tmp/perf-<pid>.map itself: run the binary with RONG_JIT_PERF_MAP=1 under perf.");
    process.exit(2);
  }
  const log = join(tmpdir(), `rong-profile-${process.pid}.log`);
  const out = openSync(log, "w");
  const child = spawn(command[0], command.slice(1), {
    env: { ...process.env, RONG_JIT_PERF_MAP: "1" },
    stdio: ["ignore", out, out],
  });
  let exited = null;
  child.on("exit", (code, signal) => (exited = signal ?? code));
  await new Promise((resolve, reject) => {
    child.on("spawn", resolve);
    child.on("error", reject);
  });
  await sleep(opts.skip);
  if (exited !== null) {
    console.error(`the binary exited (${exited}) before sampling started; its output: ${log}`);
    process.exit(1);
  }
  const sample = join(tmpdir(), `rong-profile-${child.pid}.sample`);
  const run = spawnSync("sample", [String(child.pid), String(opts.secs), "-f", sample], {
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.kill("SIGKILL");
  if (run.status !== 0 || !existsSync(sample)) {
    console.error(`sample failed: ${run.stderr}`);
    process.exit(1);
  }
  console.log(`binary output: ${log}`);
  return { sample, map: `/tmp/perf-${child.pid}.map`, cleanup: !opts.keep };
}

function readMap(path) {
  const entries = [];
  if (!path || !existsSync(path)) return entries;
  for (const line of readFileSync(path, "utf8").split("\n")) {
    const [start, size, ...rest] = line.split(" ");
    if (!size) continue;
    const name = rest.join(" ");
    // `js:<ssa|frame>:<bytecode bytes> <function> <file>:<line>`
    const kind = name.startsWith("js:") ? name.split(" ")[0].split(":")[1] : "?";
    entries.push({ start: parseInt(start, 16), size: parseInt(size, 16), name, kind });
  }
  return entries.sort((a, b) => a.start - b.start);
}

function lookup(map, addr) {
  let lo = 0;
  let hi = map.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (map[mid].start <= addr) lo = mid + 1;
    else hi = mid - 1;
  }
  const e = map[hi];
  return e && addr < e.start + e.size ? e : null;
}

// The call graph of `sample` output, each node with its parent and its own (self) count.
function readCallGraph(text, map) {
  const from = text.indexOf("Call graph:");
  if (from < 0) throw new Error("no 'Call graph:' section: is this `sample` output?");
  const to = text.indexOf("Total number in stack", from);
  const line = /^([ +!:|]*?)(\d+) (.*?)  \(in (.*?)\)(.*)$/;
  const nodes = [];
  const stack = [];
  for (const l of text.slice(from, to < 0 ? undefined : to).split("\n").slice(1)) {
    const m = line.exec(l);
    if (!m) continue;
    const addr = /\[(0x[0-9a-f]+)\]/.exec(m[5]);
    const node = { depth: m[1].length, count: Number(m[2]), name: m[3].trim(), lib: m[4] };
    node.self = node.count;
    if (node.name.startsWith("???") || node.name.startsWith("0x")) {
      node.jit = (addr && lookup(map, parseInt(addr[1], 16))) || { name: "unmapped", kind: "?" };
    }
    while (stack.length && stack[stack.length - 1].depth >= node.depth) stack.pop();
    node.parent = stack[stack.length - 1] ?? null;
    if (node.parent) node.parent.self -= node.count;
    stack.push(node);
    nodes.push(node);
  }
  return nodes;
}

const WAITS = new Set([
  "__psynch_cvwait", "__psynch_mutexwait", "__semwait_signal", "__ulock_wait",
  "__workq_kernreturn", "kevent", "mach_msg2_trap", "semaphore_timedwait_trap",
  "semaphore_wait_trap",
]);
const GC = new Set(["JS_RunGC", "free_cycles", "mark_children"]);
const MAP_OPS = new Set(["hash_string", "hash_string_rope", "map_hash_key"]);
const MEMORY = new Set(["_free", "_platform_memcmp", "_platform_memmove", "_platform_memset", "js_free_rt"]);

function category(node) {
  const n = node.name;
  if (WAITS.has(n)) return null;
  if (node.jit) return `JIT code (${node.jit.kind})`;
  if (n === "JS_CallInternal") return "interpreter loop";
  if (n.startsWith("QJS_Jit") || n.startsWith("jit_")) return "JIT helpers";
  if (/cranelift|regalloc/.test(n)) return "JIT compiler";
  if (GC.has(n) || n.startsWith("gc_") || n.startsWith("free_") || n.endsWith("_mark")) return "GC and frees";
  if (MAP_OPS.has(n) || n.startsWith("js_map_") || n.startsWith("map_") || n.startsWith("rong_map_hash")) return "Map/Set";
  if (MEMORY.has(n) || n.includes("malloc") || node.lib.startsWith("libsystem_malloc")) return "malloc and memory";
  if (n.startsWith("_R") || n.startsWith("__R") || n.startsWith("__ZN") || n.includes("::")) return "Rust";
  if (node.lib.startsWith("libsystem")) return "system";
  return "QuickJS runtime (C)";
}

function demangle(names) {
  const run = spawnSync("rustfilt", { input: names.join("\n"), encoding: "utf8" });
  if (run.status !== 0) return names;
  const out = run.stdout.split("\n");
  return names.map((n, i) => out[i] || n);
}

function report(nodes) {
  const cats = new Map();
  const selfs = new Map();
  let total = 0;
  for (const node of nodes) {
    const c = category(node);
    if (c === null || node.self <= 0) continue;
    total += node.self;
    cats.set(c, (cats.get(c) ?? 0) + node.self);
    const key = node.jit ? `[${node.jit.kind}] ${node.jit.name}` : node.name;
    selfs.set(key, (selfs.get(key) ?? 0) + node.self);
  }
  if (total === 0) throw new Error("no samples outside waits");
  const pct = (v) => `${((100 * v) / total).toFixed(1).padStart(5)}%`;
  const top = (m) => [...m].sort((a, b) => b[1] - a[1]).slice(0, opts.top);

  console.log(`samples outside waits: ${total}`);
  console.log("\n== by category (self time)");
  for (const [k, v] of top(cats)) console.log(`${pct(v)} ${k}`);

  console.log("\n== top functions (self time)");
  const rows = top(selfs);
  const names = demangle(rows.map(([k]) => k));
  rows.forEach(([, v], i) => console.log(`${pct(v)} ${names[i].slice(0, 160)}`));

  // Inclusive time of compiled JS functions, a recursive one counted once.
  const incl = new Map();
  for (const node of nodes) {
    if (!node.jit) continue;
    let up = node.parent;
    while (up && !(up.jit && up.jit.name === node.jit.name)) up = up.parent;
    if (!up) incl.set(node.jit.name, (incl.get(node.jit.name) ?? 0) + node.count);
  }
  if (incl.size) {
    console.log("\n== compiled JS functions (inclusive time)");
    for (const [k, v] of top(incl)) console.log(`${pct(v)} ${k}`);
  }

  if (opts.callers.length) {
    const wanted = new Set(opts.callers);
    const callers = new Map();
    for (const node of nodes) {
      if (!wanted.has(node.name)) continue;
      let up = node.parent;
      while (up && !up.jit) up = up.parent;
      const key = `${up ? up.jit.name : "(interpreted or native)"} -> ${node.name}`;
      callers.set(key, (callers.get(key) ?? 0) + node.count);
    }
    console.log(`\n== callers of ${opts.callers.join(", ")} (time inside them)`);
    for (const [k, v] of top(callers)) console.log(`${pct(v)} ${k}`);
  }
}

const run = opts.sample ? { sample: opts.sample, map: opts.map, cleanup: false } : await record();
try {
  report(readCallGraph(readFileSync(run.sample, "utf8"), readMap(run.map)));
} finally {
  if (run.cleanup) {
    rmSync(run.sample, { force: true });
    rmSync(run.map, { force: true });
  } else if (!opts.sample) {
    console.log(`\nsample: ${run.sample}\nperf map: ${run.map}`);
  }
}
