//! Prototype of the formatter engine described in `DESIGN.md`.
//!
//! The engine works on a single syntax tree. The leaves of the tree are the
//! [`Token`]s, which are never changed, and formatting decides what goes in the
//! gaps between them. The result is an [`Edit`] for each gap that changes.
//!
//! What follows from the source is decided here: where statements end, blank
//! lines, and the blanks without which two tokens would read differently. The
//! style choices are in `resources/format/engine.scm`.
//!
//! Not implemented yet: breaking long lines, and splitting strings
//! and comments.

use std::{collections::HashMap, ops::Range, sync::LazyLock};

use fortitude_linter::settings::FormatSettings;
use tree_sitter::{Node, Query, QueryCursor, StreamingIterator, Tree};

use crate::{
    branches::{Branches, Chunk, Variant, directive_end, parse_variant},
    preprocessor::{Directive, directive_kind},
};

/// Replace the text in `range`, the gap between two tokens or the blanks before
/// a continuation line of a string, by `text`
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edit {
    pub(crate) range: Range<usize>,
    pub(crate) text: String,
}

/// What the query says about a node
#[derive(Debug, Clone, Copy, Default)]
struct Style {
    space_before: bool,
    space_after: bool,
    nospace_before: bool,
    nospace_after: bool,
    /// The lines within the node are indented by a level
    indent_begin: bool,
    /// A line starting with the node is indented a level less
    indent_branch: bool,
    /// Ends the indentation of the parent node
    indent_end: bool,
    /// Kept exactly as in the source
    verbatim: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Code,
    /// A string literal, which may be continued on the following lines
    String,
    /// A statement label, which doesn't count as the start of its statement
    Label,
    Comment,
    /// A whole preprocessor line, which keeps its column
    Directive,
}

#[derive(Debug, Clone)]
struct Token {
    range: Range<usize>,
    kind: TokenKind,
    /// Level of indentation if a line starts with this token
    level: usize,
    /// Style of the gaps before and after the token
    space_before: bool,
    space_after: bool,
    nospace_before: bool,
    nospace_after: bool,
    /// The gap before the token is kept, as both are in a node that is kept as
    /// in the source, but has a directive within it
    keep_gap: bool,
}

impl Token {
    fn new(range: Range<usize>, kind: TokenKind, level: usize) -> Self {
        Self {
            range,
            kind,
            level,
            space_before: false,
            space_after: false,
            nospace_before: false,
            nospace_after: false,
            keep_gap: false,
        }
    }
}

/// How the tokens on both sides of a gap are separated
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Separation {
    SameLine,
    /// On different lines of a continued statement
    Continued,
    /// On different lines, the first of which isn't continued
    NewLine,
}

fn engine_query() -> &'static Query {
    static QUERY: LazyLock<Query> = LazyLock::new(|| {
        Query::new(
            &tree_sitter_fortran::LANGUAGE.into(),
            include_str!("../resources/format/engine.scm"),
        )
        .expect("building engine query")
    });
    &QUERY
}

/// Run the query, collecting the captures of each node
fn node_styles(tree: &Tree, source: &str) -> HashMap<usize, Style> {
    let query = engine_query();
    let names = query.capture_names();
    let mut styles: HashMap<usize, Style> = HashMap::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    while let Some(m) = matches.next() {
        for capture in m.captures {
            let style = styles.entry(capture.node.id()).or_default();
            match names[capture.index as usize] {
                "space.before" => style.space_before = true,
                "space.after" => style.space_after = true,
                "nospace.before" => style.nospace_before = true,
                "nospace.after" => style.nospace_after = true,
                "indent.begin" => style.indent_begin = true,
                "indent.branch" => style.indent_branch = true,
                "indent.end" => style.indent_end = true,
                "verbatim" => style.verbatim = true,
                name => unreachable!("unknown capture @{name}"),
            }
        }
    }
    styles
}

/// Collects the tokens of a tree in order
struct Tokenizer<'a> {
    source: &'a str,
    styles: &'a HashMap<usize, Style>,
    /// The parts of the source in the tree
    variant: &'a Variant,
    tokens: Vec<Token>,
    /// The parts of the enclosing `@indent.begin` nodes which are indented
    blocks: Vec<Range<usize>>,
}

impl Tokenizer<'_> {
    fn style(&self, node: Node) -> Style {
        self.styles.get(&node.id()).copied().unwrap_or_default()
    }

    /// End of the last token
    fn end(&self) -> usize {
        self.tokens.last().map_or(0, |token| token.range.end)
    }

    fn visit(&mut self, node: Node) {
        // Also skips what is part of a directive line already
        if node.end_byte() <= self.end() {
            return;
        }
        let style = self.style(node);
        let first = self.tokens.len();

        if style.indent_begin {
            let end = (0..node.child_count() as u32)
                .filter_map(|i| node.child(i))
                .find(|child| self.style(*child).indent_end)
                .map_or(node.end_byte(), |child| child.start_byte());
            self.blocks.push(node.start_byte()..end);
        }
        if node.child_count() == 0
            || node.is_error()
            || style.verbatim
            || matches!(node.kind(), "string_literal" | "number_literal")
        {
            self.push_leaf(node);
        } else {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                self.visit(child);
            }
        }
        if style.indent_begin {
            self.blocks.pop();
        }

        let Some(tokens) = self.tokens.get_mut(first..) else {
            return;
        };
        // Comments are not part of a statement, even if they are within its
        // node. Code that isn't in any leaf is.
        let is_code = |token: &&mut Token| {
            token.kind != TokenKind::Comment && token.range.start >= node.start_byte()
        };
        if let Some(token) = tokens.iter_mut().find(is_code) {
            token.space_before |= style.space_before;
            token.nospace_before |= style.nospace_before;
            if style.indent_branch {
                token.level = token.level.saturating_sub(1);
            }
        }
        if let Some(token) = tokens.iter_mut().rev().find(is_code) {
            token.space_after |= style.space_after;
            token.nospace_after |= style.nospace_after;
        }
    }

    /// The parts of `range` which are in the tree
    fn included(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let first = self
            .variant
            .partition_point(|chunk| chunk.range.end <= range.start);
        self.variant[first..]
            .iter()
            .take_while(|chunk| chunk.range.start < range.end)
            .map(|chunk| chunk.range.start.max(range.start)..chunk.range.end.min(range.end))
            .collect()
    }

    fn push_leaf(&mut self, node: Node) {
        // Nodes may start within a directive line. Directives within an error
        // or a string are not part of it.
        let start = node.start_byte().max(self.end());
        let mut keep_gap = false;
        for part in self.included(start..node.end_byte()) {
            // Errors may include the line break
            let text = &self.source[part.clone()];
            let start = part.start + (text.len() - text.trim_start().len());
            let text = text.trim();
            if text.is_empty() || text == "&" {
                continue;
            }
            self.push_text_before(start);

            let line_start = self.source[..start].rfind('\n').map_or(0, |i| i + 1);
            let starts_line = self.source[line_start..start].trim().is_empty();
            let (kind, end) = match node.kind() {
                _ if starts_line && directive_kind(text).is_some() => {
                    (TokenKind::Directive, directive_end(self.source, start))
                }
                "comment" | "custom_directive" | "multiline_preproc_comment" => {
                    (TokenKind::Comment, start + text.len())
                }
                "string_literal" => (TokenKind::String, start + text.len()),
                "statement_label" => (TokenKind::Label, start + text.len()),
                _ => (TokenKind::Code, start + text.len()),
            };
            self.push(start..end, kind);
            if let Some(token) = self.tokens.last_mut() {
                token.keep_gap = keep_gap;
            }
            keep_gap = true;
        }
    }

    /// Some text has no leaf node of its own, such as the length in
    /// 'character c*4'. It is kept as tokens, so that gaps only contain
    /// whitespace and '&'.
    fn push_text_before(&mut self, start: usize) {
        let is_gap = |c: char| c.is_whitespace() || c == '&' || c == '\\';
        for part in self.included(self.end()..start) {
            let mut offset = part.start;
            for word in self.source[part].split_inclusive(is_gap) {
                let text = word.trim_end_matches(is_gap);
                if !text.is_empty() {
                    self.push(offset..offset + text.len(), TokenKind::Code);
                }
                offset += word.len();
            }
        }
    }

    fn push(&mut self, range: Range<usize>, kind: TokenKind) {
        let level = self
            .blocks
            .iter()
            .filter(|block| block.start < range.start && range.start < block.end)
            .count();
        self.tokens.push(Token::new(range, kind, level));
    }
}

/// Whether `left` and `right` would be read differently without a blank
/// between them
fn needs_blank(left: &str, right: &str) -> bool {
    let (Some(l), Some(r)) = (left.chars().next_back(), right.chars().next()) else {
        return false;
    };
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.');
    let is_quote = |c: char| matches!(c, '"' | '\'');
    (is_word(l) && (is_word(r) || is_quote(r)))
        || (is_quote(l) && l == r)
        || matches!(
            (l, r),
            ('/', '/' | '=' | ')')
                | ('*', '*')
                | ('=', '=' | '>')
                | ('<' | '>', '=')
                | (':', ':')
                | ('(', '/')
        )
}

/// How the tokens on both sides of the gap `text` are separated. `continued` is
/// whether the line the gap starts on has ended with a '&' before its comment.
fn separation(text: &str, continued: bool) -> Separation {
    match text.split_once('\n') {
        None => Separation::SameLine,
        Some((line, _)) if continued || line.contains('&') => Separation::Continued,
        Some(_) => Separation::NewLine,
    }
}

/// The edits formatting `source`, whose syntax tree is `tree`
pub(crate) fn format_tree(source: &str, tree: &Tree, settings: &FormatSettings) -> Vec<Edit> {
    let tokens = if tree.root_node().has_error() {
        branch_tokens(source)
    } else {
        None
    };
    let tokens = tokens.unwrap_or_else(|| {
        let whole = Chunk {
            range: 0..source.len(),
            new: true,
        };
        tree_tokens(source, tree, &vec![whole])
    });
    layout(source, &tokens, settings)
}

/// The tokens of `tree`, which is that of the parts of `source` in `variant`
fn tree_tokens(source: &str, tree: &Tree, variant: &Variant) -> Vec<Token> {
    let styles = node_styles(tree, source);
    let mut tokenizer = Tokenizer {
        source,
        styles: &styles,
        variant,
        tokens: vec![],
        blocks: vec![],
    };
    tokenizer.visit(tree.root_node());
    tokenizer.push_text_before(source.len());
    tokenizer.tokens
}

/// The tokens of `source` with the branches of conditionals parsed individually.
/// `None` if there are no directives, or if it can't be parsed.
fn branch_tokens(source: &str) -> Option<Vec<Token>> {
    let branches = Branches::new(source);
    if branches.directives.is_empty() {
        return None;
    }
    let mut tokens: Vec<Token> = branches
        .directives
        .iter()
        .map(|range| Token::new(range.clone(), TokenKind::Directive, 0))
        .collect();
    for variant in branches.variants().iter().filter(|v| !v.is_empty()) {
        let tree = parse_variant(source, variant)?;
        // Each token is taken from the first variant it is in
        let mut chunks = variant.iter().peekable();
        tokens.extend(
            tree_tokens(source, &tree, variant)
                .into_iter()
                .filter(|token| {
                    while chunks
                        .next_if(|chunk| chunk.range.end <= token.range.start)
                        .is_some()
                    {}
                    chunks.peek().is_some_and(|chunk| chunk.new)
                }),
        );
    }
    tokens.sort_by_key(|token| token.range.start);
    Some(tokens)
}

/// Whether each gap, the one at index `i` being before token `i`, is between
/// parts of a statement that keeps its line breaks, because there are comments
/// or directives on its continued lines
fn kept_breaks(tokens: &[Token], separations: &[Separation]) -> Vec<bool> {
    let mut kept = vec![false; tokens.len()];
    let mut start = 0;
    while start < tokens.len() {
        let end = (start + 1..tokens.len())
            .find(|&i| separations[i] == Separation::NewLine)
            .unwrap_or(tokens.len());
        let has_comment = (start + 1..end).any(|i| {
            separations[i] == Separation::Continued
                && [i - 1, i]
                    .iter()
                    .any(|&i| matches!(tokens[i].kind, TokenKind::Comment | TokenKind::Directive))
        });
        kept[start..end].fill(has_comment);
        start = end;
    }
    kept
}

fn layout(source: &str, tokens: &[Token], settings: &FormatSettings) -> Vec<Edit> {
    let (Some(first), Some(last)) = (tokens.first(), tokens.last()) else {
        return vec![];
    };
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    // The gap before each token
    let gap = |i: usize| match i {
        0 => 0..first.range.start,
        _ => tokens[i - 1].range.end..tokens[i].range.start,
    };
    let mut separations = Vec::with_capacity(tokens.len());
    // The first token of the statement of each token
    let mut statements = Vec::with_capacity(tokens.len());
    let mut statement = 0;
    let mut continued = false;
    // Whether the code before each open conditional is continued in it, and its
    // statement
    let mut conditionals = vec![];
    for (i, token) in tokens.iter().enumerate() {
        let text = &source[gap(i)];
        let separation = match i {
            0 => Separation::NewLine,
            _ => separation(text, continued),
        };
        separations.push(separation);
        if separation == Separation::NewLine && token.kind != TokenKind::Directive {
            statement = i;
        }
        // Only comments and directives can be between the '&' and the rest of
        // the statement
        continued = match token.kind {
            TokenKind::Comment => {
                separation != Separation::NewLine && (continued || text.contains('&'))
            }
            TokenKind::Directive => separation == Separation::Continued,
            TokenKind::Code | TokenKind::String | TokenKind::Label => false,
        };
        // Each branch of a conditional continues the code before it
        if token.kind == TokenKind::Directive {
            match directive_kind(&source[token.range.clone()]) {
                Some(Directive::If) => conditionals.push((continued, statement)),
                Some(Directive::Else) => {
                    if let Some(before) = conditionals.last() {
                        (continued, statement) = *before;
                    }
                }
                Some(Directive::EndIf) => {
                    conditionals.pop();
                }
                _ => {}
            }
        }
        statements.push(statement);
    }
    let kept = kept_breaks(tokens, &separations);

    let column = |token: &Token| {
        let line_start = source[..token.range.start].rfind('\n').map_or(0, |i| i + 1);
        token.range.start - line_start
    };
    let line_indent = |i: usize| {
        let token = &tokens[i];
        match token.kind {
            TokenKind::Directive => column(token),
            TokenKind::Comment if !settings.indent_col0_comments && column(token) == 0 => 0,
            // The indentation is that of the statement after the label
            TokenKind::Label => tokens
                .get(i + 1)
                .map_or(token.level, |statement| statement.level.min(token.level))
                .saturating_mul(settings.indent_width),
            _ => token.level * settings.indent_width,
        }
    };

    let mut edits = vec![];
    let mut add_edit = |range: Range<usize>, text: String| {
        if source[range.clone()] != text {
            edits.push(Edit { range, text });
        }
    };
    for i in 0..tokens.len() {
        let text = &source[gap(i)];
        let next = &tokens[i];
        let resolved = match separations[i] {
            _ if next.keep_gap => continue,
            Separation::NewLine => {
                let breaks = match i {
                    0 => 0,
                    _ => text.matches('\n').count().min(2),
                };
                let indent = match next.kind {
                    TokenKind::Label if settings.col0_labels => 0,
                    _ => line_indent(i),
                };
                format!("{}{}", newline.repeat(breaks), " ".repeat(indent))
            }
            Separation::Continued if kept[i] => {
                let ampersand = match tokens[i - 1].kind {
                    TokenKind::Comment | TokenKind::Directive => "",
                    _ => " &",
                };
                let indent = match next.kind {
                    TokenKind::Directive => line_indent(i),
                    _ => line_indent(statements[i]) + settings.indent_width,
                };
                format!("{ampersand}{newline}{}", " ".repeat(indent))
            }
            _ if next.kind == TokenKind::Comment => {
                if text.contains('&') { " & " } else { " " }.to_string()
            }
            // The statement stays where it is if its label is moved to the first
            // column
            _ if settings.col0_labels
                && tokens[i - 1].kind == TokenKind::Label
                && statements[i] == i - 1 =>
            {
                let indent = line_indent(i - 1);
                " ".repeat(indent.saturating_sub(tokens[i - 1].range.len()).max(1))
            }
            _ => blank(source, &tokens[i - 1], next, text).to_string(),
        };
        add_edit(gap(i), resolved);

        if next.kind == TokenKind::String {
            // Continuation lines keep their indentation relative to the statement
            let before = column(&tokens[statements[i]]);
            let after = line_indent(statements[i]);
            for blanks in string_indents(source, next.range.clone()) {
                let indent = after + blanks.len().saturating_sub(before);
                add_edit(blanks, " ".repeat(indent));
            }
        }
    }
    add_edit(last.range.end..source.len(), newline.to_string());
    edits
}

/// The blanks before the '&' at the start of the continuation lines of the string
/// in `range`. They aren't part of the string, unlike those of a line without '&'.
fn string_indents(source: &str, range: Range<usize>) -> Vec<Range<usize>> {
    source[range.clone()]
        .match_indices('\n')
        .filter_map(|(i, _)| {
            let start = range.start + i + 1;
            let line = &source[start..range.end];
            let code = line.trim_start_matches([' ', '\t']);
            code.starts_with('&')
                .then(|| start..start + line.len() - code.len())
        })
        .collect()
}

/// The gap `text` between two tokens of a statement, if they are on one line
fn blank(source: &str, left: &Token, right: &Token, text: &str) -> &'static str {
    if left.nospace_after || right.nospace_before {
        return "";
    }
    if left.space_after || right.space_before {
        return " ";
    }
    // A token may be continued directly after a '&' at the start of a line
    let separated = text
        .split('&')
        .any(|part| part.contains([' ', '\t']) && !part.contains('\n'))
        || (text.contains('\n') && text.matches('&').count() < 2);
    if separated && needs_blank(&source[left.range.clone()], &source[right.range.clone()]) {
        return " ";
    }
    ""
}

/// Apply `edits`, which are in order and don't overlap, to `source`
pub(crate) fn apply_edits(source: &str, edits: &[Edit]) -> String {
    let mut result = String::with_capacity(source.len());
    let mut end = 0;
    for edit in edits {
        result.push_str(&source[end..edit.range.start]);
        result.push_str(&edit.text);
        end = edit.range.end;
    }
    result.push_str(&source[end..]);
    result
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use fortitude_linter::settings::FormatSettings;
    use insta::assert_snapshot;
    use similar::TextDiff;

    use super::{apply_edits, format_tree};
    use crate::{cached_formatter, format_source};

    /// Long lines aren't broken yet
    fn settings() -> FormatSettings {
        FormatSettings {
            line_length: 100_000,
            ..FormatSettings::default()
        }
    }

    fn format(source: &str) -> String {
        format_with(source, &settings())
    }

    fn format_with(source: &str, settings: &FormatSettings) -> String {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_fortran::LANGUAGE.into())
            .expect("Error loading Fortran parser");
        let tree = parser.parse(source, None).unwrap();
        apply_edits(source, &format_tree(source, &tree, settings))
    }

    fn fixtures() -> Vec<(String, String)> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir("./resources/test/fixtures/format")
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                // A checkout may have converted the line endings
                let source = std::fs::read_to_string(path).unwrap();
                (name, source.replace("\r\n", "\n"))
            })
            .collect()
    }

    /// All differences to the output of the current formatter. Each of them
    /// should be an improvement, or something that isn't implemented yet.
    #[test]
    fn differences_to_current_formatter() {
        let settings = settings();
        let language = cached_formatter(settings.indent_width);
        let mut differences = String::new();
        for (name, source) in fixtures() {
            let current = format_source(&source, &language, &settings)
                .unwrap()
                .join("\n")
                + "\n";
            let new = format(&source);
            if current != new {
                let diff = TextDiff::from_lines(&current, &new);
                let diff = diff.unified_diff().context_radius(1).to_string();
                differences.push_str(&format!("=== {name}\n{diff}\n"));
            }
        }
        assert_snapshot!("engine-differences", differences);
    }

    #[test]
    fn idempotent() {
        for (name, source) in fixtures() {
            let formatted = format(&source);
            assert_unchanged(&name, &formatted, &format(&formatted));
        }
    }

    fn assert_unchanged(name: &str, first: &str, second: &str) {
        let diff = TextDiff::from_lines(first, second);
        assert!(
            first == second,
            "{name} changed when formatted again:\n{}",
            diff.unified_diff()
        );
    }

    /// Only whitespace and '&' change
    #[test]
    fn text_preserved() {
        let text = |source: &str| -> String {
            source
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '&')
                .collect()
        };
        for (name, source) in fixtures() {
            assert_eq!(text(&source), text(&format(&source)), "{name}");
        }
    }

    /// Statements end where they do in the source, whatever they are parsed as
    #[test]
    fn macro_calls_keep_their_lines() {
        let source = "\
program p
a   = 1; _LOG_( \"initialized a = \" // str(1) ); a = a+1;
_LOG_(\"done\")
a = 2
end program
";
        assert_snapshot!(format(source), @r#"
        program p
          a = 1; _LOG_("initialized a = "//str(1)); a = a + 1;
          _LOG_("done")
          a = 2
        end program
        "#);
    }

    #[test]
    fn comments_around_blocks() {
        let source = "\
module m
contains
subroutine a
! in a
end subroutine a
! between
subroutine b
if (x) then
y = 1
! before else
else
10 end if
end subroutine b
end module m
! after
";
        let source = source.replace("! ", "  ! ");
        assert_snapshot!(format(&source), @"
        module m
        contains
          subroutine a
            ! in a
          end subroutine a
          ! between
          subroutine b
            if (x) then
              y = 1
              ! before else
            else
            10 end if
          end subroutine b
        end module m
        ! after
        ");
    }

    #[test]
    fn line_endings_kept() {
        let formatted = format("program p\r\nx=1\r\n\r\n\r\n\r\nend program");
        assert_eq!(formatted, "program p\r\n  x = 1\r\n\r\nend program\r\n");
    }

    #[test]
    fn no_edits_if_formatted() {
        let source = "program p\n  x = 1\nend program\n";
        assert_eq!(format(source), source);
        assert_eq!(format(""), "");
    }

    #[test]
    fn statement_with_alternative_ends() {
        let source = "\
#ifdef A
subroutine a(x)
#else
subroutine a(x,y)
#endif
call foo(x, &
#ifdef A
1)
#else
2, &
3)
#endif
x=1
#:if B
if(x) then
#:else
if(y) then
#:endif
y=2
endif
end subroutine
";
        assert_snapshot!(format(source), @r#"
        #ifdef A
        subroutine a(x)
        #else
        subroutine a(x, y)
        #endif
          call foo(x, &
        #ifdef A
            1)
        #else
            2, &
            3)
        #endif
          x = 1
        #:if B
          if (x) then
        #:else
          if (y) then
        #:endif
            y = 2
          endif
        end subroutine
        "#);
    }

    /// The text of a string is kept, also with a directive within it
    #[test]
    fn directive_within_string() {
        let source = "\
#ifdef A
subroutine a(x)
#else
subroutine a(x,y)
#endif
print *, 'a &
#ifdef A
      &b &
#endif
   &c'
end subroutine
";
        assert_snapshot!(format(source), @r#"
        #ifdef A
        subroutine a(x)
        #else
        subroutine a(x, y)
        #endif
          print *, 'a &
        #ifdef A
              &b &
        #endif
           &c'
        end subroutine
        "#);
    }

    #[test]
    fn labels_in_first_column() {
        let path = "./resources/test/fixtures/format/labels-column0.f90";
        let source = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        for indent_width in [2, 3] {
            let settings = FormatSettings {
                col0_labels: true,
                indent_width,
                ..settings()
            };
            let language = cached_formatter(indent_width);
            let current = format_source(&source, &language, &settings).unwrap();
            let new = format_with(&source, &settings);
            assert_unchanged(
                "output of the current formatter",
                &current.join("\n"),
                new.trim_end(),
            );
            assert_unchanged("labels-column0.f90", &new, &format_with(&new, &settings));
        }
    }
}
