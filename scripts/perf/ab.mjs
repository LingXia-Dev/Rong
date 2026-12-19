#!/usr/bin/env node
// A/B: run several builds of the same benchmark in turn and compare their medians.
//
//   node scripts/perf/ab.mjs [options] <label>=<binary> <label>=<binary>... [-- args...]
//
// Each repetition runs every binary once, in turn, so a machine that heats up or gets busy
// affects all of them alike. Every binary gets the same args and the caller's environment.
//
// A result is a line `TAG key=value ...`, as the logic_bundles and view_bundles benchmarks of
// rong_quickjs_jit print (`LOGIC bundle=0 mode=jit cold_ms=12.3 ...`). Keys named by --id say
// which row a line is, numeric keys matching --metrics are measured; the rest is ignored.
//
// Options:
//   --reps <n>        repetitions (default 5)
//   --id <keys>       comma-separated row keys (default page,bundle,case,mode)
//   --metrics <re>    metric keys (default _(ms|us|ns|bytes)$)
//
// Example, two checkouts of Rong on the same View pages:
//   RONG_VIEW_PAGES=a/index.js:b/index.js VIEW_MODES=interp \
//     node scripts/perf/ab.mjs base=../rong-base/target/release/deps/view_bundles-1a2b \
//       new=target/release/deps/view_bundles-3c4d -- --ignored --nocapture

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";

const usage = () => {
  const text = readFileSync(new URL(import.meta.url), "utf8");
  const head = text.split("\n").slice(1).filter((l) => l.startsWith("//"));
  console.error(head.map((l) => l.slice(3)).join("\n"));
  process.exit(2);
};

const argv = process.argv.slice(2);
let reps = 5;
let ids = ["page", "bundle", "case", "mode"];
let metric = /_(ms|us|ns|bytes)$/;
const builds = [];
let args = [];
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  const value = () => {
    if (i + 1 >= argv.length) usage();
    return argv[++i];
  };
  if (a === "--") {
    args = argv.slice(i + 1);
    break;
  } else if (a === "--reps") reps = Number(value());
  else if (a === "--id") ids = value().split(",");
  else if (a === "--metrics") metric = new RegExp(value());
  else if (/^[^=-][^=]*=./.test(a)) {
    const at = a.indexOf("=");
    builds.push({ label: a.slice(0, at), binary: a.slice(at + 1) });
  } else usage();
}
if (builds.length === 0 || !(reps > 0)) usage();

// row -> metric -> label -> values
const results = new Map();
const order = [];
function record(label, output) {
  let seen = 0;
  for (const line of output.split("\n")) {
    const m = /^([A-Z][A-Z_]*) (.*)$/.exec(line);
    if (!m) continue;
    const fields = new Map();
    for (const token of m[2].split(" ")) {
      const kv = /^(\w+)=(\S+)$/.exec(token);
      if (kv && !fields.has(kv[1])) fields.set(kv[1], kv[2]);
    }
    const row = [m[1], ...ids.filter((k) => fields.has(k)).map((k) => `${k}=${fields.get(k)}`)].join(" ");
    for (const [key, raw] of fields) {
      const v = Number(raw);
      if (!metric.test(key) || !Number.isFinite(v)) continue;
      if (!results.has(row)) {
        results.set(row, new Map());
        order.push(row);
      }
      const metrics = results.get(row);
      if (!metrics.has(key)) metrics.set(key, new Map());
      const byLabel = metrics.get(key);
      if (!byLabel.has(label)) byLabel.set(label, []);
      byLabel.get(label).push(v);
      seen++;
    }
  }
  return seen;
}

for (let rep = 1; rep <= reps; rep++) {
  for (const { label, binary } of builds) {
    process.stderr.write(`rep ${rep}/${reps} ${label}\r`);
    const run = spawnSync(binary, args, { encoding: "utf8", maxBuffer: 1 << 28 });
    const output = `${run.stdout ?? ""}${run.stderr ?? ""}`;
    if (run.error || run.status !== 0) {
      console.error(`\n${label} (${binary}) failed: ${run.error ?? `exit ${run.status}`}`);
      console.error(output.split("\n").slice(-20).join("\n"));
      process.exit(1);
    }
    if (record(label, output) === 0) {
      console.error(`\n${label} printed no \`TAG key=value\` result lines; its output ends:`);
      console.error(output.split("\n").slice(-20).join("\n"));
      process.exit(1);
    }
  }
}
process.stderr.write("\n");

const median = (v) => {
  const s = [...v].sort((a, b) => a - b);
  const mid = s.length >> 1;
  return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
};
const labels = builds.map((b) => b.label);
const base = labels[0];
const header = ["row", "metric", ...labels, ...labels.slice(1).map((l) => `${l}/${base}`)];
const table = [];
for (const row of order) {
  for (const [key, byLabel] of results.get(row)) {
    const meds = labels.map((l) => (byLabel.has(l) ? median(byLabel.get(l)) : NaN));
    const fmt = (v) => (Number.isNaN(v) ? "-" : v.toFixed(3));
    const ratio = (v) => (Number.isNaN(v) || !meds[0] ? "-" : `${(v / meds[0]).toFixed(3)}x`);
    table.push([row, key, ...meds.map(fmt), ...meds.slice(1).map(ratio)]);
  }
}
const widths = header.map((h, i) => Math.max(h.length, ...table.map((r) => r[i].length)));
const print = (r) => console.log(r.map((c, i) => (i < 2 ? c.padEnd(widths[i]) : c.padStart(widths[i]))).join("  "));
console.log(`medians of ${reps} runs`);
print(header);
for (const r of table) print(r);
