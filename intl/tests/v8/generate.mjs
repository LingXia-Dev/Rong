// Writes the V8 reference fixtures in this directory: what V8's Intl (ICU)
// answers for a sample of every option rong_intl supports, per API. Run with
// the Node whose answers the fixtures should hold, from anywhere:
//
//     node intl/tests/v8/generate.mjs
//
// v8.rs replays each case on every engine rong supplies Intl to and compares;
// known-differences.json lists the strings that may still differ.

import { writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));

const LOCALES = ['en-US', 'en-GB', 'de', 'fr', 'es', 'it', 'pt-BR', 'ru', 'pl', 'tr', 'ar', 'ar-EG',
  'fa', 'he', 'hi', 'th', 'zh-CN', 'zh-TW', 'ja', 'ko'];

// A deterministic pick, so a rerun writes the same cases.
let seed = 1;
const random = () => {
  seed = (seed * 1103515245 + 12345) % 2147483648;
  return seed / 2147483648;
};
const pick = (list) => list[Math.floor(random() * list.length)];

const iso = (s) => Date.parse(s);
const INSTANTS = {
  monday: iso('2026-01-05T03:02:07.123Z'),
  december: iso('2026-12-03T15:46:07.009Z'),
  midnight: iso('2026-07-04T00:00:00.000Z'),
  noon: iso('2026-07-04T12:00:00.000Z'),
  leapDay: iso('2024-02-29T23:59:59.999Z'),
  nySpring: iso('2026-03-08T07:00:00.000Z'),
  nyFall: iso('2026-11-01T05:30:00.000Z'),
  berlinSpring: iso('2026-03-29T00:59:59.000Z'),
  epoch: 0,
  year1: iso('0001-01-01T00:00:00.000Z'),
  year9999: iso('9999-12-31T23:59:59.999Z'),
  bce: iso('-000500-06-15T12:00:00.000Z'),
};
const ZONES = ['UTC', 'America/New_York', 'Europe/Berlin', 'Asia/Shanghai', 'Asia/Colombo',
  'Australia/Lord_Howe', 'America/Sao_Paulo', '+05:45'];
const EVERYDAY = ['monday', 'december', 'midnight', 'noon', 'leapDay'];

const parts = (list) => list.map((p) => [p.type, p.value].concat(p.source ? [p.source] : []));
// Browsers write the narrow no-break and thin spaces of CLDR's date and time
// patterns as plain spaces (web compatibility); Node's ICU keeps them. The
// fixtures hold what browsers show.
const spaces = (s) => s.replace(/[\u202f\u2009]/g, ' ');
const dateParts = (list) => parts(list).map(([type, value, ...source]) => [type, spaces(value), ...source]);
const thrown = (e) => ({ throws: e.constructor.name });

function run(fn) {
  try {
    return fn();
  } catch (e) {
    return thrown(e);
  }
}

// DateTimeFormat --------------------------------------------------------

const STYLES = {
  weekday: ['narrow', 'short', 'long'],
  era: ['narrow', 'short', 'long'],
  year: ['numeric', '2-digit'],
  month: ['numeric', '2-digit', 'narrow', 'short', 'long'],
  day: ['numeric', '2-digit'],
  dayPeriod: ['narrow', 'short', 'long'],
  hour: ['numeric', '2-digit'],
  minute: ['numeric', '2-digit'],
  second: ['numeric', '2-digit'],
  fractionalSecondDigits: [1, 2, 3],
  timeZoneName: ['short', 'long', 'shortOffset', 'longOffset', 'shortGeneric', 'longGeneric'],
};
const CYCLES = [undefined, 'h11', 'h12', 'h23', 'h24'];
const DATE_STYLES = [undefined, 'full', 'long', 'medium', 'short'];

function dateTimeBags() {
  const bags = [];
  // Each component in each style, alone.
  for (const [key, styles] of Object.entries(STYLES)) {
    for (const style of styles) bags.push({ [key]: style });
  }
  // Every date shape: year, month and day in each style, with each weekday.
  for (const weekday of [undefined, 'narrow', 'short', 'long']) {
    for (const year of STYLES.year) {
      for (const month of STYLES.month) {
        for (const day of STYLES.day) bags.push({ weekday, year, month, day });
      }
    }
  }
  // Partial dates.
  for (const month of STYLES.month) {
    bags.push({ month, day: pick(STYLES.day) });
    bags.push({ year: pick(STYLES.year), month });
    bags.push({ weekday: pick(STYLES.weekday), month, day: 'numeric' });
  }
  bags.push({ weekday: 'long', day: 'numeric' }, { year: 'numeric', day: 'numeric' });
  // Times in each hour cycle and width.
  for (const hourCycle of CYCLES) {
    for (const hour of STYLES.hour) {
      bags.push({ hour, hourCycle });
      bags.push({ hour, minute: pick(STYLES.minute), hourCycle });
      bags.push({ hour, minute: '2-digit', second: pick(STYLES.second), hourCycle });
      bags.push({ hour, minute: '2-digit', dayPeriod: pick(STYLES.dayPeriod), hourCycle });
    }
    bags.push({ hour: 'numeric', hour12: hourCycle === 'h11' || hourCycle === 'h12' });
  }
  bags.push({ minute: 'numeric', second: 'numeric' }, { hour: 'numeric', minute: 'numeric', second: 'numeric', fractionalSecondDigits: 3 });
  // Dates with times.
  for (const month of STYLES.month) {
    for (const weekday of [undefined, 'short', 'long']) {
      bags.push({
        weekday, year: 'numeric', month, day: 'numeric',
        hour: pick(STYLES.hour), minute: '2-digit', second: pick([undefined, '2-digit']), hourCycle: pick(CYCLES),
      });
    }
  }
  // Eras.
  for (const era of STYLES.era) {
    bags.push({ era, year: 'numeric' });
    bags.push({ era, year: 'numeric', month: 'numeric', day: 'numeric' });
    bags.push({ era, year: 'numeric', month: 'short', day: 'numeric' });
  }
  // Zone names, with a time and with a date and time.
  for (const timeZoneName of STYLES.timeZoneName) {
    bags.push({ hour: 'numeric', minute: '2-digit', timeZoneName });
    bags.push({ year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit', timeZoneName });
  }
  // Every dateStyle and timeStyle pair.
  for (const dateStyle of DATE_STYLES) {
    for (const timeStyle of DATE_STYLES) {
      if (dateStyle || timeStyle) bags.push({ dateStyle, timeStyle, hourCycle: pick([undefined, undefined, 'h23', 'h12']) });
    }
  }
  return bags.map((bag) => JSON.parse(JSON.stringify(bag)));
}

function dateTimeCases() {
  const cases = [];
  const bags = dateTimeBags();
  for (const locale of LOCALES) {
    for (const bag of bags) {
      const timeZone = pick(ZONES);
      cases.push(dateTimeCase(locale, Object.assign({ timeZone }, bag), [pick(EVERYDAY), pick(EVERYDAY)]));
    }
    // The edges: DST, the first and last years, BCE, in each zone.
    for (const instant of Object.keys(INSTANTS)) {
      const bag = pick([
        { dateStyle: 'full', timeStyle: 'full' },
        { year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'short' },
        { era: 'short', year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: '2-digit' },
        { weekday: 'short', hour: 'numeric', minute: '2-digit', timeZoneName: 'longOffset' },
      ]);
      cases.push(dateTimeCase(locale, Object.assign({ timeZone: pick(ZONES) }, bag), [instant]));
    }
    // Ranges.
    for (const bag of [{}, { dateStyle: 'medium' }, { month: 'short', day: 'numeric' },
      { hour: 'numeric', minute: '2-digit' }, { year: 'numeric', month: 'long' }]) {
      cases.push(dateTimeCase(locale, Object.assign({ timeZone: 'UTC' }, bag), [['monday', pick(['december', 'noon', 'leapDay'])]]));
    }
  }
  return cases;
}

// One formatter over several inputs: an instant's name, or a [start, end]
// pair for a range. Each output is the parts; format is their text.
function dateTimeCase(locale, options, instants) {
  const inputs = [...new Set(instants.map((i) => JSON.stringify(i)))].map((i) => JSON.parse(i));
  const want = run(() => {
    const f = new Intl.DateTimeFormat(locale, options);
    return {
      resolved: f.resolvedOptions(),
      outputs: inputs.map((i) => run(() => (Array.isArray(i)
        ? dateParts(f.formatRangeToParts(INSTANTS[i[0]], INSTANTS[i[1]]))
        : dateParts(f.formatToParts(INSTANTS[i]))))),
    };
  });
  const values = inputs.map((i) => (Array.isArray(i) ? i.map((n) => INSTANTS[n]) : INSTANTS[i]));
  return { locale, options, inputs, values, want };
}

// NumberFormat ----------------------------------------------------------

const NUMBERS = [0, -0, 1, -1.5, 2.5, -2.5, 1.005, 0.000123456, 1234.5678, 123456789.123, 1e21, -987654321,
  0.5, 99999.995, NaN, Infinity, -Infinity];

function numberBags() {
  const bags = [{}];
  for (const style of ['decimal', 'percent']) bags.push({ style });
  for (const currency of ['USD', 'EUR', 'JPY', 'CNY', 'BHD']) {
    for (const currencyDisplay of ['symbol', 'narrowSymbol', 'code', 'name']) {
      bags.push({ style: 'currency', currency, currencyDisplay, currencySign: pick(['standard', 'accounting']) });
    }
  }
  for (const unit of ['kilometer-per-hour', 'celsius', 'byte', 'megabyte', 'liter', 'percent', 'second', 'mile-per-gallon']) {
    for (const unitDisplay of ['short', 'long', 'narrow']) bags.push({ style: 'unit', unit, unitDisplay });
  }
  for (const notation of ['scientific', 'engineering']) bags.push({ notation }, { notation, maximumSignificantDigits: 3 });
  for (const compactDisplay of ['short', 'long']) {
    bags.push({ notation: 'compact', compactDisplay });
    bags.push({ notation: 'compact', compactDisplay, style: 'currency', currency: 'USD' });
  }
  for (const signDisplay of ['auto', 'always', 'never', 'exceptZero', 'negative']) {
    bags.push({ signDisplay });
    bags.push({ signDisplay, style: 'currency', currency: 'EUR', currencySign: 'accounting' });
  }
  bags.push({ minimumFractionDigits: 2 }, { maximumFractionDigits: 0 }, { minimumFractionDigits: 3, maximumFractionDigits: 5 },
    { minimumIntegerDigits: 4 }, { minimumSignificantDigits: 3 }, { maximumSignificantDigits: 2 },
    { minimumSignificantDigits: 2, maximumSignificantDigits: 4 });
  for (const roundingMode of ['ceil', 'floor', 'expand', 'trunc', 'halfCeil', 'halfFloor', 'halfExpand', 'halfTrunc', 'halfEven']) {
    bags.push({ roundingMode, maximumFractionDigits: 1 });
  }
  for (const roundingIncrement of [1, 2, 5, 10, 25, 50, 100, 1000, 5000]) {
    bags.push({ roundingIncrement, maximumFractionDigits: 2, minimumFractionDigits: 2 });
  }
  for (const roundingPriority of ['auto', 'morePrecision', 'lessPrecision']) {
    bags.push({ roundingPriority, maximumFractionDigits: 2, maximumSignificantDigits: 2 });
  }
  for (const trailingZeroDisplay of ['auto', 'stripIfInteger']) bags.push({ trailingZeroDisplay, minimumFractionDigits: 2 });
  for (const useGrouping of ['always', 'auto', 'min2', false]) bags.push({ useGrouping });
  bags.push({ numberingSystem: 'arab' }, { numberingSystem: 'hanidec' }, { numberingSystem: 'deva' });
  return bags;
}

const number = (x) => (Object.is(x, -0) ? '-0' : String(x));

function numberCases() {
  const cases = [];
  for (const locale of LOCALES) {
    for (const options of numberBags()) {
      const inputs = [...new Set([pick(NUMBERS), pick(NUMBERS), pick(NUMBERS)].map(number))];
      cases.push({ locale, options, inputs,
        want: run(() => {
          const f = new Intl.NumberFormat(locale, options);
          return { resolved: f.resolvedOptions(), outputs: inputs.map((x) => run(() => parts(f.formatToParts(Number(x))))) };
        }) });
    }
    for (const options of [{}, { style: 'currency', currency: 'USD' }, { notation: 'compact' }]) {
      const inputs = [[String(pick([3, 1000, 2.5])), String(pick([5, 4000, 2.5]))]];
      cases.push({ range: true, locale, options, inputs,
        want: run(() => {
          const f = new Intl.NumberFormat(locale, options);
          return { outputs: inputs.map(([x, y]) => run(() => parts(f.formatRangeToParts(Number(x), Number(y))))) };
        }) });
    }
  }
  return cases;
}

// PluralRules, RelativeTimeFormat, ListFormat ---------------------------

function pluralCases() {
  const cases = [];
  const values = [0, 1, 2, 3, 4, 5, 6, 7, 11, 12, 21, 22, 101, 1.5, 0.1, 1000000].map(String);
  for (const locale of LOCALES) {
    for (const options of [{}, { type: 'ordinal' }, { minimumFractionDigits: 1 }, { maximumSignificantDigits: 1 }]) {
      cases.push({ locale, options, inputs: values,
        want: run(() => {
          const f = new Intl.PluralRules(locale, options);
          return { resolved: f.resolvedOptions(), outputs: values.map((x) => f.select(Number(x))) };
        }) });
    }
    const ranges = [['1', '2'], ['0', '1'], ['1', '1.5'], ['2', '5']];
    cases.push({ range: true, locale, options: {}, inputs: ranges,
      want: run(() => {
        const f = new Intl.PluralRules(locale);
        return { outputs: ranges.map(([x, y]) => f.selectRange(Number(x), Number(y))) };
      }) });
  }
  return cases;
}

function relativeTimeCases() {
  const cases = [];
  const units = ['year', 'quarter', 'month', 'week', 'day', 'hour', 'minute', 'second'];
  for (const locale of LOCALES) {
    for (const style of ['long', 'short', 'narrow']) {
      for (const numeric of ['always', 'auto']) {
        const options = { style, numeric };
        const inputs = units.flatMap((unit) => [[number(pick([-1, 0, 1])), unit], [number(pick([2, -3.5, 1234.5, -0])), unit]]);
        cases.push({ locale, options, inputs,
          want: run(() => {
            const f = new Intl.RelativeTimeFormat(locale, options);
            return { resolved: f.resolvedOptions(), outputs: inputs.map(([x, unit]) => run(() => parts(f.formatToParts(Number(x), unit)))) };
          }) });
      }
    }
  }
  return cases;
}

function listCases() {
  const cases = [];
  const lists = [[], ['Ada'], ['Ada', 'Grace'], ['Ada', 'Grace', 'Edsger'], ['1', '2', '3', '4']];
  for (const locale of LOCALES) {
    for (const type of ['conjunction', 'disjunction', 'unit']) {
      for (const style of ['long', 'short', 'narrow']) {
        const options = { type, style };
        cases.push({ locale, options, inputs: lists,
          want: run(() => {
            const f = new Intl.ListFormat(locale, options);
            return { resolved: f.resolvedOptions(), outputs: lists.map((list) => parts(f.formatToParts(list))) };
          }) });
      }
    }
  }
  return cases;
}

// Collator and localeCompare -----------------------------------------

// The words each collator puts in order, each one marked `=` when it compares equal to the one
// before it, so an order and the equalities it holds are both checked.
const WORDS = ['', 'a', 'A', '\u00e1', '\u00e4', 'a\u0308', '\u00e5', 'b', 'B', 'ch', 'cz', 'c', '\u00e7', 'd', 'h', 'i',
  '\u0131', 'I', '\u0130', 'o', '\u00f6', 'oe', 'z', 'Z', '\u00df', 'ss', 'a-b', 'ab', 'a b', 'a_b', '1', '2', '10', 'a1', 'a2', 'a10',
  '-1', '\u00bd', '\u0430', '\u0451', '\u0435', '\u03b1', '\u05d0', '\u0627', '\u0e01', '\u0e40\u0e01', '\u4e2d', '\u963f',
  '\u7238', '\u957f', '\u3042', '\u30a2', '\uac00', '\u1100\u1161', '\u{1f600}', '$', '\u20ac', '@', '\ufb01', 'fi'];
const COLLATOR_LOCALES = [...LOCALES, 'sv', 'da', 'cs', 'lt', 'es-u-co-trad', 'de-u-co-phonebk', 'zh-u-co-stroke'];
const COLLATOR_OPTIONS = [{}, { sensitivity: 'base' }, { sensitivity: 'accent' }, { sensitivity: 'case' },
  { numeric: true }, { caseFirst: 'upper' }, { caseFirst: 'lower' }, { ignorePunctuation: true }, { usage: 'search' }];

const arrange = (words, compare) => {
  const order = words.slice().sort(compare);
  return order.map((w, i) => (i > 0 && compare(order[i - 1], w) === 0 ? '=' + w : w));
};

function collatorCases() {
  const cases = [];
  for (const locale of COLLATOR_LOCALES) {
    for (const options of COLLATOR_OPTIONS) {
      cases.push({ locale, options, inputs: WORDS,
        want: run(() => {
          const f = new Intl.Collator(locale, options);
          return { resolved: f.resolvedOptions(), order: arrange(WORDS, f.compare) };
        }) });
    }
  }
  return cases;
}

// toLocale* and the locale list -----------------------------------------

function toLocaleCases() {
  const cases = [];
  const text = ['istanbul İSTANBUL ıi', 'Iİ ıi', 'Straße ǅ ﬁ', 'ΟΔΥΣΣΕΥΣ Σ', 'Ĳsselmeer', 'i̇ẋ Į̃'];
  for (const locale of ['en', 'tr', 'az', 'lt', 'el', 'nl', 'de']) {
    for (const s of text) {
      for (const method of ['toLocaleUpperCase', 'toLocaleLowerCase']) {
        const id = `${method} ${locale} ${JSON.stringify(s)}`;
        cases.push({ id, kind: 'string', method, locale, s, want: run(() => ({ value: s[method](locale) })) });
      }
    }
  }
  for (const locale of LOCALES) {
    for (const method of ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString']) {
      for (const options of [undefined, { timeZone: 'UTC' }, { timeZone: 'Asia/Colombo', month: 'long', hour: 'numeric' }]) {
        const id = `Date ${method} ${locale} ${JSON.stringify(options)}`;
        const t = INSTANTS.december;
        cases.push({ id, kind: 'date', method, locale, options, t,
          want: run(() => ({ value: spaces(new Date(t)[method](locale, Object.assign({ timeZone: 'UTC' }, options))) })) });
      }
    }
    const id = `Number toLocaleString ${locale}`;
    cases.push({ id, kind: 'number', locale, x: '-1234567.891',
      want: run(() => ({ value: (-1234567.891).toLocaleString(locale) })) });
  }
  const texts = ['A\u030a', '\u00c5', '\u212b', '\ufb01', '\u1e9b\u0323', '\u1e0b\u0323', 'q\u0307\u0323', '\uac00', '\u1100\u1161\u11a8',
    '\u2126', '\u00bd', '\u2460', '\u3300', '\uff21', 'e\u0301\u0302', 'e\u0302\u0301', '\u0f73', '\u{1d15e}', 'Stra\u00dfe \u01c5'];
  for (const s of texts) {
    for (const form of ['NFC', 'NFD', 'NFKC', 'NFKD']) {
      cases.push({ id: `normalize ${form} ${JSON.stringify(s)}`, kind: 'normalize', form, s, want: run(() => ({ value: s.normalize(form) })) });
    }
  }
  const tags = ['EN-us', 'zh-hant-tw', 'sr-latn-rs', 'de-DE-u-co-phonebk', 'und', 'iw', 'in-ID', 'sh', 'zh-min-nan',
    'x-private', 'en-u-ca-gregory-nu-latn', 'en-US-u-va-posix', 'ja-JP-u-ca-japanese-x-foo', 'art-lojban', 'cel-gaulish',
    'mo', 'aar', 'hy-arevela', 'en-GB-oed', 'sgn-GR', 'ji'];
  for (const tag of tags) {
    cases.push({ id: `getCanonicalLocales ${tag}`, kind: 'canonical', tag,
      want: run(() => ({ value: Intl.getCanonicalLocales(tag) })) });
  }
  return cases;
}

const FILES = {
  'date-time-format.json': dateTimeCases,
  'number-format.json': numberCases,
  'plural-rules.json': pluralCases,
  'relative-time-format.json': relativeTimeCases,
  'list-format.json': listCases,
  'to-locale.json': toLocaleCases,
  'collator.json': collatorCases,
};
const reference = { node: process.version, v8: process.versions.v8, icu: process.versions.icu, cldr: process.versions.cldr, tz: process.versions.tz };
for (const [file, make] of Object.entries(FILES)) {
  seed = 1;
  // Random picks can repeat a case; the first one stays. v8.rs names a case
  // the same way.
  const ids = new Set();
  const cases = make().filter((c) => {
    const id = c.id || `${c.locale} ${JSON.stringify(c.options)}${c.range ? ' range' : ''}`;
    return !ids.has(id) && ids.add(id);
  });
  const lines = cases.map((c) => JSON.stringify(c));
  writeFileSync(join(HERE, file), `{"reference":${JSON.stringify(reference)},"cases":[\n${lines.join(',\n')}\n]}\n`);
  console.log(`${file}: ${cases.length} cases`);
}
