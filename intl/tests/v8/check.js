// Replays a V8 fixture (generate.mjs) on this engine's Intl. Returns each
// check that differs as [id, check, got, want]:
//   string    the text (format, or what a parts list reads as)
//   types     the part types, as a multiset, literals aside
//   numbers   the value of each numeric part, in its order per type
//   resolved  resolvedOptions()
//   style     a component's part is digits (2 of them for 2-digit) or the
//             name V8 writes, as the option asked
//   value     an exact answer: a plural category, a case mapping, a tag list, a
//             normalization, a collator's order
//   localeCompare  localeCompare orders differently from the Collator it stands for
//   throws    one side threw
(function (api, fixture) {
  const out = [];
  const show = (v) => (typeof v === 'string' ? v : JSON.stringify(v));
  const differ = (id, check, got, want) => out.push([id, check, show(got), show(want)]);

  const ZEROS = [0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6,
    0xd66, 0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80,
    0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50,
    0xabf0, 0xff10];
  const ascii = (s) => s.replace(/\p{Nd}/gu, (c) => {
    const code = c.codePointAt(0);
    const zero = ZEROS.find((z) => code >= z && code < z + 10);
    return zero === undefined ? c : String(code - zero);
  });
  const digits = (s) => /^[0-9]+$/.test(ascii(s));
  const text = (parts) => parts.map((p) => p[1]).join('');
  const sameJSON = (a, b) => {
    const sort = (v) => (v && typeof v === 'object' && !Array.isArray(v)
      ? Object.keys(v).sort().reduce((o, k) => { o[k] = sort(v[k]); return o; }, {})
      : v);
    return JSON.stringify(sort(a)) === JSON.stringify(sort(b));
  };
  const attempt = (fn) => {
    try {
      return fn();
    } catch (e) {
      return { throws: e && e.constructor ? e.constructor.name : String(e) };
    }
  };
  const toParts = (list) => list.map((p) => (p.source ? [p.type, p.value, p.source] : [p.type, p.value]));

  const NUMERIC = {
    dtf: ['year', 'relatedYear', 'month', 'day', 'hour', 'minute', 'second', 'fractionalSecond'],
    nf: ['integer', 'fraction', 'exponentInteger'],
    rtf: ['integer', 'fraction'],
  };

  function compareParts(kind, id, got, want, options) {
    if (got.throws || want.throws) {
      if (got.throws !== want.throws) differ(id, 'throws', got, want);
      return;
    }
    if (text(got) !== text(want)) differ(id, 'string', text(got), text(want));
    const types = (ps) => ps.filter((p) => p[0] !== 'literal').map((p) => p[0]).sort().join(' ');
    if (types(got) !== types(want)) differ(id, 'types', types(got), types(want));
    for (const type of NUMERIC[kind] || []) {
      const numbers = (ps) => ps.filter((p) => p[0] === type && digits(p[1])).map((p) => Number(ascii(p[1]))).join(' ');
      const w = numbers(want);
      if (w && numbers(got) !== w) differ(id, 'numbers', type + ' ' + numbers(got), type + ' ' + w);
    }
    if (kind === 'dtf' && options) styleOf(id, got, want, options);
  }

  const PART = { fractionalSecondDigits: 'fractionalSecond' };
  function styleOf(id, got, want, options) {
    for (const key of ['weekday', 'era', 'year', 'month', 'day', 'dayPeriod', 'hour', 'minute', 'second',
      'fractionalSecondDigits', 'timeZoneName']) {
      const style = options[key];
      if (style === undefined) continue;
      const type = PART[key] || key;
      const w = want.find((p) => p[0] === type);
      if (!w) continue;
      const g = got.find((p) => p[0] === type);
      let ok;
      if (!g) ok = false;
      else if (key === 'fractionalSecondDigits') ok = digits(g[1]) && g[1].length === style;
      else if (style === 'numeric') ok = digits(g[1]) === digits(w[1]);
      else if (style === '2-digit') ok = digits(g[1]) === digits(w[1]) && (!digits(w[1]) || [...g[1]].length === [...w[1]].length);
      else ok = g[1] === w[1];
      if (!ok) differ(id, 'style', key + ' ' + (g ? g[1] : 'missing'), key + ' ' + w[1]);
    }
  }

  const make = {
    dtf: (c) => new Intl.DateTimeFormat(c.locale, c.options),
    nf: (c) => new Intl.NumberFormat(c.locale, c.options),
    pr: (c) => new Intl.PluralRules(c.locale, c.options),
    rtf: (c) => new Intl.RelativeTimeFormat(c.locale, c.options),
    lf: (c) => new Intl.ListFormat(c.locale, c.options),
  };
  const output = {
    dtf: (f, c, i) => toParts(Array.isArray(c.values[i])
      ? f.formatRangeToParts(c.values[i][0], c.values[i][1])
      : f.formatToParts(c.values[i])),
    nf: (f, c, i) => toParts(Array.isArray(c.inputs[i])
      ? f.formatRangeToParts(Number(c.inputs[i][0]), Number(c.inputs[i][1]))
      : f.formatToParts(Number(c.inputs[i]))),
    pr: (f, c, i) => (Array.isArray(c.inputs[i])
      ? f.selectRange(Number(c.inputs[i][0]), Number(c.inputs[i][1]))
      : f.select(Number(c.inputs[i]))),
    rtf: (f, c, i) => toParts(f.formatToParts(Number(c.inputs[i][0]), c.inputs[i][1])),
    lf: (f, c, i) => toParts(f.formatToParts(c.inputs[i])),
  };

  function toLocale(c) {
    const got = attempt(() => {
      switch (c.kind) {
        case 'string': return { value: c.s[c.method](c.locale) };
        case 'date': return { value: new Date(c.t)[c.method](c.locale, Object.assign({ timeZone: 'UTC' }, c.options)) };
        case 'number': return { value: Number(c.x).toLocaleString(c.locale) };
        case 'normalize': return { value: c.s.normalize(c.form) };
        default: return { value: Intl.getCanonicalLocales(c.tag) };
      }
    });
    const exact = c.kind === 'string' || c.kind === 'canonical' || c.kind === 'normalize';
    if (got.throws || c.want.throws) {
      if (got.throws !== c.want.throws) differ(c.id, 'throws', got, c.want);
    } else if (!sameJSON(got.value, c.want.value)) {
      differ(c.id, exact ? 'value' : 'string', got.value, c.want.value);
    }
  }

  // The words in a collator's order, `=` marking one equal to the one before it.
  const arrange = (words, compare) => {
    const order = words.slice().sort(compare);
    return order.map((w, i) => (i > 0 && compare(order[i - 1], w) === 0 ? '=' + w : w));
  };

  // A collator's resolved options and order; localeCompare with the same arguments must give
  // the same order.
  function collator(c) {
    const id = c.locale + ' ' + JSON.stringify(c.options);
    const f = attempt(() => new Intl.Collator(c.locale, c.options));
    if (f.throws || c.want.throws) {
      if (f.throws !== c.want.throws) differ(id, 'throws', f.throws ? f : 'constructed', c.want);
      return;
    }
    if (!sameJSON(f.resolvedOptions(), c.want.resolved)) differ(id, 'resolved', f.resolvedOptions(), c.want.resolved);
    const got = arrange(c.inputs, f.compare);
    if (!sameJSON(got, c.want.order)) differ(id, 'value', got.join(' '), c.want.order.join(' '));
    const viaLocaleCompare = arrange(c.inputs, (x, y) => x.localeCompare(y, c.locale, c.options));
    if (!sameJSON(viaLocaleCompare, got)) differ(id, 'localeCompare', viaLocaleCompare.join(' '), got.join(' '));
  }

  for (const c of fixture.cases) {
    if (api === 'toLocale') {
      toLocale(c);
      continue;
    }
    if (api === 'co') {
      collator(c);
      continue;
    }
    const id = c.locale + ' ' + JSON.stringify(c.options) + (c.range ? ' range' : '');
    const f = attempt(() => make[api](c));
    if (f.throws || c.want.throws) {
      if (f.throws !== c.want.throws) differ(id, 'throws', f.throws ? f : 'constructed', c.want);
      continue;
    }
    if (c.want.resolved && !sameJSON(f.resolvedOptions(), c.want.resolved)) {
      differ(id, 'resolved', f.resolvedOptions(), c.want.resolved);
    }
    c.inputs.forEach((input, i) => {
      const oid = id + ' @' + (Array.isArray(input) ? input.join('..') : input);
      const got = attempt(() => output[api](f, c, i));
      const want = c.want.outputs[i];
      if (api === 'pr') {
        if (!sameJSON(got, want)) differ(oid, 'value', got, want);
      } else {
        compareParts(api, oid, got, want, api === 'dtf' ? c.options : null);
      }
    });
  }
  return out;
})
