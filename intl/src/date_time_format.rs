//! Intl.DateTimeFormat's patterns and FormatDateTimePattern, over ICU4X's
//! `DateTimeFormatter`. The option processing is the bootstrap's; this
//! module turns the resolved options into a formatter, reports the fields
//! of the pattern it chose, and formats a time value into ECMA-402 parts.

use crate::cldr_dates::{
    DAY_PERIOD_NAME_SETS, DAY_PERIOD_NAMES, DAY_PERIOD_RULES, DayPeriodName, DayPeriodRule,
    HOUR_CYCLES,
};
use crate::data::IntlData;
use crate::date_pattern::{self, Generator};
use crate::date_range::{self, Watch};
use icu::calendar::types::RataDie;
use icu::calendar::{Date, Gregorian, Iso};
use icu::datetime::fieldbag::DateTimeFieldBag;
use icu::datetime::fieldbag::field;
use icu::datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu::datetime::fieldsets::enums::{CompositeFieldSet, DateFieldSet};
use icu::datetime::options::{Length, TimePrecision};
use icu::datetime::pattern::{DateTimeNames, DateTimePattern, FixedCalendarDateTimeNames};
use icu::datetime::provider::pattern::GenericPatternItem;
use icu::datetime::provider::range_patterns::DatetimePatternsRangeGlueV1;
use icu::datetime::range::DateRangeFormatter;
use icu::datetime::{DateTimeFormatter, DateTimeFormatterPreferences};
use icu::time::zone::iana::IanaParserExtended;
use icu::time::zone::{IanaParser, UtcOffset};
use icu::time::{DateTime, Time, TimeZone, ZonedDateTime};
use icu_provider::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use writeable::{PartsWrite, TryWriteable, Writeable};

/// The calendars ECMA-402 names (AvailableCalendars), sorted.
pub(crate) const CALENDARS: &[&str] = &[
    "buddhist",
    "chinese",
    "coptic",
    "dangi",
    "ethioaa",
    "ethiopic",
    "gregory",
    "hebrew",
    "indian",
    "islamic-civil",
    "islamic-tbla",
    "islamic-umalqura",
    "iso8601",
    "japanese",
    "persian",
    "roc",
];

/// The options a formatter depends on, as the bootstrap resolved them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Request {
    pub data_locale: String,
    pub calendar: String,
    pub numbering_system: String,
    /// h11, h12, h23 or h24; only consulted when the pattern has an hour.
    pub hour_cycle: Option<String>,
    pub date_style: Option<String>,
    pub time_style: Option<String>,
    /// The component options (formatOptions after defaults), by property.
    pub components: Vec<(String, String)>,
}

/// A formatter and what its pattern holds.
pub(crate) struct Format {
    formatter: DateTimeFormatter<CompositeFieldSet>,
    /// What a range formatter is built from, on first use.
    prefs: DateTimeFormatterPreferences,
    field_set: CompositeFieldSet,
    range: RefCell<Option<Rc<Range>>>,
    /// The pattern's fields as resolvedOptions reports them.
    pub fields: Vec<(&'static str, String)>,
    /// What the parts need that ICU4X cannot write.
    fixups: Fixups,
    /// The Gregorian pattern ICU's generator picks for components, which
    /// formats in place of `formatter` (ranges stay on ICU4X's).
    picked: Option<Picked>,
}

/// A pattern picked from CLDR's availableFormats and the names it writes.
struct Picked {
    names: FixedCalendarDateTimeNames<Gregorian, CompositeFieldSet>,
    pattern: DateTimePattern,
    fixups: Fixups,
    /// The pattern has a zone, which `Format::formatter` writes.
    zone: bool,
}

/// A range formatter, built on first use.
struct Range {
    formatter: DateRangeFormatter<CompositeFieldSet>,
    /// False when ICU4X's range formatter would write numbers without the
    /// decimal formatter it skipped loading (see `date_range`): both dates
    /// are then formatted on their own and joined with `glue`.
    usable: bool,
    glue: Option<DataPayload<DatetimePatternsRangeGlueV1>>,
}

/// What the parts need that ICU4X cannot write.
struct Fixups {
    /// ICU4X has no h24: the pattern is h23's and hour 0 reads 24.
    hour_24: bool,
    /// The hour ICU4X adds to minutes, seconds or a lone day period, which
    /// the request did not ask for: taken out of the parts.
    strip_hour: bool,
    /// The seconds written only to carry a fraction asked without them.
    strip_second: bool,
    /// A lone minute or second asked as numeric, which ICU4X writes
    /// 2-digit.
    numeric_alone: Option<&'static str>,
    /// The numbering system's zero.
    zero: char,
    /// The flexible day period (`B`) ICU4X 2.4 cannot write: its am/pm part
    /// takes the CLDR name.
    day_period: Option<DayPeriods>,
    /// Numeric fields asked as 2-digit (a year keeps its last two digits).
    two_digit: Vec<&'static str>,
    /// Names the pattern writes in another width than asked: (part, the
    /// pattern's name, the name asked for).
    names: Vec<(&'static str, String, String)>,
}

/// A locale's flexible day periods in one width.
struct DayPeriods {
    rules: &'static [DayPeriodRule],
    names: &'static [DayPeriodName],
    /// 1 narrow, 2 short, 3 long.
    width: u8,
    /// Whether the pattern writes minutes and seconds: ICU names noon by
    /// the fields shown.
    minutes: bool,
    seconds: bool,
}

impl DayPeriods {
    fn for_locale(data: &IntlData, locale: &str, width: u8) -> Option<Self> {
        let parsed = locale.parse::<icu::locale::Locale>().ok()?;
        let mut chain = data.fallback_chain(&parsed);
        chain.push(String::from("und"));
        let find = |table: &[(&'static str, u16)]| {
            chain.iter().find_map(|l| {
                table
                    .binary_search_by(|(k, _)| (*k).cmp(l.as_str()))
                    .ok()
                    .map(|at| table[at].1)
            })
        };
        let names = DAY_PERIOD_NAME_SETS[usize::from(find(DAY_PERIOD_NAMES)?)];
        // Rules are per language, and zh-Hant's chain skips zh for the root's
        // am/pm.
        let language = parsed.id.language.as_str().to_string();
        chain.insert(chain.len() - 1, language);
        let rules = chain.iter().find_map(|l| {
            DAY_PERIOD_RULES
                .binary_search_by(|(k, _)| (*k).cmp(l.as_str()))
                .ok()
                .map(|at| DAY_PERIOD_RULES[at].1)
        })?;
        Some(DayPeriods {
            rules,
            names,
            width,
            minutes: true,
            seconds: true,
        })
    }

    fn showing(self, pattern: &str) -> Self {
        DayPeriods {
            minutes: has_symbol(pattern, &['m']),
            seconds: has_symbol(pattern, &['s']),
            ..self
        }
    }

    /// The name of the period a local time falls in: an `at` rule only at
    /// its exact minute, and never midnight's.
    fn name(&self, time: Time) -> Option<&'static str> {
        let minute = u16::from(time.hour.number()) * 60 + u16::from(time.minute.number());
        let exact = (!self.minutes || time.minute.number() == 0)
            && (!self.seconds || time.second.number() == 0 && time.subsecond.number() == 0);
        let hour = minute - u16::from(time.minute.number());
        let named = |period: &str| {
            self.names
                .iter()
                .find(|(p, ..)| *p == period)
                .map(|(_, narrow, short, long)| match self.width {
                    1 => *narrow,
                    2 => *short,
                    _ => *long,
                })
                .filter(|n| !n.is_empty())
        };
        // ICU writes no "midnight", which reads as either end of the day.
        let at = self
            .rules
            .iter()
            .filter(|(p, from, before)| {
                from == before && exact && *from == hour && *p != "midnight"
            })
            .find_map(|(p, ..)| named(p));
        at.or_else(|| {
            self.rules
                .iter()
                .filter(|(_, from, before)| {
                    from != before
                        && if from < before {
                            *from <= minute && minute < *before
                        } else {
                            minute >= *from || minute < *before
                        }
                })
                .find_map(|(p, ..)| named(p))
        })
    }
}

#[derive(Default)]
pub(crate) struct Cache {
    formats: RefCell<HashMap<Request, Rc<Format>>>,
    hour_cycles: RefCell<HashMap<String, [String; 3]>>,
}

impl Cache {
    pub(crate) fn get(&self, data: &IntlData, request: &Request) -> Result<Rc<Format>, String> {
        if let Some(found) = self.formats.borrow().get(request) {
            return Ok(found.clone());
        }
        let built = Rc::new(build(data, request)?);
        self.formats
            .borrow_mut()
            .insert(request.clone(), built.clone());
        Ok(built)
    }

    /// [[hourCycle]], [[hourCycle12]] and [[hourCycle24]] of a locale.
    pub(crate) fn hour_cycles(&self, data: &IntlData, locale: &str) -> [String; 3] {
        if let Some(found) = self.hour_cycles.borrow().get(locale) {
            return found.clone();
        }
        let found = hour_cycles(data, locale);
        self.hour_cycles
            .borrow_mut()
            .insert(locale.to_string(), found.clone());
        found
    }
}

fn preferences(
    locale: &str,
    extensions: &[(&str, &str)],
) -> Result<DateTimeFormatterPreferences, String> {
    let mut tag = locale.to_string();
    if !extensions.is_empty() {
        tag.push_str("-u");
        for (key, value) in extensions {
            tag.push('-');
            tag.push_str(key);
            tag.push('-');
            tag.push_str(value);
        }
    }
    let parsed = tag
        .parse::<icu::locale::Locale>()
        .map_err(|_| format!("{tag} is not a locale"))?;
    Ok(DateTimeFormatterPreferences::from(&parsed))
}

/// The locale's default hour cycle and its 12- and 24-hour ones, from
/// CLDR's timeData for its likely region.
fn hour_cycles(data: &IntlData, locale: &str) -> [String; 3] {
    let found = locale
        .parse::<icu::locale::LanguageIdentifier>()
        .ok()
        .and_then(|mut id| {
            let _ = data.expander().maximize(&mut id);
            let region = id.region?;
            [format!("{}-{}", id.language, region), region.to_string()]
                .into_iter()
                .find_map(|key| {
                    HOUR_CYCLES
                        .binary_search_by(|(k, ..)| (*k).cmp(key.as_str()))
                        .ok()
                })
        })
        .or_else(|| HOUR_CYCLES.binary_search_by(|(k, ..)| (*k).cmp("001")).ok());
    let (preferred, twelve) =
        found.map_or(("h23", "h12"), |at| (HOUR_CYCLES[at].1, HOUR_CYCLES[at].2));
    [
        preferred.to_string(),
        twelve.to_string(),
        String::from("h23"),
    ]
}

/// 1970-01-01.
const EPOCH_RATA_DIE: i64 = 719_163;

/// 1970-01-01 at `time`, in an unnamed zone at UTC.
fn zoned_utc(
    time: Time,
) -> ZonedDateTime<Iso, icu::time::TimeZoneInfo<icu::time::zone::models::AtTime>> {
    let date = Date::from_rata_die(RataDie::new(EPOCH_RATA_DIE), Iso);
    ZonedDateTime {
        date,
        time,
        zone: TimeZone::UNKNOWN
            .with_offset(Some(UtcOffset::zero()))
            .at_date_time(DateTime { date, time }),
    }
}

fn component<'a>(request: &'a Request, key: &str) -> Option<&'a str> {
    request
        .components
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// The field set; `length` sizes a component pattern in place of ICU4X's
/// choice.
fn field_set(request: &Request, length: Option<Length>) -> Result<CompositeFieldSet, String> {
    if request.date_style.is_some() || request.time_style.is_some() {
        let mut builder = FieldSetBuilder::new();
        let length = |style: &str| match style {
            "full" | "long" => Length::Long,
            "medium" => Length::Medium,
            _ => Length::Short,
        };
        if let Some(style) = request.date_style.as_deref() {
            builder.length = Some(length(style));
            builder.date_fields = Some(if style == "full" {
                DateFields::YMDE
            } else {
                DateFields::YMD
            });
        }
        if let Some(style) = request.time_style.as_deref() {
            if builder.length.is_none() {
                builder.length = Some(length(style));
            }
            builder.time_precision = Some(if style == "short" {
                TimePrecision::Minute
            } else {
                TimePrecision::Second
            });
            builder.zone_style = match style {
                "full" => Some(ZoneStyle::SpecificLong),
                "long" => Some(ZoneStyle::SpecificShort),
                _ => None,
            };
        }
        return builder
            .build_composite()
            .map_err(|e| format!("no pattern for these styles: {e:?}"));
    }
    let c = |key| component(request, key);
    let text = |v: Option<&str>| -> Option<u8> {
        match v? {
            "narrow" => Some(0),
            "short" => Some(1),
            "long" => Some(2),
            _ => None,
        }
    };
    let mut bag = DateTimeFieldBag::default();
    bag.era = text(c("era"))
        .map(|w| [field::Era::Narrow, field::Era::Short, field::Era::Long][w as usize]);
    bag.weekday = text(c("weekday")).map(|w| {
        [
            field::Weekday::Narrow,
            field::Weekday::Short,
            field::Weekday::Long,
        ][w as usize]
    });
    bag.year = c("year").map(|v| match v {
        "2-digit" => field::Year::TwoDigit,
        _ => field::Year::Numeric,
    });
    bag.month = c("month").map(|v| match v {
        "2-digit" => field::Month::TwoDigit,
        "narrow" => field::Month::Narrow,
        "short" => field::Month::Short,
        "long" => field::Month::Long,
        _ => field::Month::Numeric,
    });
    bag.day = c("day").map(|v| match v {
        "2-digit" => field::Day::TwoDigit,
        _ => field::Day::Numeric,
    });
    bag.day_period = text(c("dayPeriod")).map(|w| {
        [
            field::DayPeriod::FlexibleNarrow,
            field::DayPeriod::FlexibleShort,
            field::DayPeriod::FlexibleLong,
        ][w as usize]
    });
    bag.hour = c("hour").map(|v| match v {
        "2-digit" => field::Hour::TwoDigit,
        _ => field::Hour::Numeric,
    });
    // A day period alone stands beside an hour the parts drop again.
    let lone_day_period = bag.day_period.is_some()
        && bag.hour.is_none()
        && c("minute").is_none()
        && c("second").is_none();
    if lone_day_period {
        bag.hour = Some(field::Hour::Numeric);
        bag.hour_kind = Some(field::HourKind::Clock12);
    } else if bag.hour.is_some() {
        bag.hour_kind = match request.hour_cycle.as_deref() {
            Some("h11" | "h12") => Some(field::HourKind::Clock12),
            Some(_) => Some(field::HourKind::Clock24),
            None => None,
        };
    }
    bag.minute = c("minute").map(|v| match v {
        "2-digit" => field::Minute::TwoDigit,
        _ => field::Minute::Numeric,
    });
    bag.second = c("second").map(|v| match v {
        "2-digit" => field::Second::TwoDigit,
        _ => field::Second::Numeric,
    });
    bag.fractional_second_digits = c("fractionalSecondDigits").map(|v| match v {
        "1" => field::FractionalSecondDigits::F1,
        "2" => field::FractionalSecondDigits::F2,
        _ => field::FractionalSecondDigits::F3,
    });
    bag.time_zone_name = c("timeZoneName").map(|v| match v {
        "long" => field::TimeZoneName::LongSpecific,
        "shortOffset" => field::TimeZoneName::ShortOffset,
        "longOffset" => field::TimeZoneName::LongOffset,
        "shortGeneric" => field::TimeZoneName::ShortGeneric,
        "longGeneric" => field::TimeZoneName::LongGeneric,
        _ => field::TimeZoneName::ShortSpecific,
    });
    let mut builder = bag.to_field_set_builder();
    if length.is_some() {
        builder.length = length;
    }
    // Column alignment pads every number; `Fixups` pads only those asked.
    builder.alignment = None;
    builder
        .build_composite()
        .map_err(|e| format!("no pattern for these components: {e:?}"))
}

fn build(data: &IntlData, request: &Request) -> Result<Format, String> {
    let mut extensions = vec![
        ("ca", request.calendar.as_str()),
        ("nu", request.numbering_system.as_str()),
    ];
    let hour_24 = request.hour_cycle.as_deref() == Some("h24");
    if let Some(hc) = request.hour_cycle.as_deref() {
        extensions.push(("hc", if hour_24 { "h23" } else { hc }));
    }
    let prefs = preferences(&request.data_locale, &extensions)?;
    // ICU4X sizes the pattern by its widest text field (a short weekday spelled
    // a numeric month); as in ICU, the month's kind picks it, `Fixups` the widths.
    let month = component(request, "month");
    let numeric_month = matches!(month, Some("numeric" | "2-digit"));
    let (lengths, fallback): (&[Length], _) = match month {
        None => (&[], None),
        Some("numeric" | "2-digit") => (
            &[Length::Short, Length::Medium, Length::Long],
            Some(Length::Short),
        ),
        Some("long") => (&[Length::Long, Length::Medium], Some(Length::Long)),
        // de's medium date is numeric, ja's only text month is the long one.
        Some(_) => (&[Length::Medium, Length::Long], Some(Length::Long)),
    };
    let mut built = None;
    for &length in lengths {
        let (field_set, formatter, pattern) = formatter_for(data, request, prefs, Some(length))?;
        let fits = month_reads_as_text(&pattern).is_none_or(|text| text != numeric_month);
        if fits {
            built = Some((field_set, formatter, pattern));
            break;
        }
    }
    let (field_set, formatter, pattern) = match built {
        Some(built) => built,
        None => formatter_for(data, request, prefs, fallback)?,
    };
    let mut fields = pattern_fields(&pattern);
    let components = request.date_style.is_none() && request.time_style.is_none();
    let strip_hour = components
        && component(request, "hour").is_none()
        && fields.iter().any(|(k, _)| *k == "hour");
    if strip_hour {
        fields.retain(|(k, _)| *k != "hour");
    }
    let lone = |key| {
        component(request, key) == Some("numeric")
            && request
                .components
                .iter()
                .all(|(k, _)| k == key || k == "timeZoneName")
    };
    let numeric_alone = if !strip_hour {
        None
    } else if lone("minute") {
        Some("minute")
    } else if lone("second") {
        Some("second")
    } else {
        None
    };
    let numeric_field = |key: &str| (Some(key) == numeric_alone).then_some("numeric");
    for (key, value) in &mut fields {
        if let Some(numeric) = numeric_field(key) {
            *value = numeric.to_string();
        }
    }
    // The flexible day period stands where the 12-hour pattern has am/pm.
    let twelve_hour = has_symbol(&pattern, &['h', 'K']);
    let day_period = component(request, "dayPeriod")
        .filter(|_| components && twelve_hour)
        .and_then(|width| {
            let width = match width {
                "narrow" => 1,
                "short" => 2,
                _ => 3,
            };
            DayPeriods::for_locale(data, &request.data_locale, width).map(|d| d.showing(&pattern))
        });
    if let Some(width) = component(request, "dayPeriod").filter(|_| day_period.is_some()) {
        fields.push(("dayPeriod", width.to_string()));
    }
    let mut two_digit = Vec::new();
    let mut names = Vec::new();
    if components {
        for (key, value) in &mut fields {
            let asked = component(request, key);
            if asked == Some("2-digit") && matches!(*key, "year" | "month" | "day" | "hour") {
                two_digit.push(*key);
                *value = String::from("2-digit");
            }
        }
        let gregorian_months = matches!(
            request.calendar.as_str(),
            "gregory" | "iso8601" | "buddhist" | "japanese" | "roc"
        );
        let gregorian_eras = matches!(request.calendar.as_str(), "gregory" | "iso8601");
        for (key, symbols, renamable) in [
            ("weekday", &['E', 'c', 'e'][..], true),
            ("month", &['M', 'L'][..], gregorian_months),
            ("era", &['G'][..], gregorian_eras),
        ] {
            let Some(asked) = component(request, key).and_then(text_width) else {
                continue;
            };
            let Some((symbol, count, _)) = pattern_run(&pattern, symbols) else {
                continue;
            };
            let Some(written) = text_width_of(symbol, count) else {
                continue;
            };
            if written == asked {
                continue;
            }
            if let Some((_, value)) = fields.iter_mut().find(|(k, _)| *k == key) {
                *value = component(request, key).unwrap_or_default().to_string();
            }
            if renamable {
                let renamed = renames(data, prefs, symbol, count, asked, key);
                names.extend(renamed.into_iter().map(|(from, to)| (key, from, to)));
            }
        }
    }
    let zero = crate::number_format::SIMPLE_DIGITS
        .binary_search_by(|(n, _)| (*n).cmp(request.numbering_system.as_str()))
        .map_or('0', |at| crate::number_format::SIMPLE_DIGITS[at].1.digit(0));
    let picked = if request.calendar == "gregory" {
        pick(data, request, prefs, &formatter, zero)
    } else {
        None
    };
    let fields = match &picked {
        Some((_, pattern)) if components => pattern_fields(pattern),
        _ => fields,
    };
    Ok(Format {
        formatter,
        prefs,
        field_set,
        range: RefCell::new(None),
        fields,
        fixups: Fixups {
            hour_24,
            strip_hour,
            strip_second: false,
            numeric_alone,
            zero,
            day_period,
            two_digit,
            names,
        },
        picked: picked.map(|(picked, _)| picked),
    })
}

/// The pattern ICU's generator picks for the components, V8's way, and the
/// names to write it; None where ICU4X cannot write it.
fn pick(
    data: &IntlData,
    request: &Request,
    prefs: DateTimeFormatterPreferences,
    formatter: &DateTimeFormatter<CompositeFieldSet>,
    zero: char,
) -> Option<(Picked, String)> {
    let symbol = |hc: &str| match hc {
        "h11" => 'K',
        "h12" => 'h',
        "h24" => 'k',
        _ => 'H',
    };
    let [default, ..] = hour_cycles(data, &request.data_locale);
    let default = symbol(default.as_str());
    // V8 asks for `j` unless an hour cycle was chosen, then for h or H and
    // moves the pattern to the cycle.
    let chosen = request
        .hour_cycle
        .as_deref()
        .map(symbol)
        .filter(|s| *s != default);
    let hour = match chosen {
        Some('h' | 'K') => 'h',
        Some(_) => 'H',
        None => default,
    };
    let locale = request.data_locale.parse::<icu::locale::Locale>().ok()?;
    let generator = Generator::new(&data.fallback_chain(&locale))?;
    let styles = request.date_style.is_some() || request.time_style.is_some();
    let mut pattern = if styles {
        let style =
            generator.style(request.date_style.as_deref(), request.time_style.as_deref())?;
        // V8 regenerates a style whose hour is not the cycle's from its skeleton.
        match chosen
            .filter(|&c| pattern_run(&style, &['h', 'H', 'K', 'k']).is_some_and(|(s, ..)| s != c))
        {
            Some(_) => generator.best(&date_pattern::style_skeleton(&style, hour), default),
            None => style,
        }
    } else {
        generator.best(&date_pattern::skeleton(&request.components, hour), default)
    };
    if let Some(chosen) = chosen {
        pattern = date_pattern::with_hour_cycle(&pattern, chosen);
    }
    let written = date_pattern::for_icu4x(&pattern);
    let parsed = written.pattern.parse::<DateTimePattern>().ok()?;
    let mut names =
        FixedCalendarDateTimeNames::<Gregorian, CompositeFieldSet>::new_without_number_formatting(
            prefs,
        );
    let provider = data.provider();
    names.load_for_pattern(&provider, &parsed).ok()?;
    let day_period = written
        .day_period
        .and_then(|width| DayPeriods::for_locale(data, &request.data_locale, width))
        .map(|d| d.showing(&written.pattern));
    let picked = Picked {
        names,
        pattern: parsed,
        fixups: Fixups {
            hour_24: written.hour_24,
            strip_hour: false,
            strip_second: written.lone_fraction,
            numeric_alone: None,
            zero,
            day_period,
            two_digit: Vec::new(),
            names: Vec::new(),
        },
        zone: written.zone,
    };
    // A field the names cannot write: ICU4X's own pattern instead.
    let (sample, _) = local_time(data, "UTC", 1_767_225_600_000.0).ok()?;
    if let Err(e) = picked.parts(&sample, formatter) {
        log::debug!("rong_intl: {e}; using ICU4X's own pattern");
        return None;
    }
    Some((picked, pattern))
}

impl Picked {
    /// The parts; the zone's name is `formatter`'s.
    fn parts(
        &self,
        input: &Input,
        formatter: &DateTimeFormatter<CompositeFieldSet>,
    ) -> Result<Vec<Part>, String> {
        let mut sink = Collector::default();
        let written = self
            .names
            .with_pattern_unchecked(&self.pattern)
            .format(&gregorian(input))
            .try_write_to_parts(&mut sink)
            .map_err(|_| String::from("formatting failed"))?;
        if written.is_err() || sink.has_error() {
            return Err(format!(
                "the data blob cannot write every field of {:?}",
                self.pattern.to_string()
            ));
        }
        let parts = adjust(&self.fixups, sink.parts(), input.time, input.time);
        if !self.zone {
            return Ok(parts);
        }
        let mut sink = Collector::default();
        formatter
            .format(input)
            .write_to_parts(&mut sink)
            .map_err(|_| String::from("formatting failed"))?;
        let zone: String = sink
            .parts()
            .into_iter()
            .filter(|(kind, ..)| *kind == "timeZoneName")
            .map(|(_, text, _)| text)
            .collect();
        let mut out = Vec::with_capacity(parts.len() + 2);
        for (kind, text, source) in parts {
            if kind != "literal" || !text.contains(date_pattern::ZONE_MARK) {
                out.push((kind, text, source));
                continue;
            }
            for (i, piece) in text.split(date_pattern::ZONE_MARK).enumerate() {
                if i > 0 {
                    out.push(("timeZoneName", zone.clone(), source));
                }
                if !piece.is_empty() {
                    out.push(("literal", piece.to_string(), source));
                }
            }
        }
        Ok(out)
    }
}

/// The input in the Gregorian calendar.
fn gregorian(
    input: &Input,
) -> ZonedDateTime<Gregorian, icu::time::TimeZoneInfo<icu::time::zone::models::AtTime>> {
    ZonedDateTime {
        date: input.date.to_calendar(Gregorian),
        time: input.time,
        zone: input.zone,
    }
}

/// A formatter for the request and the pattern it writes.
fn formatter_for(
    data: &IntlData,
    request: &Request,
    prefs: DateTimeFormatterPreferences,
    length: Option<Length>,
) -> Result<
    (
        CompositeFieldSet,
        DateTimeFormatter<CompositeFieldSet>,
        String,
    ),
    String,
> {
    let field_set = field_set(request, length)?;
    let watch = Watch::new(data.provider(), Vec::new());
    let formatter = DateTimeFormatter::try_new_unstable(&watch, prefs, field_set).map_err(|e| {
        format!(
            "the data blob has no date and time data for {} in the {} calendar: {e}",
            request.data_locale, request.calendar
        )
    })?;
    let formatter = if watch.decimal() {
        formatter
    } else {
        with_decimal_formatter(data, prefs, field_set, formatter)?
    };
    // The pattern does not depend on the instant for these field sets.
    let sample = zoned_utc(Time::try_new(0, 0, 0, 0).map_err(|e| e.to_string())?);
    let pattern = formatter.format(&sample).pattern().to_string();
    Ok((field_set, formatter, pattern))
}

/// A text width as a UTS 35 field length: 3 abbreviated, 4 wide, 5 narrow.
fn text_width(option: &str) -> Option<usize> {
    match option {
        "short" => Some(3),
        "long" => Some(4),
        "narrow" => Some(5),
        _ => None,
    }
}

/// The text width of a pattern field; None for a numeric one.
fn text_width_of(symbol: char, count: usize) -> Option<usize> {
    match (symbol, count) {
        ('M' | 'L' | 'c' | 'e', 1 | 2) => None,
        (_, 1..=3) => Some(3),
        (_, 4) => Some(4),
        (_, 5) => Some(5),
        // 'EEEEEE', CLDR's short weekday, reads as abbreviated.
        _ => Some(3),
    }
}

/// Whether a pattern's month reads as a name: a text field, or a number
/// with a word after it, as ja and zh write every month ("M月").
fn month_reads_as_text(pattern: &str) -> Option<bool> {
    let (_, count, rest) = pattern_run(pattern, &['M', 'L'])?;
    if count > 2 {
        return Some(true);
    }
    Some(
        rest.chars()
            .find(|c| *c != '\'')
            .is_some_and(char::is_alphabetic),
    )
}

/// The first field of a UTS 35 pattern with one of these symbols, outside
/// quotes: its symbol, its length and the pattern after it.
fn pattern_run<'a>(pattern: &'a str, symbols: &[char]) -> Option<(char, usize, &'a str)> {
    let mut quoted = false;
    let mut chars = pattern.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        if c == '\'' {
            quoted = !quoted;
        }
        if quoted || !symbols.contains(&c) {
            continue;
        }
        let mut n = 1;
        while chars.peek().is_some_and(|(_, next)| *next == c) {
            chars.next();
            n += 1;
        }
        let rest = chars.peek().map_or("", |(at, _)| &pattern[*at..]);
        return Some((c, n, rest));
    }
    None
}

/// The names of a weekday, month or era in the width the pattern writes and
/// in the width asked, over the Gregorian calendar's (weekday names are the
/// same in every calendar).
fn renames(
    data: &IntlData,
    prefs: DateTimeFormatterPreferences,
    symbol: char,
    count: usize,
    asked: usize,
    key: &str,
) -> Vec<(String, String)> {
    let symbol = if key == "weekday" && symbol == 'e' {
        'E'
    } else {
        symbol
    };
    let parse = |n: usize| {
        std::iter::repeat_n(symbol, n)
            .collect::<String>()
            .parse::<DateTimePattern>()
            .ok()
    };
    let (Some(from), Some(to)) = (parse(count), parse(asked)) else {
        return Vec::new();
    };
    let samples: Vec<Date<Gregorian>> = match key {
        // 2026-01-05 is a Monday.
        "weekday" => (5..12)
            .filter_map(|d| Date::try_new_gregorian(2026, 1, d).ok())
            .collect(),
        "month" => (1..=12)
            .filter_map(|m| Date::try_new_gregorian(2026, m, 15).ok())
            .collect(),
        _ => [2026, -99]
            .into_iter()
            .filter_map(|y| Date::try_new_gregorian(y, 6, 15).ok())
            .collect(),
    };
    let provider = data.provider();
    // One width per name kind fits in a names object: one object per width.
    let names = |pattern: &DateTimePattern| -> Option<Vec<String>> {
        let mut names =
            FixedCalendarDateTimeNames::<Gregorian, DateFieldSet>::new_without_number_formatting(
                prefs,
            );
        let formatter = names.load_for_pattern(&provider, pattern).ok()?;
        samples
            .iter()
            .map(|date| {
                formatter
                    .format(date)
                    .try_write_to_string()
                    .ok()
                    .map(|s| s.into_owned())
            })
            .collect()
    };
    let (Some(from), Some(to)) = (names(&from), names(&to)) else {
        return Vec::new();
    };
    from.into_iter()
        .zip(to)
        .filter(|(from, to)| from != to)
        .collect()
}

/// The formatter with a decimal formatter, which ICU4X 2.4 leaves out for
/// some patterns whose numbers need it (pt `{year, month: 'long'}`, where
/// one variant's year is quoted text): their numbers then fail as missing
/// names do.
fn with_decimal_formatter(
    data: &IntlData,
    prefs: DateTimeFormatterPreferences,
    field_set: CompositeFieldSet,
    formatter: DateTimeFormatter<CompositeFieldSet>,
) -> Result<DateTimeFormatter<CompositeFieldSet>, String> {
    let provider = data.provider();
    let mut names = DateTimeNames::from_formatter(prefs, formatter);
    // A blob without decimal data leaves the names as they were.
    let _ = names.as_mut().load_decimal_formatter(&provider);
    names
        .try_into_formatter_unstable(&provider, field_set)
        .map_err(|(e, _)| format!("the data blob cannot rebuild a date formatter: {e}"))
}

/// Whether a UTS 35 pattern has one of these field symbols outside quotes.
fn has_symbol(pattern: &str, symbols: &[char]) -> bool {
    let mut quoted = false;
    pattern.chars().any(|c| {
        if c == '\'' {
            quoted = !quoted;
        }
        !quoted && symbols.contains(&c)
    })
}

/// The ECMA-402 component values of a UTS 35 pattern's fields.
fn pattern_fields(pattern: &str) -> Vec<(&'static str, String)> {
    let mut fields = Vec::new();
    let mut chars = pattern.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            quoted = !quoted;
            continue;
        }
        if quoted || !c.is_ascii_alphabetic() {
            continue;
        }
        let mut n = 1;
        while chars.peek() == Some(&c) {
            chars.next();
            n += 1;
        }
        let text = |n: usize| match n {
            4 => "long",
            5 | 6 => "narrow",
            _ => "short",
        };
        let digits = |n: usize| if n == 2 { "2-digit" } else { "numeric" };
        let (key, value): (&'static str, String) = match c {
            'G' => ("era", text(n).into()),
            'y' | 'Y' | 'u' | 'r' | 'U' => ("year", digits(n).into()),
            'M' | 'L' => (
                "month",
                match n {
                    1 => "numeric",
                    2 => "2-digit",
                    3 => "short",
                    4 => "long",
                    _ => "narrow",
                }
                .into(),
            ),
            'd' => ("day", digits(n).into()),
            'E' => ("weekday", text(n).into()),
            'c' | 'e' if n >= 3 => ("weekday", text(n).into()),
            'B' => ("dayPeriod", text(n).into()),
            'h' | 'H' | 'K' | 'k' => ("hour", digits(n).into()),
            'm' => ("minute", digits(n).into()),
            's' => ("second", digits(n).into()),
            'S' => ("fractionalSecondDigits", n.min(3).to_string()),
            'z' => ("timeZoneName", if n >= 4 { "long" } else { "short" }.into()),
            'O' | 'Z' | 'x' | 'X' => (
                "timeZoneName",
                if n >= 4 { "longOffset" } else { "shortOffset" }.into(),
            ),
            'v' | 'V' => (
                "timeZoneName",
                if n >= 4 {
                    "longGeneric"
                } else {
                    "shortGeneric"
                }
                .into(),
            ),
            _ => continue,
        };
        if !fields.iter().any(|(k, _)| *k == key) {
            fields.push((key, value));
        }
    }
    fields
}

/// A time zone as the bootstrap resolved it: an IANA name, or an offset
/// `±HH:MM`.
pub(crate) fn zone_offset_seconds(zone: &str, epoch_ms: i64) -> Result<i32, String> {
    if let Some(minutes) = offset_minutes(zone) {
        return Ok(minutes * 60);
    }
    rong_intl_tz::offset_seconds(zone, epoch_ms).map_err(|e| e.to_string())
}

fn offset_minutes(zone: &str) -> Option<i32> {
    let bytes = zone.as_bytes();
    if bytes.len() != 6 || bytes[3] != b':' {
        return None;
    }
    let sign = match bytes[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours: i32 = zone.get(1..3)?.parse().ok()?;
    let minutes: i32 = zone.get(4..6)?.parse().ok()?;
    Some(sign * (hours * 60 + minutes))
}

/// A part: ECMA-402's [[Type]], [[Value]] and, for ranges, [[Source]].
pub(crate) type Part = (&'static str, String, &'static str);

/// The ICU4X input for one instant.
type Input = ZonedDateTime<Iso, icu::time::TimeZoneInfo<icu::time::zone::models::AtTime>>;

/// ToLocalTime: the ICU4X input for a time value and its offset in seconds.
fn local_time(data: &IntlData, zone: &str, epoch_ms: f64) -> Result<(Input, i32), String> {
    let ms = epoch_ms as i64;
    let offset = zone_offset_seconds(zone, ms)?;
    let local = ms + i64::from(offset) * 1000;
    let day = local.div_euclid(86_400_000);
    let in_day = local.rem_euclid(86_400_000);
    let date = Date::from_rata_die(RataDie::new(EPOCH_RATA_DIE + day), Iso);
    let time = Time::try_new(
        (in_day / 3_600_000) as u8,
        (in_day / 60_000 % 60) as u8,
        (in_day / 1000 % 60) as u8,
        (in_day % 1000) as u32 * 1_000_000,
    )
    .map_err(|e| e.to_string())?;
    let id = if offset_minutes(zone).is_some() {
        TimeZone::UNKNOWN
    } else {
        zone_id(data, zone)
    };
    let zone_info = id
        .with_offset(UtcOffset::try_from_seconds(offset).ok())
        .at_date_time(DateTime { date, time });
    Ok((
        ZonedDateTime {
            date,
            time,
            zone: zone_info,
        },
        offset,
    ))
}

/// What ICU4X cannot write itself: h24's hour 24, the flexible day period,
/// and parts without the hour it implied. Each part takes its own side's
/// local time.
fn adjust(format: &Fixups, parts: Vec<Part>, start: Time, end: Time) -> Vec<Part> {
    let time_of = |source: &str| if source == "endRange" { end } else { start };
    let mut out: Vec<Part> = Vec::with_capacity(parts.len());
    // Whether a dropped field lies between the last kept part and the next.
    let mut dropped = false;
    for (kind, mut text, source) in parts {
        let time = time_of(source);
        match kind {
            "hour" if format.strip_hour => {
                dropped = true;
                continue;
            }
            "second" if format.strip_second => {
                dropped = true;
                continue;
            }
            "dayPeriod" if format.strip_hour && format.day_period.is_none() => {
                dropped = true;
                continue;
            }
            "hour" if format.hour_24 && time.hour.number() == 0 => text = twenty_four(&text),
            "dayPeriod" => {
                if let Some(name) = format.day_period.as_ref().and_then(|d| d.name(time)) {
                    text = name.to_string();
                }
            }
            _ => {}
        }
        if Some(kind) == format.numeric_alone {
            let mut chars = text.chars();
            if let (Some(first), Some(_), None) = (chars.next(), chars.next(), chars.next())
                && first == format.zero
            {
                text = text[first.len_utf8()..].to_string();
            }
        }
        if format.two_digit.contains(&kind) {
            text = two_digits(&text, format.zero);
        }
        if let Some((.., to)) = format
            .names
            .iter()
            .find(|(k, from, _)| *k == kind && *from == text)
        {
            text = to.clone();
        }
        if kind == "literal" && dropped {
            match out.last_mut() {
                // Nothing before it: the separator went with the field.
                None => {
                    dropped = false;
                    continue;
                }
                // Two separators meet where a field was: keep the wider.
                Some((last_kind, last_text, _)) if *last_kind == "literal" => {
                    if text.chars().count() > last_text.chars().count() {
                        *last_text = text;
                    }
                    dropped = false;
                    continue;
                }
                _ => {}
            }
        }
        if kind != "literal" {
            dropped = false;
        }
        out.push((kind, text, source));
    }
    // A separator left at the end went with a dropped field.
    if dropped && out.last().is_some_and(|(k, ..)| *k == "literal") {
        out.pop();
    }
    out
}

/// FormatDateTimePattern for a time value already through TimeClip.
pub(crate) fn format_to_parts(
    data: &IntlData,
    format: &Format,
    zone: &str,
    epoch_ms: f64,
) -> Result<Vec<Part>, String> {
    let (input, _) = local_time(data, zone, epoch_ms)?;
    if let Some(picked) = &format.picked {
        return picked.parts(&input, &format.formatter);
    }
    let mut sink = Collector::default();
    let formatted = format.formatter.format(&input);
    formatted
        .write_to_parts(&mut sink)
        .map_err(|_| String::from("formatting failed"))?;
    // A field ICU4X could not write (names or digits it did not load): an
    // error, not a month code in the text.
    if sink.has_error() {
        return Err(format!(
            "the data blob cannot write every field of {:?}",
            formatted.pattern().to_string()
        ));
    }
    Ok(adjust(&format.fixups, sink.parts(), input.time, input.time))
}

/// PartitionDateTimeRangePattern for time values already through TimeClip.
pub(crate) fn format_range_to_parts(
    data: &IntlData,
    format: &Format,
    zone: &str,
    x: f64,
    y: f64,
) -> Result<Vec<Part>, String> {
    let range = {
        let mut slot = format.range.borrow_mut();
        match slot.as_ref() {
            Some(range) => range.clone(),
            None => {
                let built = Rc::new(build_range(data, format)?);
                *slot = Some(built.clone());
                built
            }
        }
    };
    let (start, start_offset) = local_time(data, zone, x)?;
    let (mut end, end_offset) = local_time(data, zone, y)?;
    // Two dates the format writes alike are one date, as the format writes it.
    if let Some(picked) = &format.picked {
        let left = picked.parts(&start, &format.formatter)?;
        if left == picked.parts(&end, &format.formatter)? {
            return Ok(left.into_iter().map(|(k, v, _)| (k, v, "shared")).collect());
        }
    }
    // ICU4X compares the zone with its name timestamp, so two instants in
    // one zone never share a range pattern; at the same offset the names are
    // the same.
    if start_offset == end_offset {
        end.zone = start.zone;
    }
    if range.usable {
        let mut sink = Collector::default();
        range
            .formatter
            .format(&start, &end)
            .write_to_parts(&mut sink)
            .map_err(|_| String::from("formatting failed"))?;
        // A field ICU4X could not write; the checks in `build_range` leave
        // none, and two whole dates are better than a broken one.
        if !sink.has_error() {
            let parts = adjust(&format.fixups, sink.parts(), start.time, end.time);
            return Ok(shared_sources(parts));
        }
    }
    joined_range(format, range.glue.as_ref(), &start, &end)
}

/// The range formatter, built through `Watch` with the names the date
/// formatter's patterns load, over sample years in each of ICU4X's year
/// variants (recent, centuries away, first millennium, BCE).
fn build_range(data: &IntlData, format: &Format) -> Result<Range, String> {
    let patterns: Vec<String> = [2026, 1500, 500, -500, 9000]
        .into_iter()
        .filter_map(sample)
        .map(|input| format.formatter.format(&input).pattern().to_string())
        .collect();
    let loaded = date_range::names_of(patterns.iter().map(String::as_str));
    let watch = Watch::new(data.provider(), loaded);
    let formatter = DateRangeFormatter::try_new_unstable(&watch, format.prefs, format.field_set)
        .map_err(|e| format!("the data blob has no date range patterns: {e}"))?;
    if watch.emptied() > 0 {
        log::debug!(
            "rong_intl: {} range pattern entries need names the date patterns do not load",
            watch.emptied()
        );
    }
    let locale = DatetimePatternsRangeGlueV1::INFO.make_locale(format.prefs.locale_preferences);
    let glue = DataProvider::<DatetimePatternsRangeGlueV1>::load(
        &data.provider(),
        DataRequest {
            id: DataIdentifierBorrowed::for_locale(&locale),
            ..Default::default()
        },
    )
    .ok()
    .map(|response| response.payload);
    Ok(Range {
        formatter,
        usable: watch.decimal() || !needs_digits(&patterns),
        glue,
    })
}

/// Whether any of the patterns writes a number.
fn needs_digits(patterns: &[String]) -> bool {
    patterns.iter().any(|pattern| {
        date_range::pattern_runs(pattern)
            .iter()
            .any(|&(symbol, length)| match symbol {
                'M' | 'L' | 'e' | 'c' => length <= 2,
                _ => "yuUdDFghHkKmsSA".contains(symbol),
            })
    })
}

/// An instant in `year` (ISO) at noon, at UTC.
fn sample(year: i32) -> Option<Input> {
    let date = Date::try_new_iso(year, 1, 15).ok()?;
    let time = Time::try_new(12, 0, 0, 0).ok()?;
    Some(ZonedDateTime {
        date,
        time,
        zone: TimeZone::UNKNOWN
            .with_offset(Some(UtcOffset::zero()))
            .at_date_time(DateTime { date, time }),
    })
}

/// Each date formatted on its own, joined with the locale's range glue
/// (`{0} – {1}`); one date when both read the same.
fn joined_range(
    format: &Format,
    glue: Option<&DataPayload<DatetimePatternsRangeGlueV1>>,
    start: &Input,
    end: &Input,
) -> Result<Vec<Part>, String> {
    let side = |input: &Input| -> Result<Vec<Part>, String> {
        let mut sink = Collector::default();
        format
            .formatter
            .format(input)
            .write_to_parts(&mut sink)
            .map_err(|_| String::from("formatting failed"))?;
        Ok(adjust(&format.fixups, sink.parts(), input.time, input.time))
    };
    let left = side(start)?;
    let right = side(end)?;
    if left
        .iter()
        .map(|(k, v, _)| (*k, v.as_str()))
        .eq(right.iter().map(|(k, v, _)| (*k, v.as_str())))
    {
        return Ok(left.into_iter().map(|(k, v, _)| (k, v, "shared")).collect());
    }
    let items: Vec<GenericPatternItem> = match glue {
        Some(glue) => glue.get().pattern.items.iter().collect(),
        None => [
            GenericPatternItem::Placeholder(0),
            GenericPatternItem::Literal(' '),
            GenericPatternItem::Literal('\u{2013}'),
            GenericPatternItem::Literal(' '),
            GenericPatternItem::Placeholder(1),
        ]
        .into(),
    };
    let mut parts: Vec<Part> = Vec::new();
    let (mut left, mut right) = (Some(left), Some(right));
    for item in items {
        match item {
            GenericPatternItem::Literal(c) => match parts.last_mut() {
                Some(("literal", text, "shared")) => text.push(c),
                _ => parts.push(("literal", c.to_string(), "shared")),
            },
            GenericPatternItem::Placeholder(0) => parts.extend(
                left.take()
                    .into_iter()
                    .flatten()
                    .map(|(k, v, _)| (k, v, "startRange")),
            ),
            GenericPatternItem::Placeholder(_) => parts.extend(
                right
                    .take()
                    .into_iter()
                    .flatten()
                    .map(|(k, v, _)| (k, v, "endRange")),
            ),
        }
    }
    Ok(parts)
}

/// ICU4X's range spans take in the fields written once and the separator;
/// ECMA-402 marks them shared. A field is a side's own when the other side
/// writes the same field; a literal is a side's own between two of that
/// side's own fields.
fn shared_sources(mut parts: Vec<Part>) -> Vec<Part> {
    let written =
        |kind: &str, source: &str| parts.iter().any(|(k, _, s)| *k == kind && *s == source);
    let own: Vec<Option<&'static str>> = parts
        .iter()
        .map(|(kind, _, source)| match *source {
            _ if *kind == "literal" => None,
            "startRange" if written(kind, "endRange") => Some("startRange"),
            "endRange" if written(kind, "startRange") => Some("endRange"),
            _ => None,
        })
        .collect();
    let field: Vec<bool> = parts.iter().map(|(kind, ..)| *kind != "literal").collect();
    let len = parts.len();
    for (i, part) in parts.iter_mut().enumerate() {
        part.2 = if field[i] {
            own[i].unwrap_or("shared")
        } else {
            let before = (0..i).rev().find(|&j| field[j]).and_then(|j| own[j]);
            let after = (i + 1..len).find(|&j| field[j]).and_then(|j| own[j]);
            match (before, after) {
                (Some(a), Some(b)) if a == b => a,
                _ => "shared",
            }
        };
    }
    parts
}

/// A number in the numbering system's digits as exactly two: padded, or
/// its last two (a 2-digit year). Anything else, such as a signed year, is
/// left as it is.
fn two_digits(text: &str, zero: char) -> String {
    let digit = |c: char| (u32::from(c).wrapping_sub(u32::from(zero))) < 10;
    if !text.chars().all(digit) {
        return text.to_string();
    }
    let digits: Vec<char> = text.chars().collect();
    match digits.len() {
        1 => [zero, digits[0]].iter().collect(),
        n => digits[n.saturating_sub(2)..].iter().collect(),
    }
}

/// "0" or "00" as 24 in the same digits.
fn twenty_four(zero: &str) -> String {
    let Some(z) = zero.chars().last() else {
        return String::from("24");
    };
    let shift = |d: u32| char::from_u32(u32::from(z) + d).unwrap_or('?');
    [shift(2), shift(4)].iter().collect()
}

/// The BCP 47 zone ICU4X names an IANA zone by; unknown if the blob lacks
/// the zone identifiers (names then fall back to offsets).
fn zone_id(data: &IntlData, zone: &str) -> TimeZone {
    IanaParser::try_new_unstable(&data.provider())
        .map(|parser| parser.as_borrowed().parse(zone))
        .unwrap_or(TimeZone::UNKNOWN)
}

/// GetAvailableNamedTimeZoneIdentifier's [[PrimaryIdentifier]] for a zone
/// the system database holds: IANA's canonical name for a link, "UTC" for
/// UTC's aliases.
pub(crate) fn primary_zone(data: &IntlData, name: &str) -> Result<String, String> {
    let spelled = rong_intl_tz::canonical_zone(name).map_err(|e| e.to_string())?;
    let canonical = IanaParserExtended::<IanaParser>::try_new_unstable(&data.provider())
        .ok()
        .map(|parser| parser.as_borrowed().parse(&spelled).canonical.to_string())
        .filter(|c| c != "Etc/Unknown")
        .unwrap_or(spelled);
    const UTC: &[&str] = &[
        "Etc/UTC",
        "Etc/GMT",
        "GMT",
        "Etc/UCT",
        "UCT",
        "Etc/Universal",
        "Universal",
        "Etc/Zulu",
        "Zulu",
        "Etc/GMT0",
        "Etc/GMT+0",
        "Etc/GMT-0",
        "GMT0",
        "GMT+0",
        "GMT-0",
        "Etc/Greenwich",
        "Greenwich",
        "UTC",
    ];
    if UTC.iter().any(|u| u.eq_ignore_ascii_case(&canonical)) {
        return Ok(String::from("UTC"));
    }
    Ok(canonical)
}

/// Collects written text with the parts around each run.
#[derive(Default)]
struct Collector {
    text: String,
    /// (start, end, part, depth), innermost first.
    spans: Vec<(usize, usize, writeable::Part, usize)>,
    depth: usize,
}

impl fmt::Write for Collector {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.text.push_str(s);
        Ok(())
    }
}

impl PartsWrite for Collector {
    type SubPartsWrite = Self;
    fn with_part(
        &mut self,
        part: writeable::Part,
        mut f: impl FnMut(&mut Self::SubPartsWrite) -> fmt::Result,
    ) -> fmt::Result {
        let start = self.text.len();
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        self.spans.push((start, self.text.len(), part, self.depth));
        result
    }
}

impl Collector {
    /// Whether ICU4X marked a field it could not write.
    fn has_error(&self) -> bool {
        self.spans
            .iter()
            .any(|(.., part, _)| *part == writeable::Part::ERROR)
    }

    /// ECMA-402 parts: each run takes its outermost date-time field part
    /// (a second with a fraction splits at the decimal separator) and the
    /// range side it falls in.
    fn parts(&self) -> Vec<Part> {
        use icu::datetime::parts as dt;
        let classify = |at: usize| -> (&'static str, &'static str) {
            let mut field: Option<(writeable::Part, usize)> = None;
            let mut inner: Option<(writeable::Part, usize)> = None;
            let mut source = "shared";
            for (s, e, part, depth) in &self.spans {
                if !(*s <= at && at < *e) {
                    continue;
                }
                if *part == dt::RANGE_START {
                    source = "startRange";
                } else if *part == dt::RANGE_END {
                    source = "endRange";
                } else if part.category == "datetime" {
                    if field.is_none_or(|(_, d)| *depth < d) {
                        field = Some((*part, *depth));
                    }
                } else if inner.is_none_or(|(_, d)| *depth > d) {
                    inner = Some((*part, *depth));
                }
            }
            let kind = match field.map(|(p, _)| p) {
                Some(p) if p == dt::ERA => "era",
                Some(p) if p == dt::YEAR || p == dt::EXTENDED_YEAR => "year",
                Some(p) if p == dt::RELATED_YEAR => "relatedYear",
                Some(p) if p == dt::YEAR_NAME => "yearName",
                Some(p) if p == dt::MONTH => "month",
                Some(p) if p == dt::DAY => "day",
                Some(p) if p == dt::WEEKDAY => "weekday",
                Some(p) if p == dt::DAY_PERIOD => "dayPeriod",
                Some(p) if p == dt::HOUR => "hour",
                Some(p) if p == dt::MINUTE => "minute",
                Some(p) if p == dt::SECOND => match inner.map(|(p, _)| p) {
                    Some(p) if p == icu::decimal::parts::DECIMAL => "literal",
                    Some(p) if p == icu::decimal::parts::FRACTION => "fractionalSecond",
                    _ => "second",
                },
                Some(p) if p == dt::TIME_ZONE_NAME => "timeZoneName",
                _ => "literal",
            };
            (kind, source)
        };
        let mut parts: Vec<Part> = Vec::new();
        for (at, c) in self.text.char_indices() {
            let (kind, source) = classify(at);
            // CLDR's narrow no-break and thin spaces read as plain spaces,
            // as JavaScriptCore and V8 write them for web compatibility.
            let c = if c == '\u{202f}' || c == '\u{2009}' {
                ' '
            } else {
                c
            };
            match parts.last_mut() {
                Some((k, text, s)) if *k == kind && *s == source => text.push(c),
                _ => parts.push((kind, c.to_string(), source)),
            }
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_fields_read_ecma_402_values() {
        let fields = pattern_fields("EEEE, MMMM d, y 'at' h:mm:ss a zzzz");
        let get = |k| {
            fields
                .iter()
                .find(|(f, _)| *f == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("weekday"), Some("long"));
        assert_eq!(get("month"), Some("long"));
        assert_eq!(get("day"), Some("numeric"));
        assert_eq!(get("year"), Some("numeric"));
        assert_eq!(get("minute"), Some("2-digit"));
        assert_eq!(get("timeZoneName"), Some("long"));
        assert_eq!(get("hour"), Some("numeric"));
        assert_eq!(get("dayPeriod"), None);
    }

    #[test]
    fn offsets_parse_only_the_resolved_form() {
        assert_eq!(offset_minutes("+05:30"), Some(330));
        assert_eq!(offset_minutes("-00:45"), Some(-45));
        assert_eq!(offset_minutes("+0530"), None);
        assert_eq!(offset_minutes("Europe/Paris"), None);
    }

    fn test_data() -> IntlData {
        static BLOB: &[u8] = include_bytes!("../tests/data/intl-test.postcard");
        IntlData::try_from_static_blob(BLOB).expect("test blob")
    }

    fn at(hour: u8, minute: u8) -> Time {
        Time::try_new(hour, minute, 0, 0).expect("time")
    }

    #[test]
    fn flexible_day_periods_follow_the_language_rules() {
        let data = test_data();
        let en = DayPeriods::for_locale(&data, "en-GB", 3).expect("en names");
        assert_eq!(en.name(at(13, 30)), Some("in the afternoon"));
        assert_eq!(en.name(at(12, 0)), Some("noon"));
        assert_eq!(en.name(at(0, 0)), Some("in the morning"));
        assert_eq!(en.name(at(0, 1)), Some("in the morning"));
        assert_eq!(en.name(at(22, 0)), Some("at night"));
        // ja's night2 runs past midnight, from 23:00 to 04:00.
        let ja = DayPeriods::for_locale(&data, "ja", 3).expect("ja names");
        assert_eq!(ja.name(at(2, 0)), ja.name(at(23, 30)));
        assert_ne!(ja.name(at(2, 0)), ja.name(at(20, 0)));
        // zh-Hant names over zh's rules, not the root's am/pm.
        let zh = DayPeriods::for_locale(&data, "zh-TW", 3).expect("zh-TW names");
        assert_eq!(zh.name(at(20, 0)), Some("晚上"));
        assert_eq!(zh.name(at(6, 0)), Some("清晨"));
    }

    #[test]
    fn hour_cycles_come_from_the_likely_region() {
        let data = test_data();
        assert_eq!(hour_cycles(&data, "en"), ["h12", "h12", "h23"]);
        assert_eq!(hour_cycles(&data, "de"), ["h23", "h12", "h23"]);
        assert_eq!(hour_cycles(&data, "ja"), ["h23", "h11", "h23"]);
    }

    #[test]
    fn a_dropped_hour_takes_its_separator() {
        let fixups = Fixups {
            hour_24: false,
            strip_hour: true,
            strip_second: false,
            numeric_alone: None,
            zero: '0',
            day_period: None,
            two_digit: Vec::new(),
            names: Vec::new(),
        };
        let parts: Vec<Part> = vec![
            ("hour", "1".into(), "shared"),
            ("literal", ":".into(), "shared"),
            ("minute", "04".into(), "shared"),
            ("literal", ":".into(), "shared"),
            ("second", "05".into(), "shared"),
            ("literal", " ".into(), "shared"),
            ("dayPeriod", "PM".into(), "shared"),
        ];
        let kept = adjust(&fixups, parts, at(13, 4), at(13, 4));
        let text: String = kept.iter().map(|(_, t, _)| t.as_str()).collect();
        assert_eq!(text, "04:05");
    }

    #[test]
    fn hour_24_keeps_the_digits() {
        assert_eq!(twenty_four("0"), "24");
        assert_eq!(twenty_four("00"), "24");
        assert_eq!(twenty_four("٠"), "٢٤");
    }

    #[test]
    fn two_digits_pad_or_keep_the_last_two() {
        assert_eq!(two_digits("5", '0'), "05");
        assert_eq!(two_digits("12", '0'), "12");
        assert_eq!(two_digits("2026", '0'), "26");
        assert_eq!(two_digits("٣", '٠'), "٠٣");
        assert_eq!(two_digits("۱۴۰۴", '۰'), "۰۴");
        // A signed year, or digits of another system, are left alone.
        assert_eq!(two_digits("-500", '0'), "-500");
        assert_eq!(two_digits("2026", '٠'), "2026");
    }

    #[test]
    fn a_month_reads_as_text_when_spelled_or_suffixed() {
        assert_eq!(month_reads_as_text("EEE, M/d/y"), Some(false));
        assert_eq!(month_reads_as_text("y/MM/dd"), Some(false));
        assert_eq!(month_reads_as_text("y. M. d."), Some(false));
        assert_eq!(month_reads_as_text("EEE, MMM d, y"), Some(true));
        assert_eq!(month_reads_as_text("y年M月d日"), Some(true));
        assert_eq!(month_reads_as_text("'Mo' d"), None);
    }
}
