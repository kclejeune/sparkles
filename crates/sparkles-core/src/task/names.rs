//! Names of files as people see them.

/// `name` with a `?` for each character that would move a terminal's cursor, reorder the
/// text around it or not show at all, such as an escape or a bidirectional override.
pub fn printable_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}' => '?',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

/// The last component of the path `name`, as [`printable_name`] shows it. Both `/` and `\`
/// separate components on every platform, since the name can come from another machine.
/// A name without a component is `unnamed`.
pub fn display_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).find(|part| !part.is_empty());
    printable_name(last.unwrap_or("unnamed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_name_has_no_directory_of_any_platform() {
        for (name, shown) in [
            ("a.ttl", "a.ttl"),
            ("/tmp/sparkles-upload-1/a.ttl", "a.ttl"),
            (r"C:\Users\ann\a.ttl", "a.ttl"),
            (r"C:\Users/ann\a.ttl", "a.ttl"),
            (r"\\host\share\a.ttl\", "a.ttl"),
            ("dir/", "dir"),
            ("<request body>", "<request body>"),
            ("données 漢字.nt", "données 漢字.nt"),
            ("", "unnamed"),
            (r"/\", "unnamed"),
        ] {
            assert_eq!(display_name(name), shown, "{name:?}");
        }
    }

    #[test]
    fn a_shown_name_cannot_control_the_text_around_it() {
        for c in [
            '\0',
            '\n',
            '\x1b',
            '\x7f',
            '\u{85}',
            '\u{ad}',
            '\u{61c}',
            '\u{200b}',
            '\u{200f}',
            '\u{2028}',
            '\u{202e}',
            '\u{2066}',
            '\u{2069}',
            '\u{feff}',
            '\u{e0041}',
        ] {
            assert_eq!(display_name(&format!("d/a{c}b.nt")), "a?b.nt", "{c:?}");
            assert_eq!(printable_name(&format!("d/a{c}b.nt")), "d/a?b.nt", "{c:?}");
        }
    }
}
