//! XSD's temporal types and Bolt's (spec F29 §3.2 to §3.4).

use crate::packstream::{Structure, Value};
use oxsdatatypes::{
    Date, DateTime, DayTimeDuration, Decimal, Duration, Time, TimezoneOffset, YearMonthDuration,
};
use std::fmt::Write as _;
use std::str::FromStr;

pub const DATE: u8 = 0x44;
pub const TIME: u8 = 0x54;
pub const LOCAL_TIME: u8 = 0x74;
pub const DATE_TIME: u8 = 0x49;
pub const DATE_TIME_ZONE_ID: u8 = 0x69;
pub const LOCAL_DATE_TIME: u8 = 0x64;
pub const DURATION: u8 = 0x45;

const DAY: i128 = 86_400;
const NANOS: i128 = 1_000_000_000;
/// the units of an XSD decimal in one nanosecond
const UNITS: i128 = 1_000_000_000;

/// A temporal type of XSD that has a Bolt structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Date,
    Time,
    DateTime,
    Duration,
}

impl Kind {
    /// The kind of a datatype by its IRI.
    pub fn of(datatype: &str) -> Option<Kind> {
        Some(
            match datatype.strip_prefix("http://www.w3.org/2001/XMLSchema#")? {
                "date" => Kind::Date,
                "time" => Kind::Time,
                "dateTime" => Kind::DateTime,
                "duration" | "dayTimeDuration" | "yearMonthDuration" => Kind::Duration,
                _ => return None,
            },
        )
    }

    /// The IRI of the datatype that a Bolt value becomes.
    pub fn datatype(self) -> &'static str {
        match self {
            Kind::Date => "http://www.w3.org/2001/XMLSchema#date",
            Kind::Time => "http://www.w3.org/2001/XMLSchema#time",
            Kind::DateTime => "http://www.w3.org/2001/XMLSchema#dateTime",
            Kind::Duration => "http://www.w3.org/2001/XMLSchema#duration",
        }
    }
}

/// How a literal goes to the client.
#[derive(Clone, Debug, PartialEq)]
pub enum Sent {
    Value(Structure),
    /// the value has no exact Bolt form
    Inexact,
    /// the text is not a value of its datatype
    IllTyped,
}

fn of(tag: u8, fields: impl IntoIterator<Item = i64>) -> Sent {
    Sent::Value(Structure {
        tag,
        fields: fields.into_iter().map(Value::Integer).collect(),
    })
}

/// The nanoseconds of a decimal number of seconds, when it has no finer part.
fn nanos(d: Decimal) -> Option<i128> {
    let units = i128::from_be_bytes(d.to_be_bytes());
    (units % UNITS == 0).then_some(units / UNITS)
}

fn offset_seconds(o: TimezoneOffset) -> i64 {
    i64::from(i16::from_be_bytes(o.to_be_bytes())) * 60
}

/// The days from 1970-01-01 to a date of the proleptic Gregorian calendar.
fn days(year: i64, month: u8, day: u8) -> i128 {
    // years begin in March, so that the leap day is their last
    let (month, day) = (i128::from(month), i128::from(day));
    let year = i128::from(year) - i128::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The date that is `days` days after 1970-01-01.
fn civil(days: i128) -> (i128, i128, i128) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    (year + era * 400 + i128::from(month <= 2), month, day)
}

/// The Bolt value of a literal, or `None` when its datatype is not a temporal one.
pub fn literal(datatype: &str, text: &str) -> Option<Sent> {
    let kind = Kind::of(datatype)?;
    // the two subtypes of duration allow less than it does
    let narrow = match datatype.rsplit('#').next() {
        Some("dayTimeDuration") => DayTimeDuration::from_str(text).is_ok(),
        Some("yearMonthDuration") => YearMonthDuration::from_str(text).is_ok(),
        _ => true,
    };
    Some(if narrow {
        to_bolt(kind, text)
    } else {
        Sent::IllTyped
    })
}

fn to_bolt(kind: Kind, text: &str) -> Sent {
    fn sent(value: Option<Sent>) -> Sent {
        value.unwrap_or(Sent::Inexact)
    }
    match kind {
        Kind::Date => match Date::from_str(text) {
            Err(_) => Sent::IllTyped,
            Ok(d) if d.timezone_offset().is_some() => Sent::Inexact,
            Ok(d) => sent(
                i64::try_from(days(d.year(), d.month(), d.day()))
                    .ok()
                    .map(|n| of(DATE, [n])),
            ),
        },
        Kind::Time => match Time::from_str(text) {
            Err(_) => Sent::IllTyped,
            Ok(t) => sent(nanos(t.second()).and_then(|second| {
                let minutes = i128::from(t.hour()) * 60 + i128::from(t.minute());
                let n = i64::try_from(minutes * 60 * NANOS + second).ok()?;
                Some(match t.timezone_offset() {
                    Some(o) => of(TIME, [n, offset_seconds(o)]),
                    None => of(LOCAL_TIME, [n]),
                })
            })),
        },
        Kind::DateTime => match DateTime::from_str(text) {
            Err(_) => Sent::IllTyped,
            Ok(t) => sent(nanos(t.second()).and_then(|second| {
                let offset = t.timezone_offset().map(offset_seconds);
                let local = days(t.year(), t.month(), t.day()) * DAY
                    + i128::from(t.hour()) * 3600
                    + i128::from(t.minute()) * 60
                    + second.div_euclid(NANOS);
                let seconds = i64::try_from(local - i128::from(offset.unwrap_or(0))).ok()?;
                let nano = i64::try_from(second.rem_euclid(NANOS)).ok()?;
                Some(match offset {
                    Some(o) => of(DATE_TIME, [seconds, nano, o]),
                    None => of(LOCAL_DATE_TIME, [seconds, nano]),
                })
            })),
        },
        Kind::Duration => match Duration::from_str(text) {
            Err(_) => Sent::IllTyped,
            Ok(d) => {
                let bytes = d.to_be_bytes();
                let (months, seconds) = bytes.split_at(8);
                let months = i64::from_be_bytes(months.try_into().expect("8 bytes"));
                let units = i128::from_be_bytes(seconds.try_into().expect("16 bytes"));
                if units % UNITS != 0 {
                    return Sent::Inexact;
                }
                let n = units / UNITS;
                // each part has the sign of the whole
                sent(i64::try_from(n / NANOS / DAY).ok().map(|days| {
                    of(
                        DURATION,
                        [months, days, (n / NANOS % DAY) as i64, (n % NANOS) as i64],
                    )
                }))
            }
        },
    }
}

/// The XSD literal of a temporal structure that a client sent, or why there is none. A
/// structure of another type gives `None`.
pub fn from_bolt(s: &Structure) -> Option<Result<(Kind, String), &'static str>> {
    let integers = || -> Option<Vec<i64>> {
        s.fields
            .iter()
            .map(|f| match f {
                Value::Integer(n) => Some(*n),
                _ => None,
            })
            .collect()
    };
    const FIELDS: &str = "the structure does not have the fields of its type";
    let kind = match s.tag {
        DATE => Kind::Date,
        TIME | LOCAL_TIME => Kind::Time,
        DATE_TIME | DATE_TIME_ZONE_ID | LOCAL_DATE_TIME => Kind::DateTime,
        DURATION => Kind::Duration,
        _ => return None,
    };
    let text = if s.tag == DATE_TIME_ZONE_ID {
        // the name is not read, since XSD cannot hold it
        match s.fields.as_slice() {
            [
                Value::Integer(seconds),
                Value::Integer(nano),
                Value::String(_),
            ] => date_time(*seconds, *nano, Some(0)),
            _ => Err(FIELDS),
        }
    } else {
        match (s.tag, integers().as_deref()) {
            (DATE, Some(&[days])) => Ok(date(i128::from(days))),
            (TIME, Some(&[nano, offset])) => time(nano, Some(offset)),
            (LOCAL_TIME, Some(&[nano])) => time(nano, None),
            (DATE_TIME, Some(&[seconds, nano, offset])) => date_time(seconds, nano, Some(offset)),
            (LOCAL_DATE_TIME, Some(&[seconds, nano])) => date_time(seconds, nano, None),
            (DURATION, Some(&[months, days, seconds, nano])) => {
                duration(months, days, seconds, nano)
            }
            _ => Err(FIELDS),
        }
    };
    Some(text.and_then(|text| {
        // the engine's types are narrower than 64 bits in places
        let fits = match kind {
            Kind::Date => Date::from_str(&text).is_ok(),
            Kind::Time => Time::from_str(&text).is_ok(),
            Kind::DateTime => DateTime::from_str(&text).is_ok(),
            Kind::Duration => Duration::from_str(&text).is_ok(),
        };
        if fits {
            Ok((kind, text))
        } else {
            Err("the value is outside the range of its XSD type")
        }
    }))
}

fn date(days: i128) -> String {
    let (year, month, day) = civil(days);
    let sign = if year < 0 { "-" } else { "" };
    format!("{sign}{:04}-{month:02}-{day:02}", year.abs())
}

/// `:SS` with the nanoseconds that are not zero.
fn seconds(out: &mut String, second: i128, nano: i128) {
    let _ = write!(out, ":{second:02}");
    fraction(out, nano);
}

fn fraction(out: &mut String, nano: i128) {
    if nano != 0 {
        let digits = format!("{nano:09}");
        let _ = write!(out, ".{}", digits.trim_end_matches('0'));
    }
}

fn zone(out: &mut String, offset: Option<i64>) -> Result<(), &'static str> {
    let Some(offset) = offset else { return Ok(()) };
    if offset % 60 != 0 {
        return Err("the offset is not a whole number of minutes");
    }
    if !(-14 * 3600..=14 * 3600).contains(&offset) {
        return Err("the offset is larger than 14 hours");
    }
    if offset == 0 {
        out.push('Z');
    } else {
        let sign = if offset < 0 { '-' } else { '+' };
        let minutes = offset.abs() / 60;
        let _ = write!(out, "{sign}{:02}:{:02}", minutes / 60, minutes % 60);
    }
    Ok(())
}

fn clock(out: &mut String, second: i128, nano: i128) {
    let _ = write!(out, "{:02}:{:02}", second / 3600, second / 60 % 60);
    seconds(out, second % 60, nano);
}

fn time(nano: i64, offset: Option<i64>) -> Result<String, &'static str> {
    let nano = i128::from(nano);
    if !(0..DAY * NANOS).contains(&nano) {
        return Err("the time of day is outside 24 hours");
    }
    let mut out = String::new();
    clock(&mut out, nano / NANOS, nano % NANOS);
    zone(&mut out, offset)?;
    Ok(out)
}

fn date_time(second: i64, nano: i64, offset: Option<i64>) -> Result<String, &'static str> {
    let nano = i128::from(nano);
    if !(0..NANOS).contains(&nano) {
        return Err("the nanoseconds are outside 0 to 999,999,999");
    }
    let local = i128::from(second) + i128::from(offset.unwrap_or(0));
    let mut out = date(local.div_euclid(DAY));
    out.push('T');
    clock(&mut out, local.rem_euclid(DAY), nano);
    zone(&mut out, offset)?;
    Ok(out)
}

fn duration(months: i64, days: i64, second: i64, nano: i64) -> Result<String, &'static str> {
    let total = (i128::from(days) * DAY + i128::from(second)) * NANOS + i128::from(nano);
    let months = i128::from(months);
    if months.signum() * total.signum() < 0 {
        return Err("XSD has no duration whose months and seconds have opposite signs");
    }
    if months == 0 && total == 0 {
        return Ok("PT0S".into());
    }
    let mut out = String::new();
    if months < 0 || total < 0 {
        out.push('-');
    }
    out.push('P');
    let mut part = |n: i128, unit: char| {
        if n != 0 {
            let _ = write!(out, "{n}{unit}");
        }
    };
    let (months, total) = (months.abs(), total.abs());
    part(months / 12, 'Y');
    part(months % 12, 'M');
    let (second, nano) = (total / NANOS, total % NANOS);
    part(second / DAY, 'D');
    if total % (DAY * NANOS) != 0 {
        out.push('T');
        let mut part = |n: i128, unit: char| {
            if n != 0 {
                let _ = write!(out, "{n}{unit}");
            }
        };
        part(second % DAY / 3600, 'H');
        part(second / 60 % 60, 'M');
        if second % 60 != 0 || nano != 0 {
            let _ = write!(out, "{}", second % 60);
            fraction(&mut out, nano);
            out.push('S');
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn structure(tag: u8, fields: &[i64]) -> Structure {
        Structure {
            tag,
            fields: fields.iter().copied().map(Value::Integer).collect(),
        }
    }

    fn sent(kind: Kind, text: &str) -> (u8, Vec<i64>) {
        match to_bolt(kind, text) {
            Sent::Value(s) => (
                s.tag,
                s.fields
                    .iter()
                    .map(|f| match f {
                        Value::Integer(n) => *n,
                        f => panic!("{f:?}"),
                    })
                    .collect(),
            ),
            other => panic!("{text}: {other:?}"),
        }
    }

    fn read(tag: u8, fields: &[i64]) -> Result<String, &'static str> {
        from_bolt(&structure(tag, fields))
            .unwrap()
            .map(|(_, text)| text)
    }

    #[test]
    fn literals_become_structures() {
        assert_eq!(sent(Kind::Date, "1970-01-01"), (DATE, vec![0]));
        assert_eq!(sent(Kind::Date, "1969-12-31"), (DATE, vec![-1]));
        assert_eq!(sent(Kind::Date, "2024-02-29"), (DATE, vec![19_782]));
        assert_eq!(sent(Kind::Date, "0000-03-01"), (DATE, vec![-719_468]));
        assert_eq!(
            sent(Kind::Time, "12:34:56.789"),
            (LOCAL_TIME, vec![45_296_789_000_000])
        );
        assert_eq!(
            sent(Kind::Time, "01:00:00-05:30"),
            (TIME, vec![3_600_000_000_000, -19_800])
        );
        // the documented example
        assert_eq!(
            sent(Kind::DateTime, "1970-01-01T02:15:00.000000042+01:00"),
            (DATE_TIME, vec![4500, 42, 3600])
        );
        assert_eq!(
            sent(Kind::DateTime, "1969-12-31T23:59:59.5"),
            (LOCAL_DATE_TIME, vec![-1, 500_000_000])
        );
        assert_eq!(
            sent(Kind::Duration, "PT25H"),
            (DURATION, vec![0, 1, 3600, 0])
        );
        assert_eq!(
            sent(Kind::Duration, "-P1Y2M3DT0.5S"),
            (DURATION, vec![-14, -3, 0, -500_000_000])
        );
    }

    #[test]
    fn what_bolt_cannot_hold_is_inexact() {
        for (kind, text) in [
            (Kind::Date, "2024-01-01Z"),
            (Kind::Time, "01:00:00.0000000001"),
            (Kind::DateTime, "2024-01-01T00:00:00.0000000001Z"),
            (Kind::Duration, "PT0.0000000001S"),
        ] {
            assert_eq!(to_bolt(kind, text), Sent::Inexact, "{text}");
        }
        for (kind, text) in [
            (Kind::Date, "yesterday"),
            (Kind::Date, "2023-02-29"),
            (Kind::Time, "25:00:00"),
            (Kind::DateTime, "2024-01-01"),
            (Kind::Duration, "1 day"),
        ] {
            assert_eq!(to_bolt(kind, text), Sent::IllTyped, "{text}");
        }
        let xsd = |name: &str| format!("http://www.w3.org/2001/XMLSchema#{name}");
        let of = |name: &str, text: &str| literal(&xsd(name), text);
        assert_eq!(of("dayTimeDuration", "P1Y"), Some(Sent::IllTyped));
        assert_eq!(of("yearMonthDuration", "P1D"), Some(Sent::IllTyped));
        assert_eq!(
            of("yearMonthDuration", "P1Y"),
            Some(Sent::Value(structure(DURATION, &[12, 0, 0, 0])))
        );
        assert_eq!(of("integer", "1"), None);
    }

    #[test]
    fn structures_become_literals() {
        let zone = Structure {
            tag: DATE_TIME_ZONE_ID,
            fields: vec![
                Value::Integer(4500),
                Value::Integer(42),
                Value::string("Mars/Olympus"),
            ],
        };
        assert_eq!(
            from_bolt(&zone).unwrap().unwrap().1,
            "1970-01-01T01:15:00.000000042Z"
        );
        for (tag, fields, text) in [
            (DATE, &[-719_529][..], "-0001-12-31"),
            (LOCAL_TIME, &[86_399_999_999_999], "23:59:59.999999999"),
            (TIME, &[0, 50_400], "00:00:00+14:00"),
            (DATE_TIME, &[0, 0, -50_400], "1969-12-31T10:00:00-14:00"),
            (LOCAL_DATE_TIME, &[-1, 1], "1969-12-31T23:59:59.000000001"),
            (DURATION, &[1, 1, -3600, 0], "P1MT23H"),
            (DURATION, &[0, 0, 90_000, 0], "P1DT1H"),
            (DURATION, &[0, 0, 1, -1], "PT0.999999999S"),
            (DURATION, &[-13, 0, 0, 0], "-P1Y1M"),
            (DURATION, &[0, 0, 0, 0], "PT0S"),
            (DURATION, &[5, 1, -86_400, 0], "P5M"),
        ] {
            assert_eq!(read(tag, fields).as_deref(), Ok(text));
        }
    }

    #[test]
    fn values_that_xsd_cannot_hold_are_refused() {
        for (tag, fields) in [
            (TIME, &[0, 50_460][..]),
            (TIME, &[0, -64_800]),
            (TIME, &[0, 3630]),
            (DATE_TIME, &[0, 0, 3630]),
            (DATE_TIME, &[0, 1_000_000_000, 0]),
            (LOCAL_DATE_TIME, &[0, -1]),
            (LOCAL_TIME, &[86_400_000_000_000]),
            (LOCAL_TIME, &[-1]),
            (DURATION, &[1, -1, 0, 0]),
            (DURATION, &[-1, 0, 0, 1]),
            (DURATION, &[0, i64::MAX, i64::MAX, i64::MAX]),
            (DATE, &[i64::MAX]),
            (DATE, &[]),
            (DURATION, &[1, 2, 3]),
        ] {
            assert!(read(tag, fields).is_err(), "{tag:02X} {fields:?}");
        }
        assert!(from_bolt(&structure(0x4E, &[1])).is_none());
    }

    proptest! {
        #[test]
        fn structures_survive_a_round_trip(
            second in -200_000_000_000i64..200_000_000_000,
            nano in 0i64..1_000_000_000,
            minutes in -840i64..=840,
            months in 0i64..10_000,
        ) {
            let day = second / 100_000;
            let clock = second.rem_euclid(86_400) * 1_000_000_000 + nano;
            for (tag, fields) in [
                (DATE, vec![day]),
                (LOCAL_TIME, vec![clock]),
                (TIME, vec![clock, minutes * 60]),
                (LOCAL_DATE_TIME, vec![second, nano]),
                (DATE_TIME, vec![second, nano, minutes * 60]),
                (DURATION, vec![months, second.abs() / 86_400, second.abs() % 86_400, nano]),
            ] {
                let (kind, text) = from_bolt(&structure(tag, &fields)).unwrap().unwrap();
                prop_assert_eq!(sent(kind, &text), (tag, fields));
            }
        }

        #[test]
        fn no_structure_panics(
            tag in prop::sample::select(vec![0x44u8, 0x54, 0x74, 0x49, 0x69, 0x64, 0x45]),
            fields in prop::collection::vec(any::<i64>(), 0..5),
        ) {
            let _ = from_bolt(&structure(tag, &fields));
        }
    }
}
