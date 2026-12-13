use super::work::{ParseError::Invalid, ParseResult, Work};
use std::net::Ipv6Addr;

// Namespace names use the ASCII subset of oxiri's non-resolving IriRef parser.
// Keep the authority probe and host rescan in separate states, as oxiri does.
pub(super) fn namespace_uri<W: Work>(s: &str, absolute: bool, work: &mut W) -> ParseResult<(), W> {
    if s.is_empty() {
        return Ok(());
    }
    if !W::CONTROLLED {
        return match oxiri::IriRef::parse(s) {
            Ok(iri) if s.is_ascii() && (!absolute || iri.is_absolute()) => Ok(()),
            _ => Err(Invalid),
        };
    }
    let mut uri = Uri {
        rest: s.as_bytes(),
        work,
    };
    let has_scheme = uri.scheme()?;
    if absolute && !has_scheme {
        return Err(Invalid);
    }
    if uri.consume(b"//") {
        uri.authority()?;
    } else if !has_scheme && !uri.rest.starts_with(b"/") {
        uri.until(b"/?#", |b| unreserved_or_sub_delim(b) || b == b'@')?;
    }
    uri.until(b"?#", |b| path_char(b) || b == b'/')?;
    if uri.consume(b"?") {
        uri.until(b"#", query_char)?;
    }
    if uri.consume(b"#") {
        uri.until(b"", query_char)?;
    }
    Ok(())
}

struct Uri<'s, 'w, W> {
    rest: &'s [u8],
    work: &'w mut W,
}

impl<W: Work> Uri<'_, '_, W> {
    fn consume(&mut self, prefix: &[u8]) -> bool {
        if let Some(rest) = self.rest.strip_prefix(prefix) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn take(&mut self) -> ParseResult<u8, W> {
        let (&byte, rest) = self.rest.split_first().ok_or(Invalid)?;
        self.work.step(1)?;
        self.rest = rest;
        Ok(byte)
    }

    fn scheme(&mut self) -> ParseResult<bool, W> {
        if !self.rest.first().is_some_and(u8::is_ascii_alphabetic) {
            return Ok(false);
        }
        let start = self.rest;
        while self
            .rest
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            self.take()?;
        }
        if self.consume(b":") {
            return Ok(true);
        }
        self.rest = start;
        Ok(false)
    }

    fn until(&mut self, stops: &[u8], allowed: impl Fn(u8) -> bool) -> ParseResult<(), W> {
        while self.rest.first().is_some_and(|b| !stops.contains(b)) {
            let b = self.take()?;
            if !allowed(b)
                && (b != b'%'
                    || !self.take()?.is_ascii_hexdigit()
                    || !self.take()?.is_ascii_hexdigit())
            {
                return Err(Invalid);
            }
        }
        Ok(())
    }

    fn authority(&mut self) -> ParseResult<(), W> {
        let start = self.rest;
        self.until(b"@[/#?", |b| unreserved_or_sub_delim(b) || b == b':')?;
        if !self.consume(b"@") {
            self.rest = start;
        }
        if self.consume(b"[") {
            self.ip_literal()?;
            if self.rest.first().is_some_and(|b| !b":/?#".contains(b)) {
                return Err(Invalid);
            }
        } else {
            self.until(b":/?#", unreserved_or_sub_delim)?;
        }
        if self.consume(b":") {
            while self.rest.first().is_some_and(|b| !b"/?#".contains(b)) {
                if !self.take()?.is_ascii_digit() {
                    return Err(Invalid);
                }
            }
        }
        Ok(())
    }

    fn ip_literal(&mut self) -> ParseResult<(), W> {
        if self.consume(b"v") || self.consume(b"V") {
            if !self.take()?.is_ascii_hexdigit() {
                return Err(Invalid);
            }
            while self.rest.first().is_some_and(u8::is_ascii_hexdigit) {
                self.take()?;
            }
            if !self.consume(b".") || self.rest.starts_with(b"]") {
                return Err(Invalid);
            }
            loop {
                match self.take()? {
                    b']' => return Ok(()),
                    b':' => {}
                    b if unreserved_or_sub_delim(b) => {}
                    _ => return Err(Invalid),
                }
            }
        }
        let start = self.rest;
        // The longest IPv6 spelling has six four-digit groups and a dotted quad.
        // Bound the standard library parser's input by that grammar maximum.
        for len in 0..=45 {
            if self.take()? == b']' {
                let ip = std::str::from_utf8(&start[..len]).map_err(|_| Invalid)?;
                return ip.parse::<Ipv6Addr>().map(|_| ()).map_err(|_| Invalid);
            }
        }
        Err(Invalid)
    }
}

fn unreserved_or_sub_delim(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'-'
                | b'.'
                | b';'
                | b'='
                | b'_'
                | b'~'
        )
}

fn path_char(b: u8) -> bool {
    unreserved_or_sub_delim(b) || matches!(b, b':' | b'@')
}

fn query_char(b: u8) -> bool {
    path_char(b) || matches!(b, b'/' | b'?')
}
