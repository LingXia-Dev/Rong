// Publishes the repository's own documents as pages: one per built-in module (docs/api, or the crate's README)
// and the JavaScript testing guide. The output is ignored by git; edit the sources, never the copies.
import { readdirSync, rmSync, writeFileSync } from 'node:fs';
import { posix } from 'node:path';
import { GITHUB, MODULE_NEEDS, blob, moduleDoc, read } from '../src/lib/repo.mjs';
import { MODULES } from '../src/data/modules.mjs';

const OUT = 'src/content/docs';
const pages = new Map([...MODULE_NEEDS.keys()].map((name) => [moduleDoc(name), `modules/rong_${name}`]));
pages.set('docs/guides/javascript-testing.md', 'guide/javascript-testing');

/** A relative link becomes the page made from that file, or the file on GitHub. */
function link(from, href) {
  if (/^[a-z]+:|^[#/]/i.test(href)) return href;
  const [path, hash] = href.split('#');
  const target = posix.join(posix.dirname(from), path);
  read(target);
  const page = pages.get(target);
  const url = page ? `${posix.relative(pages.get(from), page)}/` : blob(target);
  return hash ? `${url}#${hash}` : url;
}

function page(from, { title, description, lead = '' }) {
  let code = false;
  const body = read(from).replace(/^# .*\n/, '').split('\n').map((line) => {
    if (line.startsWith('```')) code = !code;
    if (code) return line;
    // Text inside inline code is not a link.
    return line.split('`').map((part, i) => (i % 2 ? part : part.replace(/\]\(([^)\s]+)\)/g, (_, href) => `](${link(from, href)})`))).join('`');
  }).join('\n').trim().replace(/^((?![#`]).+(?:\n.+)*\n\n)?/, (intro) => intro + lead);
  const front = { title, description, editUrl: `${GITHUB}/edit/master/${from}` };
  return `---\n${Object.entries(front).map(([k, v]) => `${k}: ${JSON.stringify(v)}`).join('\n')}\n---\n\n${body}\n`;
}

for (const file of readdirSync(`${OUT}/modules`)) if (file.startsWith('rong_')) rmSync(`${OUT}/modules/${file}`);

for (const [name, needs] of MODULE_NEEDS) {
  const { title, does } = MODULES[name];
  const with_ = needs.length ? ` It brings ${needs.map((n) => `[\`${n}\`](../rong_${n}/)`).join(', ')} with it.` : '';
  const lead = `Install it as \`"${name}"\` ([how](../../guide/modules/)) or use the crate [\`rong_${name}\`](https://docs.rs/rong_${name}).${with_}\n\n`;
  writeFileSync(`${OUT}/modules/rong_${name}.md`, page(moduleDoc(name), { title: title.en, description: `${does.en}.`, lead }));
}
writeFileSync(`${OUT}/guide/javascript-testing.md`, page('docs/guides/javascript-testing.md', {
  title: 'Test JavaScript',
  description: 'Write tests with @rongjs/test and run them in any engine.',
}));
console.log(`[gen-docs] ${pages.size} pages`);
