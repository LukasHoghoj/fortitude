//! Access to the Fortitude formatter for the LSP

use fortitude_formatter::{Edit, format_edits, format_lines};
use ruff_text_size::{TextRange, TextSize};

use crate::{
    PositionEncoding, edit::ToRangeExt, resolve::is_document_excluded_for_formatting,
    session::DocumentQuery,
};

/// Format the whole document, returning the edits to apply to it, or `None` if
/// formatting doesn't change it or the document is excluded from formatting
pub(crate) fn format(
    query: &DocumentQuery,
    encoding: PositionEncoding,
) -> crate::Result<Option<Vec<lsp_types::TextEdit>>> {
    if is_excluded(query) {
        return Ok(None);
    }

    let source = query.as_single_document().contents();
    let edits = format_edits(source, &query.settings().format);
    text_edits(query, edits, encoding)
}

/// Format the statements on the lines of `range`, returning the edits to apply
/// to the document, or `None` if formatting doesn't change them or the document
/// is excluded from formatting
pub(crate) fn format_range(
    query: &DocumentQuery,
    range: lsp_types::Range,
    encoding: PositionEncoding,
) -> crate::Result<Option<Vec<lsp_types::TextEdit>>> {
    if is_excluded(query) {
        return Ok(None);
    }

    let source = query.as_single_document().contents();
    let lines = range_lines(range);
    let settings = &query.settings().format;
    let edits = format_lines(source, settings, std::slice::from_ref(&lines));
    text_edits(query, edits, encoding)
}

/// The edits of the formatter as edits of the document, `None` if there are none
fn text_edits(
    query: &DocumentQuery,
    edits: Vec<Edit>,
    encoding: PositionEncoding,
) -> crate::Result<Option<Vec<lsp_types::TextEdit>>> {
    if edits.is_empty() {
        return Ok(None);
    }
    let document = query.as_single_document();
    edits
        .into_iter()
        .map(|edit| {
            let range = TextRange::new(
                TextSize::try_from(edit.range.start)?,
                TextSize::try_from(edit.range.end)?,
            );
            Ok(lsp_types::TextEdit {
                range: range.to_range(document.contents(), document.index(), encoding),
                new_text: edit.text,
            })
        })
        .collect::<crate::Result<_>>()
        .map(Some)
}

fn is_excluded(query: &DocumentQuery) -> bool {
    is_document_excluded_for_formatting(
        &query.virtual_file_path(),
        &query.settings().file_resolver,
        query.text_document_language_id(),
    )
}

/// The lines touched by `range`, numbered from 0. A range ending at the start
/// of a line, such as a selection of whole lines, doesn't include that line.
fn range_lines(range: lsp_types::Range) -> std::ops::Range<usize> {
    let start = range.start.line as usize;
    let end = if range.end.character == 0 && range.end.line > range.start.line {
        range.end.line as usize
    } else {
        range.end.line as usize + 1
    };
    start..end
}

#[cfg(test)]
mod tests {
    use lsp_types::{Position, Range};

    use super::range_lines;

    #[test]
    fn lines_of_range() {
        let range = |start: (u32, u32), end: (u32, u32)| {
            range_lines(Range::new(
                Position::new(start.0, start.1),
                Position::new(end.0, end.1),
            ))
        };
        // A cursor position
        assert_eq!(range((3, 4), (3, 4)), 3..4);
        // Part of a line
        assert_eq!(range((3, 0), (3, 4)), 3..4);
        // Whole lines, ending at the start of the next line
        assert_eq!(range((3, 0), (5, 0)), 3..5);
        // Ending within a line
        assert_eq!(range((3, 2), (5, 1)), 3..6);
    }
}
