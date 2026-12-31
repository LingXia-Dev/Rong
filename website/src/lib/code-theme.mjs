// One pair of code themes for the landing page and the docs: ink, one vermilion for the language's own words.
const scopes = {
  comment: ['comment', 'punctuation.definition.comment'],
  keyword: ['keyword', 'storage', 'keyword.operator.new', 'meta.attribute', 'punctuation.definition.attribute', 'entity.other.attribute-name', 'support.macro', 'entity.name.function.macro', 'constant.language', 'variable.language'],
  string: ['string', 'punctuation.definition.string', 'constant.character.escape'],
  number: ['constant.numeric'],
  type: ['entity.name.type', 'support.type', 'support.class', 'entity.name.section', 'entity.name.tag', 'support.type.property-name.toml', 'entity.name.type.numeric', 'variable.other.key'],
  plain: ['keyword.operator', 'punctuation', 'variable', 'meta.function-call', 'entity.name.namespace', 'meta.attribute.rust meta.brackets', 'constant.other', 'punctuation.definition.template-expression', 'string.unquoted', 'string.template meta.template.expression'],
  name: ['entity.name.function', 'support.function'],
};

/** @param {string} name @param {'light' | 'dark'} type @param {string} bg @param {string} fg @param {Record<string, string>} c */
const theme = (name, type, bg, fg, c) => ({
  name, type,
  colors: { 'editor.background': bg, 'editor.foreground': fg, 'terminal.ansiGreen': c.string },
  settings: [
    { settings: { background: bg, foreground: fg } },
    ...Object.entries(scopes).map(([key, scope]) => ({
      scope,
      settings: { foreground: c[key] ?? fg, ...(key === 'name' ? { fontStyle: 'bold' } : {}) },
    })),
  ],
});

export const light = theme('rong-light', 'light', '#ffffff', '#1b1e25', {
  comment: '#5f6775', keyword: '#b02a10', string: '#0c6352', number: '#80500a', type: '#274f8f',
});
export const dark = theme('rong-dark', 'dark', '#14171d', '#e4e7ec', {
  comment: '#929bab', keyword: '#ff8a70', string: '#7fd0bb', number: '#e5b872', type: '#a3c0f2',
});
