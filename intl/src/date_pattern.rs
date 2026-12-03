//! The pattern for a bag of date-time components, picked from CLDR's
//! Gregorian availableFormats as ICU's DateTimePatternGenerator picks it
//! (V8 and JavaScriptCore both ask it): the nearest skeleton, its field
//! widths adjusted to the request, missing fields appended, and a date and a
//! time joined with the locale's date-time glue.

use crate::cldr_dates::{GREGORIAN_PATTERNS, PATTERN_STRINGS};
use std::collections::BTreeMap;

const ERA: usize = 0;
const YEAR: usize = 1;
const MONTH: usize = 3;
const WEEKDAY: usize = 6;
const DAY: usize = 9;
const DAY_PERIOD: usize = 10;
const HOUR: usize = 11;
const MINUTE: usize = 12;
const SECOND: usize = 13;
const FRACTION: usize = 14;
const ZONE: usize = 15;
const FIELDS: usize = 16;
const DATE_MASK: u32 = (1 << 10) - 1;
const TIME_MASK: u32 = ((1 << FIELDS) - 1) & !DATE_MASK;

const NARROW: i32 = -0x101;
const SHORTER: i32 = -0x102;
const SHORT: i32 = -0x103;
const LONG: i32 = -0x104;
const NUMERIC: i32 = 0x100;
const DELTA: i32 = 0x10;

/// ICU's field table: (symbol, field, type, minimum length). A symbol's
/// rows are adjacent, by length; numeric types add the field's length.
#[rustfmt::skip]
const ROWS: &[(char, usize, i32, usize)] = &[
    ('G', ERA, SHORT, 1), ('G', ERA, LONG, 4), ('G', ERA, NARROW, 5),
    ('y', YEAR, NUMERIC, 1), ('Y', YEAR, NUMERIC + DELTA, 1), ('u', YEAR, NUMERIC + 2 * DELTA, 1),
    ('M', MONTH, NUMERIC, 1), ('M', MONTH, SHORT, 3), ('M', MONTH, LONG, 4), ('M', MONTH, NARROW, 5),
    ('L', MONTH, NUMERIC + DELTA, 1), ('L', MONTH, SHORT - DELTA, 3), ('L', MONTH, LONG - DELTA, 4), ('L', MONTH, NARROW - DELTA, 5),
    ('E', WEEKDAY, SHORT, 1), ('E', WEEKDAY, LONG, 4), ('E', WEEKDAY, NARROW, 5), ('E', WEEKDAY, SHORTER, 6),
    ('c', WEEKDAY, NUMERIC + 2 * DELTA, 1), ('c', WEEKDAY, SHORT - 2 * DELTA, 3), ('c', WEEKDAY, LONG - 2 * DELTA, 4), ('c', WEEKDAY, NARROW - 2 * DELTA, 5), ('c', WEEKDAY, SHORTER - 2 * DELTA, 6),
    ('e', WEEKDAY, NUMERIC + DELTA, 1), ('e', WEEKDAY, SHORT - DELTA, 3), ('e', WEEKDAY, LONG - DELTA, 4), ('e', WEEKDAY, NARROW - DELTA, 5), ('e', WEEKDAY, SHORTER - DELTA, 6),
    ('d', DAY, NUMERIC, 1),
    ('a', DAY_PERIOD, SHORT, 1), ('a', DAY_PERIOD, LONG, 4), ('a', DAY_PERIOD, NARROW, 5),
    ('b', DAY_PERIOD, SHORT - DELTA, 1), ('b', DAY_PERIOD, LONG - DELTA, 4), ('b', DAY_PERIOD, NARROW - DELTA, 5),
    ('B', DAY_PERIOD, SHORT - 3 * DELTA, 1), ('B', DAY_PERIOD, LONG - 3 * DELTA, 4), ('B', DAY_PERIOD, NARROW - 3 * DELTA, 5),
    ('H', HOUR, NUMERIC + 10 * DELTA, 1), ('k', HOUR, NUMERIC + 11 * DELTA, 1),
    ('h', HOUR, NUMERIC, 1), ('K', HOUR, NUMERIC + DELTA, 1),
    ('m', MINUTE, NUMERIC, 1),
    ('s', SECOND, NUMERIC, 1),
    ('S', FRACTION, NUMERIC, 1),
    ('v', ZONE, SHORT - 2 * DELTA, 1), ('v', ZONE, LONG - 2 * DELTA, 4),
    ('z', ZONE, SHORT, 1), ('z', ZONE, LONG, 4),
    ('Z', ZONE, NARROW - DELTA, 1), ('Z', ZONE, LONG - DELTA, 4), ('Z', ZONE, SHORT - DELTA, 5),
    ('O', ZONE, SHORT - DELTA, 1), ('O', ZONE, LONG - DELTA, 4),
    ('V', ZONE, SHORT - DELTA, 1), ('V', ZONE, LONG - DELTA, 2), ('V', ZONE, LONG - 1 - DELTA, 3), ('V', ZONE, LONG - 2 - DELTA, 4),
    ('X', ZONE, NARROW - DELTA, 1), ('X', ZONE, SHORT - DELTA, 2), ('X', ZONE, LONG - DELTA, 4),
    ('x', ZONE, NARROW - DELTA, 1), ('x', ZONE, SHORT - DELTA, 2), ('x', ZONE, LONG - DELTA, 4),
];

/// The append item and display name of each field, as CLDR keys them.
const APPEND: [Option<(&str, &str)>; FIELDS] = [
    Some(("Era", "era")),
    Some(("Year", "year")),
    None,
    Some(("Month", "month")),
    None,
    None,
    Some(("Day-Of-Week", "weekday")),
    None,
    None,
    Some(("Day", "day")),
    None,
    Some(("Hour", "hour")),
    Some(("Minute", "minute")),
    Some(("Second", "second")),
    None,
    Some(("Timezone", "zone")),
];

/// The row of a field `count` symbols long.
fn row(symbol: char, count: usize) -> Option<(char, usize, i32, usize)> {
    let at = ROWS.iter().position(|r| r.0 == symbol)?;
    let mut found = ROWS[at];
    for next in &ROWS[at + 1..] {
        if next.0 != symbol || next.3 > count {
            break;
        }
        found = *next;
    }
    Some(found)
}

/// A pattern's items.
#[derive(Clone, Debug, PartialEq)]
enum Item {
    Literal(String),
    Field(char, usize),
}

fn items(pattern: &str) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut chars = pattern.chars().peekable();
    // Whether the last literal may take more unquoted text.
    let mut open = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            let mut text = String::new();
            if chars.peek() == Some(&'\'') {
                chars.next();
                text.push('\'');
            } else {
                while let Some(q) = chars.next() {
                    if q == '\'' {
                        if chars.peek() == Some(&'\'') {
                            chars.next();
                            text.push('\'');
                            continue;
                        }
                        break;
                    }
                    text.push(q);
                }
            }
            out.push(Item::Literal(text));
            open = false;
        } else if c.is_ascii_alphabetic() {
            let mut n = 1;
            while chars.peek() == Some(&c) {
                chars.next();
                n += 1;
            }
            out.push(Item::Field(c, n));
            open = false;
        } else {
            match out.last_mut() {
                Some(Item::Literal(text)) if open => text.push(c),
                _ => {
                    out.push(Item::Literal(c.to_string()));
                    open = true;
                }
            }
        }
    }
    out
}

fn write(items: &[Item]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            Item::Field(c, n) => out.extend(std::iter::repeat_n(*c, *n)),
            Item::Literal(text) => out.push_str(&quoted(text)),
        }
    }
    out
}

/// Literal text as a pattern writes it.
fn quoted(text: &str) -> String {
    if text.chars().any(|c| c.is_ascii_alphabetic() || c == '\'') {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        text.to_string()
    }
}

/// What a skeleton or pattern asks of each field.
#[derive(Clone, Debug, Default, PartialEq)]
struct Skeleton {
    original: [Option<(char, usize)>; FIELDS],
    kind: [i32; FIELDS],
}

impl Skeleton {
    fn of(fields: impl IntoIterator<Item = (char, usize)>) -> Self {
        let mut s = Skeleton::default();
        for (symbol, count) in fields {
            let Some((_, field, kind, _)) = row(symbol, count) else {
                continue;
            };
            s.original[field] = Some((symbol, count));
            s.kind[field] = if kind > 0 { kind + count as i32 } else { kind };
        }
        match s.original[HOUR] {
            Some(('h' | 'K', _)) if s.original[DAY_PERIOD].is_none() => {
                s.original[DAY_PERIOD] = Some(('a', 1));
                s.kind[DAY_PERIOD] = SHORT;
            }
            Some(('H' | 'k', _)) => {
                s.original[DAY_PERIOD] = None;
                s.kind[DAY_PERIOD] = 0;
            }
            _ => {}
        }
        s
    }

    fn parse(text: &str) -> Self {
        Self::of(items(text).into_iter().filter_map(|item| match item {
            Item::Field(c, n) => Some((c, n)),
            Item::Literal(_) => None,
        }))
    }

    fn mask(&self) -> u32 {
        (0..FIELDS)
            .filter(|&i| self.kind[i] != 0)
            .fold(0, |m, i| m | (1 << i))
    }

    /// Each field's symbol at its kind's shortest length.
    fn base(&self) -> String {
        self.original
            .iter()
            .flatten()
            .filter_map(|&(c, n)| row(c, n))
            .flat_map(|(symbol, _, _, min)| std::iter::repeat_n(symbol, min))
            .collect()
    }

    /// The symbol of its first field, which orders ICU's pattern map.
    fn first_symbol(&self) -> char {
        self.original
            .iter()
            .flatten()
            .find_map(|&(c, n)| row(c, n).map(|r| r.0))
            .unwrap_or('~')
    }
}

/// How far a pattern is from the request over the fields in `mask`.
struct Distance {
    distance: i32,
    missing: u32,
    extra: u32,
}

fn distance(request: &Skeleton, trial: &Skeleton, mask: u32) -> Distance {
    let mut d = Distance {
        distance: 0,
        missing: 0,
        extra: 0,
    };
    for i in 0..FIELDS {
        let mine = if mask & (1 << i) != 0 {
            request.kind[i]
        } else {
            0
        };
        let other = trial.kind[i];
        if mine == other {
            continue;
        }
        if mine == 0 {
            d.distance += 0x10000;
            d.extra |= 1 << i;
        } else if other == 0 {
            d.distance += 0x1000;
            d.missing |= 1 << i;
        } else {
            d.distance += (mine - other).abs();
        }
    }
    d
}

struct Entry {
    pattern: &'static str,
    /// Set when the pattern came with an availableFormats skeleton.
    specified: Option<Skeleton>,
    fields: Skeleton,
    /// Each field at its kind's shortest length: ICU keys conflicts by it.
    base: String,
}

/// A locale's Gregorian patterns, in the order ICU's generator tries them.
pub(crate) struct Generator {
    entries: Vec<Entry>,
    strings: BTreeMap<&'static str, &'static str>,
}

impl Generator {
    /// The patterns of a fallback chain (the locale first, short of the
    /// root); None when the table has none.
    pub(crate) fn new(chain: &[String]) -> Option<Self> {
        // The chain's tables, the locale's first and the root's last.
        let levels: Vec<&'static [(u16, u16)]> = chain
            .iter()
            .map(String::as_str)
            .chain(["und"])
            .filter_map(|locale| {
                GREGORIAN_PATTERNS
                    .binary_search_by(|(k, _)| (*k).cmp(locale))
                    .ok()
                    .map(|at| GREGORIAN_PATTERNS[at].1)
            })
            .collect();
        let entry = |(key, value): &(u16, u16)| {
            (
                PATTERN_STRINGS[usize::from(*key)],
                PATTERN_STRINGS[usize::from(*value)],
            )
        };
        let mut strings = BTreeMap::new();
        for table in levels.iter().rev() {
            strings.extend(table.iter().map(entry));
        }
        let mut entries: Vec<Entry> = Vec::new();
        // addPatternWithSkeleton, where only availableFormats override: a
        // pattern without a skeleton never displaces one with its base.
        let mut add = |pattern: &'static str, skeleton: Option<&str>| {
            let fields = Skeleton::parse(skeleton.unwrap_or(pattern));
            let base = fields.base();
            let specified = skeleton.is_some();
            if !specified
                && entries
                    .iter()
                    .any(|e| e.base == base && e.specified.is_none())
            {
                return;
            }
            let listed = entries
                .iter()
                .find(|e| e.fields.original == fields.original);
            if listed.is_some_and(|e| !specified || e.specified.is_some()) {
                return;
            }
            if let Some(same) = entries
                .iter_mut()
                .find(|e| e.base == base && e.fields.kind == fields.kind)
            {
                same.pattern = pattern;
                same.specified = specified.then(|| same.fields.clone());
                return;
            }
            entries.push(Entry {
                pattern,
                specified: specified.then(|| fields.clone()),
                fields,
                base,
            });
        };
        for style in ["full", "long", "medium", "short"] {
            for kind in ["d:", "t:"] {
                if let Some(&pattern) = strings.get(format!("{kind}{style}").as_str()) {
                    add(pattern, None);
                }
            }
        }
        for canonical in ["G", "y", "M", "E", "d", "a", "H", "m", "s", "S", "v"] {
            add(canonical, None);
        }
        // availableFormats table by table, a skeleton's first listing only.
        // ICU's locale data repeats the root's items, so all of them override.
        let mut listed = std::collections::BTreeSet::new();
        for table in &levels {
            for (skeleton, pattern) in table.iter().map(entry) {
                if skeleton.contains(':') || !listed.insert(skeleton) {
                    continue;
                }
                add(pattern, Some(skeleton));
            }
        }
        let order = |c: char| -> u32 {
            if c.is_ascii_lowercase() {
                26 + u32::from(c) - u32::from('a')
            } else {
                u32::from(c).wrapping_sub(u32::from('A'))
            }
        };
        // Stable: within a symbol, the order they were added.
        entries.sort_by_key(|e| order(e.fields.first_symbol()));
        Some(Generator { entries, strings })
    }

    /// The pattern for the requested fields (UTS 35 symbols and lengths),
    /// as getBestPattern with UDATPG_MATCH_HOUR_FIELD_LENGTH writes it.
    /// `hour` is the locale's default hour symbol.
    pub(crate) fn best(&self, requested: &[(char, usize)], hour: char) -> String {
        let request = Skeleton::of(requested.iter().copied());
        let (entry, d) = self.nearest(&request, u32::MAX);
        if d.missing == 0 && d.extra == 0 {
            return self.adjust(entry, &request, hour, false);
        }
        let needed = request.mask();
        let date = self.appending(&request, needed & DATE_MASK, hour);
        let time = self.appending(&request, needed & TIME_MASK, hour);
        if date.is_empty() {
            return time;
        }
        if time.is_empty() {
            return date;
        }
        let style = match request.original[MONTH] {
            Some((_, 4)) if request.original[WEEKDAY].is_some() => "full",
            Some((_, 4)) => "long",
            Some((_, 3)) => "medium",
            _ => "short",
        };
        let glue = self
            .strings
            .get(format!("@:{style}").as_str())
            .or_else(|| self.strings.get(format!("g:{style}").as_str()))
            .copied()
            .unwrap_or("{1} {0}");
        glue.replace("{1}", &date).replace("{0}", &time)
    }

    /// The pattern of a date and a time style, glued as ICU's
    /// SimpleDateFormat glues them: the at-time glue where CLDR has one.
    pub(crate) fn style(&self, date: Option<&str>, time: Option<&str>) -> Option<String> {
        let get =
            |kind: &str, style: &str| self.strings.get(format!("{kind}{style}").as_str()).copied();
        let date_pattern = match date {
            Some(style) => Some(get("d:", style)?),
            None => None,
        };
        let time_pattern = match time {
            Some(style) => Some(get("t:", style)?),
            None => None,
        };
        let (Some(date_pattern), Some(time_pattern), Some(style)) =
            (date_pattern, time_pattern, date)
        else {
            return date_pattern.or(time_pattern).map(str::to_string);
        };
        let glue = get("@:", style).or_else(|| get("g:", style))?;
        Some(
            glue.replace("{1}", date_pattern)
                .replace("{0}", time_pattern),
        )
    }

    fn nearest(&self, request: &Skeleton, mask: u32) -> (&Entry, Distance) {
        let mut best: Option<(&Entry, Distance)> = None;
        for entry in &self.entries {
            let d = distance(request, &entry.fields, mask);
            let better = best.as_ref().is_none_or(|(_, b)| {
                d.distance < b.distance || (d.distance == b.distance && b.missing < d.missing)
            });
            if better {
                let exact = d.distance == 0;
                best = Some((entry, d));
                if exact {
                    break;
                }
            }
        }
        // The canonical items alone make the list non-empty.
        best.expect("a generator holds patterns")
    }

    /// The fields in `mask`: the nearest pattern, and those it lacks
    /// appended with the locale's append items.
    fn appending(&self, request: &Skeleton, mask: u32, hour: char) -> String {
        if mask == 0 {
            return String::new();
        }
        let (entry, mut d) = self.nearest(request, mask);
        let mut result = self.adjust(entry, request, hour, false);
        const SECONDS: u32 = (1 << SECOND) | (1 << FRACTION);
        for _ in 0..FIELDS {
            if d.missing == 0 {
                break;
            }
            if d.missing & SECONDS == 1 << FRACTION && mask & SECONDS == SECONDS {
                result = self.adjust(entry, request, hour, true);
                d.missing &= !(1 << FRACTION);
                continue;
            }
            let starting = d.missing;
            let (next, next_d) = self.nearest(request, d.missing);
            let piece = self.adjust(next, request, hour, false);
            let found = starting & !next_d.missing;
            d = next_d;
            if found == 0 {
                break;
            }
            let top = 31 - found.leading_zeros() as usize;
            let (item, name) = APPEND[top].unwrap_or(("", ""));
            let template = self
                .strings
                .get(format!("i:{item}").as_str())
                .copied()
                .unwrap_or("{0} \u{251c}{2}: {1}\u{2524}");
            let name = self
                .strings
                .get(format!("n:{name}").as_str())
                .map(|n| quoted(n))
                .unwrap_or_default();
            result = template
                .replace("{0}", &result)
                .replace("{1}", &piece)
                .replace("{2}", &name);
        }
        result
    }

    /// adjustFieldTypes: the pattern with the request's field widths.
    fn adjust(&self, entry: &Entry, request: &Skeleton, hour: char, fraction: bool) -> String {
        let mut out = Vec::new();
        for item in items(entry.pattern) {
            let Item::Field(symbol, count) = item else {
                out.push(item);
                continue;
            };
            let Some((_, field, kind, _)) = row(symbol, count) else {
                out.push(item);
                continue;
            };
            if fraction && field == SECOND {
                out.push(item);
                out.push(Item::Literal(String::from(".")));
                if let Some((c, n)) = request.original[FRACTION] {
                    out.push(Item::Field(c, n));
                }
                continue;
            }
            let Some((asked, mut asked_count)) = request.original[field] else {
                out.push(item);
                continue;
            };
            if asked == 'E' && asked_count < 3 {
                asked_count = 3;
            }
            let mut width = asked_count;
            if field == MINUTE || field == SECOND {
                width = count;
            } else if let Some(specified) = entry.specified.as_ref()
                && asked != 'c'
                && asked != 'e'
            {
                let listed = specified.original[field].map_or(0, |(_, n)| n);
                let pattern_numeric = kind > 0;
                let listed_numeric = specified.kind[field] > 0;
                if listed == asked_count || pattern_numeric != listed_numeric {
                    width = count;
                }
            }
            let keeps_symbol =
                matches!(field, HOUR | MONTH | WEEKDAY) || (field == YEAR && asked != 'Y');
            let mut c = if keeps_symbol { symbol } else { asked };
            if c == 'E' && width < 3 {
                c = 'e';
            }
            if field == HOUR {
                c = match (asked, hour) {
                    (a, h) if a == h => h,
                    ('h', 'K') => 'K',
                    ('H', 'k') => 'k',
                    ('k', 'H') => 'H',
                    ('K', 'h') => 'h',
                    _ => c,
                };
            }
            out.push(Item::Field(c, width));
        }
        write(&out)
    }
}

/// ECMA-402's components as skeleton fields, V8's way: an hour asked with
/// no hour cycle of its own takes the locale's symbol, one asked with a
/// cycle takes `h` or `H` and the pattern is moved to the cycle after.
pub(crate) fn skeleton(components: &[(String, String)], hour: char) -> Vec<(char, usize)> {
    let get = |key: &str| {
        components
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let text = |v: &str| match v {
        "narrow" => 5,
        "long" => 4,
        _ => 3,
    };
    let digits = |v: &str| if v == "2-digit" { 2 } else { 1 };
    let mut out = Vec::new();
    if let Some(v) = get("weekday") {
        out.push(('E', text(v)));
    }
    if let Some(v) = get("era") {
        out.push(('G', text(v)));
    }
    if let Some(v) = get("year") {
        out.push(('y', digits(v)));
    }
    if let Some(v) = get("month") {
        let n = match v {
            "numeric" => 1,
            "2-digit" => 2,
            v => text(v),
        };
        out.push(('M', n));
    }
    if let Some(v) = get("day") {
        out.push(('d', digits(v)));
    }
    if let Some(v) = get("dayPeriod") {
        out.push((
            'B',
            match v {
                "narrow" => 5,
                "long" => 4,
                _ => 1,
            },
        ));
    }
    if let Some(v) = get("hour") {
        out.push((hour, digits(v)));
    }
    if let Some(v) = get("minute") {
        out.push(('m', digits(v)));
    }
    if let Some(v) = get("second") {
        out.push(('s', digits(v)));
    }
    if let Some(v) = get("fractionalSecondDigits") {
        out.push(('S', v.parse().unwrap_or(3)));
    }
    if let Some(v) = get("timeZoneName") {
        out.push(match v {
            "long" => ('z', 4),
            "shortOffset" => ('O', 1),
            "longOffset" => ('O', 4),
            "shortGeneric" => ('v', 1),
            "longGeneric" => ('v', 4),
            _ => ('z', 1),
        });
    }
    out
}

/// A pattern's skeleton as V8 regenerates a style for another hour cycle:
/// the hour takes `hour`, day periods are dropped.
pub(crate) fn style_skeleton(pattern: &str, hour: char) -> Vec<(char, usize)> {
    items(pattern)
        .into_iter()
        .filter_map(|item| match item {
            Item::Field('a' | 'b' | 'B', _) | Item::Literal(_) => None,
            Item::Field('h' | 'H' | 'K' | 'k', n) => Some((hour, n)),
            Item::Field(c, n) => Some((c, n)),
        })
        .collect()
}

/// V8's ReplaceHourCycleInPattern: every hour symbol becomes the cycle's,
/// with a space after a day that runs into it.
pub(crate) fn with_hour_cycle(pattern: &str, symbol: char) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut last = '\0';
    for c in pattern.chars() {
        if c == '\'' {
            quoted = !quoted;
        }
        if !quoted && matches!(c, 'H' | 'h' | 'K' | 'k') {
            if last == 'd' {
                out.push(' ');
            }
            out.push(symbol);
        } else {
            out.push(c);
        }
        last = c;
    }
    out
}

/// Where a pattern's time zone goes when ICU4X's names write it: the
/// formatter writes the name (the names leave a generic location empty).
pub(crate) const ZONE_MARK: char = '\u{e000}';

/// A pattern as ICU4X's names can write it.
pub(crate) struct ForIcu4x {
    pub pattern: String,
    /// h24's hour, written as h23's.
    pub hour_24: bool,
    /// The flexible day period's width (1 narrow, 2 short, 3 long), written
    /// as am/pm.
    pub day_period: Option<u8>,
    /// The zone, written as ZONE_MARK.
    pub zone: bool,
    /// A fraction with no seconds, written after seconds the parts drop.
    pub lone_fraction: bool,
}

pub(crate) fn for_icu4x(pattern: &str) -> ForIcu4x {
    let mut out = ForIcu4x {
        pattern: String::new(),
        hour_24: false,
        day_period: None,
        zone: false,
        lone_fraction: false,
    };
    let mut written = Vec::new();
    for item in items(pattern) {
        let item = match item {
            Item::Field('k', n) => {
                out.hour_24 = true;
                Item::Field('H', n)
            }
            Item::Field('B', n) => {
                out.day_period = Some(match n {
                    4 => 3,
                    5 => 1,
                    _ => 2,
                });
                Item::Field('a', n)
            }
            Item::Field('z' | 'v' | 'O' | 'V' | 'Z' | 'X' | 'x', _) => {
                out.zone = true;
                Item::Literal(ZONE_MARK.to_string())
            }
            Item::Field('S', n) => {
                let after_seconds = match written.as_slice() {
                    [.., Item::Field('s', _)] => true,
                    [.., Item::Field('s', _), Item::Literal(dot)] => dot == ".",
                    _ => false,
                };
                if !after_seconds {
                    out.lone_fraction = true;
                    written.push(Item::Field('s', 1));
                    written.push(Item::Literal(String::from(".")));
                }
                Item::Field('S', n)
            }
            item => item,
        };
        written.push(item);
    }
    out.pattern = write(&written);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best(locale: &str, fields: &[(char, usize)], hour: char) -> String {
        Generator::new(&[locale.to_string()])
            .unwrap()
            .best(fields, hour)
    }

    #[test]
    fn widths_follow_the_request_where_cldr_lists_another() {
        // de lists Md as d.M.; a 2-digit month and day widen it.
        assert_eq!(best("de", &[('y', 1), ('M', 2), ('d', 2)], 'H'), "dd.MM.y");
        assert_eq!(best("de", &[('y', 1), ('M', 1), ('d', 1)], 'H'), "d.M.y");
        assert_eq!(
            best("en", &[('E', 3), ('y', 1), ('M', 1), ('d', 1)], 'h'),
            "EEE, M/d/y"
        );
    }

    #[test]
    fn a_date_and_a_time_take_the_glue_of_the_month_width() {
        assert_eq!(
            best(
                "en",
                &[('y', 1), ('M', 4), ('d', 1), ('h', 1), ('m', 2)],
                'h'
            ),
            "MMMM d, y 'at' h:mm\u{202f}a"
        );
        assert_eq!(
            best(
                "en",
                &[('y', 1), ('M', 1), ('d', 1), ('h', 1), ('m', 2)],
                'h'
            ),
            "M/d/y, h:mm\u{202f}a"
        );
    }

    #[test]
    fn a_missing_field_takes_the_append_item() {
        assert_eq!(best("en", &[('y', 1), ('d', 1)], 'h'), "y ('day': d)");
    }

    #[test]
    fn fractional_seconds_follow_the_seconds() {
        assert_eq!(
            best("en", &[('H', 1), ('m', 1), ('s', 1), ('S', 3)], 'h'),
            "HH:mm:ss.SSS"
        );
    }

    #[test]
    fn styles_take_the_at_time_glue_for_a_long_date() {
        let en = Generator::new(&["en".to_string()]).unwrap();
        assert_eq!(
            en.style(Some("long"), Some("short")).unwrap(),
            "MMMM d, y 'at' h:mm\u{202f}a"
        );
        assert_eq!(
            en.style(Some("short"), Some("short")).unwrap(),
            "M/d/yy, h:mm\u{202f}a"
        );
        let ja = Generator::new(&["ja".to_string()]).unwrap();
        assert_eq!(
            style_skeleton(&ja.style(Some("long"), Some("short")).unwrap(), 'h'),
            [('y', 1), ('M', 1), ('d', 1), ('h', 1), ('m', 2)]
        );
    }

    #[test]
    fn an_hour_cycle_moves_every_hour_symbol() {
        assert_eq!(with_hour_cycle("h:mm a 'h'", 'K'), "K:mm a 'h'");
        assert_eq!(with_hour_cycle("dH", 'k'), "d k");
    }

    #[test]
    fn icu4x_gets_what_its_names_write() {
        let w = for_icu4x("kk:mm BBBB v");
        assert_eq!(w.pattern, "HH:mm aaaa \u{e000}");
        assert!(w.hour_24 && w.zone && !w.lone_fraction);
        assert_eq!(w.day_period, Some(3));
        let w = for_icu4x("SSS");
        assert_eq!(w.pattern, "s.SSS");
        assert!(w.lone_fraction);
        assert!(!for_icu4x("mm:ss.SSS").lone_fraction);
    }

    #[test]
    fn literals_survive_a_round_trip() {
        for p in ["d 'de' MMMM 'de' y", "h:mm a", "y年M月d日", "'o''clock' h"] {
            assert_eq!(write(&items(p)), p);
        }
    }
}
