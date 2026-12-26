//! The server's local timezone, for `afn:system-timezone` and `afn:nowtz`.
//!
//! `chrono::Local` finds the same offsets, but it keeps each thread's zone in 168 bytes of
//! thread-local storage. The language bindings are loaded with `dlopen` and have little of
//! that storage to spend, so this module reads the zone itself and keeps the current offset
//! in one process-wide atomic.
//!
//! Zones are read from files of their own, as Linux, macOS and the BSDs install them. The
//! single `tzdata` file in which Android and OpenHarmony pack every zone is not supported.
//! On those systems zone names and the system's zone read as UTC, and only POSIX rules and
//! absolute paths to zone files give another offset.

use chrono::{DateTime, Datelike, NaiveDate};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The directories searched for the system's time zone database.
const ZONE_DIRECTORIES: [&str; 4] = [
    "/usr/share/zoneinfo",
    "/share/zoneinfo",
    "/etc/zoneinfo",
    "/usr/share/lib/zoneinfo",
];
/// The bytes read from a zone file. The files of the database take a few kilobytes.
const MAX_ZONE_BYTES: u64 = 1 << 20;
const HOUR: i32 = 3600;
const DAY: i32 = 24 * HOUR;

/// The local system timezone's offset from UTC, in seconds (UTC where it is unknown).
///
/// `TZ` names the zone and `/etc/localtime` holds it when `TZ` is unset. An empty `TZ` is
/// UTC. A `TZ` that is neither a zone nor a complete POSIX rule, such as a daylight saving
/// rule without its transition dates, falls back to the system's zone, and to UTC when that
/// does not load. An offset of a day or more, which a valid `TZ` can imply, also reads as UTC.
pub fn local_offset() -> i64 {
    /// The low bits of [`CURRENT`], which hold the offset plus a day.
    const OFFSET_BITS: u32 = 18;
    const OFFSET_MASK: u64 = (1 << OFFSET_BITS) - 1;
    /// The last second an offset was read for, and that offset. An offset changes only
    /// between seconds, so it holds for all of its second. The initial value has offset bits
    /// that no offset has.
    static CURRENT: AtomicU64 = AtomicU64::new(u64::MAX);

    let now = chrono::Utc::now().timestamp();
    let second = now.cast_unsigned() << OFFSET_BITS;
    let current = CURRENT.load(Ordering::Relaxed);
    if current != u64::MAX && current & !OFFSET_MASK == second {
        return (current & OFFSET_MASK).cast_signed() - i64::from(DAY);
    }
    let offset = i64::from(offset_at(std::env::var("TZ").ok().as_deref(), now));
    let biased = (offset + i64::from(DAY)).cast_unsigned();
    CURRENT.store(second | biased, Ordering::Relaxed);
    offset
}

/// The offset at the Unix time `now` under this value of `TZ`.
fn offset_at(tz: Option<&str>, now: i64) -> i32 {
    environment_offset(tz.unwrap_or("localtime"), now)
        .or_else(|| {
            let name = iana_time_zone::get_timezone().ok()?;
            tzif_offset(&read_zone(open_zone(&name)?)?, now)
        })
        .filter(|offset| (1 - DAY..DAY).contains(offset))
        .unwrap_or(0)
}

fn environment_offset(tz: &str, now: i64) -> Option<i32> {
    if tz.is_empty() {
        return Some(0);
    }
    if tz == "localtime" {
        let file = std::fs::File::open("/etc/localtime").ok()?;
        return tzif_offset(&read_zone(file)?, now);
    }
    // A leading colon rules out a POSIX rule.
    if let Some(name) = tz.strip_prefix(':') {
        return tzif_offset(&read_zone(open_zone(name)?)?, now);
    }
    match open_zone(tz) {
        Some(file) => tzif_offset(&read_zone(file)?, now),
        None => rule_offset(
            tz.trim_matches(|c: char| c.is_ascii_whitespace()),
            false,
            now,
        ),
    }
}

/// The file of a zone of the database, or the file at an absolute path.
fn open_zone(name: &str) -> Option<std::fs::File> {
    ZONE_DIRECTORIES
        .iter()
        // `join` returns an absolute `name` unchanged
        .find_map(|dir| std::fs::File::open(Path::new(dir).join(name)).ok())
}

fn read_zone(file: std::fs::File) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    file.take(MAX_ZONE_BYTES).read_to_end(&mut data).ok()?;
    Some(data)
}

/// The first `n` bytes of `rest`, which moves past them.
fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(n)?;
    *rest = tail;
    Some(head)
}

/// A signed big-endian integer of up to eight bytes.
fn signed_be(bytes: &[u8]) -> i64 {
    let negative = bytes.first().is_some_and(|b| b & 0x80 != 0);
    bytes.iter().fold(if negative { -1 } else { 0 }, |n, &b| {
        (n << 8) | i64::from(b)
    })
}

/// One of the data blocks of a TZif file (RFC 9636), whose times have `time_size` bytes.
struct Block<'a> {
    version: u8,
    time_size: usize,
    /// The times of the transitions, ascending.
    times: &'a [u8],
    /// The local time type that each transition starts.
    starts: &'a [u8],
    /// The local time types, of six bytes each.
    types: &'a [u8],
    /// The names of the local time types, each ending in a zero byte.
    names: &'a [u8],
    /// The leap seconds, each a time and a four-byte total correction.
    leaps: &'a [u8],
    /// Whether each type's transitions were given in standard time, or none.
    standard_indicators: &'a [u8],
    /// Whether each type's transitions were given in UT, or none.
    ut_indicators: &'a [u8],
}

impl<'a> Block<'a> {
    fn read(rest: &mut &'a [u8], time_size: usize) -> Option<Block<'a>> {
        if take(rest, 4)? != b"TZif" {
            return None;
        }
        let version = take(rest, 1)?[0];
        take(rest, 15)?;
        let mut count = || usize::try_from(signed_be(take(rest, 4)?)).ok();
        let (ut_indicators, standard_indicators) = (count()?, count()?);
        let (leaps, times, types, names) = (count()?, count()?, count()?, count()?);
        let indicators_fit = |n: usize| n == 0 || n == types;
        if types == 0
            || names == 0
            || !indicators_fit(ut_indicators)
            || !indicators_fit(standard_indicators)
        {
            return None;
        }
        // The fields are in the order of the file.
        Some(Block {
            version,
            time_size,
            times: take(rest, times.checked_mul(time_size)?)?,
            starts: take(rest, times)?,
            types: take(rest, types.checked_mul(6)?)?,
            names: take(rest, names)?,
            leaps: take(rest, leaps.checked_mul(time_size + 4)?)?,
            standard_indicators: take(rest, standard_indicators)?,
            ut_indicators: take(rest, ut_indicators)?,
        })
    }

    /// The local time types, or `None` when one is malformed.
    fn local_types(&self) -> Option<Vec<LocalType<'a>>> {
        let names = self.names;
        let indicator = |indicators: &[u8], i: usize| indicators.get(i).copied().unwrap_or(0);
        self.types
            .as_chunks::<6>()
            .0
            .iter()
            .enumerate()
            .map(|(i, record)| {
                let (offset, rest) = record.split_at(4);
                let offset = i32::try_from(signed_be(offset)).ok()?;
                let daylight = match rest[0] {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let name = names.get(usize::from(rest[1])..)?;
                let name = &name[..name.iter().position(|&b| b == 0)?];
                // A transition given in UT is also given in standard time.
                let indicators = (
                    indicator(self.standard_indicators, i),
                    indicator(self.ut_indicators, i),
                );
                let valid = offset != i32::MIN
                    && (name.is_empty() || is_zone_name(name))
                    && matches!(indicators, (0, 0) | (1, 0) | (1, 1));
                valid.then_some(LocalType {
                    offset,
                    daylight,
                    name,
                })
            })
            .collect()
    }

    /// The times of the leap seconds and their total corrections, or `None` when they are
    /// not one second each and at least 28 days apart.
    fn leap_seconds(&self) -> Option<Vec<(i64, i64)>> {
        const MIN_INTERVAL: i64 = 28 * DAY as i64 - 1;
        let leaps: Vec<(i64, i64)> = self
            .leaps
            .chunks_exact(self.time_size + 4)
            .map(|leap| {
                let (time, correction) = leap.split_at(self.time_size);
                (signed_be(time), signed_be(correction))
            })
            .collect();
        let first = leaps
            .first()
            .is_none_or(|&(time, correction)| time >= 0 && correction.abs() == 1);
        let apart = leaps.windows(2).all(|pair| {
            pair[1].0.saturating_sub(pair[0].0) >= MIN_INTERVAL
                && (pair[1].1 - pair[0].1).abs() == 1
        });
        (first && apart).then_some(leaps)
    }
}

/// Standard or daylight saving time in one zone.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LocalType<'a> {
    offset: i32,
    daylight: bool,
    /// Empty when a zone file gives none.
    name: &'a [u8],
}

/// The offset at `now` in the zone that a TZif file describes. The whole file is checked
/// first, so a malformed one gives `None` at every time.
fn tzif_offset(data: &[u8], now: i64) -> Option<i32> {
    let mut rest = data;
    // Version 1 has only a block of 32-bit times. Versions 2 and 3 repeat it with 64-bit
    // times and end in a rule for the time after the last transition.
    let mut block = Block::read(&mut rest, 4)?;
    let mut rule = None;
    match block.version {
        0 if rest.is_empty() => {}
        version @ (b'2' | b'3') => {
            block = Block::read(&mut rest, 8)?;
            if block.version != version {
                return None;
            }
            let footer = rest.strip_prefix(b"\n")?.strip_suffix(b"\n")?;
            if !footer.is_empty() {
                let footer = std::str::from_utf8(footer).ok()?;
                rule = Some(Rule::parse(footer, version == b'3')?);
            }
        }
        _ => return None,
    }

    let types = block.local_types()?;
    let leaps = block.leap_seconds()?;
    let times: Vec<i64> = block
        .times
        .chunks_exact(block.time_size)
        .map(signed_be)
        .collect();
    let starts = block.starts;
    if !times.is_sorted_by(|a, b| a < b) || starts.iter().any(|&t| usize::from(t) >= types.len()) {
        return None;
    }
    if let (Some(rule), Some(&time), Some(&start)) = (&rule, times.last(), starts.last()) {
        // The rule must agree with the last transition where it takes over. As in `chrono`, the
        // least time has no rule to agree with.
        if time == i64::MIN {
            return None;
        }
        let correction = leaps
            .iter()
            .rfind(|(leap, _)| *leap < time)
            .map_or(0, |(_, correction)| *correction);
        if rule.at(time.checked_sub(correction)?)? != types[usize::from(start)] {
            return None;
        }
    }

    // The transitions of the database's `right` zones count leap seconds.
    let mut counted = now;
    for (time, correction) in leaps {
        if counted < time {
            break;
        }
        counted = now.checked_add(correction)?;
    }
    let passed = times.partition_point(|&time| time <= counted);
    if passed == times.len()
        && let Some(rule) = rule
    {
        return Some(rule.at(now)?.offset);
    }
    // The first type applies before the first transition.
    let start = passed.checked_sub(1).map_or(0, |last| starts[last]);
    Some(types[usize::from(start)].offset)
}

/// The day of a year on which daylight saving time starts or ends.
enum ChangeDay {
    /// `Jn`, from 1 to 365, which never counts 29 February.
    WithoutLeapDay(i64),
    /// `n`, from 0 to 365, which counts 29 February.
    WithLeapDay(i64),
    /// `Mm.w.d`, the `w`th weekday `d` of month `m`, where the fifth is the last one.
    Weekday { month: u32, week: i64, day: i64 },
}

/// The start or the end of daylight saving time in every year.
struct Change {
    day: ChangeDay,
    /// Seconds from local midnight.
    time: i64,
}

impl Change {
    /// The Unix time of the change in `year`, where `offset` applies until it.
    fn at(&self, year: i32, offset: i32) -> Option<i64> {
        let first_of = |year, month| {
            let date = NaiveDate::from_ymd_opt(year, month, 1)?;
            Some(date.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / i64::from(DAY))
        };
        let days = match self.day {
            ChangeDay::WithLeapDay(n) => first_of(year, 1)? + n,
            // Days from March on are counted from 1 March, which is day 60.
            ChangeDay::WithoutLeapDay(n) if n >= 60 => first_of(year, 3)? + n - 60,
            ChangeDay::WithoutLeapDay(n) => first_of(year, 1)? + n - 1,
            ChangeDay::Weekday { month, week, day } => {
                let first = first_of(year, month)?;
                let next = match month {
                    12 => first_of(year.checked_add(1)?, 1)?,
                    _ => first_of(year, month + 1)?,
                };
                // 1 January 1970 was a Thursday.
                let mut days = first + (day - (first + 4)).rem_euclid(7) + (week - 1) * 7;
                if days >= next {
                    days -= 7;
                }
                days
            }
        };
        Some(days * i64::from(DAY) + self.time - i64::from(offset))
    }
}

/// A POSIX rule such as `EST5EDT,M3.2.0,M11.1.0`.
struct Rule<'a> {
    standard: LocalType<'a>,
    /// Daylight saving time with its start and end, in a zone that has it.
    daylight: Option<(LocalType<'a>, Change, Change)>,
}

impl<'a> Rule<'a> {
    /// `None` when the rule is malformed or has daylight saving time without its dates.
    /// `extended` admits the times of day from -167 to 167 hours that TZif files use since
    /// version 3.
    fn parse(rule: &'a str, extended: bool) -> Option<Rule<'a>> {
        let mut rest = rule;
        let name = zone_name(&mut rest)?;
        let standard = LocalType {
            // POSIX counts offsets west of UTC.
            offset: -signed_time(&mut rest, 23)?,
            daylight: false,
            name,
        };
        if rest.is_empty() {
            return Some(Rule {
                standard,
                daylight: None,
            });
        }
        let name = zone_name(&mut rest)?;
        let offset = if rest.starts_with(',') {
            standard.offset + HOUR
        } else {
            -signed_time(&mut rest, 23)?
        };
        let daylight = LocalType {
            offset,
            daylight: true,
            name,
        };
        let start = change(&mut rest, extended)?;
        let end = change(&mut rest, extended)?;
        rest.is_empty().then_some(Rule {
            standard,
            daylight: Some((daylight, start, end)),
        })
    }

    /// The local time type at `now`, or `None` when its year is out of range.
    fn at(&self, now: i64) -> Option<LocalType<'a>> {
        let standard = self.standard;
        let Some((daylight, start, end)) = &self.daylight else {
            return Some(standard);
        };
        let year = DateTime::from_timestamp(now, 0)?.year();
        // South of the equator, daylight saving time ends in the year after it starts.
        let ends_next_year = start.at(year, standard.offset)? > end.at(year, daylight.offset)?;
        // A time of day outside 0 to 24 hours can move a change into a neighbouring year.
        for from in year - 2..=year + 1 {
            let until = from + i32::from(ends_next_year);
            if start.at(from, standard.offset)? <= now && now < end.at(until, daylight.offset)? {
                return Some(*daylight);
            }
        }
        Some(standard)
    }
}

/// The offset at `now` under a POSIX rule, or `None` when [`Rule::parse`] refuses it.
fn rule_offset(rule: &str, extended: bool, now: i64) -> Option<i32> {
    Some(Rule::parse(rule, extended)?.at(now)?.offset)
}

/// Whether `name` can be a zone abbreviation.
fn is_zone_name(name: &[u8]) -> bool {
    let valid = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-');
    (3..=7).contains(&name.len()) && name.iter().all(valid)
}

/// Reads a zone abbreviation, which is letters or is quoted as in `<+0545>`.
fn zone_name<'a>(rest: &mut &'a str) -> Option<&'a [u8]> {
    let name;
    if let Some(quoted) = rest.strip_prefix('<') {
        (name, *rest) = quoted.split_once('>')?;
    } else {
        let end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        (name, *rest) = rest.split_at(end);
    }
    is_zone_name(name.as_bytes()).then_some(name.as_bytes())
}

/// Reads a decimal number of at most `max`.
fn number(rest: &mut &str, max: i32) -> Option<i32> {
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let (digits, tail) = rest.split_at(end);
    *rest = tail;
    digits.parse().ok().filter(|n| *n <= max)
}

/// Reads past `mark`, and returns whether it was there.
fn skip(rest: &mut &str, mark: char) -> bool {
    match rest.strip_prefix(mark) {
        Some(tail) => {
            *rest = tail;
            true
        }
        None => false,
    }
}

/// Reads `h[:mm[:ss]]` with at most `max_hour` hours, as seconds.
fn time(rest: &mut &str, max_hour: i32) -> Option<i32> {
    let mut seconds = number(rest, max_hour)? * HOUR;
    if skip(rest, ':') {
        seconds += number(rest, 59)? * 60;
        if skip(rest, ':') {
            seconds += number(rest, 59)?;
        }
    }
    Some(seconds)
}

/// Reads a [`time`] that may have a sign.
fn signed_time(rest: &mut &str, max_hour: i32) -> Option<i32> {
    let negative = skip(rest, '-');
    if !negative {
        skip(rest, '+');
    }
    let seconds = time(rest, max_hour)?;
    Some(if negative { -seconds } else { seconds })
}

/// Reads `,date[/time]`, where the time is 02:00 when it is left out.
fn change(rest: &mut &str, extended: bool) -> Option<Change> {
    if !skip(rest, ',') {
        return None;
    }
    let positive = |n: i32| (n > 0).then_some(n);
    let day = if skip(rest, 'M') {
        let month = positive(number(rest, 12)?)?.cast_unsigned();
        let week = skip(rest, '.').then(|| number(rest, 5))??;
        let day = skip(rest, '.').then(|| number(rest, 6))??;
        ChangeDay::Weekday {
            month,
            week: positive(week)?.into(),
            day: day.into(),
        }
    } else if skip(rest, 'J') {
        ChangeDay::WithoutLeapDay(positive(number(rest, 365)?)?.into())
    } else {
        ChangeDay::WithLeapDay(number(rest, 365)?.into())
    };
    let time = match (skip(rest, '/'), extended) {
        (false, _) => 2 * HOUR,
        (true, true) => signed_time(rest, 167)?,
        (true, false) => time(rest, 24)?,
    };
    Some(Change {
        day,
        time: time.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Offset, TimeZone};

    /// Set in the child processes that [`offset_under`] starts.
    const CHILD: &str = "SPARKLES_TEST_LOCAL_OFFSET";

    /// 2026-01-15 and 2026-07-15 at noon in UTC.
    const JANUARY: i64 = 1_768_478_400;
    const JULY: i64 = 1_784_116_800;

    /// [`local_offset`] in a child process that runs the test below with this `TZ`, since the
    /// variable is process-wide. With `compare`, the child also checks this module against
    /// `chrono::Local`.
    fn offset_under(tz: Option<&str>, compare: bool) -> i64 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "sparql::localtz::tests::local_offset_follows_tz",
                "--nocapture",
            ])
            .env(CHILD, if compare { "compare" } else { "read" })
            .env_remove("TZ");
        if let Some(tz) = tz {
            child.env("TZ", tz);
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let offset = stdout
            .split_once("local_offset=")
            .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok());
        match offset {
            Some(offset) if output.status.success() => offset,
            _ => panic!(
                "TZ={tz:?}\n{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            ),
        }
    }

    /// Checks the offsets from 1900 to 2100 under this process's `TZ` against `chrono`'s.
    fn compare_with_chrono() {
        let tz = std::env::var("TZ").ok();
        // The step is 20 days and an odd part of a day.
        for now in (-2_208_988_800..4_102_444_800).step_by(1_750_123) {
            let expected = chrono::Local
                .timestamp_opt(now, 0)
                .unwrap()
                .offset()
                .fix()
                .local_minus_utc();
            assert_eq!(offset_at(tz.as_deref(), now), expected, "TZ={tz:?} {now}");
        }
    }

    #[test]
    fn local_offset_follows_tz() {
        if let Ok(mode) = std::env::var(CHILD) {
            if mode == "compare" {
                compare_with_chrono();
            }
            // The second call reads the offset that the first one stored.
            let offset = local_offset();
            assert_eq!(local_offset(), offset);
            println!("local_offset={offset}");
            return;
        }
        let mut cases = vec![
            ("", 0),
            ("UTC0", 0),
            ("EST5", -18_000),
            ("IST-5:30", 19_800),
            ("<+0545>-5:45", 20_700),
        ];
        // The named zones need the system's time zone database.
        let database = open_zone("Asia/Kolkata").is_some();
        if database {
            cases.extend([("Asia/Kolkata", 19_800), (":Asia/Kolkata", 19_800)]);
        }
        for (tz, expected) in cases {
            assert_eq!(offset_under(Some(tz), true), expected, "TZ={tz:?}");
        }

        // Zones with daylight saving time, north and south of the equator.
        let mut zones = vec![
            "EST5EDT,M3.2.0,M11.1.0",
            "AEST-10AEDT,M10.1.0,M4.1.0/3",
            "AAA3BBB,J60/0,J300/24",
            "AAA3BBB,59,300",
        ];
        if database {
            zones.extend([
                "America/New_York",
                "Europe/Dublin",
                "Australia/Lord_Howe",
                "America/Nuuk",
                "Africa/Casablanca",
                "Pacific/Apia",
            ]);
        }
        for tz in zones {
            offset_under(Some(tz), true);
        }

        // An offset of 24 hours is out of range and reads as UTC. This rule's standard time
        // of 23 hours still applies for the first hour of 31 December in UTC.
        let offset = offset_under(Some("AAA-23BBB,J1/0,J365/24"), false);
        assert!([0, 82_800].contains(&offset), "{offset}");

        // Neither is readable, so the system's zone applies, or UTC where it does not load.
        let system = offset_under(None, false);
        for tz in ["Not/AZone", "AAA5BBB4"] {
            let offset = offset_under(Some(tz), false);
            assert!([0, system].contains(&offset), "TZ={tz:?}: {offset}");
        }
    }

    #[test]
    fn rules_switch_at_their_transitions() {
        let new_york = "EST5EDT,M3.2.0,M11.1.0";
        // 2026-03-08 at 07:00 and 2026-11-01 at 06:00 in UTC
        for (now, before, after) in [
            (1_772_953_200, -5 * HOUR, -4 * HOUR),
            (1_793_512_800, -4 * HOUR, -5 * HOUR),
        ] {
            assert_eq!(rule_offset(new_york, false, now - 1), Some(before));
            assert_eq!(rule_offset(new_york, false, now), Some(after));
        }
        let sydney = "AEST-10AEDT,M10.1.0,M4.1.0/3";
        assert_eq!(rule_offset(sydney, false, JANUARY), Some(11 * HOUR));
        assert_eq!(rule_offset(sydney, false, JULY), Some(10 * HOUR));
        // Daylight saving time that never ends stays on across the turn of the year.
        for now in [1_767_225_599, 1_767_225_600, 1_767_236_400, JULY] {
            let offset = rule_offset("EST5EDT,0/0,J365/25", true, now);
            assert_eq!(offset, Some(-4 * HOUR), "{now}");
        }
        assert_eq!(offset_at(Some(" EST5 "), JULY), -5 * HOUR);
        assert_eq!(offset_at(Some("AAA-23BBB,J1/0,J365/24"), JULY), 0);
    }

    #[test]
    fn malformed_rules_are_refused() {
        for rule in [
            "",
            "EST",
            "5",
            "ES5",
            "<EST5",
            "EST24",
            "EST5:60",
            "EST5x",
            "EST5EDT",
            "EST5EDT4",
            "EST5EDT,",
            "EST5EDT,M3.2.0",
            "EST5EDT,M3.2.0,M11.1.0,",
            "EST5EDT,M13.2.0,M11.1.0",
            "EST5EDT,M3.0.0,M11.1.0",
            "EST5EDT,M3.2.7,M11.1.0",
            "EST5EDT,J0,J365",
            "EST5EDT,0,366",
            "EST5EDT,0/-1,365",
            "EST5EDT,0/25,365",
            "EST99999999999",
            "é5",
        ] {
            assert_eq!(rule_offset(rule, false, JULY), None, "{rule:?}");
        }
    }

    /// A version 3 file whose type changes from one hour to two at `times`, with `rule`.
    fn tzif(times: &[i64], rule: &str) -> Vec<u8> {
        let mut data = Vec::new();
        for size in [4, 8] {
            data.extend_from_slice(b"TZif3");
            data.extend_from_slice(&[0; 15]);
            // UT indicators, standard indicators, leap seconds, transitions, types, names
            for count in [0, 0, 0, u32::try_from(times.len()).unwrap(), 2, 4] {
                data.extend_from_slice(&count.to_be_bytes());
            }
            for time in times {
                data.extend_from_slice(&time.to_be_bytes()[8 - size..]);
            }
            data.resize(data.len() + times.len(), 1);
            for offset in [HOUR, 2 * HOUR] {
                data.extend_from_slice(&offset.to_be_bytes());
                data.extend_from_slice(&[0, 0]);
            }
            data.extend_from_slice(b"AAA\0");
        }
        data.extend_from_slice(format!("\n{rule}\n").as_bytes());
        data
    }

    /// The file of [`tzif`] with one transition, and with these standard and UT indicators
    /// for its first type.
    fn tzif_with_indicators(standard: u8, ut: u8) -> Vec<u8> {
        let mut data = tzif(&[JANUARY], "");
        // The counts in the second header, then the indicators after the names.
        data[88] = 2;
        data[92] = 2;
        data.splice(134..134, [standard, 0, ut, 0]);
        data
    }

    const DAYLIGHT_RULE: &str = "AAA-2BBB,M3.2.0,M11.1.0";

    /// Files that `chrono` refuses too, each with what is wrong with it.
    fn malformed_files() -> Vec<(&'static str, Vec<u8>)> {
        let mut files: Vec<_> = [
            ("not a rule", "AAA"),
            ("rule with another offset", "AAA-3"),
            ("rule with another name", "BBB-2"),
            ("rule in daylight saving time", "BBB-1AAA,0/0,J365/25"),
        ]
        .map(|(what, rule)| (what, tzif(&[JANUARY], rule)))
        .into();
        files.push(("equal transitions", tzif(&[JANUARY, JANUARY], "")));
        files.push(("descending transitions", tzif(&[JULY, JANUARY], "")));
        files.push(("rule after the least time", tzif(&[i64::MIN], "AAA-2")));
        // The first block takes 65 bytes and the second header 44.
        for (what, at, byte) in [
            ("version 1 with a second block", 4, 0),
            ("version before 2", 4, b'1'),
            ("version after 3", 4, b'4'),
            ("second magic number", 65, b'X'),
            ("one UT indicator for two types", 88, 1),
            ("transition to a third type", 117, 2),
            ("daylight saving indicator", 122, 2),
            ("name past the names", 123, 4),
            ("character of a name", 130, b'_'),
            ("name without an end", 133, b'A'),
        ] {
            let mut data = tzif(&[JANUARY], "");
            data[at] = byte;
            files.push((what, data));
        }
        files
    }

    #[test]
    fn zone_files_give_transitions_then_their_rule() {
        let data = tzif(&[JANUARY], "");
        assert_eq!(tzif_offset(&data, JANUARY - 1), Some(HOUR));
        assert_eq!(tzif_offset(&data, JANUARY), Some(2 * HOUR));
        assert_eq!(tzif_offset(&data, JULY), Some(2 * HOUR));
        let data = tzif(&[JANUARY], DAYLIGHT_RULE);
        assert_eq!(tzif_offset(&data, JANUARY - 1), Some(HOUR));
        assert_eq!(tzif_offset(&data, JANUARY), Some(2 * HOUR));
        assert_eq!(tzif_offset(&data, JULY), Some(3 * HOUR));
        for (standard, ut) in [(0, 0), (1, 0), (1, 1)] {
            let data = tzif_with_indicators(standard, ut);
            assert_eq!(tzif_offset(&data, JANUARY), Some(2 * HOUR));
        }
        // The least time is refused only before a rule.
        let data = tzif(&[i64::MIN], "");
        assert_eq!(tzif_offset(&data, JANUARY), Some(2 * HOUR));
        // Without transitions, the rule applies at all times.
        let data = tzif(&[], DAYLIGHT_RULE);
        assert_eq!(tzif_offset(&data, JANUARY - 1), Some(2 * HOUR));
    }

    #[test]
    fn malformed_zone_files_are_refused_at_every_time() {
        let mut files = malformed_files();
        let data = tzif(&[JANUARY], DAYLIGHT_RULE);
        for len in 0..data.len() {
            files.push(("truncated", data[..len].to_vec()));
        }
        let mut data = tzif(&[JANUARY], "");
        data[69] = b'2';
        files.push(("two versions", data));
        for (standard, ut) in [(0, 1), (2, 0), (0, 2), (1, 2), (2, 1), (2, 2), (255, 0)] {
            files.push(("indicators", tzif_with_indicators(standard, ut)));
        }
        for (what, data) in files {
            for now in [JANUARY - 1, JANUARY, JULY] {
                let len = data.len();
                assert_eq!(tzif_offset(&data, now), None, "{what}, {len} bytes, {now}");
            }
        }
    }

    /// `TZ` can name a file. A malformed one gives the system's zone, as it does in `chrono`.
    #[test]
    fn zone_files_match_chrono() {
        // `chrono` looks for the system's zone in this directory only.
        if !Path::new(ZONE_DIRECTORIES[0]).exists() {
            return;
        }
        let mut files = malformed_files();
        files.push(("valid", tzif(&[JANUARY], "")));
        files.push(("valid with a rule", tzif(&[JANUARY], DAYLIGHT_RULE)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zone");
        for (what, data) in files {
            println!("{what}");
            std::fs::write(&path, data).unwrap();
            offset_under(Some(path.to_str().unwrap()), true);
        }
    }

    #[test]
    fn leap_seconds_are_checked() {
        let block = |leaps: &[(i64, i32)]| {
            let mut bytes = Vec::new();
            for (time, correction) in leaps {
                bytes.extend_from_slice(&time.to_be_bytes());
                bytes.extend_from_slice(&correction.to_be_bytes());
            }
            let block = Block {
                version: b'2',
                time_size: 8,
                times: &[],
                starts: &[],
                types: &[],
                names: &[],
                leaps: &bytes,
                standard_indicators: &[],
                ut_indicators: &[],
            };
            block.leap_seconds()
        };
        // The leap seconds at the end of June and of December 1972.
        let valid = [(78_796_800, 1), (94_694_401, 2)];
        assert_eq!(block(&valid), Some(vec![(78_796_800, 1), (94_694_401, 2)]));
        assert_eq!(block(&[]), Some(Vec::new()));
        for leaps in [
            &[(78_796_800, 2)][..],
            &[(-1, 1)],
            &[(78_796_800, 1), (94_694_401, 3)],
            &[(78_796_800, 1), (78_796_801, 2)],
        ] {
            assert_eq!(block(leaps), None, "{leaps:?}");
        }
    }

    #[test]
    fn reads_signed_integers() {
        assert_eq!(signed_be(&(-18_000_i32).to_be_bytes()), -18_000);
        assert_eq!(signed_be(&i64::MIN.to_be_bytes()), i64::MIN);
        assert_eq!(signed_be(&JULY.to_be_bytes()), JULY);
    }
}
