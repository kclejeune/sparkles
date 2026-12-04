//! Text formatting functions of ARQ's library: `afn:sprintf`, which formats as Java's
//! `String.format` does, and `fn:format-number`, which ARQ implements with Java's
//! `DecimalFormat` in the root locale.

use super::value::{EvalResult, TypeError};
use oxsdatatypes::{DateTime, Decimal};
use std::borrow::Cow;

/// An argument of `afn:sprintf`, as ARQ hands it to `String.format`: numbers as
/// `BigInteger`, `BigDecimal`, `Double` or `Float`, dates and dateTimes as a
/// `java.util.Date`, booleans, and strings (every other term as its string).
#[derive(Clone, Debug)]
pub enum Arg<'a> {
    Integer(i128),
    Decimal(Decimal),
    Double(f64),
    Float(f32),
    Date(DateTime),
    Bool(bool),
    Str(Cow<'a, str>),
}

/// A decimal number as digits and the position of the decimal point: the value is
/// `0.d₁d₂…dₙ × 10^point`, without leading zeros (`digits` empty for zero).
#[derive(Clone, Debug)]
struct Digits {
    neg: bool,
    digits: Vec<u8>,
    point: i64,
}

impl Digits {
    /// From a decimal numeral (`-?\d+(\.\d+)?`) or `{:e}` output (`-?d(.ddd)?e±x`).
    fn parse(s: &str) -> Digits {
        let (neg, s) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s),
        };
        let (mant, exp) = match s.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i64>().unwrap_or(0)),
            None => (s, 0),
        };
        let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
        let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
        let mut point = int.len() as i64 + exp;
        while digits.first() == Some(&0) {
            digits.remove(0);
            point -= 1;
        }
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.is_empty() {
            point = 0;
        }
        Digits { neg, digits, point }
    }

    /// The shortest digits that read back as `x` (as Java's `Double.toString` finds).
    fn of_f64(x: f64) -> Digits {
        Digits::parse(&format!("{x:e}"))
    }

    fn of_f32(x: f32) -> Digits {
        Digits::parse(&format!("{x:e}"))
    }

    fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    /// Rounded half up (away from zero on ties) to `frac` digits after the point.
    fn round_frac(&self, frac: i64) -> Digits {
        self.round_at(self.point + frac)
    }

    /// Rounded half up to `n` significant digits.
    fn round_sig(&self, n: i64) -> Digits {
        self.round_at(n)
    }

    /// Keep the first `keep` digits, rounding half up.
    fn round_at(&self, keep: i64) -> Digits {
        if keep >= self.digits.len() as i64 {
            return self.clone();
        }
        let mut point = self.point;
        if keep < 0 {
            return Digits {
                neg: self.neg,
                digits: Vec::new(),
                point: 0,
            };
        }
        let keep = keep as usize;
        let mut digits = self.digits[..keep].to_vec();
        if self.digits[keep] >= 5 {
            let mut i = digits.len();
            loop {
                if i == 0 {
                    digits.insert(0, 1);
                    point += 1;
                    break;
                }
                i -= 1;
                if digits[i] == 9 {
                    digits[i] = 0;
                } else {
                    digits[i] += 1;
                    break;
                }
            }
        }
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.is_empty() {
            point = 0;
        }
        Digits {
            neg: self.neg,
            digits,
            point,
        }
    }

    fn digit(&self, i: i64) -> u8 {
        if i < 0 {
            return 0;
        }
        self.digits.get(i as usize).copied().unwrap_or(0)
    }

    /// The integer part's digits (at least `0`) and `frac` digits after the point,
    /// without the sign.
    fn fixed(&self, frac: usize) -> (String, String) {
        let int = if self.point <= 0 {
            "0".into()
        } else {
            let mut s = String::with_capacity(self.point as usize);
            for i in 0..self.point {
                s.push(char::from(b'0' + self.digit(i)));
            }
            s
        };
        let mut f = String::with_capacity(frac);
        for i in 0..frac as i64 {
            f.push(char::from(b'0' + self.digit(self.point + i)));
        }
        (int, f)
    }
}

/// Insert `sep` between groups of `size` digits, from the right.
fn group(int: &str, sep: char, size: usize) -> String {
    if size == 0 {
        return int.to_string();
    }
    let n = int.len();
    let mut out = String::with_capacity(n + (n / size) * sep.len_utf8());
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (n - i).is_multiple_of(size) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

// ------------------------------------------------------------------ afn:sprintf ----

#[derive(Default, Clone, Copy)]
struct Flags {
    left: bool,
    alt: bool,
    plus: bool,
    space: bool,
    zero: bool,
    group: bool,
    paren: bool,
}

/// Reserve room in `out` for `add_bytes` additional UTF-8 bytes after admitting the
/// reallocation peak plus any `live_temp` scratch bytes already allocated.
fn reserve_out(
    out: &mut String,
    add_bytes: usize,
    live_temp: u64,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<()> {
    let next_len = out.len().checked_add(add_bytes).ok_or(TypeError)?;
    if next_len > out.capacity() {
        let next_cap = next_len.max(out.capacity().saturating_mul(2));
        let realloc_peak = if out.capacity() > 0 {
            (out.capacity() as u64).saturating_add(next_cap as u64)
        } else {
            next_cap as u64
        };
        admit(realloc_peak.saturating_add(live_temp))?;
        out.reserve_exact(next_cap - out.len());
    }
    Ok(())
}

/// `afn:sprintf(format, args…)`: Java's `String.format` with ARQ's arguments. A
/// conversion that does not fit its argument, or a missing argument, is an error.
/// Dates are formatted in UTC.
#[cfg(test)]
pub fn sprintf(format: &str, args: &[Arg<'_>]) -> EvalResult<String> {
    sprintf_checked(format, args, &mut |_| Ok(()))
}

/// Like `sprintf`, calling `admit(peak_bytes)` before every buffer allocation or growth.
pub fn sprintf_checked(
    format: &str,
    args: &[Arg<'_>],
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<String> {
    let mut out = String::new();
    let mut chars = format.char_indices().peekable();
    let mut next = 0usize;
    let mut last: Option<usize> = None;
    while let Some((pct_idx, c)) = chars.next() {
        if c != '%' {
            reserve_out(&mut out, c.len_utf8(), 0, admit)?;
            out.push(c);
            continue;
        }
        // %[index$][flags][width][.precision]conversion
        let spec_start = pct_idx + 1;
        let (conv_idx, conv) = loop {
            let (idx, d) = chars.next().ok_or(TypeError)?;
            if d.is_ascii_alphabetic() || d == '%' {
                break (idx, d);
            }
        };
        let (conv, tconv) = if conv == 't' || conv == 'T' {
            let (_, t) = chars.next().ok_or(TypeError)?;
            (conv, Some(t))
        } else {
            (conv, None)
        };
        let mut rest = &format[spec_start..conv_idx];
        let mut index: Option<usize> = None;
        if let Some(r) = rest.strip_prefix('<') {
            index = Some(last.ok_or(TypeError)?);
            rest = r;
        } else if let Some(p) = rest.find('$') {
            let n: usize = rest[..p].parse().map_err(|_| TypeError)?;
            if n == 0 {
                return Err(TypeError);
            }
            index = Some(n - 1);
            rest = &rest[p + 1..];
        }
        let mut flags = Flags::default();
        let mut flag_end = 0usize;
        for (idx, f) in rest.char_indices() {
            match f {
                '-' => flags.left = true,
                '#' => flags.alt = true,
                '+' => flags.plus = true,
                ' ' => flags.space = true,
                '0' => flags.zero = true,
                ',' => flags.group = true,
                '(' => flags.paren = true,
                _ => break,
            }
            flag_end = idx + f.len_utf8();
        }
        let rest = &rest[flag_end..];
        let (width, precision) = match rest.split_once('.') {
            Some((w, p)) => (w, Some(p.parse::<usize>().map_err(|_| TypeError)?)),
            None => (rest, None),
        };
        let width: Option<usize> = if width.is_empty() {
            None
        } else {
            Some(width.parse().map_err(|_| TypeError)?)
        };
        if (flags.left || flags.zero) && width.is_none() {
            return Err(TypeError);
        }
        if conv == '%' {
            pad_into(&mut out, "%", width, flags.left, ' ', 0, admit)?;
            continue;
        }
        if conv == 'n' {
            reserve_out(&mut out, 1, 0, admit)?;
            out.push('\n');
            continue;
        }
        let i = match index {
            Some(i) => i,
            None => {
                next += 1;
                next - 1
            }
        };
        last = Some(i);
        let arg = args.get(i).ok_or(TypeError)?;
        let text: Cow<'_, str> = match conv {
            'b' | 'B' => {
                let s: Cow<'_, str> = match arg {
                    Arg::Bool(true) => Cow::Borrowed("true"),
                    Arg::Bool(false) => Cow::Borrowed("false"),
                    _ => Cow::Borrowed("true"),
                };
                truncate(s, precision)
            }
            's' | 'S' => truncate(to_java_string(arg), precision),
            // Java formats no BigInteger or String with %c
            'c' | 'C' => return Err(TypeError),
            'd' => {
                let Arg::Integer(n) = arg else {
                    return Err(TypeError);
                };
                if precision.is_some() {
                    return Err(TypeError);
                }
                let digits = n.unsigned_abs().to_string();
                let digits = if flags.group {
                    group(&digits, ',', 3)
                } else {
                    digits
                };
                return_signed_into(&mut out, &digits, *n < 0, flags, width, admit)?;
                continue;
            }
            'o' | 'x' | 'X' => {
                let Arg::Integer(n) = arg else {
                    return Err(TypeError);
                };
                let mag = n.unsigned_abs();
                let mut digits = match conv {
                    'o' => format!("{mag:o}"),
                    _ => format!("{mag:x}"),
                };
                if flags.alt {
                    digits.insert_str(0, if conv == 'o' { "0" } else { "0x" });
                }
                if conv == 'X' {
                    digits = digits.to_uppercase();
                }
                return_signed_into(&mut out, &digits, *n < 0, flags, width, admit)?;
                continue;
            }
            'e' | 'E' | 'f' | 'g' | 'G' => {
                let d = match arg {
                    a if !finite(a) => {
                        let x = match a {
                            Arg::Float(f) => f64::from(*f),
                            Arg::Double(x) => *x,
                            _ => return Err(TypeError),
                        };
                        let s = if x.is_nan() {
                            "NaN"
                        } else if x > 0.0 {
                            if flags.plus { "+Infinity" } else { "Infinity" }
                        } else if flags.paren {
                            "(Infinity)"
                        } else {
                            "-Infinity"
                        };
                        pad_into(&mut out, s, width, flags.left, ' ', 0, admit)?;
                        continue;
                    }
                    Arg::Double(x) => Digits::of_f64(*x),
                    Arg::Float(x) => Digits::of_f32(*x),
                    Arg::Decimal(x) => Digits::parse(&x.to_string()),
                    _ => return Err(TypeError),
                };
                let neg = d.neg;
                let p = precision.unwrap_or(6);
                // Admit temporary fixed/scientific formatting buffers before allocating.
                let int_est = d.point.max(1) as u64;
                let work_est = (out.capacity() as u64)
                    .saturating_add(int_est.saturating_mul(4))
                    .saturating_add((p as u64).saturating_mul(4))
                    .saturating_add(256);
                admit(work_est)?;
                let body = match conv {
                    'f' => fixed(&d, p, flags.group),
                    'e' | 'E' => scientific(&d, p, conv == 'E'),
                    _ => {
                        // %g: `p` significant digits, in decimal notation from 10⁻⁴ up
                        // to 10^p
                        let p = p.max(1);
                        let r = d.round_sig(p as i64);
                        let m = if r.is_zero() { 0 } else { r.point - 1 };
                        let s = if (-4..p as i64).contains(&m) {
                            fixed(&d, (p as i64 - 1 - m) as usize, flags.group)
                        } else {
                            scientific(&d, p - 1, conv == 'G')
                        };
                        if conv == 'G' { s.to_uppercase() } else { s }
                    }
                };
                return_signed_into(&mut out, &body, neg, flags, width, admit)?;
                continue;
            }
            't' | 'T' => {
                let Arg::Date(dt) = arg else {
                    return Err(TypeError);
                };
                let s = date_conversion(dt, tconv.ok_or(TypeError)?)?;
                Cow::Owned(if conv == 'T' { s.to_uppercase() } else { s })
            }
            _ => return Err(TypeError),
        };
        let text: Cow<'_, str> = if conv.is_ascii_uppercase() && conv != 'T' {
            let up_len: usize = text
                .chars()
                .map(|ch| ch.to_uppercase().map(char::len_utf8).sum::<usize>())
                .sum();
            let temp_in = match &text {
                Cow::Owned(s) => s.capacity() as u64,
                Cow::Borrowed(_) => 0,
            };
            admit(
                (out.capacity() as u64)
                    .saturating_add(temp_in)
                    .saturating_add(up_len as u64),
            )?;
            let mut up = String::with_capacity(up_len);
            for ch in text.chars() {
                for uc in ch.to_uppercase() {
                    up.push(uc);
                }
            }
            Cow::Owned(up)
        } else {
            text
        };
        let temp_bytes = match &text {
            Cow::Owned(s) => s.capacity() as u64,
            Cow::Borrowed(_) => 0,
        };
        pad_into(&mut out, &text, width, flags.left, ' ', temp_bytes, admit)?;
    }
    Ok(out)
}

fn finite(a: &Arg<'_>) -> bool {
    match a {
        Arg::Double(x) => x.is_finite(),
        Arg::Float(x) => x.is_finite(),
        _ => true,
    }
}

fn truncate<'a>(s: Cow<'a, str>, precision: Option<usize>) -> Cow<'a, str> {
    match precision {
        Some(p) => {
            let cut = s
                .char_indices()
                .nth(p)
                .map_or(s.len(), |(byte_idx, _)| byte_idx);
            if cut == s.len() {
                s
            } else {
                match s {
                    Cow::Borrowed(st) => Cow::Borrowed(&st[..cut]),
                    Cow::Owned(mut st) => {
                        st.truncate(cut);
                        Cow::Owned(st)
                    }
                }
            }
        }
        None => s,
    }
}

fn pad_into(
    out: &mut String,
    s: &str,
    width: Option<usize>,
    left: bool,
    fill: char,
    live_temp: u64,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<()> {
    let n = s.chars().count();
    let pad_chars = width.map_or(0, |w| w.saturating_sub(n));
    let pad_bytes = pad_chars.checked_mul(fill.len_utf8()).ok_or(TypeError)?;
    let add_bytes = s.len().checked_add(pad_bytes).ok_or(TypeError)?;
    reserve_out(out, add_bytes, live_temp, admit)?;
    if left {
        out.push_str(s);
        for _ in 0..pad_chars {
            out.push(fill);
        }
    } else {
        for _ in 0..pad_chars {
            out.push(fill);
        }
        out.push_str(s);
    }
    Ok(())
}

/// Write a number's `digits` with its sign and the flags' padding directly into `out`.
fn return_signed_into(
    out: &mut String,
    digits: &str,
    neg: bool,
    flags: Flags,
    width: Option<usize>,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<()> {
    let (pre, post) = if neg {
        if flags.paren { ("(", ")") } else { ("-", "") }
    } else if flags.plus {
        ("+", "")
    } else if flags.space {
        (" ", "")
    } else {
        ("", "")
    };
    let chars = pre.len() + digits.chars().count() + post.len();
    let pad_chars = width.map_or(0, |w| w.saturating_sub(chars));
    let add_bytes = pre
        .len()
        .checked_add(digits.len())
        .and_then(|n| n.checked_add(post.len()))
        .and_then(|n| n.checked_add(pad_chars))
        .ok_or(TypeError)?;
    reserve_out(out, add_bytes, digits.len() as u64, admit)?;
    if flags.zero && pad_chars > 0 {
        out.push_str(pre);
        for _ in 0..pad_chars {
            out.push('0');
        }
        out.push_str(digits);
        out.push_str(post);
    } else if flags.left {
        out.push_str(pre);
        out.push_str(digits);
        out.push_str(post);
        for _ in 0..pad_chars {
            out.push(' ');
        }
    } else {
        for _ in 0..pad_chars {
            out.push(' ');
        }
        out.push_str(pre);
        out.push_str(digits);
        out.push_str(post);
    }
    Ok(())
}

/// `%f`: `p` digits after the point, rounded half up.
fn fixed(d: &Digits, p: usize, grouping: bool) -> String {
    let r = d.round_frac(p as i64);
    let (int, frac) = r.fixed(p);
    let int = if grouping { group(&int, ',', 3) } else { int };
    if p == 0 { int } else { format!("{int}.{frac}") }
}

/// `%e`: one digit, `p` after the point, and an exponent of at least two digits.
fn scientific(d: &Digits, p: usize, upper: bool) -> String {
    let r = d.round_sig(p as i64 + 1);
    let exp = if r.is_zero() { 0 } else { r.point - 1 };
    let mut mant = String::with_capacity(p + 1);
    for i in 0..=p as i64 {
        mant.push(char::from(b'0' + r.digit(i)));
    }
    let (first, rest) = mant.split_at(1);
    let e = if upper { 'E' } else { 'e' };
    let sign = if exp < 0 { '-' } else { '+' };
    if p == 0 {
        format!("{first}{e}{sign}{:02}", exp.abs())
    } else {
        format!("{first}.{rest}{e}{sign}{:02}", exp.abs())
    }
}

/// Java's `toString` of an argument (`%s`).
fn to_java_string<'a>(a: &'a Arg<'a>) -> Cow<'a, str> {
    match a {
        Arg::Integer(n) => Cow::Owned(n.to_string()),
        Arg::Decimal(d) => Cow::Owned(d.to_string()),
        Arg::Double(x) => Cow::Owned(java_double(*x, false)),
        Arg::Float(x) => Cow::Owned(java_double(f64::from(*x), true)),
        Arg::Bool(true) => Cow::Borrowed("true"),
        Arg::Bool(false) => Cow::Borrowed("false"),
        Arg::Str(s) => Cow::Borrowed(s.as_ref()),
        Arg::Date(dt) => Cow::Owned(date_conversion(dt, 'c').unwrap_or_default()),
    }
}

/// Java's `Double.toString`: decimal notation between 10⁻³ and 10⁷, else `d.dddE±n`.
fn java_double(x: f64, float: bool) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let d = if float {
        Digits::of_f32(x as f32)
    } else {
        Digits::of_f64(x)
    };
    let sign = if d.neg { "-" } else { "" };
    if d.is_zero() {
        return format!("{sign}0.0");
    }
    let m = d.point - 1;
    if (-3..7).contains(&m) {
        let frac = (d.digits.len() as i64 - d.point).max(1) as usize;
        let (int, f) = d.fixed(frac);
        format!("{sign}{int}.{f}")
    } else {
        let digits: String = d.digits.iter().map(|&b| char::from(b'0' + b)).collect();
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { "0" } else { rest };
        format!("{sign}{first}.{rest}E{m}")
    }
}

/// A `%t` conversion of a date-time, in UTC.
fn date_conversion(dt: &DateTime, c: char) -> EvalResult<String> {
    let utc = dt
        .adjust(Some(oxsdatatypes::TimezoneOffset::UTC))
        .ok_or(TypeError)?;
    let (y, mo, d) = (utc.year(), utc.month(), utc.day());
    let (h, mi) = (utc.hour(), utc.minute());
    let sec = utc.second();
    let whole = |d: Decimal| -> EvalResult<i64> {
        let i = oxsdatatypes::Integer::try_from(d.checked_floor().ok_or(TypeError)?)
            .map_err(|_| TypeError)?;
        Ok(i64::from(i))
    };
    let s = whole(sec)?;
    let millis = whole(
        sec.checked_sub(Decimal::from(s))
            .and_then(|f| f.checked_mul(Decimal::from(1000)))
            .ok_or(TypeError)?,
    )?;
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    // days since 1970-01-01, and the weekday (1970-01-01 was a Thursday)
    let days = days_from_civil(y, mo, d);
    let weekday = DAYS[((days % 7 + 7 + 3) % 7) as usize];
    let month = MONTHS[(mo - 1) as usize];
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    let epoch = days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + s;
    Ok(match c {
        'Y' => format!("{y:04}"),
        'y' => format!("{:02}", y.rem_euclid(100)),
        'C' => format!("{:02}", y.div_euclid(100)),
        'm' => format!("{mo:02}"),
        'd' => format!("{d:02}"),
        'e' => d.to_string(),
        'j' => format!("{:03}", days - days_from_civil(y, 1, 1) + 1),
        'B' => month.into(),
        'b' | 'h' => month[..3].into(),
        'A' => weekday.into(),
        'a' => weekday[..3].into(),
        'H' => format!("{h:02}"),
        'k' => h.to_string(),
        'I' => format!("{h12:02}"),
        'l' => h12.to_string(),
        'M' => format!("{mi:02}"),
        'S' => format!("{s:02}"),
        'L' => format!("{millis:03}"),
        'N' => format!("{:09}", millis * 1_000_000),
        'p' => if h < 12 { "am" } else { "pm" }.into(),
        'Z' => "UTC".into(),
        'z' => "+0000".into(),
        's' => epoch.to_string(),
        'Q' => (epoch * 1000 + millis).to_string(),
        'R' => format!("{h:02}:{mi:02}"),
        'T' => format!("{h:02}:{mi:02}:{s:02}"),
        'r' => format!(
            "{h12:02}:{mi:02}:{s:02} {}",
            if h < 12 { "AM" } else { "PM" }
        ),
        'D' => format!("{mo:02}/{d:02}/{:02}", y.rem_euclid(100)),
        'F' => format!("{y:04}-{mo:02}-{d:02}"),
        'c' => format!(
            "{} {} {d:02} {h:02}:{mi:02}:{s:02} UTC {y}",
            &weekday[..3],
            &month[..3]
        ),
        _ => return Err(TypeError),
    })
}

/// Days from 1970-01-01 to a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u8, d: u8) -> i64 {
    let (m, d) = (i64::from(m), i64::from(d));
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ------------------------------------------------------------- fn:format-number ----

/// The parts of a `DecimalFormat` pattern.
struct Pattern {
    prefix: String,
    suffix: String,
    neg: Option<(String, String)>,
    min_int: usize,
    group: usize,
    min_frac: usize,
    max_frac: usize,
    /// minimum exponent digits, for scientific notation
    exp: Option<usize>,
    /// the largest number of integer digits, for scientific notation
    max_int: usize,
    multiplier: i32,
}

/// Append the literal text a pattern character starts: a quoted text, `''` for a quote, or the
/// character itself, admitting growth before allocating.
fn push_literal_text(
    p: &str,
    c: char,
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    target: &mut String,
    other_bytes: u64,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<()> {
    if c != '\'' {
        reserve_out(target, c.len_utf8(), other_bytes, admit)?;
        target.push(c);
        return Ok(());
    }
    if chars.peek().map(|&(_, next)| next) == Some('\'') {
        chars.next();
        reserve_out(target, 1, other_bytes, admit)?;
        target.push('\'');
        return Ok(());
    }
    let start = chars.peek().map(|&(i, _)| i).unwrap_or(p.len());
    let mut end = start;
    for (i, q) in chars.by_ref() {
        if q == '\'' {
            break;
        }
        end = i + q.len_utf8();
    }
    let slice = &p[start..end];
    if !slice.is_empty() {
        reserve_out(target, slice.len(), other_bytes, admit)?;
        target.push_str(slice);
    }
    Ok(())
}

/// Split off the prefix, the number part (borrowed directly from `p`) and the suffix of one
/// subpattern, admitting affix buffer growth before allocating.
fn subpattern<'a>(
    p: &'a str,
    base_bytes: u64,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<(String, &'a str, String, i32)> {
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut num_range: Option<(usize, usize)> = None;
    let mut seen_e = false;
    let mut multiplier = 1;
    let mut stage = 0;
    let mut chars = p.char_indices().peekable();
    while let Some((idx, c)) = chars.next() {
        let special = matches!(c, '#' | '0' | ',' | '.' | 'E');
        if stage == 0 && special && c != 'E' {
            stage = 1;
        } else if stage == 1 && !(special || (seen_e && c.is_ascii_digit())) {
            stage = 2;
        }
        match stage {
            1 => {
                if c == 'E' {
                    seen_e = true;
                }
                let end = idx + c.len_utf8();
                match &mut num_range {
                    Some((_, e)) => *e = end,
                    None => num_range = Some((idx, end)),
                }
            }
            _ => {
                if c == '%' {
                    multiplier = 100;
                } else if c == '\u{2030}' {
                    multiplier = 1000;
                }
                if stage == 0 {
                    let other = base_bytes.saturating_add(suffix.capacity() as u64);
                    push_literal_text(p, c, &mut chars, &mut prefix, other, admit)?;
                } else {
                    let other = base_bytes.saturating_add(prefix.capacity() as u64);
                    push_literal_text(p, c, &mut chars, &mut suffix, other, admit)?;
                }
            }
        }
    }
    let Some((ns, ne)) = num_range else {
        return Err(TypeError);
    };
    Ok((prefix, &p[ns..ne], suffix, multiplier))
}

fn parse_pattern(
    picture: &str,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<Pattern> {
    let (pos, neg) = match picture.split_once(';') {
        Some((p, n)) => (p, Some(n)),
        None => (picture, None),
    };
    let (prefix, number, suffix, multiplier) = subpattern(pos, 0, admit)?;
    let pos_cap = (prefix.capacity() as u64).saturating_add(suffix.capacity() as u64);
    let neg = match neg {
        Some(n) => {
            let (np, _, ns, _) = subpattern(n, pos_cap, admit)?;
            Some((np, ns))
        }
        None => None,
    };
    let (mantissa, exp) = match number.split_once('E') {
        Some((m, e)) => {
            if e.is_empty() || !e.bytes().all(|b| b == b'0') {
                return Err(TypeError);
            }
            (m, Some(e.len()))
        }
        None => (number, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if frac.contains(',') {
        return Err(TypeError);
    }
    let group = match int.rfind(',') {
        Some(p) => int.len() - p - 1,
        None => 0,
    };
    let max_int = int.bytes().filter(|&b| b != b',').count();
    let mut min_int = int.bytes().filter(|&b| b == b'0').count();
    // `#.##` is `0.##` (DecimalFormat's applyPattern), and `.##` stays as it is
    if min_int == 0 && !frac.contains('0') && max_int > 0 && mantissa.contains('.') {
        min_int = 1;
    }
    let min_frac = frac.bytes().take_while(|&b| b == b'0').count();
    let max_frac = frac.len();
    Ok(Pattern {
        prefix,
        suffix,
        neg,
        min_int,
        group,
        min_frac,
        max_frac,
        exp,
        max_int,
        multiplier,
    })
}

/// A number for `fn:format-number`: integers exactly, other numbers as doubles (as
/// ARQ passes them to `DecimalFormat`).
pub enum FormatValue {
    Integer(i128),
    Double(f64),
}

/// The decimal separator, grouping separator and minus sign of a language tag, as
/// Java 21's CLDR data has them for the common languages; the root locale's for others.
fn symbols(locale: Option<&str>) -> (char, char, char) {
    let Some(tag) = locale else {
        return ('.', ',', '-');
    };
    if tag.len() == 5
        && matches!(tag.as_bytes()[2], b'-' | b'_')
        && tag[3..].eq_ignore_ascii_case("ch")
        && (tag[..2].eq_ignore_ascii_case("de") || tag[..2].eq_ignore_ascii_case("it"))
    {
        return ('.', '\u{2019}', '-');
    }
    let primary = tag.split(['-', '_']).next().unwrap_or("");
    if primary.len() > 3 || !primary.is_ascii() {
        return ('.', ',', '-');
    }
    let mut buf = [0u8; 3];
    for (dst, &b) in buf.iter_mut().zip(primary.as_bytes()) {
        *dst = b.to_ascii_lowercase();
    }
    let lang = std::str::from_utf8(&buf[..primary.len()]).unwrap_or("");
    match lang {
        "de" | "es" | "it" | "nl" | "pt" | "id" | "tr" | "da" | "el" | "ro" | "hr" | "sl" => {
            (',', '.', '-')
        }
        "fr" => (',', '\u{202f}', '-'),
        "sv" | "fi" | "nb" | "no" | "nn" => (',', '\u{a0}', '\u{2212}'),
        "ru" | "uk" | "pl" | "cs" | "sk" | "hu" | "bg" | "et" | "lv" | "lt" => (',', '\u{a0}', '-'),
        _ => ('.', ',', '-'),
    }
}

/// `fn:format-number(value, picture[, locale])` as ARQ computes it: Java's
/// `DecimalFormat` with the picture as its pattern and the symbols of the language tag
/// (the root locale's without one), rounding half to even.
#[cfg(test)]
pub fn format_number(v: FormatValue, picture: &str, locale: Option<&str>) -> EvalResult<String> {
    format_number_checked(v, picture, locale, &mut |_| Ok(()))
}

/// Like `format_number`, calling `admit(peak_bytes)` before allocating pattern and
/// formatting buffers.
pub fn format_number_checked(
    v: FormatValue,
    picture: &str,
    locale: Option<&str>,
    admit: &mut impl FnMut(u64) -> EvalResult<()>,
) -> EvalResult<String> {
    let p = parse_pattern(picture, admit)?;
    let (dec, sep, minus) = symbols(locale);
    let affixes_cap = (p.prefix.capacity() as u64)
        .saturating_add(p.suffix.capacity() as u64)
        .saturating_add(
            p.neg
                .as_ref()
                .map_or(0, |(np, ns)| (np.capacity() + ns.capacity()) as u64),
        );
    // Handle NaN and infinity before finite-number buffer estimation so infinity admits
    // only the parsed affixes plus the exact output string capacity.
    if let FormatValue::Double(x) = v {
        if x.is_nan() {
            admit(affixes_cap.saturating_add(3))?;
            return Ok("NaN".into());
        }
        let scaled = x * f64::from(p.multiplier);
        if scaled.is_infinite() {
            let (pre, suf, add_minus) = match (&p.neg, scaled < 0.0) {
                (Some((np, ns)), true) => (np.as_str(), ns.as_str(), false),
                (None, true) => (p.prefix.as_str(), p.suffix.as_str(), true),
                _ => (p.prefix.as_str(), p.suffix.as_str(), false),
            };
            let out_len = (if add_minus { minus.len_utf8() } else { 0 })
                .saturating_add(pre.len())
                .saturating_add('\u{221e}'.len_utf8())
                .saturating_add(suf.len());
            admit(affixes_cap.saturating_add(out_len as u64))?;
            let mut out = String::with_capacity(out_len);
            if add_minus {
                out.push(minus);
            }
            out.push_str(pre);
            out.push('\u{221e}');
            out.push_str(suf);
            return Ok(out);
        }
    }
    // Admit working digit, grouping, padding, and output buffers before formatting.
    // Engineering notation (`exp.is_some()` with optional integer digits) shifts the
    // mantissa by multiples of `max_int`, producing up to `max_int + 1` integer digits.
    let int_est = match p.exp {
        Some(_) => p.min_int.max(p.max_int).saturating_add(1).max(320) as u64,
        None => p.min_int.max(320) as u64,
    };
    let grouped_int_est = if p.exp.is_none() && p.group > 0 {
        int_est.saturating_add((int_est / p.group as u64).saturating_mul(sep.len_utf8() as u64))
    } else {
        int_est
    };
    let affixes = (p.prefix.len() as u64)
        .saturating_add(p.suffix.len() as u64)
        .saturating_add(
            p.neg
                .as_ref()
                .map_or(0, |(np, ns)| (np.len() + ns.len()) as u64),
        );
    let frac_est = p.max_frac.max(p.min_frac) as u64;
    let exp_est = p.exp.map_or(0, |e| {
        (e as u64)
            .saturating_add(minus.len_utf8() as u64)
            .saturating_add(24)
    });
    let body_len = grouped_int_est
        .saturating_add(frac_est)
        .saturating_add(exp_est)
        .saturating_add(8);
    // Peak during padding/grouping: `affixes_cap` + `raw_int`/`padded` + `grouped` + `frac` + `frac_out`.
    let peak_build = affixes_cap
        .saturating_add(int_est)
        .saturating_add(grouped_int_est)
        .saturating_add(frac_est.saturating_mul(2))
        .saturating_add(4096);
    // Peak during body or final affix assembly: `affixes_cap` + `affixes` + 2×`body_len`.
    let peak_final = affixes_cap
        .saturating_add(affixes)
        .saturating_add(body_len.saturating_mul(2))
        .saturating_add(4096);
    admit(peak_build.max(peak_final))?;
    let (neg, digits) = match v {
        FormatValue::Integer(n) => {
            let n = n.checked_mul(i128::from(p.multiplier)).ok_or(TypeError)?;
            (n < 0, Digits::parse(&n.unsigned_abs().to_string()))
        }
        FormatValue::Double(x) => {
            let x = x * f64::from(p.multiplier);
            let neg = x.is_sign_negative();
            // the exact binary value, rounded half to even below
            (neg, Digits::parse(&format!("{:.1100}", x.abs())))
        }
    };
    let body = match p.exp {
        None => {
            let r = round_half_even(&digits, digits.point + p.max_frac as i64);
            drop(digits);
            let (raw_int, frac) = r.fixed(p.max_frac);
            drop(r);
            let trimmed_int = raw_int.trim_start_matches('0');
            let pad = p.min_int.saturating_sub(trimmed_int.len());
            let mut padded = String::with_capacity(pad + trimmed_int.len());
            for _ in 0..pad {
                padded.push('0');
            }
            padded.push_str(trimmed_int);
            drop(raw_int);
            let trimmed_frac = frac.trim_end_matches('0');
            let mut frac_out = String::with_capacity(trimmed_frac.len().max(p.min_frac));
            frac_out.push_str(trimmed_frac);
            while frac_out.len() < p.min_frac {
                frac_out.push('0');
            }
            drop(frac);
            let int = if p.group == 0 {
                padded
            } else {
                let grouped = group(&padded, sep, p.group);
                drop(padded);
                grouped
            };
            if frac_out.is_empty() {
                int
            } else {
                let mut out = String::with_capacity(int.len() + dec.len_utf8() + frac_out.len());
                out.push_str(&int);
                out.push(dec);
                out.push_str(&frac_out);
                drop(int);
                drop(frac_out);
                out
            }
        }
        Some(min_exp) => {
            // the exponent is a multiple of the integer digits when there are optional
            // ones (engineering notation), else it leaves `min_int` digits before the point
            let sig = p.min_int + p.max_frac;
            let (int_digits, exp) = if digits.is_zero() {
                (p.min_int.max(1), 0)
            } else if p.max_int > p.min_int && p.max_int > 1 {
                let e = digits.point - 1;
                let step = p.max_int as i64;
                let e = e.div_euclid(step) * step;
                ((digits.point - e) as usize, e)
            } else {
                let lead = p.min_int.max(1) as i64;
                (lead as usize, digits.point - lead)
            };
            let keep = if p.max_int > p.min_int && p.max_int > 1 {
                (p.min_int.max(1) + p.max_frac) as i64
            } else {
                sig.max(1) as i64
            };
            let r = round_half_even(&digits, keep);
            drop(digits);
            let shifted = Digits {
                neg: false,
                digits: r.digits,
                point: r.point - exp,
            };
            let int_digits = int_digits.max(1);
            let (raw_int, frac) = shifted.fixed(p.max_frac);
            drop(shifted);
            let trimmed = raw_int.trim_start_matches('0');
            let pad = int_digits.saturating_sub(raw_int.len());
            let int = if pad == 0 && trimmed.is_empty() {
                drop(raw_int);
                "0".to_string()
            } else if pad == 0 && trimmed.len() == raw_int.len() {
                raw_int
            } else {
                let mut padded = String::with_capacity(pad + trimmed.len());
                for _ in 0..pad {
                    padded.push('0');
                }
                padded.push_str(trimmed);
                drop(raw_int);
                padded
            };
            let trimmed_frac = frac.trim_end_matches('0');
            let mut frac_out = String::with_capacity(trimmed_frac.len().max(p.min_frac));
            frac_out.push_str(trimmed_frac);
            while frac_out.len() < p.min_frac {
                frac_out.push('0');
            }
            drop(frac);
            let exp_digits = exp.unsigned_abs().to_string();
            let exp_pad = min_exp.saturating_sub(exp_digits.len());
            let exp_len = (if exp < 0 { minus.len_utf8() } else { 0 }) + exp_pad + exp_digits.len();
            let cap = int.len()
                + if frac_out.is_empty() {
                    0
                } else {
                    dec.len_utf8() + frac_out.len()
                }
                + 1
                + exp_len;
            let mut out = String::with_capacity(cap);
            out.push_str(&int);
            if !frac_out.is_empty() {
                out.push(dec);
                out.push_str(&frac_out);
            }
            out.push('E');
            if exp < 0 {
                out.push(minus);
            }
            for _ in 0..exp_pad {
                out.push('0');
            }
            out.push_str(&exp_digits);
            drop(int);
            drop(frac_out);
            out
        }
    };
    let (pre, suf, add_minus) = match (neg, &p.neg) {
        (true, Some((np, ns))) => (np.as_str(), ns.as_str(), false),
        (true, None) => (p.prefix.as_str(), p.suffix.as_str(), true),
        (false, _) => (p.prefix.as_str(), p.suffix.as_str(), false),
    };
    if pre.is_empty() && suf.is_empty() && !add_minus {
        return Ok(body);
    }
    let mut out = String::with_capacity(
        (if add_minus { minus.len_utf8() } else { 0 }) + pre.len() + body.len() + suf.len(),
    );
    if add_minus {
        out.push(minus);
    }
    out.push_str(pre);
    out.push_str(&body);
    out.push_str(suf);
    Ok(out)
}

/// Keep the first `keep` digits, rounding half to even.
fn round_half_even(d: &Digits, keep: i64) -> Digits {
    if keep >= d.digits.len() as i64 {
        return d.clone();
    }
    if keep < 0 {
        return Digits {
            neg: d.neg,
            digits: Vec::new(),
            point: 0,
        };
    }
    let k = keep as usize;
    let tail = &d.digits[k..];
    let up = match tail[0].cmp(&5) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => {
            tail[1..].iter().any(|&x| x != 0) || (k > 0 && d.digits[k - 1] % 2 == 1)
        }
    };
    if up {
        // half up from the truncation is the same as rounding up here
        let mut digits = d.digits[..k].to_vec();
        digits.push(9);
        let r = Digits {
            neg: d.neg,
            digits,
            point: d.point,
        };
        r.round_at(k as i64)
    } else {
        let mut digits = d.digits[..k].to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Digits {
            neg: d.neg,
            point: if digits.is_empty() { 0 } else { d.point },
            digits,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn f(fmt: &str, args: &[Arg]) -> String {
        sprintf(fmt, args).unwrap_or_else(|_| "<error>".into())
    }

    /// Java 21's `String.format` gives the same strings.
    #[test]
    fn sprintf_matches_java() {
        assert_eq!(
            f(
                "%5.2f|%d|%s|%x|%-4s|%e",
                &[
                    Arg::Decimal(Decimal::from_str("3.14159").unwrap()),
                    Arg::Integer(42),
                    Arg::Str("s".into()),
                    Arg::Integer(255),
                    Arg::Str("ab".into()),
                    Arg::Decimal(Decimal::from_str("12345.678").unwrap()),
                ]
            ),
            " 3.14|42|s|ff|ab  |1.234568e+04"
        );
        assert_eq!(f("%.2f", &[Arg::Double(0.125)]), "0.13");
        assert_eq!(f("%.2f", &[Arg::Double(1.005)]), "1.01");
        assert_eq!(f("%08.3f", &[Arg::Double(-3.5)]), "-003.500");
        assert_eq!(f("%,d", &[Arg::Integer(1234567)]), "1,234,567");
        assert_eq!(f("%+d %(d", &[Arg::Integer(5), Arg::Integer(-5)]), "+5 (5)");
        assert_eq!(
            f("%s %S", &[Arg::Double(1e10), Arg::Str("ab".into())]),
            "1.0E10 AB"
        );
        assert_eq!(f("%s", &[Arg::Double(3.0)]), "3.0");
        assert_eq!(
            f("%2$s %1$s", &[Arg::Str("a".into()), Arg::Str("b".into())]),
            "b a"
        );
        assert_eq!(f("%b %%", &[Arg::Bool(false)]), "false %");
        assert_eq!(f("%c", &[Arg::Integer(65)]), "<error>");
        assert_eq!(
            f(
                "%10.4s|%-6b|",
                &[Arg::Str("abcdef".into()), Arg::Bool(true)]
            ),
            "      abcd|true  |"
        );
        assert_eq!(
            f(
                "%x %X %#x %o",
                &[
                    Arg::Integer(255),
                    Arg::Integer(255),
                    Arg::Integer(255),
                    Arg::Integer(8)
                ]
            ),
            "ff FF 0xff 10"
        );
        assert_eq!(
            f(
                "%.1f|%e",
                &[
                    Arg::Decimal(Decimal::from_str("2.25").unwrap()),
                    Arg::Double(0.0)
                ]
            ),
            "2.3|0.000000e+00"
        );
        assert_eq!(f("%.3s", &[Arg::Str("abcdef".into())]), "abc");
        assert_eq!(f("%g", &[Arg::Double(0.0001234)]), "0.000123400");
        assert_eq!(f("%g", &[Arg::Double(123456789.0)]), "1.23457e+08");
        assert_eq!(f("%d", &[Arg::Double(1.5)]), "<error>");
        assert_eq!(f("%f", &[Arg::Integer(1)]), "<error>");
        assert_eq!(f("%s %s", &[Arg::Integer(1)]), "<error>");
        let dt = DateTime::from_str("2020-01-31T10:05:06.789Z").unwrap();
        assert_eq!(
            f("%tF %<tT %<tB %<tA %<tL", &[Arg::Date(dt)]),
            "2020-01-31 10:05:06 January Friday 789"
        );
    }

    fn n(picture: &str, v: FormatValue) -> String {
        format_number(v, picture, None).unwrap_or_else(|_| "<error>".into())
    }

    /// Java 21's `DecimalFormat` with `Locale.ROOT` gives the same strings.
    #[test]
    fn format_number_matches_java() {
        use FormatValue::*;
        assert_eq!(n("#,##0.00", Double(1234.5678)), "1,234.57");
        assert_eq!(n("0.00", Double(0.125)), "0.12");
        assert_eq!(n("0.00", Double(0.375)), "0.38");
        assert_eq!(n("#.##", Double(0.5)), "0.5");
        assert_eq!(n(".##", Double(0.5)), ".5");
        assert_eq!(n("#.00", Double(0.5)), ".50");
        assert_eq!(n("0.0", Double(f64::INFINITY * 2.0)), "\u{221e}");
        let de = format_number(Double(1234.5), "#,##0.00", Some("de"));
        assert_eq!(de.as_deref(), Ok("1.234,50"));
        let sv = format_number(Double(-12345.5), "#,##0.00", Some("sv"));
        assert_eq!(sv.as_deref(), Ok("\u{2212}12\u{a0}345,50"));
        assert_eq!(n("000", Integer(7)), "007");
        assert_eq!(n("#,###", Integer(1234567)), "1,234,567");
        assert_eq!(n("0.#", Double(-2.0)), "-2");
        assert_eq!(n("0.0%", Double(0.256)), "25.6%");
        assert_eq!(n("$#,##0.00;($#,##0.00)", Double(-1234.5)), "($1,234.50)");
        assert_eq!(n("0.###E0", Double(1234.0)), "1.234E3");
        assert_eq!(n("00.###E0", Double(0.00123)), "12.3E-4");
        assert_eq!(n("##0.#####E0", Double(12345.0)), "12.345E3");
        assert_eq!(n("'#'0", Integer(5)), "#5");
    }

    #[test]
    fn format_number_live_peak_stays_within_admitted_ceilings() {
        let cases: &[(&str, FormatValue, String, Option<&str>, u64)] = &[
            (
                "engineering-optional-width",
                FormatValue::Double(0.1),
                format!("{}0E0", "#".repeat(600_000)),
                None,
                1_433_600,
            ),
            (
                "grouped-fixed-fr",
                FormatValue::Double(1.1),
                format!("{},0.0", "0".repeat(100_000)),
                Some("fr"),
                849_920,
            ),
            (
                "exponent-padding-sv",
                FormatValue::Double(0.1),
                format!("0E{}", "0".repeat(50_000)),
                Some("sv"),
                112_640,
            ),
            (
                "pos-infinity-large-prefix",
                FormatValue::Double(f64::INFINITY),
                format!("'{}'0", "a".repeat(120_000)),
                None,
                300_000,
            ),
            (
                "neg-infinity-large-prefix",
                FormatValue::Double(f64::NEG_INFINITY),
                format!("'{}'0", "a".repeat(120_000)),
                None,
                300_000,
            ),
        ];

        for (label, value, picture, locale, ceiling) in cases {
            let v = match value {
                FormatValue::Integer(n) => FormatValue::Integer(*n),
                FormatValue::Double(x) => FormatValue::Double(*x),
            };
            let mut max_admitted = 0u64;
            let (res, stats) = crate::test_alloc::record_alloc_stats(|| {
                format_number_checked(v, picture, *locale, &mut |bytes| {
                    if bytes > *ceiling {
                        return Err(TypeError);
                    }
                    max_admitted = max_admitted.max(bytes);
                    Ok(())
                })
            });
            let out = res.unwrap_or_else(|_| {
                panic!("{label}: expected format_number_checked to fit within ceiling {ceiling}")
            });
            assert!(
                max_admitted <= *ceiling,
                "{label}: admitted {max_admitted} exceeded ceiling {ceiling}"
            );
            assert!(
                (stats.peak_live as u64) <= max_admitted,
                "{label}: live peak {} exceeded admitted {max_admitted} (ceiling {ceiling})",
                stats.peak_live
            );
            assert!(
                (stats.peak_live as u64) <= *ceiling,
                "{label}: live peak {} exceeded ceiling {ceiling}",
                stats.peak_live
            );
            if *label == "pos-infinity-large-prefix" {
                assert_eq!(out.len(), 120_000 + '\u{221e}'.len_utf8());
                assert!(out.ends_with('\u{221e}'));
            } else if *label == "neg-infinity-large-prefix" {
                assert_eq!(out.len(), 1 + 120_000 + '\u{221e}'.len_utf8());
                assert!(out.starts_with('-') && out.ends_with('\u{221e}'));
            }
        }

        // Under a 200,000 B ceiling, +inf with a 120,000 B prefix must refuse before allocating
        // the second 120 KB copy.
        let inf_picture = format!("'{}'0", "a".repeat(120_000));
        let (res, stats) = crate::test_alloc::record_alloc_stats(|| {
            format_number_checked(
                FormatValue::Double(f64::INFINITY),
                &inf_picture,
                None,
                &mut |bytes| {
                    if bytes > 200_000 {
                        return Err(TypeError);
                    }
                    Ok(())
                },
            )
        });
        assert!(res.is_err());
        assert!(
            stats.peak_live <= 200_000,
            "refused +inf exceeded 200,000 B ceiling: live peak {}",
            stats.peak_live
        );
    }
}
