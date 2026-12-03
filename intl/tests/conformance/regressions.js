// One named case for each defect found so far, so none comes back.

const PERCENT_SIGNS = [
  ['ar-EG', {}, '\u061c-\u0662\u0665\u066a\u061c'],
  ['en', { numberingSystem: 'arab' }, '\u061c-\u0662\u0665\u066a\u061c'],
  ['ar-EG', { numberingSystem: 'latn' }, '\u200e-25\u200e%\u200e'],
  ['fa', {}, '\u200e\u2212\u06f2\u06f5\u066a'],
];
for (const [locale, options, want] of PERCENT_SIGNS) {
  test('regression', 'percent sign of ' + locale + ' ' + JSON.stringify(options), () => {
    const nf = new Intl.NumberFormat(locale, Object.assign({ style: 'percent' }, options));
    assert.sameValue(nf.format(-0.25), want);
    assert.sameValue(joinParts(nf.formatToParts(-0.25)), want);
    assert.ok(nf.formatToParts(-0.25).some((p) => p.type === 'percentSign'));
  });
}

only('rong', 'ICU writes the bidi marks around a sign as literal parts; ICU4X\'s symbols carry them', 'regression',
  'the arab percent and minus signs carry their marks', () => {
    const parts = new Intl.NumberFormat('en', { style: 'percent', numberingSystem: 'arab' }).formatToParts(-0.25);
    assert.deepEqual(parts.map((p) => [p.type, p.value]),
      [['minusSign', '\u061c-'], ['integer', '\u0662\u0665'], ['percentSign', '\u066a\u061c']]);
  });

test('regression', 'a pt year and long month keep their digits, alone and in a range', () => {
  // ICU4X 2.4 loads no decimal formatter for this pattern (one variant quotes its year).
  const f = new Intl.DateTimeFormat('pt', { year: 'numeric', month: 'long', timeZone: 'UTC' });
  assert.sameValue(f.format(Date.UTC(2026, 0, 5)), 'janeiro de 2026');
  assert.deepEqual(f.formatToParts(Date.UTC(2026, 0, 5)).map((p) => p.type), ['month', 'literal', 'year']);
  const range = f.formatRangeToParts(Date.UTC(2026, 10, 5), Date.UTC(2026, 11, 5));
  assert.ok(range.some((p) => p.type === 'year' && p.value === '2026'));
  assert.ok(range.some((p) => p.type === 'month' && p.value === 'novembro' && p.source === 'startRange'));
  assert.ok(range.some((p) => p.type === 'month' && p.value === 'dezembro' && p.source === 'endRange'));
});

test('regression', 'NaN under signDisplay takes the positive-zero pattern', () => {
  const nan = (signDisplay) => new Intl.NumberFormat('en', { signDisplay }).format(NaN);
  assert.sameValue(nan('auto'), 'NaN');
  assert.sameValue(nan('always'), '+NaN');
  assert.sameValue(nan('exceptZero'), 'NaN');
  assert.sameValue(nan('negative'), 'NaN');
  assert.sameValue(nan('never'), 'NaN');
});

test('regression', 'the default locale is one every constructor supports, and they agree', () => {
  const nf = new Intl.NumberFormat().resolvedOptions().locale;
  const pr = new Intl.PluralRules().resolvedOptions().locale;
  assert.sameValue(nf, pr);
  assert.deepEqual(Intl.NumberFormat.supportedLocalesOf(nf), [nf]);
  assert.deepEqual(Intl.PluralRules.supportedLocalesOf(pr), [pr]);
  assert.sameValue(new Intl.NumberFormat([]).resolvedOptions().locale, nf);
  assert.sameValue(new Intl.NumberFormat(undefined).resolvedOptions().locale, nf);
});

test('regression', 'a long non-decimal literal is bounded, and returns', () => {
  const nf = new Intl.NumberFormat('en', { useGrouping: false });
  assert.sameValue(nf.format('0x' + 'f'.repeat(64)), BigInt('0x' + 'f'.repeat(64)).toString());
  assert.sameValue(nf.format('0b' + '1'.repeat(200000)), nf.format('0b' + '1'.repeat(200000)));
  assert.sameValue(nf.format('0x'), 'NaN');
  assert.sameValue(nf.format('-0x10'), 'NaN', 'no sign on a non-decimal literal');
  assert.sameValue(new Intl.PluralRules('en').select('0x1'), 'one');
});

test('regression', 'a Symbol option is a TypeError, not a crash', () => {
  assert.throws(TypeError, () => new Intl.NumberFormat('en', { style: Symbol('percent') }));
  assert.throws(TypeError, () => new Intl.NumberFormat('en', { minimumIntegerDigits: Symbol() }));
  assert.throws(TypeError, () => new Intl.NumberFormat('en', { useGrouping: Symbol() }));
  assert.throws(TypeError, () => new Intl.PluralRules('en', { type: Symbol() }));
  assert.throws(TypeError, () => new Intl.PluralRules([Symbol()]));
  assert.throws(TypeError, () => Intl.NumberFormat.supportedLocalesOf('en', { localeMatcher: Symbol() }));
});

test('regression', 'minimumIntegerDigits pads to the full count', () => {
  assert.sameValue(new Intl.NumberFormat('en', { minimumIntegerDigits: 3 }).format(5), '005');
  assert.sameValue(new Intl.NumberFormat('en', { minimumIntegerDigits: 3 }).format(1234), '1,234');
  assert.sameValue(new Intl.NumberFormat('en', { minimumIntegerDigits: 5 }).format(-5), '-00,005');
  assert.sameValue(new Intl.NumberFormat('en', { minimumIntegerDigits: 2, minimumFractionDigits: 1 }).format(0.5), '00.5');
  assert.sameValue(new Intl.NumberFormat('en', { minimumIntegerDigits: 4, useGrouping: false }).format(0), '0000');
  assert.sameValue(new Intl.NumberFormat('en', { minimumIntegerDigits: 3, style: 'percent' }).format(0.05), '005%');
});

test('regression', 'slots left unset by the digit options are read as absent', () => {
  const nf = new Intl.NumberFormat('en', { maximumSignificantDigits: 2 });
  assert.sameValue(nf.format(1234), '1,200');
  const o = nf.resolvedOptions();
  assert.sameValue('minimumFractionDigits' in o, false);
  assert.sameValue('maximumFractionDigits' in o, false);
  const pr = new Intl.PluralRules('en', { minimumSignificantDigits: 2 });
  assert.sameValue(pr.select(1), 'other', '1.0 shows a fraction digit');
  assert.sameValue('minimumFractionDigits' in pr.resolvedOptions(), false);
});

test('regression', 'GetOption converts with ToString once', () => {
  let calls = 0;
  const nf = new Intl.NumberFormat('en', { style: { toString() { calls++; return 'percent'; } } });
  assert.sameValue(calls, 1);
  assert.sameValue(nf.format(0.5), '50%');
});

test('regression', 'percent digits default to zero fraction digits', () => {
  assert.sameValue(new Intl.NumberFormat('en', { style: 'percent' }).format(0.1234), '12%');
  assert.sameValue(new Intl.NumberFormat('en', { style: 'percent', maximumFractionDigits: 2 }).format(0.123456), '12.35%');
});

test('regression', 'a BigInt is exact, never an infinity of RoundMVResult', () => {
  const nf = new Intl.NumberFormat('en', { useGrouping: false });
  const big = 10n ** 400n + 7n;
  assert.sameValue(nf.format(big), String(big));
  assert.sameValue(nf.format(-big), String(-big));
  assert.sameValue(nf.format('n1'), 'NaN', 'a string starting with n is not a BigInt');
});

test('regression', 'every integer digit of a long numeric string is kept', () => {
  const nf = new Intl.NumberFormat('en', { useGrouping: false, maximumFractionDigits: 2 });
  const digits = '1' + '23456789'.repeat(37);
  assert.sameValue(nf.format(digits), digits);
  assert.sameValue(nf.format(digits + '.125'), digits + '.13');
});

only('rong', 'the reference reads select\'s value with ToNumber, from before ToIntlMathematicalValue', 'sec-intl.pluralrules.prototype.select',
  'PluralRules selects a BigInt exactly', () => {
    const pr = new Intl.PluralRules('en');
    assert.sameValue(pr.select(1n), 'one');
    assert.sameValue(pr.select(10n ** 400n + 1n), 'other');
  });

only('rong', 'the reference has no such bound', 'regression', 'a BigInt past 32767 digits is an infinity (implementation limit)', () => {
  assert.sameValue(new Intl.NumberFormat('en').format(10n ** 40000n), '\u221e');
});

// Each date field takes the style asked for, whatever the others ask: a short
// weekday once spelled a numeric month ("Thu, Dec 3, 2026"). The expected
// values are V8's; resolved is weekday, era, year, month, day.
const DEC3 = Date.UTC(2026, 11, 3, 3, 2, 7);
const JAN5 = Date.UTC(2026, 0, 5, 3, 2, 7);
const HMS = { hour: 'numeric', minute: 'numeric', second: 'numeric', hourCycle: 'h23' };
const COMPONENT_STYLES = [
  ['en-US', Object.assign({ weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' }, HMS), DEC3,
    'Thu, 12/3/2026, 11:02:07', 'weekday=Thu month=12 day=3 year=2026 hour=11 minute=02 second=07', 'short,,numeric,numeric,numeric'],
  ['en-US', { weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' }, DEC3,
    'Thu, 12/3/2026', 'weekday=Thu month=12 day=3 year=2026', 'short,,numeric,numeric,numeric'],
  ['en-US', { weekday: 'long', year: 'numeric', month: 'numeric', day: 'numeric' }, DEC3,
    'Thursday, 12/3/2026', 'weekday=Thursday month=12 day=3 year=2026', 'long,,numeric,numeric,numeric'],
  ['en-US', { weekday: 'narrow', year: 'numeric', month: '2-digit', day: '2-digit' }, JAN5,
    'M, 01/05/2026', 'weekday=M month=01 day=05 year=2026', 'narrow,,numeric,2-digit,2-digit'],
  ['en-US', { weekday: 'short', month: 'numeric', day: 'numeric' }, JAN5, 'Mon, 1/5', 'weekday=Mon month=1 day=5', 'short,,,numeric,numeric'],
  ['en-US', { year: '2-digit', month: 'short', day: 'numeric' }, JAN5, 'Jan 5, 26', 'month=Jan day=5 year=26', ',,2-digit,short,numeric',
    undefined, [{ cldrAtLeast: 49 }, ['Jan 5, \u201926', 'month=Jan day=5 year=26'], 'CLDR 49 gave en yyMMMd an apostrophe: MMM d, \u2019yy']],
  ['en-US', { year: 'numeric', month: 'narrow', day: 'numeric' }, JAN5, 'J 5, 2026', 'month=J day=5 year=2026', ',,numeric,narrow,numeric'],
  ['en-US', { weekday: 'short', year: 'numeric', month: 'long', day: 'numeric' }, JAN5,
    'Mon, January 5, 2026', 'weekday=Mon month=January day=5 year=2026', 'short,,numeric,long,numeric'],
  ['en-US', { era: 'long', year: 'numeric', month: 'short', day: 'numeric' }, JAN5,
    'Jan 5, 2026 Anno Domini', 'month=Jan day=5 year=2026 era=Anno Domini', ',long,numeric,short,numeric'],
  ['en-US', Object.assign({ month: '2-digit', day: '2-digit' }, HMS), JAN5,
    '01/05, 11:02:07', 'month=01 day=05 hour=11 minute=02 second=07', ',,,2-digit,2-digit'],
  ['de', Object.assign({ weekday: 'short', year: 'numeric', month: '2-digit', day: '2-digit' }, HMS), DEC3,
    'Do., 03.12.2026, 11:02:07', 'weekday=Do. day=03 month=12 year=2026 hour=11 minute=02 second=07', 'short,,numeric,2-digit,2-digit',
    ['Do. 03.12.2026, 11:02:07', 'weekday=Do. day=03 month=12 year=2026 hour=11 minute=02 second=07']],
  ['de', { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }, JAN5,
    'Montag, 5. Januar 2026', 'weekday=Montag day=5 month=Januar year=2026', 'long,,numeric,long,numeric'],
  ['de', { year: 'numeric', month: 'short', day: 'numeric' }, JAN5, '5. Jan. 2026', 'day=5 month=Jan. year=2026', ',,numeric,short,numeric'],
  ['zh', Object.assign({ weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' }, HMS), DEC3,
    '2026/12/3周四 11:02:07', 'year=2026 month=12 day=3 weekday=周四 hour=11 minute=02 second=07', 'short,,numeric,numeric,numeric'],
  ['zh', { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }, JAN5,
    '2026年1月5日星期一', 'year=2026 month=1 day=5 weekday=星期一', 'long,,numeric,numeric,numeric',
    ['2026年1月5日 星期一', 'year=2026 month=1 day=5 weekday=星期一']],
  ['zh', { year: '2-digit', month: '2-digit', day: '2-digit' }, JAN5, '26/01/05', 'year=26 month=01 day=05', ',,2-digit,2-digit,2-digit'],
  ['ja', { weekday: 'short', year: 'numeric', month: '2-digit', day: '2-digit' }, JAN5,
    '2026/01/05(月)', 'year=2026 month=01 day=05 weekday=月', 'short,,numeric,2-digit,2-digit'],
  ['ja', { year: 'numeric', month: 'short', day: 'numeric' }, JAN5, '2026年1月5日', 'year=2026 month=1 day=5', ',,numeric,numeric,numeric'],
  // Older CLDR writes ar in Arabic-Indic digits by default.
  ['ar-u-nu-latn', { weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' }, JAN5,
    'الاثنين، 5\u200f/1\u200f/2026', 'weekday=الاثنين day=5 month=1 year=2026', 'short,,numeric,numeric,numeric',
    ['اثنين، 5\u200f/1\u200f/2026', 'weekday=اثنين day=5 month=1 year=2026']],
  ['ar-u-nu-latn', { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }, JAN5,
    'الاثنين، 5 يناير 2026', 'weekday=الاثنين day=5 month=يناير year=2026', 'long,,numeric,long,numeric',
    ['الاثنين، 5 يناير، 2026', 'weekday=الاثنين day=5 month=يناير year=2026']],
  ['ar-EG', { weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' }, DEC3,
    'الخميس، ٣\u200f/١٢\u200f/٢٠٢٦', 'weekday=الخميس day=٣ month=١٢ year=٢٠٢٦', 'short,,numeric,numeric,numeric',
    ['خميس، ٣\u200f/١٢\u200f/٢٠٢٦', 'weekday=خميس day=٣ month=١٢ year=٢٠٢٦']],
  ['ar-EG', { year: '2-digit', month: '2-digit', day: '2-digit' }, JAN5,
    '٠٥\u200f/٠١\u200f/٢٦', 'day=٠٥ month=٠١ year=٢٦', ',,2-digit,2-digit,2-digit'],
  ['hi-u-nu-deva', { weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' }, JAN5,
    'सोम, ५/१/२०२६', 'weekday=सोम day=५ month=१ year=२०२६', 'short,,numeric,numeric,numeric'],
  ['fa', { year: '2-digit', month: '2-digit', day: '2-digit' }, JAN5, '۰۴/۱۰/۱۵', 'year=۰۴ month=۱۰ day=۱۵', ',,2-digit,2-digit,2-digit'],
  ['fr', { weekday: 'long', year: 'numeric', month: 'short', day: 'numeric' }, JAN5,
    'lundi 5 janv. 2026', 'weekday=lundi day=5 month=janv. year=2026', 'long,,numeric,short,numeric'],
  ['ru', { weekday: 'short', year: 'numeric', month: 'long', day: 'numeric' }, JAN5,
    'пн, 5 января 2026 г.', 'weekday=пн day=5 month=января year=2026', 'short,,numeric,long,numeric',
    ['Пн, 5 января 2026 г.', 'weekday=Пн day=5 month=января year=2026']],
];
const APPLE_DATA = 'Apple\'s ICU carries its own CLDR data: weekday abbreviations, separators';
for (const [locale, options, t, want, fields, resolved, apple, other] of COMPONENT_STYLES) {
  const name = 'component styles hold together: ' + locale + ' ' + JSON.stringify(options);
  const variants = (apple ? [[{ vendor: 'apple' }, apple, APPLE_DATA]] : []).concat(other ? [other] : []);
  dataTest('regression', name, [want, fields], variants, ([want, fields]) => {
    const f = new Intl.DateTimeFormat(locale, Object.assign({ timeZone: 'Asia/Shanghai' }, options));
    assert.sameValue(f.format(t), want);
    const parts = f.formatToParts(t).filter((p) => p.type !== 'literal');
    assert.sameValue(parts.map((p) => p.type + '=' + p.value).join(' '), fields);
    const r = f.resolvedOptions();
    assert.sameValue(['weekday', 'era', 'year', 'month', 'day'].map((k) => r[k] || '').join(','), resolved);
  });
}

test('regression', 'a numeric month is a number in every part, for every date of a month', () => {
  // A date picker keyed its days by Number(part.value): a spelled month read NaN.
  const f = new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' });
  for (let day = 1; day <= 31; day++) {
    const parts = f.formatToParts(Date.UTC(2026, 11, day));
    const get = (type) => Number(parts.find((p) => p.type === type).value);
    assert.sameValue([get('year'), get('month'), get('day')].join('-'), '2026-12-' + day);
  }
});
