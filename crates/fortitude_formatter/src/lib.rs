//! The Fortitude formatter, see `DESIGN.md`

mod branches;
mod engine;
mod lines;
mod preprocessor;
mod range;
mod split;
mod wrap;

use std::{
    io::{self, Write},
    ops::Range,
    path::Path,
};

use fortitude_linter::settings::FormatSettings;

pub use engine::{Edit, apply_edits};
pub use range::format_lines;

/// The edits formatting `source`, in order
pub fn format_edits(source: &str, settings: &FormatSettings) -> Vec<Edit> {
    let window = 0..source.len();
    engine::format_tree(
        source,
        &engine::parse(source),
        settings,
        std::slice::from_ref(&window),
        false,
    )
}

/// Format `source`, keeping its line endings. Unless it is empty, the result ends
/// with a line ending.
pub fn format_text(source: &str, settings: &FormatSettings) -> String {
    apply_edits(source, &format_edits(source, settings))
}

/// Format `source`, or only the given ranges of `lines` of it (numbered from
/// 0), keeping its line endings
pub fn format_text_or_lines(
    source: &str,
    settings: &FormatSettings,
    lines: Option<&[Range<usize>]>,
) -> String {
    match lines {
        Some(lines) => apply_edits(source, &format_lines(source, settings, lines)),
        None => format_text(source, settings),
    }
}

/// Format an individual file, or only the given ranges of `lines` of it
/// (numbered from 0), writing the result to `output`
pub fn format_file(
    file: &Path,
    settings: &FormatSettings,
    lines: Option<&[Range<usize>]>,
    output: &mut impl Write,
) -> io::Result<()> {
    let source = std::fs::read_to_string(file)?;
    output.write_all(format_text_or_lines(&source, settings, lines).as_bytes())
}

/// Format an individual file in place, or only the given ranges of `lines` of
/// it (numbered from 0). The file is only written if formatting changes it.
/// Returns whether the file was changed.
pub fn format_file_in_place(
    file: &Path,
    settings: &FormatSettings,
    lines: Option<&[Range<usize>]>,
) -> io::Result<bool> {
    let source = std::fs::read_to_string(file)?;
    let formatted = format_text_or_lines(&source, settings, lines);
    if formatted == source {
        return Ok(false);
    }
    std::fs::write(file, formatted)?;
    Ok(true)
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use fortitude_linter::settings::FormatSettings;
    use insta::assert_snapshot;
    use test_case::test_case;

    macro_rules! apply_common_filters {
        {} => {
            let mut settings = insta::Settings::clone_current();
            // Convert windows paths to Unix Paths.
            settings.add_filter(r"\\\\?([\w\d.])", "/$1");
            let _bound = settings.bind_to_scope();
        }
    }

    use super::{format_file, format_text};

    type Result = std::io::Result<()>;

    #[test_case(Path::new("simple.f90"))]
    #[test_case(Path::new("block-construct.f90"))]
    #[test_case(Path::new("block-data-obsolescent.f90"))]
    #[test_case(Path::new("deferred-binding.f90"))]
    #[test_case(Path::new("derived-type-attributes.f90"))]
    #[test_case(Path::new("derived-type-private-type-bound-procedures.f90"))]
    #[test_case(Path::new("derived-type-procedure-pointer-components.f90"))]
    #[test_case(Path::new("derived-type-variable-declarations.f90"))]
    #[test_case(Path::new("enumeration-type.f90"))]
    #[test_case(Path::new("functions-complex.f90"))]
    #[test_case(Path::new("functions-simple.f90"))]
    #[test_case(Path::new("interface-abstract.f90"))]
    #[test_case(Path::new("interface-assignment.f90"))]
    #[test_case(Path::new("interface-explicit-2.f90"))]
    #[test_case(Path::new("interface-explicit.f90"))]
    #[test_case(Path::new("interface-generic.f90"))]
    #[test_case(Path::new("interface-operator.f90"))]
    #[test_case(Path::new("long-lines.f90"))]
    #[test_case(Path::new("module-definition-with-internal-module-procedures.f90"))]
    #[test_case(Path::new("procedure-as-argument.f90"))]
    #[test_case(Path::new("program.f90"))]
    #[test_case(Path::new("semicolon-in-interface.f90"))]
    #[test_case(Path::new("submodule-definition-simple.f90"))]
    #[test_case(Path::new("subroutine.f90"))]
    #[test_case(Path::new("use-operator-and-assignment.f90"))]
    #[test_case(Path::new("continued-strings.f90"))]
    #[test_case(Path::new("continued-string-after-semicolon.f90"))]
    #[test_case(Path::new("continuation-comments.f90"))]
    #[test_case(Path::new("preprocessor-alternatives.f90"))]
    #[test_case(Path::new("fypp-directives.f90"))]
    #[test_case(Path::new("statements.f90"))]
    #[test_case(Path::new("attribute-statements.f90"))]
    #[test_case(Path::new("declarations-and-constructs.f90"))]
    #[test_case(Path::new("unary-operators.f90"))]
    #[test_case(Path::new("brackets-and-not.f90"))]
    fn format(path: &Path) -> Result {
        let snapshot = format!("{}", path.to_string_lossy());

        let path = Path::new("./resources/test/fixtures/format").join(path);

        let mut buf = Vec::new();
        let settings = FormatSettings::default();
        format_file(&path, &settings, None, &mut buf)?;
        apply_common_filters!();

        let string = String::from_utf8(buf).unwrap();
        assert_snapshot!(snapshot, string);

        Ok(())
    }

    #[test_case(Path::new("long-lines.f90"))]
    fn format_shorter_lines(path: &Path) -> Result {
        let snapshot = format!("shorter_{}", path.to_string_lossy());

        let path = Path::new("./resources/test/fixtures/format").join(path);

        let mut buf = Vec::new();
        let settings = FormatSettings {
            line_length: 20,
            ..FormatSettings::default()
        };
        format_file(&path, &settings, None, &mut buf)?;
        apply_common_filters!();

        let string = String::from_utf8(buf).unwrap();
        assert_snapshot!(snapshot, string);

        Ok(())
    }

    #[test_case(Path::new("split-comments.f90"), 64, true, false)]
    #[test_case(Path::new("split-comments.f90"), 64, false, false)]
    #[test_case(Path::new("split-strings.f90"), 60, false, true)]
    #[test_case(Path::new("split-strings.f90"), 60, false, false)]
    #[test_case(Path::new("code-after-continued-string.f90"), 60, false, false)]
    #[test_case(Path::new("long-names-with-brackets.f90"), 90, false, false)]
    #[test_case(Path::new("preprocessor-long-headers.f90"), 70, false, false)]
    #[test_case(Path::new("continued-strings.f90"), 100, true, true)]
    #[test_case(Path::new("statements.f90"), 100, false, false)]
    #[test_case(Path::new("attribute-statements.f90"), 100, false, false)]
    #[test_case(Path::new("declarations-and-constructs.f90"), 100, false, false)]
    #[test_case(Path::new("blank-lines.f90"), 100, false, false)]
    #[test_case(Path::new("main-program-without-statement.f90"), 100, false, false)]
    #[test_case(Path::new("labelled-constructs.f90"), 100, false, false)]
    #[test_case(Path::new("procedure-arguments.f90"), 100, false, false)]
    #[test_case(Path::new("procedure-arguments.f90"), 60, false, false)]
    #[test_case(Path::new("keyword-spellings.f90"), 100, false, false)]
    #[test_case(Path::new("obsolete-forms.f90"), 100, false, false)]
    #[test_case(Path::new("text-without-nodes.f90"), 100, false, false)]
    #[test_case(Path::new("continuation-comments.f90"), 100, false, false)]
    #[test_case(Path::new("continuation-comments.f90"), 40, false, false)]
    #[test_case(Path::new("line-length.f90"), 40, false, false)]
    #[test_case(Path::new("line-length.f90"), 40, true, true)]
    #[test_case(Path::new("line-length.f90"), 60, false, false)]
    #[test_case(Path::new("statements.f90"), 60, false, false)]
    #[test_case(Path::new("preprocessor-alternatives.f90"), 100, false, false)]
    #[test_case(Path::new("assignment-lhs.f90"), 72, false, false)]
    #[test_case(Path::new("one-line-if.f90"), 90, false, false)]
    fn format_with_options(
        path: &Path,
        line_length: usize,
        split_comments: bool,
        split_strings: bool,
    ) -> Result {
        let mut snapshot = format!("{}_{line_length}", path.to_string_lossy());
        if split_comments {
            snapshot.push_str("_split-comments");
        }
        if split_strings {
            snapshot.push_str("_split-strings");
        }

        let path = Path::new("./resources/test/fixtures/format").join(path);
        let source = std::fs::read_to_string(path)?;
        let settings = FormatSettings {
            line_length,
            split_comments,
            split_strings,
            ..FormatSettings::default()
        };
        let formatted = format_text(&source, &settings);
        apply_common_filters!();
        assert_snapshot!(snapshot, formatted);

        // Formatting again doesn't change anything
        let reformatted = format_text(&formatted, &settings);
        assert_eq!(formatted, reformatted);

        Ok(())
    }

    #[test_case(Path::new("statements.f90"), 4, 60)]
    #[test_case(Path::new("continuation-comments.f90"), 4, 60)]
    #[test_case(Path::new("preprocessor-alternatives.f90"), 3, 60)]
    #[test_case(Path::new("line-length.f90"), 3, 40)]
    fn format_with_indent(path: &Path, indent_width: usize, line_length: usize) -> Result {
        let snapshot = format!(
            "{}_indent-{indent_width}_{line_length}",
            path.to_string_lossy()
        );
        let path = Path::new("./resources/test/fixtures/format").join(path);
        let source = std::fs::read_to_string(path)?;
        let settings = FormatSettings {
            line_length,
            indent_width,
            ..FormatSettings::default()
        };
        let formatted = format_text(&source, &settings);
        apply_common_filters!();
        assert_snapshot!(snapshot, formatted);

        // Formatting again doesn't change anything
        let reformatted = format_text(&formatted, &settings);
        assert_eq!(formatted, reformatted);

        Ok(())
    }

    #[test_case(false)]
    #[test_case(true)]
    fn format_column0_comments(indent_col0_comments: bool) -> Result {
        let snapshot = format!("comments-column0.f90_indent-col0-{indent_col0_comments}");
        let path = Path::new("./resources/test/fixtures/format/comments-column0.f90");
        let source = std::fs::read_to_string(path)?;
        let settings = FormatSettings {
            indent_col0_comments,
            ..FormatSettings::default()
        };
        let formatted = format_text(&source, &settings);
        apply_common_filters!();
        assert_snapshot!(snapshot, formatted);

        // Formatting again doesn't change anything
        let reformatted = format_text(&formatted, &settings);
        assert_eq!(formatted, reformatted);
        Ok(())
    }

    #[test_case(2)]
    #[test_case(3)]
    fn format_column0_labels(indent_width: usize) -> Result {
        let snapshot = format!("labels-column0.f90_indent-{indent_width}");
        let path = Path::new("./resources/test/fixtures/format/labels-column0.f90");
        let source = std::fs::read_to_string(path)?;
        let settings = FormatSettings {
            col0_labels: true,
            indent_width,
            ..FormatSettings::default()
        };
        let formatted = format_text(&source, &settings);
        apply_common_filters!();
        assert_snapshot!(snapshot, formatted);

        // Formatting again doesn't change anything
        let reformatted = format_text(&formatted, &settings);
        assert_eq!(formatted, reformatted);
        Ok(())
    }

    /// With strings and comments split, no line exceeds the line length, except for
    /// one with only a component of a derived type, which is never broken
    #[test_case(40)]
    #[test_case(60)]
    #[test_case(80)]
    fn line_length_respected(line_length: usize) -> Result {
        let path = Path::new("./resources/test/fixtures/format/line-length.f90");
        let source = std::fs::read_to_string(path)?;
        let settings = FormatSettings {
            line_length,
            split_comments: true,
            split_strings: true,
            ..FormatSettings::default()
        };
        let formatted = format_text(&source, &settings);
        let too_long: Vec<&str> = formatted
            .lines()
            .filter(|line| line.len() > line_length)
            .filter(|line| !line.contains('%') || line.trim_start().contains(' '))
            .collect();
        assert!(too_long.is_empty(), "lines too long: {too_long:#?}");
        Ok(())
    }

    /// The tokens of Fortran source code, ignoring comments, preprocessor
    /// lines and continuation lines, with statements separated by ";"
    fn tokens(source: &str) -> Vec<String> {
        // Join continuation lines, skipping comment and blank lines
        let mut code = String::new();
        let mut in_string = None;
        let mut continued = false;
        for line in source.lines() {
            let trimmed = line.trim_start();
            if in_string.is_none()
                && (trimmed.is_empty()
                    || trimmed.starts_with('!')
                    || (!continued && trimmed.starts_with('#')))
            {
                continue;
            }
            // Text continues directly after a leading '&', else after a blank
            let text = match (continued, trimmed.strip_prefix('&')) {
                (true, Some(rest)) => rest,
                (true, None) => {
                    if in_string.is_none() {
                        code.push(' ');
                    }
                    trimmed
                }
                (false, _) => line,
            };
            let scan = crate::lines::scan_line(text, in_string);
            in_string = scan.open_string;
            let line_code = text[..scan.code_end].trim_end();
            match line_code.strip_suffix('&') {
                Some(line_code) => {
                    code.push_str(line_code);
                    continued = true;
                }
                None => {
                    code.push_str(line_code);
                    code.push('\n');
                    continued = false;
                }
            }
        }
        let token = lazy_regex::regex!(
            r#"^([A-Za-z0-9_]+|"([^"]|"")*"|'([^']|'')*'|\.[A-Za-z]+\.|\*\*|//|::|=>|==|/=|<=|>=|\(/|/\)|\S)"#
        );
        let mut result: Vec<String> = vec![];
        for line in code.lines() {
            let mut rest = line.trim_start();
            while let Some(m) = token.find(rest) {
                let text = m.as_str();
                if text == "!" {
                    break;
                }
                if text == ";" {
                    if result.last().is_some_and(|t| t != ";") {
                        result.push(";".to_string());
                    }
                } else if text.starts_with(['"', '\'']) {
                    result.push(text.to_string());
                } else {
                    result.push(text.to_lowercase());
                }
                rest = rest[m.end()..].trim_start();
            }
            if result.last().is_some_and(|t| t != ";") {
                result.push(";".to_string());
            }
        }
        result
    }

    /// Formatting only changes whitespace, line breaks and comments: no tokens
    /// are merged, split or lost
    #[test]
    fn tokens_preserved() -> Result {
        let settings = FormatSettings {
            line_length: 60,
            ..FormatSettings::default()
        };
        let mut fixtures: Vec<_> = std::fs::read_dir("./resources/test/fixtures/format")?
            .map(|entry| entry.unwrap().path())
            .collect();
        fixtures.sort();
        let mut failures = vec![];
        for path in fixtures {
            let source = std::fs::read_to_string(&path)?;
            let formatted = format_text(&source, &settings);
            let (before, after) = (tokens(&source), tokens(&formatted));
            if before != after {
                let first = before
                    .iter()
                    .zip(&after)
                    .position(|(a, b)| a != b)
                    .unwrap_or(before.len().min(after.len()));
                let context =
                    |t: &[String]| t[first.saturating_sub(5)..(first + 5).min(t.len())].join(" ");
                failures.push(format!(
                    "{}: '{}' became '{}'",
                    path.display(),
                    context(&before),
                    context(&after)
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }
}
