//! What can be said about the lines of a source without parsing it.

use std::ops::Range;

/// Result of scanning a single physical line of free-form Fortran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LineScan {
    /// Byte index at which a trailing comment starts (or the line length)
    pub code_end: usize,
    /// Delimiter of a string literal still open at the end of the line
    pub open_string: Option<char>,
}

/// Scan `line` for string literals and comments. `in_string` is the
/// delimiter of a string literal continued from the previous line.
pub(crate) fn scan_line(line: &str, in_string: Option<char>) -> LineScan {
    let mut in_string = in_string;
    let mut chars = line.char_indices().peekable();
    while let Some((pos, c)) = chars.next() {
        match in_string {
            Some(delim) if c == delim => {
                // A doubled delimiter is an escaped delimiter
                if chars.peek().is_some_and(|&(_, next)| next == delim) {
                    chars.next();
                } else {
                    in_string = None;
                }
            }
            Some(_) => {}
            None if c == '"' || c == '\'' => in_string = Some(c),
            None if c == '!' => {
                return LineScan {
                    code_end: pos,
                    open_string: None,
                };
            }
            None => {}
        }
    }
    LineScan {
        code_end: line.len(),
        // A string literal can only be continued with a trailing '&', otherwise
        // it is unterminated (e.g. because of a fypp expression with quotes)
        open_string: in_string.filter(|_| line.trim_end().ends_with('&')),
    }
}

/// Widen each of `ranges` to include the whole statements on its lines, and
/// merge those that overlap or meet, returning them in order
pub(crate) fn widen_and_merge(lines: &[&str], ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut widened: Vec<_> = ranges
        .iter()
        .map(|range| widen_to_statements(lines, range.clone()))
        .collect();
    widened.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(widened.len());
    for range in widened {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Widen `lines` to include the whole statements on these lines
fn widen_to_statements(lines: &[&str], range: Range<usize>) -> Range<usize> {
    let continued = continued_lines(lines);
    let start = range.start.min(lines.len());
    let end = range.end.clamp(start, lines.len());

    let start = (0..start)
        .rev()
        .find(|&line| !continued[line])
        .map_or(0, |line| line + 1);
    let end = (end.max(start + 1).min(lines.len())..lines.len())
        .find(|&line| !continued[line - 1])
        .unwrap_or(lines.len());
    start..end.max(start)
}

/// For each line, whether the statement on it continues on the next line. This
/// is the case if the line ends with `&`, outside of comments, or if it is a
/// comment or blank line within a continued statement.
fn continued_lines(lines: &[&str]) -> Vec<bool> {
    continuation(lines).iter().map(|c| c.continued).collect()
}

/// How a line relates to the statements continued around it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Continuation {
    /// The statement on this line continues on the next line
    continued: bool,
    /// This line starts within a character context continued from the
    /// previous line
    in_string: bool,
}

fn continuation(lines: &[&str]) -> Vec<Continuation> {
    let mut result = Vec::with_capacity(lines.len());
    // Whether the previous line was continued, and the quote of a character
    // context it was continued in
    let mut previous = false;
    let mut open_quote = None;

    for line in lines {
        let in_string = open_quote.is_some();
        let mut chars = line.trim_start().chars().peekable();
        // Like comments, preprocessor directives don't end a continued statement
        if open_quote.is_none() && chars.peek() == Some(&'#') {
            result.push(Continuation {
                continued: previous,
                in_string,
            });
            continue;
        }
        if open_quote.is_some() && chars.peek() == Some(&'&') {
            chars.next();
        }

        let mut quote = open_quote;
        let mut last = None;
        while let Some(c) = chars.next() {
            match quote {
                Some(q) if c == q => {
                    // A doubled quote is an escaped quote
                    if chars.peek() == Some(&q) {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
                Some(_) => {}
                None if c == '!' => break,
                None if c == '\'' || c == '"' => quote = Some(c),
                None => {}
            }
            if !c.is_whitespace() {
                last = Some(c);
            }
        }

        let is_continued = match last {
            Some(c) => c == '&',
            // Comment and blank lines don't end a continued statement
            None => previous,
        };
        open_quote = if is_continued { quote } else { None };
        previous = is_continued;
        result.push(Continuation {
            continued: is_continued,
            in_string,
        });
    }
    result
}

/// `source` with the strings continued on a line without a '&' at its start joined,
/// which the grammar can't parse. The '&' and the line break are replaced by
/// blanks, so that positions stay the same. `None` if there are no such strings.
pub(crate) fn join_invalid_strings(source: &str) -> Option<String> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut joined = false;
    let mut result = String::with_capacity(source.len());
    for (i, next) in continuation(&lines).iter().enumerate() {
        let line = lines[i];
        if next.in_string
            && !line.trim_start().starts_with('&')
            && let Some(ampersand) = result.rfind('&')
        {
            let blanks = result.len() - ampersand;
            result.truncate(ampersand);
            result.extend(std::iter::repeat_n(' ', blanks));
            joined = true;
        }
        result.push_str(line);
    }
    joined.then_some(result)
}

/// Whether a source with parse errors is in fixed form: it has a line with only
/// a 'C' in the first column, or one followed by a word, as in 'C Comment'. In free
/// form, a statement can't start like that.
pub(crate) fn is_fixed_form(source: &str) -> bool {
    let mut continued = false;
    source.lines().any(|line| {
        let is_comment = !continued
            && line.strip_prefix(['C', 'c']).is_some_and(|rest| {
                let text = rest.trim_start();
                text.is_empty()
                    || (text.len() < rest.len() && text.starts_with(char::is_alphanumeric))
            });
        continued = line.trim_end().ends_with('&');
        is_comment
    })
}

#[cfg(test)]
mod tests {
    use super::{continued_lines, join_invalid_strings, scan_line};

    #[test]
    fn scan_bang_in_string() {
        let scan = scan_line(r#"print *, "a ! b", 'c'' ! d' ! comment"#, None);
        assert_eq!(scan.code_end, 28);
        assert_eq!(scan.open_string, None);

        let scan = scan_line(r#"   &mark! and &"#, Some('"'));
        assert_eq!(scan.code_end, 15);
        assert_eq!(scan.open_string, Some('"'));
    }

    #[test]
    fn scan_unterminated_string() {
        let scan = scan_line(
            r#"write(*,*) 'Condition: ${cond.replace("'", "''")}$'"#,
            None,
        );
        assert_eq!(scan.open_string, None);
    }

    #[test]
    fn continuation_lines() {
        let lines = [
            "x = 'a & b' ! c &\n",
            "y = 'abc &\n",
            "  &def ! not a comment &\n",
            "  &ghi' &\n",
            "\n",
            "! comment\n",
            "  + 1\n",
            "#ifdef X\n",
            "z = 'it''s' &\n",
            "#ifdef Y\n",
            "  // 's'\n",
        ];
        assert_eq!(
            continued_lines(&lines),
            vec![
                false, true, true, true, true, true, false, false, true, true, false
            ]
        );
    }

    #[test]
    fn invalid_strings() {
        assert_eq!(
            join_invalid_strings("x = 'a &\nb &\n  &c'\ny = 'd&'\n").as_deref(),
            Some("x = 'a   b &\n  &c'\ny = 'd&'\n")
        );
        assert_eq!(join_invalid_strings("x = 'a &\n  &c' &\n + 1\n"), None);
    }
}
