// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import { GROUPS, MODULES } from './src/data/modules.mjs';
import { dark, light } from './src/lib/code-theme.mjs';
import { GITHUB } from './src/lib/repo.mjs';

// GitHub Pages serves this repository's site at https://lingxia-dev.github.io/Rong/.
// Another address builds with SITE_URL=https://<domain> BASE_PATH=/<path>.
const site = process.env.SITE_URL ?? 'https://lingxia-dev.github.io';
const base = process.env.BASE_PATH ?? '/Rong';

/** @param {string} label @param {string} zh @param {any[]} items */
const group = (label, zh, items) => ({ label, translations: { 'zh-CN': zh }, items });

export default defineConfig({
  site,
  base,
  trailingSlash: 'ignore',
  integrations: [
    // The docs: /guide/* and /modules/*, Chinese under /zh/. The landing pages are src/pages.
    starlight({
      title: 'Rong',
      favicon: '/favicon.svg',
      customCss: ['./src/styles/starlight.css'],
      expressiveCode: {
        themes: /** @type {any} */ ([dark, light]),
        useStarlightUiThemeColors: true,
        defaultProps: { overridesByLang: { 'bash,sh,shell': { frame: 'none' } } },
        styleOverrides: { borderRadius: '0.75rem', frames: { shadowColor: 'transparent' } },
      },
      components: {
        MarkdownContent: './src/components/docs/MarkdownContent.astro',
        SiteTitle: './src/components/docs/SiteTitle.astro',
        FallbackContentNotice: './src/components/docs/FallbackContentNotice.astro',
      },
      head: [{ tag: 'meta', attrs: { property: 'og:image', content: `${new URL(`${base.replace(/\/$/, '')}/og.png`, site)}` } }],
      social: [{ icon: 'github', label: 'GitHub', href: GITHUB }],
      defaultLocale: 'root',
      locales: { root: { label: 'English', lang: 'en' }, zh: { label: '简体中文', lang: 'zh-CN' } },
      editLink: { baseUrl: `${GITHUB}/edit/master/website/` },
      sidebar: [
        group('Embed Rong', '嵌入 Rong', ['guide/getting-started', 'guide/engines', 'guide/functions', 'guide/classes', 'guide/modules']),
        group('Run it well', '稳定运行', ['guide/threads', 'guide/deadlines']),
        group('Write JavaScript', '编写 JavaScript', ['guide/scripts', { slug: 'guide/javascript-testing', label: 'Test JavaScript', translations: { 'zh-CN': '测试 JavaScript' } }]),
        group('Modules', '模块', [
          { slug: 'modules', label: 'Overview', translations: { 'zh-CN': '总览' } },
          ...GROUPS.map((g) => ({
            ...group(g.title.en, g.title.zh, Object.entries(MODULES).filter(([, m]) => m.group === g.id)
              .map(([name, m]) => ({ slug: `modules/rong_${name}`, label: m.title.en, translations: { 'zh-CN': m.title.zh } }))),
            collapsed: true,
          })),
        ]),
      ],
    }),
  ],
});
