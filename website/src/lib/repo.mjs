// Facts the site states, read from the repository when it is built. A source that has moved fails the build.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { MODULES } from '../data/modules.mjs';

// npm runs every script from website/.
const ROOT = resolve(process.cwd(), '..');
export const GITHUB = 'https://github.com/LingXia-Dev/Rong';
export const blob = (/** @type {string} */ path) => `${GITHUB}/blob/master/${path}`;

/** @param {string} path */
export function read(path) {
  if (!existsSync(join(ROOT, path))) throw new Error(`[site] ${path} is not in the repository`);
  return readFileSync(join(ROOT, path), 'utf8').replace(/\r/g, '');
}

/** @param {string} path @param {RegExp} pattern */
function find(path, pattern) {
  const found = read(path).match(pattern)?.[1];
  if (!found) throw new Error(`[site] ${pattern} matches nothing in ${path}`);
  return found;
}

const minor = (/** @type {string} */ version) => version.split('.').slice(0, 2).join('.');

/** The newest product release: its tag, or the changelog where tags are not fetched. */
function release() {
  try {
    const tag = execFileSync('git', ['describe', '--tags', '--abbrev=0', '--match', 'v[0-9]*'], { cwd: ROOT, stdio: ['ignore', 'pipe', 'ignore'] })
      .toString().trim();
    if (/^v\d+\.\d+\.\d+$/.test(tag)) return tag.slice(1);
  } catch {
    // Not a git checkout.
  }
  return find('CHANGELOG.md', /^## \[(\d+\.\d+\.\d+)\]/m);
}

export const RELEASE = release();
/** The version to write in Cargo.toml: the crate's, which a release may leave alone. */
export const RONG_VERSION = minor(find('Cargo.toml', /^\[package\]\nname = "rong"\nversion = "([\d.]+)"/m));
export const MODULES_VERSION = minor(find('rong_modules/Cargo.toml', /^version = "([\d.]+)"/m));
export const RUST_VERSION = find('Cargo.toml', /^rust-version = "([\d.]+)"/m);

/** Module name → the modules it brings along, in the order rong_modules installs them. */
export const MODULE_NEEDS = new Map(
  [...read('rong_modules/src/lib.rs').split('define_modules!(').at(-1).split('\n);')[0]
    .matchAll(/\(\s*"\w+",\s*"(\w+)",\s*\[([^\]]*)\],/g)]
    .map(([, name, needs]) => [name, [...needs.matchAll(/"(\w+)"/g)].map((m) => m[1])]),
);

/** The document a module's page is made from. @param {string} name */
export const moduleDoc = (name) =>
  existsSync(join(ROOT, `docs/api/${name}.md`)) ? `docs/api/${name}.md` : `modules/rong_${name}/README.md`;

for (const name of new Set([...MODULE_NEEDS.keys(), ...Object.keys(MODULES)])) {
  if (!MODULE_NEEDS.has(name)) throw new Error(`[site] src/data/modules.mjs lists ${name}, which rong_modules does not have`);
  if (!MODULES[name]) throw new Error(`[site] rong_modules has ${name}; describe it in src/data/modules.mjs`);
  const text = read(moduleDoc(name));
  for (const given of MODULES[name].gives) {
    if (!text.includes(given)) throw new Error(`[site] ${moduleDoc(name)} does not mention ${given}`);
  }
}

/** Targets with a prebuilt JavaScriptCore, as Rust names them. */
export const JSC_PREBUILT = [...read('javascriptcore/sys/webkit-artifacts.tsv').matchAll(/^([a-z0-9_]+-[a-z0-9_-]+)\s+jsc-/gm)].map((m) => m[1]);
for (const os of ['linux', 'windows']) {
  if (!JSC_PREBUILT.some((t) => t.includes(os))) throw new Error(`[site] no prebuilt JavaScriptCore for ${os} any more; the engine map says there is`);
}

/**
 * Lines of a repository file, from the one that starts with `from` to the first after it that starts with `to`,
 * both included and moved to the left edge. @param {string} path @param {string} from @param {string} [to]
 */
export function excerpt(path, from, to) {
  const lines = read(path).split('\n');
  const first = lines.findIndex((l) => l.trimStart().startsWith(from));
  const last = to === undefined ? first : lines.findIndex((l, i) => i > first && l.trimEnd().startsWith(to));
  if (first < 0 || last < 0) throw new Error(`[site] ${path} has no lines from “${from}” to “${to}”`);
  const cut = lines.slice(first, last + 1);
  const indent = Math.min(...cut.filter((l) => l.trim()).map((l) => l.search(/\S/)));
  return cut.map((l) => l.slice(indent)).join('\n');
}

/** The first code block of a Markdown file that contains `has`. @param {string} path @param {string} has */
export function fence(path, has) {
  const block = [...read(path).matchAll(/^```\w*\n([\s\S]*?)^```$/gm)].map((m) => m[1].trimEnd()).find((b) => b.includes(has));
  if (!block) throw new Error(`[site] ${path} has no code block with “${has}”`);
  return block;
}
