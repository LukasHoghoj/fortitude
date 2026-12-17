//! Where to split strings, comments, and lines at blanks.

use crate::lines::scan_line;

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// For each byte of `line`, the delimiter of the string literal it is part of
/// (excluding the delimiters themselves). `in_string` is the delimiter of a
/// string literal continued from the previous line.
fn string_contents(line: &str, in_string: Option<char>) -> Vec<Option<char>> {
    let bytes = line.as_bytes();
    let mut states = vec![None; bytes.len()];
    let mut in_string = in_string.map(|c| c as u8);
    let mut pos = 0;
    while pos < bytes.len() {
        let c = bytes[pos];
        match in_string {
            Some(delim) if c == delim => {
                if bytes.get(pos + 1) == Some(&delim) {
                    // Escaped delimiter
                    states[pos] = Some(delim as char);
                    states[pos + 1] = Some(delim as char);
                    pos += 1;
                } else {
                    in_string = None;
                }
            }
            Some(delim) => states[pos] = Some(delim as char),
            None if c == b'"' || c == b'\'' => in_string = Some(c),
            None if c == b'!' => break,
            None => {}
        }
        pos += 1;
    }
    states
}

/// Find a position within a string literal of `line` at which the string can
/// be continued on the next line ('...&' / '&...'), with the first part
/// `line[..pos]` not longer than `max_pos`. Prefer splitting after
/// whitespace, unless that leaves less than half of the line.
pub(crate) fn find_string_split(
    line: &str,
    max_pos: usize,
    in_string: Option<char>,
) -> Option<usize> {
    let states = string_contents(line, in_string);
    let bytes = line.as_bytes();
    let min_pos = indent_of(line) + 1;
    let mut best = None;
    for pos in (min_pos..=max_pos.min(states.len().saturating_sub(1))).rev() {
        // Both neighbours must be ordinary characters of the string
        let (Some(delim), Some(_)) = (states[pos], states[pos - 1]) else {
            continue;
        };
        let ordinary = |c: u8| c != delim as u8 && c != b'&';
        if !ordinary(bytes[pos]) || !ordinary(bytes[pos - 1]) || !line.is_char_boundary(pos) {
            continue;
        }
        let best = *best.get_or_insert(pos);
        if bytes[pos - 1] == b' ' {
            if pos >= best / 2 {
                return Some(pos);
            }
            break;
        }
    }
    best
}

/// Find the last blank outside of string literals and comments at which
/// `line` can be broken, so that the first part followed by ' &' is not longer
/// than `line_length`. The part after the break must contain code, and the
/// blank must be `allowed`.
pub(crate) fn find_blank_split(
    line: &str,
    line_length: usize,
    in_string: Option<char>,
    allowed: impl Fn(usize) -> bool,
) -> Option<usize> {
    let scan = scan_line(line, in_string);
    let code = line[..scan.code_end].trim_end();
    // Don't separate a trailing '&' from the code in front of it
    let code = match scan.open_string {
        Some(_) => return None,
        None => code.strip_suffix('&').unwrap_or(code).trim_end(),
    };
    let states = string_contents(line, in_string);
    let bytes = code.as_bytes();
    let min_pos = indent_of(line) + 1;
    let max_pos = line_length
        .saturating_sub(2)
        .min(code.len().saturating_sub(1));
    (min_pos..=max_pos).rev().find(|&pos| {
        bytes[pos] == b' '
            && states[pos].is_none()
            && !code[..pos].trim_end().ends_with('&')
            // Keep statements following ';' on the line
            && !code[..pos].trim_end().ends_with(';')
            && !code[pos..].trim().is_empty()
            && allowed(pos)
    })
}

/// Comments that must not be wrapped: compiler and OpenMP/OpenACC directives
/// (`!$omp`, `!$`, `!DIR$`, ...), '!&' and `! allow(...)` comments
fn is_unsplittable_comment(comment: &str) -> bool {
    let Some(rest) = comment.strip_prefix('!') else {
        return true;
    };
    let word: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    rest.starts_with('$')
        || rest.starts_with('&')
        || rest[word.len()..].starts_with('$')
        || rest.trim_start().starts_with("allow(")
}

/// Wrap the comment `line` at whitespace so that each part fits within
/// `line_length`. The comment marker (e.g. '! ', '!> ') is repeated on every
/// part, and the indentation kept. Returns None if the comment must not or
/// can't be split.
pub(crate) fn split_comment(line: &str, line_length: usize) -> Option<Vec<String>> {
    let indent = &line[..indent_of(line)];
    let comment = line.trim();
    if is_unsplittable_comment(comment) {
        return None;
    }

    let marker_len = comment.chars().take_while(|&c| c == '!').count();
    let marker_len = marker_len
        + usize::from(matches!(
            comment[marker_len..].chars().next(),
            Some('<' | '>')
        ));
    let prefix_len = comment.len() - comment[marker_len..].trim_start().len();
    let first_prefix = &comment[..prefix_len];
    let prefix = if prefix_len > marker_len {
        first_prefix.to_string()
    } else {
        format!("{first_prefix} ")
    };

    let width = line_length.checked_sub(indent.len() + prefix.len())?;
    if width < 10 {
        return None;
    }

    let mut text = &comment[prefix_len..];
    let mut parts = vec![];
    while text.len() > width {
        let Some(pos) = text[..=width].rfind(' ').filter(|&p| p > 0) else {
            break;
        };
        parts.push(text[..pos].trim_end());
        text = text[pos..].trim_start();
    }
    if parts.is_empty() {
        return None;
    }
    parts.push(text);

    Some(
        parts
            .into_iter()
            .enumerate()
            .map(|(i, part)| {
                let prefix = if i == 0 { first_prefix } else { &prefix };
                format!("{indent}{prefix}{part}")
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::{find_blank_split, find_string_split, split_comment};

    #[test]
    fn string_split() {
        let line =
            r#"  print *, "short", "this one has a bang! and ""escaped quotes"" intact", 42"#;
        let pos = find_string_split(line, 49, None).unwrap();
        assert_eq!(
            &line[..pos],
            r#"  print *, "short", "this one has a bang! "#
        );
        // Not between the two quotes of an escaped one
        assert_eq!(find_string_split(r#"x = "a""""b""#, 8, None), None);
        assert_eq!(
            find_string_split("a_long_name = other_name", 12, None),
            None
        );
    }

    #[test]
    fn blank_split() {
        let line = "  a = b + 'c d e' ! f g";
        assert_eq!(find_blank_split(line, 20, None, |_| true), Some(9));
        assert_eq!(find_blank_split(line, 20, None, |pos| pos < 9), Some(7));
        assert_eq!(find_blank_split("a = 1; b = 2", 9, None, |_| true), Some(3));
    }

    #[test]
    fn comment_split() {
        assert_eq!(
            split_comment("  !> some words to be wrapped", 20).unwrap(),
            ["  !> some words to", "  !> be wrapped"]
        );
        for kept in [
            "!$omp parallel do private(i, j)",
            "! allow(C001, C002, C003)",
            "!averyveryverylongword",
        ] {
            assert_eq!(split_comment(kept, 20), None);
        }
    }
}
