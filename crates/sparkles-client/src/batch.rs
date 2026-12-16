//! Lexical boundaries for a batch entry. The server parses the complete request,
//! including dataset prefixes and declarations shared by subsequent entries.

fn trivia(mut text: &str) -> &str {
    loop {
        text = text.trim_start_matches([' ', '\t', '\n', '\r']);
        if !text.starts_with('#') {
            return text;
        }
        text = &text[text.find(['\n', '\r']).unwrap_or(text.len())..];
    }
}

fn iri_end(text: &str) -> Option<usize> {
    for (i, c) in text.char_indices().skip(1) {
        match c {
            '>' => return Some(i + 1),
            '\0'..=' ' | '<' | '"' | '{' | '}' | '|' | '^' | '`' => return None,
            _ => {}
        }
    }
    None
}

fn string_end(text: &str, quote: u8) -> Option<usize> {
    let n = if text.as_bytes().starts_with(&[quote; 3]) {
        3
    } else {
        1
    };
    let mut i = n;
    while let Some(&b) = text.as_bytes().get(i) {
        if text.as_bytes()[i..].starts_with(&text.as_bytes()[..n]) {
            return Some(i + n);
        }
        if n == 1 && matches!(b, b'\n' | b'\r') {
            return None;
        }
        i += if b == b'\\' { 2 } else { 1 };
    }
    None
}

/// Preserve the documented multi-operation form of update(). A separator must
/// never complete an open group or land inside a comment, string or IRI.
pub(super) fn entry(text: &str, first: bool) -> Option<&str> {
    let mut rest = trivia(text);
    if first {
        loop {
            let word = rest.split(|c: char| !c.is_ascii_alphabetic()).next()?;
            match word.to_ascii_uppercase().as_str() {
                "PREFIX" | "BASE" => {
                    rest = trivia(&rest[word.len()..]);
                    if word.eq_ignore_ascii_case("prefix") {
                        let (label, tail) = rest.split_once(':')?;
                        // Before the first colon the blank-node label grammar
                        // differs from PN_PREFIX only in its initial digit or '_'.
                        if !label.is_empty()
                            && (label.starts_with(|c: char| c == '_' || c.is_ascii_digit())
                                || oxrdf::BlankNodeRef::new(label).is_err())
                        {
                            return None;
                        }
                        rest = trivia(tail);
                    }
                    if !rest.starts_with('<') {
                        return None;
                    }
                    rest = trivia(&rest[iri_end(rest)?..]);
                }
                "VERSION" => {
                    rest = trivia(&rest[word.len()..]);
                    let quote = *rest.as_bytes().first()?;
                    if !matches!(quote, b'\'' | b'"') {
                        return None;
                    }
                    rest = trivia(&rest[string_end(rest, quote)?..]);
                }
                _ => break,
            }
        }
    }
    let mut closing = Vec::new();
    let mut need_operation = true;
    while !rest.is_empty() {
        let b = rest.as_bytes()[0];
        if need_operation {
            let word = rest.split(|c: char| !c.is_ascii_alphabetic()).next()?;
            match word.to_ascii_uppercase().as_str() {
                "LOAD" | "CLEAR" | "DROP" | "ADD" | "MOVE" | "COPY" | "CREATE" | "INSERT"
                | "DELETE" | "WITH" => {}
                _ => return None,
            }
            need_operation = false;
        }
        let mut advance = 1;
        match b {
            b'\'' | b'"' => advance = string_end(rest, b)?,
            b'<' => advance = iri_end(rest).unwrap_or(1), // comparison or triple term
            b'\\' => advance += rest[1..].chars().next()?.len_utf8(),
            b'{' => closing.push(b'}'),
            b'(' => closing.push(b')'),
            b'[' => closing.push(b']'),
            b'}' | b')' | b']' if closing.pop() != Some(b) => return None,
            b';' if closing.is_empty() => {
                if trivia(&rest[1..]).is_empty() {
                    return Some(text[..text.len() - rest.len()].trim_end());
                }
                need_operation = true;
            }
            _ => advance = rest.chars().next()?.len_utf8(),
        }
        rest = trivia(&rest[advance..]);
    }
    (!need_operation && closing.is_empty()).then_some(text.trim_end())
}
