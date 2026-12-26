//! The server's local timezone, for `afn:system-timezone` and `afn:nowtz`.
//!
//! `chrono::Local` finds the same offsets, but it keeps each thread's zone in 168 bytes of
//! thread-local storage. The language bindings are loaded with `dlopen` and have little of
//! that storage to spend, so this module reads the zone itself and keeps the current offset
//! in one process-wide atomic.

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
    /// The leap seconds, each a time and a four-byte total correction.
    leaps: &'a [u8],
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
        let block = Block {
            version,
            time_size,
            times: take(rest, times.checked_mul(time_size)?)?,
            starts: take(rest, times)?,
            types: take(rest, types.checked_mul(6)?)?,
            leaps: {
                take(rest, names)?;
                take(rest, leaps.checked_mul(time_size + 4)?)?
            },
        };
        take(rest, standard_indicators)?;
        take(rest, ut_indicators)?;
        Some(block)
    }
}

/// The offset at `now` in the zone that a TZif file describes. `None` when it is malformed.
fn tzif_offset(data: &[u8], now: i64) -> Option<i32> {
    let mut rest = data;
    // Version 1 has only a block of 32-bit times. Later versions repeat it with 64-bit times
    // and end in a rule for the time after the last transition.
    let mut block = Block::read(&mut rest, 4)?;
    let mut rule = "";
    if block.version != 0 {
        block = Block::read(&mut rest, 8)?;
        let footer = rest.strip_prefix(b"\n")?.strip_suffix(b"\n")?;
        rule = std::str::from_utf8(footer).ok()?;
    }

    // The transitions of the database's `right` zones count leap seconds.
    let mut counted = now;
    for leap in block.leaps.chunks_exact(block.time_size + 4) {
        let (time, correction) = leap.split_at(block.time_size);
        if counted < signed_be(time) {
            break;
        }
        counted = now.checked_add(signed_be(correction))?;
    }

    let times = block.times.chunks_exact(block.time_size);
    if !times.clone().map(signed_be).is_sorted_by(|a, b| a < b) {
        return None;
    }
    let passed = times.take_while(|time| signed_be(time) <= counted).count();
    if passed == block.starts.len() && !rule.is_empty() {
        return rule_offset(rule, block.version >= b'3', now);
    }
    // The first type applies before the first transition.
    let start = match passed.checked_sub(1) {
        Some(last) => usize::from(block.starts[last]),
        None => 0,
    };
    let offset = block.types.chunks_exact(6).nth(start)?.get(..4)?;
    i32::try_from(signed_be(offset)).ok()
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

/// The offset at `now` under a POSIX rule such as `EST5EDT,M3.2.0,M11.1.0`. `None` when it
/// is malformed or has daylight saving time without its dates. `extended` admits the times
/// of day from -167 to 167 hours that TZif files use since version 3.
fn rule_offset(rule: &str, extended: bool, now: i64) -> Option<i32> {
    let mut rest = rule;
    zone_name(&mut rest)?;
    // POSIX counts offsets west of UTC.
    let standard = -signed_time(&mut rest, 23)?;
    if rest.is_empty() {
        return Some(standard);
    }
    zone_name(&mut rest)?;
    let daylight = if rest.starts_with(',') {
        standard + HOUR
    } else {
        -signed_time(&mut rest, 23)?
    };
    let start = change(&mut rest, extended)?;
    let end = change(&mut rest, extended)?;
    if !rest.is_empty() {
        return None;
    }

    let year = DateTime::from_timestamp(now, 0)?.year();
    // South of the equator, daylight saving time ends in the year after it starts.
    let ends_next_year = start.at(year, standard)? > end.at(year, daylight)?;
    // A time of day outside 0 to 24 hours can move a change into a neighbouring year.
    for from in year - 2..=year + 1 {
        let until = from + i32::from(ends_next_year);
        if start.at(from, standard)? <= now && now < end.at(until, daylight)? {
            return Some(daylight);
        }
    }
    Some(standard)
}

/// Reads a zone abbreviation, which is letters or is quoted as in `<+0545>`.
fn zone_name(rest: &mut &str) -> Option<()> {
    let name;
    if let Some(quoted) = rest.strip_prefix('<') {
        (name, *rest) = quoted.split_once('>')?;
    } else {
        let end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        (name, *rest) = rest.split_at(end);
    }
    let valid = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'-';
    ((3..=7).contains(&name.len()) && name.bytes().all(valid)).then_some(())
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

    /// A version 3 file with one transition, from one hour to two at `JANUARY`, and `rule`.
    fn tzif(rule: &str) -> Vec<u8> {
        let mut data = Vec::new();
        for size in [4, 8] {
            data.extend_from_slice(b"TZif3");
            data.extend_from_slice(&[0; 15]);
            // UT indicators, standard indicators, leap seconds, transitions, types, names
            for count in [0_u32, 0, 0, 1, 2, 4] {
                data.extend_from_slice(&count.to_be_bytes());
            }
            data.extend_from_slice(&JANUARY.to_be_bytes()[8 - size..]);
            data.push(1);
            for offset in [HOUR, 2 * HOUR] {
                data.extend_from_slice(&offset.to_be_bytes());
                data.extend_from_slice(&[0, 0]);
            }
            data.extend_from_slice(b"AAA\0");
        }
        data.extend_from_slice(format!("\n{rule}\n").as_bytes());
        data
    }

    #[test]
    fn zone_files_give_transitions_then_their_rule() {
        let data = tzif("");
        assert_eq!(tzif_offset(&data, JANUARY - 1), Some(HOUR));
        assert_eq!(tzif_offset(&data, JANUARY), Some(2 * HOUR));
        let data = tzif("AAA-3");
        assert_eq!(tzif_offset(&data, JANUARY - 1), Some(HOUR));
        assert_eq!(tzif_offset(&data, JANUARY), Some(3 * HOUR));
        for len in 0..data.len() {
            assert_eq!(tzif_offset(&data[..len], JANUARY), None, "{len}");
        }
        assert_eq!(tzif_offset(&tzif("AAA"), JANUARY), None);
    }

    #[test]
    fn reads_signed_integers() {
        assert_eq!(signed_be(&(-18_000_i32).to_be_bytes()), -18_000);
        assert_eq!(signed_be(&i64::MIN.to_be_bytes()), i64::MIN);
        assert_eq!(signed_be(&JULY.to_be_bytes()), JULY);
    }
}
