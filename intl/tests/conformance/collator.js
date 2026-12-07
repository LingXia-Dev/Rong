// Intl.Collator and the String methods ECMA-402 builds on it, per their clauses: the
// constructor and its options, resolvedOptions, supportedLocalesOf, compare under each option,
// the tailorings of the languages CLDR tailors, localeCompare as a Collator, and normalize.

const C = Intl.Collator;
const sorted = (list, locale, options) => list.slice().sort(new C(locale, options).compare).join(' ');

test('sec-the-intl-collator-constructor', 'name, length, prototype, methods', () => {
  verifyFunction(C, 'Collator', 0, true);
  verifyProperty(Intl, 'Collator', { writable: true, enumerable: false, configurable: true });
  verifyProperty(C, 'prototype', { writable: false, enumerable: false, configurable: false });
  verifyProperty(C.prototype, 'constructor', { value: C, writable: true, enumerable: false, configurable: true });
  verifyToStringTag(C.prototype, 'Intl.Collator');
  assert.sameValue(Object.getPrototypeOf(C), Function.prototype);
  verifyMethod(C, 'supportedLocalesOf', 1);
  verifyGetter(C.prototype, 'compare');
  verifyMethod(C.prototype, 'resolvedOptions', 0);
});

test('sec-intl.collator', 'callable without new; subclassing; a NewTarget without a prototype', () => {
  assert.sameValue(Object.getPrototypeOf(C('en')), C.prototype);
  assert.sameValue(C('en').resolvedOptions().locale, 'en');
  class Sub extends C {}
  assert.sameValue(Object.getPrototypeOf(new Sub('en')), Sub.prototype);
  const nt = function () {}.bind();
  Object.defineProperty(nt, 'prototype', { value: null });
  assert.sameValue(Object.getPrototypeOf(Reflect.construct(C, ['en'], nt)), C.prototype);
});

test('sec-initializecollator', 'options are read once each, in the spec order', () => {
  const log = [];
  new C('en', readLog(log));
  assert.deepEqual(log, ['usage', 'localeMatcher', 'collation', 'numeric', 'caseFirst', 'sensitivity',
    'ignorePunctuation']);
  assert.throws(TypeError, () => new C('en', null));
  assert.sameValue(new C('en', 5).resolvedOptions().usage, 'sort', 'options are coerced to an object');
  assert.throws(RangeError, () => new C('en', { usage: 'x' }));
  assert.throws(RangeError, () => new C('en', { sensitivity: 'x' }));
  assert.throws(RangeError, () => new C('en', { caseFirst: 'x' }));
  assert.throws(RangeError, () => new C('en', { collation: 'a b' }));
  assert.throws(RangeError, () => new C('not a tag!'));
});

test('sec-intl.collator.prototype.resolvedoptions', 'resolvedOptions', () => {
  const ro = new C('sv').resolvedOptions();
  assert.deepEqual(Object.keys(ro), ['locale', 'usage', 'sensitivity', 'ignorePunctuation', 'collation',
    'numeric', 'caseFirst']);
  assert.deepEqual(ro, { locale: 'sv', usage: 'sort', sensitivity: 'variant', ignorePunctuation: false,
    collation: 'default', numeric: false, caseFirst: 'false' });
  assert.sameValue(new C('en', { usage: 'search' }).resolvedOptions().usage, 'search');
  assert.sameValue(new C('th').resolvedOptions().ignorePunctuation, true, 'Thai ignores punctuation');
  assert.sameValue(new C('th', { ignorePunctuation: false }).resolvedOptions().ignorePunctuation, false);
  assert.sameValue(new C().resolvedOptions().locale, 'en-US', 'the default locale');
});

only('rong', "JavaScriptCore's ICU builds have no Maltese tailoring and differ in Thai search defaults",
  'sec-intl.collator.prototype.resolvedoptions', 'locale defaults: Maltese upper case first, Thai search', () => {
    assert.sameValue(new C('mt').resolvedOptions().caseFirst, 'upper');
    assert.sameValue(sorted(['a', 'A', 'b', 'B'], 'mt'), 'A a B b');
    assert.sameValue(new C('th', { usage: 'search' }).resolvedOptions().ignorePunctuation, false,
      'Thai search data does not ignore punctuation');
  });

test('sec-collator-comparestrings', 'usage search compares by the search collation', () => {
  assert.sameValue(sorted(['AE', '\u00c4'], 'de'), '\u00c4 AE');
  assert.sameValue(sorted(['AE', '\u00c4'], 'de', { usage: 'search' }), 'AE \u00c4');
  const ro = new C('de-u-co-phonebk', { usage: 'search', collation: 'phonebk' }).resolvedOptions();
  assert.sameValue(ro.locale, 'de', 'search data has no collation types');
  assert.sameValue(ro.collation, 'default');
});

test('sec-intl.collator', 'extension keys and the options that override them', () => {
  const ro = (tag, options) => new C(tag, options).resolvedOptions();
  assert.sameValue(ro('en-u-kn').locale, 'en-u-kn');
  assert.sameValue(ro('de-u-attrval-co-phonebk').locale, 'de-u-co-phonebk', 'attributes are left out');
  assert.sameValue(ro('en-u-kn').numeric, true);
  assert.sameValue(ro('en-u-kn-true', { numeric: false }).numeric, false);
  assert.sameValue(ro('en-u-kf-upper').caseFirst, 'upper');
  assert.sameValue(ro('en', { caseFirst: 'lower' }).caseFirst, 'lower');
  assert.sameValue(ro('de-u-co-phonebk').locale, 'de-u-co-phonebk');
  assert.sameValue(ro('de-u-co-phonebk').collation, 'phonebk');
  assert.sameValue(ro('de', { collation: 'phonebk' }).collation, 'phonebk');
  assert.sameValue(ro('en-u-co-phonebk').locale, 'en', 'a collation the language lacks is dropped');
  assert.sameValue(ro('en-u-co-phonebk').collation, 'default');
  assert.sameValue(ro('de-u-co-standard').collation, 'default', 'standard is not a value to ask for');
});

test('sec-intl.collator.supportedlocalesof', 'supportedLocalesOf', () => {
  assert.deepEqual(C.supportedLocalesOf(['sv', 'zh', 'de-AT', 'en-US']), ['sv', 'zh', 'de-AT', 'en-US']);
  assert.throws(RangeError, () => C.supportedLocalesOf('en', { localeMatcher: 'x' }));
});

test('sec-intl.collator.prototype.compare', 'receivers; the bound function', () => {
  for (const bad of [undefined, null, 1, {}, new Intl.ListFormat(), C.prototype]) {
    assert.throws(TypeError, () => Object.getOwnPropertyDescriptor(C.prototype, 'compare').get.call(bad),
      'compare on ' + show(bad));
    assert.throws(TypeError, () => C.prototype.resolvedOptions.call(bad), 'resolvedOptions on ' + show(bad));
  }
  const collator = new C('en');
  const compare = collator.compare;
  assert.sameValue(collator.compare, compare, 'bound once');
  verifyFunction(compare, '', 2, false);
  assert.sameValue(compare('a', 'b'), -1);
  assert.sameValue(compare('b', 'a'), 1);
  assert.sameValue(compare('a', 'a'), 0);
  assert.sameValue(compare(1, '1'), 0, 'arguments are strings');
  assert.sameValue(compare(), 0, 'undefined is "undefined"');
  assert.throws(TypeError, () => compare(Symbol(), 'a'));
});

test('sec-collator-comparestrings', 'canonically equivalent strings are equal', () => {
  const compare = new C('en').compare;
  assert.sameValue(compare('ä', 'ä'), 0);
  assert.sameValue(compare('ṩ', 'ṩ'), 0);
  assert.sameValue(compare('ṩ', 'ṩ'), 0);
});

test('sec-collator-comparestrings', 'sensitivity', () => {
  const compare = (sensitivity, x, y) => new C('en', { sensitivity }).compare(x, y);
  assert.sameValue(compare('base', 'a', 'á'), 0);
  assert.sameValue(compare('base', 'a', 'A'), 0);
  assert.sameValue(compare('base', 'a', 'b'), -1);
  assert.sameValue(compare('accent', 'a', 'A'), 0);
  assert.sameValue(compare('accent', 'a', 'á'), -1);
  assert.sameValue(compare('case', 'a', 'á'), 0);
  assert.sameValue(compare('case', 'a', 'A'), -1);
  assert.sameValue(compare('variant', 'a', 'A'), -1);
  assert.sameValue(compare('variant', 'a', 'á'), -1);
});

test('sec-collator-comparestrings', 'numeric, caseFirst and ignorePunctuation', () => {
  assert.sameValue(sorted(['a10', 'a2', 'a1'], 'en'), 'a1 a10 a2');
  assert.sameValue(sorted(['a10', 'a2', 'a1'], 'en', { numeric: true }), 'a1 a2 a10');
  assert.sameValue(sorted(['a10', 'a2', 'a1'], 'en-u-kn'), 'a1 a2 a10');
  assert.sameValue(sorted(['a', 'A', 'b', 'B'], 'en'), 'a A b B');
  assert.sameValue(sorted(['a', 'A', 'b', 'B'], 'en', { caseFirst: 'upper' }), 'A a B b');
  assert.sameValue(new C('en').compare('a-b', 'ab'), -1);
  assert.sameValue(new C('en', { ignorePunctuation: true }).compare('a-b', 'ab'), 0);
  assert.sameValue(new C('th').compare('a-b', 'ab'), 0);
});

test('sec-collator-comparestrings', 'the tailorings of the languages CLDR tailors', () => {
  assert.sameValue(sorted(['ö', 'a', 'z', 'å', 'ä'], 'sv'), 'a z å ä ö',
    'Swedish puts å ä ö after z');
  assert.sameValue(sorted(['ö', 'a', 'z', 'å', 'ä'], 'de'), 'a å ä ö z');
  assert.sameValue(sorted(['中', '阿', '爸', '长'], 'zh'), '阿 爸 长 中',
    'Chinese in pinyin order');
  assert.sameValue(new C('zh').resolvedOptions().locale, 'zh',
    'Chinese, whose tailoring is keyed by script (und-Hans), resolves as itself');
  assert.sameValue(sorted(['中', '阿', '爸', '长'], 'zh-Hant'), '中 长 爸 阿',
    'Traditional Chinese by stroke count');
  assert.sameValue(sorted(['cz', 'ch', 'd'], 'es'), 'ch cz d');
  assert.sameValue(sorted(['cz', 'ch', 'd'], 'es-u-co-trad'), 'cz ch d', 'traditional Spanish ch');
  assert.sameValue(sorted(['af', 'ä', 'ad'], 'de'), 'ä ad af');
  assert.sameValue(sorted(['af', 'ä', 'ad'], 'de-u-co-phonebk'), 'ad ä af', 'phone book ä as ae');
  assert.sameValue(sorted(['ç', 'd', 'c'], 'tr'), 'c ç d');
  assert.sameValue(sorted(['ch', 'h', 'i'], 'cs'), 'h ch i', 'Czech ch after h');
});

test('sec-string.prototype.localecompare', 'localeCompare is a Collator', () => {
  verifyMethod(String.prototype, 'localeCompare', 1);
  const words = ['ä', 'a', 'A', 'z', 'ö', 'a10', 'a2', 'a-b', 'ab', '中', '阿', 'ch', 'cz'];
  const settings = [
    [undefined, undefined], ['sv', undefined], ['de', { sensitivity: 'base' }], ['en', { numeric: true }],
    ['en', { caseFirst: 'upper' }], ['zh', undefined], ['th', undefined], ['es-u-co-trad', undefined],
    [['xx', 'sv'], { ignorePunctuation: true }],
  ];
  for (const [locales, options] of settings) {
    const compare = new C(locales, options).compare;
    for (const x of words) {
      for (const y of words) {
        assert.sameValue(x.localeCompare(y, locales, options), compare(x, y),
          show(x) + ' ' + show(y) + ' ' + show(locales) + ' ' + show(options));
      }
    }
  }
  assert.sameValue(String.prototype.localeCompare.call(1, '1'), 0, 'this is a string');
  assert.throws(TypeError, () => String.prototype.localeCompare.call(undefined, 'a'));
  assert.throws(RangeError, () => 'a'.localeCompare('b', 'not a tag!'));
  assert.throws(RangeError, () => 'a'.localeCompare('b', 'en', { sensitivity: 'x' }));
});

test('sec-string.prototype.localecompare', 'options are read on every call', () => {
  const log = [];
  'a'.localeCompare('b', 'en', readLog(log));
  'a'.localeCompare('b', 'en', readLog(log));
  assert.sameValue(log.length, 14);
});

test('sec-string.prototype.localecompare', 'lone surrogates compare without throwing', () => {
  assert.sameValue(typeof '\ud800'.localeCompare('a'), 'number');
  assert.sameValue('a\ud800'.localeCompare('a\ud800'), 0);
  assert.sameValue(new C('en').compare('\udfffb', '\udfffa'), 1);
});

test('sec-string.prototype.normalize', 'every form', () => {
  verifyMethod(String.prototype, 'normalize', 0);
  assert.sameValue('Å'.normalize(), 'Å');
  assert.sameValue('Å'.normalize('NFC'), 'Å');
  assert.sameValue('Å'.normalize('NFD'), 'Å');
  assert.sameValue('ﬁ'.normalize('NFKC'), 'fi');
  assert.sameValue('ﬁ'.normalize('NFC'), 'ﬁ', 'a compatibility character stays under NFC');
  assert.sameValue('ẛ̣'.normalize('NFC'), 'ẛ̣');
  assert.sameValue('ẛ̣'.normalize('NFD'), 'ẛ̣');
  assert.sameValue('ẛ̣'.normalize('NFKC'), 'ṩ');
  assert.sameValue('ẛ̣'.normalize('NFKD'), 'ṩ');
  assert.sameValue('가'.normalize('NFD'), '가', 'Hangul syllables decompose');
  assert.sameValue('가'.normalize('NFC'), '가');
  assert.sameValue('\ud800́é'.normalize('NFC'), '\ud800́é', 'a lone surrogate stays');
  assert.sameValue(''.normalize('NFKD'), '');
  assert.throws(RangeError, () => 'a'.normalize('nfc'));
  assert.throws(TypeError, () => String.prototype.normalize.call(undefined));
});
