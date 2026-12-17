//! Formatting only some lines of a file
//!
//! The requested lines are first widened to whole statements, including all their
//! continuation lines, and several ranges of lines are merged where they overlap
//! or meet. Only these lines are laid out. They are indented like the code around
//! them, which may not be formatted.

use std::ops::Range;

use fortitude_linter::settings::FormatSettings;

use crate::{
    engine::{Edit, format_tree, parse},
    lines::widen_and_merge,
};

/// Format the statements on the given ranges of `lines` of `source` (numbered from
/// 0), which may be in any order and overlap. The edits are ordered and don't
/// overlap.
pub fn format_lines(source: &str, settings: &FormatSettings, lines: &[Range<usize>]) -> Vec<Edit> {
    format_windows(source, settings, lines, true)
}

fn format_windows(
    source: &str,
    settings: &FormatSettings,
    lines: &[Range<usize>],
    match_indent: bool,
) -> Vec<Edit> {
    let source_lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut offsets = vec![0];
    offsets.extend(source_lines.iter().scan(0, |end, line| {
        *end += line.len();
        Some(*end)
    }));
    let windows: Vec<Range<usize>> = widen_and_merge(&source_lines, lines)
        .into_iter()
        .map(|range| offsets[range.start]..offsets[range.end])
        .collect();
    if windows.is_empty() {
        return vec![];
    }
    format_tree(source, &parse(source), settings, &windows, match_indent)
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use fortitude_linter::settings::FormatSettings;

    use super::{format_lines, format_windows};
    use crate::{apply_edits, format_text};

    fn format_range(source: &str, lines: Range<usize>) -> String {
        format_ranges(source, &[lines])
    }

    fn format_ranges(source: &str, lines: &[Range<usize>]) -> String {
        let edits = format_lines(source, &FormatSettings::default(), lines);
        apply_edits(source, &edits)
    }

    const SOURCE: &str = "program p
integer :: i
do i = 1, 3
print *, i
end do
x=1
end program p
";

    /// `SOURCE` with the lines replaced
    fn with_lines(lines: &[(usize, &str)]) -> String {
        let mut result: Vec<&str> = SOURCE.lines().collect();
        for (i, line) in lines {
            result[*i] = line;
        }
        result.join("\n") + "\n"
    }

    /// Lines are indented like those around them
    #[test]
    fn single_line() {
        let expected = with_lines(&[(3, "  print *, i")]);
        assert_eq!(format_range(SOURCE, 3..4), expected);
        assert_eq!(format_range(SOURCE, 3..3), expected);
    }

    #[test]
    fn several_ranges() {
        let expected = with_lines(&[(3, "  print *, i"), (5, "x = 1")]);
        assert_eq!(format_ranges(SOURCE, &[5..6, 3..4]), expected);
        for ranges in [&[3..5, 4..6][..], &[3..4, 4..6], &[4..6, 3..5, 3..4]] {
            assert_eq!(format_ranges(SOURCE, ranges), format_range(SOURCE, 3..6));
        }
        assert_eq!(format_ranges(SOURCE, &[]), SOURCE);
    }

    #[test]
    fn whole_range_is_whole_file() {
        let settings = FormatSettings::default();
        let formatted = format_text(SOURCE, &settings);
        assert_eq!(format_range(SOURCE, 0..usize::MAX), formatted);
        let whole = 0..usize::MAX;
        assert_eq!(
            format_lines(&formatted, &settings, std::slice::from_ref(&whole)),
            vec![]
        );
    }

    #[test]
    fn widens_to_continued_statement() {
        let source = "program p
x = 1 + &
2 + &
! comment
3
y=2
end program p
";
        // Only the middle of the statement is in the range
        assert_eq!(
            format_range(source, 2..3),
            "program p
x = 1 + &
  2 + &
  ! comment
  3
y=2
end program p
"
        );
    }

    /// Only the lines of the range change within a parse error, and those around it
    #[test]
    fn within_parse_error() {
        let source = "program p\n  x = (1\n   ) ) y   +\n z  = (\nend program p\n";
        for line in 0..5 {
            let formatted = format_range(source, line..line + 1);
            let (before, after): (Vec<_>, Vec<_>) =
                (source.lines().collect(), formatted.lines().collect());
            assert_eq!(before.len(), after.len());
            for i in (0..5).filter(|&i| i != line) {
                assert_eq!(before[i], after[i]);
            }
        }
    }

    /// The code around the range has another indentation than the settings
    #[test]
    fn matches_indentation() {
        let source = "\
module m
contains
subroutine s
    integer :: i
    do i = 1, 3
  x=i
        if (a) then
 y=i
  do j=1,2
 z=j
   end do
        end if
    end do
      x=1
end subroutine s
end module m
";
        // A single line in a block
        let formatted = format_range(source, 5..6);
        assert_eq!(formatted, source.replace("  x=i", "        x = i"));
        // Nested blocks
        assert_eq!(
            format_range(source, 5..12),
            "\
module m
contains
subroutine s
    integer :: i
    do i = 1, 3
        x = i
        if (a) then
            y = i
            do j = 1, 2
                z = j
            end do
        end if
    end do
      x=1
end subroutine s
end module m
"
        );
        // The code before is closer than the code after
        let formatted = format_range(source, 13..14);
        assert_eq!(formatted, source.replace("      x=1", "    x = 1"));
    }

    #[test]
    fn matches_code_after_range() {
        let source = "program p\nx=1\n     y = 2\nend program p\n";
        assert_eq!(
            format_range(source, 1..2),
            source.replace("x=1", "     x = 1")
        );
    }

    /// Formatting lines of a formatted file doesn't change them
    #[test]
    fn formatted_lines_unchanged() {
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/fixtures/format");
        let settings = FormatSettings {
            indent_width: 3,
            ..FormatSettings::default()
        };
        for entry in std::fs::read_dir(fixtures).unwrap() {
            let path = entry.unwrap().path();
            let source = std::fs::read_to_string(&path).unwrap();
            let formatted = format_text(&source, &settings);
            for line in 0..formatted.lines().count() {
                let range = line..line + 1;
                let edits = format_lines(&formatted, &settings, std::slice::from_ref(&range));
                assert_eq!(edits, vec![], "{}:{}", path.display(), line + 1);
            }
        }
    }

    /// Apart from their indentation, formatting each line in turn gives the same
    /// result as formatting the whole file
    #[test]
    fn line_by_line_matches_whole_file() {
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/test/fixtures/format");
        let settings = FormatSettings {
            line_length: 60,
            ..FormatSettings::default()
        };
        let mut checked = 0;
        for entry in std::fs::read_dir(fixtures).unwrap() {
            let path = entry.unwrap().path();
            let source = std::fs::read_to_string(&path).unwrap();
            let expected = format_text(&source, &settings);

            // From the last line, so that edits don't move the lines left
            let mut text = source.clone();
            for line in (0..source.lines().count()).rev() {
                let range = line..line + 1;
                let edits = format_windows(&text, &settings, std::slice::from_ref(&range), false);
                text = apply_edits(&text, &edits);
            }
            assert_eq!(text, expected, "{}", path.display());
            checked += 1;
        }
        assert!(checked > 30);
    }
}
