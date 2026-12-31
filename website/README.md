# Rong website

The site at <https://lingxia-dev.github.io/Rong/>: a landing page and the docs, in English at the root and in Chinese under `/zh/`. It is built with [Astro](https://astro.build) and [Starlight](https://starlight.astro.build).

```bash
npm ci
npm run dev      # http://localhost:4321/Rong/
npm run build    # the site in dist/
npm run preview  # serve dist/
```

## Where things are

| What | Where |
|---|---|
| Landing page text, both languages | `src/i18n/home.ts` |
| Landing page sections | `src/components/` |
| Guides | `src/content/docs/guide/` and `src/content/docs/zh/guide/` |
| Module reference | the repository's `docs/api/*.md`, or the module's `README.md` |
| JavaScript testing guide | `docs/guides/javascript-testing.md` |
| Names and one-line descriptions of modules | `src/data/modules.mjs` |
| Colors and fonts | `src/styles/fonts.css` |

Change an English page and its Chinese one together. The module reference and the testing guide are in English only.

## Nothing is copied by hand

- `scripts/gen-docs.mjs` turns the repository's documents into pages. The pages are ignored by git: edit the documents.
- `src/lib/repo.mjs` reads versions, the module list with its dependencies, and the JavaScriptCore downloads from the repository.
- Code samples marked "From …" are cut out of tests, examples and documents by `Excerpt.astro`.

The build stops with a message when one of these no longer matches, for example when a module has no description or the first line of an excerpt has changed. A new module needs an entry in `src/data/modules.mjs`.

## Deploying

`.github/workflows/deploy-website.yml` builds and publishes the site when a push to `master` changes `website/` or a file the site reads. It also runs after a product release, for the version number, and by hand. If the site reads a new file, add its path to the workflow.

To build for another address, set both variables:

```bash
SITE_URL=https://example.com BASE_PATH=/ npm run build
```
