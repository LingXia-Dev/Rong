// Intl.Segmenter, per ECMA-402's clauses: the constructor and its options, resolvedOptions,
// segment, the %IntlSegmentsPrototype% (containing, @@iterator), the segment iterator and the
// segment data objects, for each granularity. Chinese words come from the dictionary.

const S = Intl.Segmenter;
const segments = (granularity, text, locale) =>
  [...new S(locale || 'en', { granularity }).segment(text)].map((d) => d.segment);

test('sec-intl-segmenter-constructor', 'name, length, prototype, methods', () => {
  verifyFunction(S, 'Segmenter', 0, true);
  verifyProperty(Intl, 'Segmenter', { writable: true, enumerable: false, configurable: true });
  verifyProperty(S, 'prototype', { writable: false, enumerable: false, configurable: false });
  verifyProperty(S.prototype, 'constructor', { value: S, writable: true, enumerable: false, configurable: true });
  verifyToStringTag(S.prototype, 'Intl.Segmenter');
  assert.sameValue(Object.getPrototypeOf(S), Function.prototype);
  verifyMethod(S, 'supportedLocalesOf', 1);
  verifyMethod(S.prototype, 'segment', 1);
  verifyMethod(S.prototype, 'resolvedOptions', 0);
});

test('sec-intl-segmenter-constructor', 'needs new; subclassing; a NewTarget without a prototype', () => {
  assert.throws(TypeError, () => S());
  class Sub extends S {}
  assert.sameValue(Object.getPrototypeOf(new Sub('en')), Sub.prototype);
  const nt = function () {}.bind();
  Object.defineProperty(nt, 'prototype', { value: null });
  assert.sameValue(Object.getPrototypeOf(Reflect.construct(S, ['en'], nt)), S.prototype);
});

test('sec-intl.segmenter', 'options are read once each, in the spec order', () => {
  const log = [];
  new S('en', readLog(log));
  assert.deepEqual(log, ['localeMatcher', 'granularity']);
  assert.throws(TypeError, () => new S('en', null));
  assert.throws(TypeError, () => new S('en', 5), 'options must be an object');
  assert.throws(RangeError, () => new S('en', { granularity: 'line' }));
  assert.throws(RangeError, () => new S('en', { localeMatcher: 'x' }));
  assert.throws(RangeError, () => new S('not a tag!'));
});

test('sec-intl.segmenter.prototype.resolvedoptions', 'resolvedOptions', () => {
  const ro = new S('en-US', { granularity: 'word' }).resolvedOptions();
  assert.deepEqual(Object.keys(ro), ['locale', 'granularity']);
  assert.sameValue(ro.locale, 'en-US');
  assert.sameValue(ro.granularity, 'word');
  assert.sameValue(new S('zh').resolvedOptions().granularity, 'grapheme');
  assert.sameValue(new S().resolvedOptions().locale, 'en-US', 'the default locale');
});

test('sec-intl.segmenter.supportedlocalesof', 'supportedLocalesOf', () => {
  assert.deepEqual(S.supportedLocalesOf(['en-US', 'zh-Hans', 'ja']), ['en-US', 'zh-Hans', 'ja']);
  assert.throws(RangeError, () => S.supportedLocalesOf('en', { localeMatcher: 'x' }));
});

test('sec-intl.segmenter.prototype.segment', 'receivers and the string', () => {
  for (const bad of [undefined, null, 1, {}, new Intl.ListFormat(), S.prototype]) {
    assert.throws(TypeError, () => S.prototype.segment.call(bad, 'a'), 'segment on ' + show(bad));
    assert.throws(TypeError, () => S.prototype.resolvedOptions.call(bad), 'resolvedOptions on ' + show(bad));
  }
  const seg = new S('en');
  assert.throws(TypeError, () => seg.segment(Symbol('x')));
  assert.deepEqual([...seg.segment(12)].map((d) => d.segment), ['1', '2'], 'ToString');
  assert.deepEqual([...seg.segment()].map((d) => d.segment), ['u', 'n', 'd', 'e', 'f', 'i', 'n', 'e', 'd']);
  assert.deepEqual([...seg.segment('')], []);
});

test('sec-%intlsegmentsprototype%-object', 'the Segments prototype and the iterator prototype', () => {
  const segs = new S('en').segment('ab');
  const proto = Object.getPrototypeOf(segs);
  assert.sameValue(Object.getPrototypeOf(proto), Object.prototype);
  assert.deepEqual(Reflect.ownKeys(segs), []);
  verifyMethod(proto, 'containing', 1);
  verifyProperty(proto, Symbol.iterator, { writable: true, enumerable: false, configurable: true });
  assert.sameValue(proto[Symbol.iterator].length, 0);
  assert.sameValue(Object.prototype.hasOwnProperty.call(proto, Symbol.toStringTag), false);
  assert.throws(TypeError, () => proto.containing.call({}, 0));
  assert.throws(TypeError, () => proto[Symbol.iterator].call({}));
  const it = segs[Symbol.iterator]();
  const itProto = Object.getPrototypeOf(it);
  const iteratorPrototype = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
  assert.sameValue(Object.getPrototypeOf(itProto), iteratorPrototype);
  assert.sameValue(it[Symbol.iterator](), it, '%IteratorPrototype%[@@iterator]');
  verifyMethod(itProto, 'next', 0);
  assert.throws(TypeError, () => itProto.next.call({}));
  assert.throws(TypeError, () => itProto.next.call(segs));
});

test('sec-createsegmentdataobject', 'segment data: keys in order, isWordLike for word only', () => {
  const [grapheme] = new S('en').segment('ab');
  assert.deepEqual(Object.keys(grapheme), ['segment', 'index', 'input']);
  assert.deepEqual(grapheme, { segment: 'a', index: 0, input: 'ab' });
  assert.sameValue(Object.getPrototypeOf(grapheme), Object.prototype);
  const words = [...new S('en', { granularity: 'word' }).segment('Hi, 42 cats!')];
  assert.deepEqual(Object.keys(words[0]), ['segment', 'index', 'input', 'isWordLike']);
  assert.deepEqual(words.map((d) => [d.segment, d.index]), [
    ['Hi', 0], [',', 2], [' ', 3], ['42', 4], [' ', 6], ['cats', 7], ['!', 11],
  ]);
  // A number's isWordLike is checked on rong only, below.
  assert.deepEqual(words.filter((d) => d.segment !== '42').map((d) => d.isWordLike),
    [true, false, false, false, true, false]);
  const [sentence] = new S('en', { granularity: 'sentence' }).segment('One.');
  assert.deepEqual(Object.keys(sentence), ['segment', 'index', 'input']);
});

only('rong', 'JavaScriptCore names the method "anonymous" (system build) or tags the iterator "Segment String Iterator" (source build)',
  'sec-%intlsegmentsprototype%-object', 'the iterator method\'s name and the iterator\'s tag', () => {
  const segs = new S('en').segment('ab');
  assert.sameValue(Object.getPrototypeOf(segs)[Symbol.iterator].name, '[Symbol.iterator]');
  verifyToStringTag(Object.getPrototypeOf(segs[Symbol.iterator]()), 'Segmenter String Iterator');
});

only('rong', 'the system JavaScriptCore on macOS reads a number as not word-like',
  'sec-createsegmentdataobject', 'a number is word-like', () => {
  const words = [...new S('en', { granularity: 'word' }).segment('42 cats')];
  assert.sameValue(words[0].isWordLike, true);
});

test('sec-segment-iterator', 'iterating twice and a finished iterator', () => {
  const segs = new S('en', { granularity: 'word' }).segment('a b');
  assert.deepEqual([...segs].map((d) => d.segment), ['a', ' ', 'b']);
  assert.deepEqual([...segs].map((d) => d.segment), ['a', ' ', 'b'], 'each iterator starts over');
  const it = segs[Symbol.iterator]();
  it.next(); it.next(); it.next();
  const done = it.next();
  assert.deepEqual(Object.keys(done), ['value', 'done']);
  assert.sameValue(done.done, true);
  assert.sameValue(done.value, undefined);
  assert.sameValue(it.next().done, true);
});

test('sec-%intlsegmentsprototype%.containing', 'containing', () => {
  const segs = new S('en', { granularity: 'word' }).segment('Hello, world');
  assert.deepEqual(segs.containing(0), { segment: 'Hello', index: 0, input: 'Hello, world', isWordLike: true });
  assert.deepEqual(segs.containing(4), segs.containing(0));
  assert.sameValue(segs.containing(5).segment, ',');
  assert.sameValue(segs.containing(6).segment, ' ');
  assert.sameValue(segs.containing(11).segment, 'world');
  assert.sameValue(segs.containing(12), undefined, 'past the end');
  assert.sameValue(segs.containing(-1), undefined, 'before the start');
  assert.sameValue(segs.containing(Infinity), undefined);
  assert.sameValue(segs.containing(-Infinity), undefined);
  assert.sameValue(segs.containing().segment, 'Hello', 'undefined is 0');
  assert.sameValue(segs.containing(NaN).segment, 'Hello', 'NaN is 0');
  assert.sameValue(segs.containing(7.9).segment, 'world', 'truncated');
  assert.sameValue(segs.containing('8').segment, 'world', 'ToNumber');
  assert.sameValue(segs.containing(-0.5).segment, 'Hello', '-0.5 truncates to -0');
  assert.throws(TypeError, () => segs.containing(1n));
  assert.sameValue(new S('en').segment('').containing(0), undefined);
});

test('sec-intl-segmenter-grapheme', 'graphemes: emoji sequences, flags, combining marks, Hangul, CRLF', () => {
  assert.deepEqual(segments('grapheme', 'éa'), ['é', 'a'], 'a combining mark');
  assert.deepEqual(segments('grapheme', '👨‍👩‍👧‍👦x'), ['👨‍👩‍👧‍👦', 'x'], 'a ZWJ family');
  assert.deepEqual(segments('grapheme', '👍🏽👍'), ['👍🏽', '👍'], 'a skin tone modifier');
  assert.deepEqual(segments('grapheme', '🇨🇳🇯🇵🇺'), ['🇨🇳', '🇯🇵', '🇺'], 'regional indicator pairs');
  assert.deepEqual(segments('grapheme', '❤️a'), ['❤️', 'a'], 'a variation selector');
  assert.deepEqual(segments('grapheme', '각가'), ['각', '가'], 'Hangul jamo');
  assert.deepEqual(segments('grapheme', 'a\r\nb'), ['a', '\r\n', 'b'], 'CRLF');
  assert.deepEqual(segments('grapheme', '中文'), ['中', '文']);
  const segs = new S('en').segment('a👨‍👩‍👧b');
  assert.deepEqual(segs.containing(3), { segment: '👨‍👩‍👧', index: 1, input: 'a👨‍👩‍👧b' }, 'inside the sequence');
  assert.sameValue(segs.containing(9).segment, 'b');
});

test('sec-intl-segmenter-grapheme', 'lone surrogates are segments of their own, indices in code units', () => {
  const text = 'a\uD800b\uDC00😀';
  const data = [...new S('en').segment(text)];
  assert.deepEqual(data.map((d) => [d.segment, d.index]),
    [['a', 0], ['\uD800', 1], ['b', 2], ['\uDC00', 3], ['😀', 4]]);
  assert.sameValue(data[1].input, text, 'the input is the string as given');
  const words = [...new S('en', { granularity: 'word' }).segment('x\uD800 y')];
  assert.deepEqual(words.map((d) => d.index), [0, 1, 2, 3]);
});

only('rong', 'JavaScriptCore joins a mark or ZWJ to a lone surrogate before it, against UAX #29 GB4',
  'sec-intl-segmenter-grapheme', 'a lone surrogate breaks as a control: a following mark is its own cluster', () => {
  assert.deepEqual(segments('grapheme', '\uD800\u0301'), ['\uD800', '\u0301']);
  assert.deepEqual(segments('grapheme', '\uDC00\u200D'), ['\uDC00', '\u200D']);
  assert.deepEqual(segments('grapheme', 'e\u0301\uD800'), ['e\u0301', '\uD800']);
});

test('sec-%intlsegmentsprototype%.containing', 'segments of one string agree across segment() calls', () => {
  const segmenter = new S('en', { granularity: 'word' });
  const text = 'one two three';
  assert.deepEqual(segmenter.segment(text).containing(5), { segment: 'two', index: 4, input: text, isWordLike: true });
  assert.deepEqual(segmenter.segment(text).containing(9), { segment: 'three', index: 8, input: text, isWordLike: true });
  assert.sameValue(segmenter.segment('four').containing(1).segment, 'four', 'another string is segmented afresh');
  assert.sameValue(segmenter.segment(text).containing(0).segment, 'one');
});

only('rong', 'ICU joins supplementary ideographs by its dictionary; rong splits them one per word',
  'sec-intl-segmenter-word', 'ideographs outside the BMP split one per word', () => {
  assert.deepEqual(segments('word', '\u{20BB7}\u{20000}', 'zh'), ['\u{20BB7}', '\u{20000}']);
  assert.deepEqual(segments('word', '\u{20BB7}\u{20000}', 'en'), ['\u{20BB7}', '\u{20000}']);
  const mixed = [...new S('zh', { granularity: 'word' }).segment('\u{20BB7}北京')];
  assert.deepEqual(mixed.map((d) => [d.segment, d.isWordLike]), [['\u{20BB7}', true], ['北京', true]]);
});

test('sec-intl-segmenter-word', 'Thai words from the dictionary', () => {
  const th = [...new S('th', { granularity: 'word' }).segment('ภาษาไทยง่ายนิดเดียว')];
  assert.deepEqual(th.map((d) => d.segment), ['ภาษา', 'ไทย', 'ง่าย', 'นิด', 'เดียว']);
  assert.deepEqual(th.map((d) => d.isWordLike), [true, true, true, true, true]);
});

only('rong', 'the reference engine ships every dictionary; the suite leaves Lao\'s out',
  'sec-intl-segmenter-word', 'a script without its dictionary splits by grapheme cluster beside one with it', () => {
  const words = [...new S('en', { granularity: 'word' }).segment('ສະບາຍ ไทย')];
  assert.deepEqual(words.map((d) => d.segment), ['ສ', 'ະ', 'ບ', 'າ', 'ຍ', ' ', 'ไทย']);
  assert.deepEqual(words.map((d) => d.isWordLike), [true, true, true, true, true, false, true]);
});

test('sec-intl-segmenter-word', 'words: punctuation, numbers, apostrophes, whitespace runs', () => {
  assert.deepEqual(segments('word', "It's 3.14,  isn't it?"),
    ["It's", ' ', '3.14', ',', '  ', "isn't", ' ', 'it', '?']);
  assert.deepEqual(segments('word', 'Привет, мир'), ['Привет', ',', ' ', 'мир']);
  assert.deepEqual(segments('word', 'e-mail a_b'), ['e', '-', 'mail', ' ', 'a_b']);
});

test('sec-intl-segmenter-word', 'Chinese and Japanese words from the dictionary', () => {
  const zh = [...new S('zh', { granularity: 'word' }).segment('我们今天去北京大学。')];
  assert.deepEqual(zh.map((d) => d.segment), ['我们', '今天', '去', '北京', '大学', '。']);
  assert.deepEqual(zh.map((d) => d.isWordLike), [true, true, true, true, true, false]);
  assert.deepEqual(segments('word', 'abc中文 café, мир', 'zh'), ['abc', '中文', ' ', 'café', ',', ' ', 'мир']);
  assert.deepEqual(segments('word', '東京は日本の首都です', 'ja'), ['東京', 'は', '日本', 'の', '首都', 'です']);
  const segs = new S('zh', { granularity: 'word' }).segment('我们今天');
  assert.deepEqual(segs.containing(3), { segment: '今天', index: 2, input: '我们今天', isWordLike: true });
});

test('sec-intl-segmenter-sentence', 'sentences', () => {
  assert.deepEqual(segments('sentence', 'Hello there. How are you? Fine!'),
    ['Hello there. ', 'How are you? ', 'Fine!']);
  assert.deepEqual(segments('sentence', 'Mr. Smith went. He left.'), ['Mr. ', 'Smith went. ', 'He left.']);
  assert.deepEqual(segments('sentence', '你好。今天天气很好！走吧'), ['你好。', '今天天气很好！', '走吧']);
  assert.deepEqual(segments('sentence', 'line one\nline two'), ['line one\n', 'line two']);
  assert.deepEqual(new S('en', { granularity: 'sentence' }).segment('A. B.').containing(3),
    { segment: 'B.', index: 3, input: 'A. B.' });
});
