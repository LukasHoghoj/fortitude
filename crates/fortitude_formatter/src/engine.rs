//! The formatter engine, as described in `DESIGN.md`.
//!
//! The engine works on a single syntax tree. The leaves of the tree are the
//! [`Token`]s, which are never changed, and formatting decides what goes in the
//! gaps between them. The result is an [`Edit`] for each gap that changes.
//!
//! What follows from the source is decided here: where statements end, blank
//! lines, and the blanks without which two tokens would read differently. The
//! style choices are in `resources/format/fortran.scm`.
//! Long lines are broken by `wrap.rs`.

use std::{borrow::Cow, collections::HashMap, ops::Range, sync::LazyLock};

use fortitude_linter::settings::FormatSettings;
use log::debug;
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

use crate::{
    branches::{Branches, Chunk, Variant, directive_end, parse_variant},
    lines::{is_fixed_form, join_invalid_strings},
    preprocessor::{Directive, directive_kind},
    wrap::Statement,
};

/// Replace the text in `range`, a gap between two tokens, or a string or comment
/// which is split over several lines, by `text`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Byte offsets in the source
    pub range: Range<usize>,
    pub text: String,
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
    /// Never broken over several lines
    single_line: bool,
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
    /// A parse error, which is kept as it is
    Error,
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
    /// The same for the gap after the token
    keep_gap_after: bool,
    /// The line of the token isn't broken
    single_line: bool,
    /// Index of the tree the token is in
    tree: usize,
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
            keep_gap_after: false,
            single_line: false,
            tree: 0,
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
            include_str!("../resources/format/fortran.scm"),
        )
        .expect("building engine query")
    });
    &QUERY
}

/// Run the query, collecting the captures of each node
fn node_styles(tree: &Tree, source: &str) -> HashMap<usize, Style> {
    let mut styles: HashMap<usize, Style> = HashMap::new();
    let mut cursor = QueryCursor::new();
    let query = engine_query();
    let names = query.capture_names();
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
                "single-line" => style.single_line = true,
                name => unreachable!("unknown capture @{name}"),
            }
        }
    }
    styles
}

/// Collects the tokens of a tree, in order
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
            let mut cursor = node.walk();
            let end = node
                .children(&mut cursor)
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
            token.single_line |= style.single_line;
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
            // The blanks at the end of '1H ' are part of it
            let text = match node.kind() {
                "hollerith_constant" => text.trim_start(),
                _ => text.trim(),
            };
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
                _ if node.is_error() => (TokenKind::Error, start + text.len()),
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
        if start <= self.end() {
            return;
        }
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

pub(crate) fn parse(source: &str) -> Tree {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_fortran::LANGUAGE.into())
        .expect("Error loading Fortran parser");
    parser
        .parse(source, None)
        .expect("parsing is never cancelled")
}

/// The edits formatting the parts of `source` in `windows`, whose syntax tree is
/// `tree`. Windows are in order, and consist of the whole lines of statements. They
/// are indented like the code around them if `match_indent`, and else from the first
/// column.
pub(crate) fn format_tree(
    source: &str,
    tree: &Tree,
    settings: &FormatSettings,
    windows: &[Range<usize>],
    match_indent: bool,
) -> Vec<Edit> {
    let mut tree = tree.clone();
    let mut branches = None;
    if tree.root_node().has_error() {
        if is_fixed_form(source) {
            debug!("Not formatting source in fixed form");
            return vec![];
        }
        // Only used to parse, the tokens are those of the source
        let joined = join_invalid_strings(source);
        if let Some(joined) = &joined {
            tree = parse(joined);
        }
        if tree.root_node().has_error() {
            branches = branch_tokens(source, joined.as_deref().unwrap_or(source));
        }
    }

    let (tokens, trees) = branches.unwrap_or_else(|| {
        let whole = Chunk {
            range: 0..source.len(),
            new: true,
        };
        (tree_tokens(source, &tree, &vec![whole]), vec![tree])
    });
    windows
        .iter()
        .flat_map(|window| {
            let columns = match match_indent {
                true => surrounding_columns(source, &tokens, windows, window, settings),
                false => vec![],
            };
            layout(source, tokens.clone(), &trees, settings, window, &columns)
        })
        .collect()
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

/// The column that lines of each level of indentation start in, to match the code
/// around `window`, one of the `windows` that are formatted.
///
/// That is the column of the closest statement of this level in the same block, or
/// else a step further than the level outside of it. The step is the one of the
/// closest level around it, if there is any.
fn surrounding_columns(
    source: &str,
    tokens: &[Token],
    windows: &[Range<usize>],
    window: &Range<usize>,
    settings: &FormatSettings,
) -> Vec<usize> {
    let (separations, _) = find_statements(source, tokens);
    // The level and column of a token, if it starts a statement that isn't
    // formatted. Those indented by tabs are skipped.
    let line_start = |i: usize| {
        let token = &tokens[i];
        let start = token.range.start;
        let indent = &source[source[..start].rfind('\n').map_or(0, |i| i + 1)..start];
        (separations[i] == Separation::NewLine
            && matches!(token.kind, TokenKind::Code | TokenKind::String)
            && indent.chars().all(|c| c == ' ')
            && !windows.iter().any(|window| window.contains(&start)))
        .then_some((token.level, indent.len()))
    };
    let first = tokens.partition_point(|token| token.range.start < window.start);
    let end = tokens.partition_point(|token| token.range.start < window.end);
    let levels = tokens[first..end].iter().map(|token| token.level + 1).max();

    let mut columns: Vec<usize> = vec![];
    let mut step = settings.indent_width;
    for level in 0..levels.unwrap_or_default() {
        // Lines of a lower level are outside of the block
        let closest = |mut lines: &mut dyn Iterator<Item = (usize, usize)>| {
            (&mut lines)
                .find(|line| line.0 <= level)
                .filter(|line| line.0 == level)
                .map(|line| line.1)
        };
        let outer = columns.last().copied();
        let column = closest(&mut (0..first).rev().filter_map(line_start))
            .or_else(|| closest(&mut (end..tokens.len()).filter_map(line_start)));
        if let (Some(column), Some(outer)) = (column, outer)
            && column > outer
        {
            step = column - outer;
        }
        columns.push(column.unwrap_or_else(|| outer.map_or(0, |outer| outer + step)));
    }
    columns
}

/// The tokens of `source` with the branches of conditionals parsed individually,
/// and the trees they are from.
/// `None` if there are no directives, or if it can't be parsed. The text to parse
/// may differ from the source.
fn branch_tokens(source: &str, parsed: &str) -> Option<(Vec<Token>, Vec<Tree>)> {
    let branches = Branches::new(source);
    if branches.directives.is_empty() {
        return None;
    }
    let mut tokens: Vec<Token> = branches
        .directives
        .iter()
        .map(|range| Token::new(range.clone(), TokenKind::Directive, 0))
        .collect();
    let mut trees = vec![];
    for variant in branches.variants().iter().filter(|v| !v.is_empty()) {
        let tree = parse_variant(parsed, variant)?;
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
                })
                .map(|token| Token {
                    tree: trees.len(),
                    ..token
                }),
        );
        trees.push(tree);
    }
    tokens.sort_by_key(|token| token.range.start);
    Some((tokens, trees))
}

/// The range of the gap before token `i`
fn token_gap(tokens: &[Token], i: usize) -> Range<usize> {
    match i {
        0 => 0..tokens[0].range.start,
        _ => tokens[i - 1].range.end..tokens[i].range.start,
    }
}

/// How each token is separated from the one before it, and the first token of its
/// statement
fn find_statements(source: &str, tokens: &[Token]) -> (Vec<Separation>, Vec<usize>) {
    let mut separations = Vec::with_capacity(tokens.len());
    // The first token of the statement of each token
    let mut statements = Vec::with_capacity(tokens.len());
    let mut statement = 0;
    let mut continued = false;
    // Whether the code before each open conditional is continued in it, and its
    // statement
    let mut conditionals = vec![];
    for (i, token) in tokens.iter().enumerate() {
        let text = &source[token_gap(tokens, i)];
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
            TokenKind::Code | TokenKind::String | TokenKind::Label | TokenKind::Error => false,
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
    (separations, statements)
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

/// Cut off the parts of tokens outside of `window`, which can only be those of
/// parse errors. Returns the indices of the tokens in the window.
fn clip(source: &str, tokens: &mut [Token], window: &Range<usize>) -> Range<usize> {
    for token in tokens.iter_mut() {
        let range = token.range.clone();
        if range.start < window.start && window.start < range.end {
            let text = &source[window.start..range.end];
            token.range.start = range.end - text.trim_start().len();
            token.keep_gap = true;
        }
        if range.start < window.end && window.end < range.end {
            let text = &source[token.range.start..window.end];
            token.range.end = token.range.start + text.trim_end().len();
            token.keep_gap_after = true;
        }
    }
    let first = tokens.partition_point(|token| token.range.start < window.start);
    let end = tokens.partition_point(|token| token.range.start < window.end);
    first..end
}

/// Whether `text` ends with a blank line, or is empty
fn ends_with_blank_line(text: &str) -> bool {
    let end = &text[text.trim_end().len()..];
    end.len() == text.len() || end.matches('\n').count() > 1
}

/// The edits formatting the lines of `window`. The tokens are those of the whole
/// source. `columns` are those of the first levels of indentation, if they aren't
/// multiples of the indentation width.
fn layout(
    source: &str,
    mut tokens: Vec<Token>,
    trees: &[Tree],
    settings: &FormatSettings,
    window: &Range<usize>,
    columns: &[usize],
) -> Vec<Edit> {
    let indent_of = |level: usize| match columns.get(level) {
        Some(column) => *column,
        None => level * settings.indent_width,
    };
    let indices = clip(source, &mut tokens, window);
    let tokens = tokens.as_slice();
    let blank_before = ends_with_blank_line(&source[..window.start]);
    let nothing_after = source[window.end..].trim().is_empty();
    // The gap before each token, but only what is in the window
    let gap = |i: usize| match i == indices.start {
        true => window.start..tokens[i].range.start,
        false => token_gap(tokens, i),
    };
    let (separations, statements) = find_statements(source, tokens);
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
            TokenKind::Label => indent_of(
                tokens
                    .get(i + 1)
                    .map_or(token.level, |statement| statement.level.min(token.level)),
            ),
            _ => indent_of(token.level),
        }
    };

    // Line breaks are '\n' until the edits are created
    let resolve_gap = |i: usize| -> Cow<str> {
        let text = &source[gap(i)];
        let next = &tokens[i];
        match separations[i] {
            _ if next.keep_gap => text.into(),
            Separation::NewLine => {
                let breaks = text.matches('\n').count().min(2);
                format!("{}{}", "\n".repeat(breaks), " ".repeat(line_indent(i))).into()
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
                format!("{ampersand}\n{}", " ".repeat(indent)).into()
            }
            _ if next.kind == TokenKind::Comment => {
                if text.contains('&') { " & " } else { " " }.into()
            }
            _ => blank(source, &tokens[i - 1], next, text).into(),
        }
    };
    let mut gaps: Vec<Cow<str>> = (0..tokens.len())
        .map(|i| {
            if !indices.contains(&i) {
                return "".into();
            }
            let resolved = resolve_gap(i);
            if i > indices.start || tokens[i].keep_gap {
                return resolved;
            }
            // Blank lines at the start of the window
            let blank = separations[i] == Separation::NewLine
                && !blank_before
                && source[gap(i)].contains('\n');
            let indent = resolved.rsplit('\n').next().unwrap_or_default();
            format!("{}{indent}", if blank { "\n" } else { "" }).into()
        })
        .collect();
    let mut texts: Vec<Cow<str>> = tokens
        .iter()
        .enumerate()
        .map(|(i, token)| {
            let text = &source[token.range.clone()];
            if token.kind == TokenKind::String && text.contains('\n') {
                let statement = statements[i];
                let moved = (column(&tokens[statement]), line_indent(statement));
                continued_string(text, moved, settings.split_strings).into()
            } else {
                text.into()
            }
        })
        .collect();

    let mut start = indices.start;
    while start < indices.end {
        let end = (start + 1..indices.end)
            .find(|&i| separations[i] == Separation::NewLine)
            .unwrap_or(indices.end);
        let statement = &tokens[start..end];
        // Statements with a directive or an error of several lines within them
        // aren't wrapped
        if let Some(tree) = trees.get(tokens[start].tree)
            && !statement.iter().any(|token| match token.kind {
                TokenKind::Directive => true,
                TokenKind::Error => source[token.range.clone()].contains('\n'),
                _ => token.single_line,
            })
        {
            Statement {
                texts: &mut texts[start..end],
                gaps: &mut gaps[start..end],
                ranges: statement.iter().map(|token| token.range.clone()).collect(),
                // After e.g. 'then', that is the indentation of the body
                keeps_breaks: kept[start],
                trailing_comment: (end - start > 1 && tokens[end - 1].kind == TokenKind::Comment)
                    .then(|| indent_of(tokens[end - 1].level)),
            }
            .wrap(tree, source, settings);
        }
        start = end;
    }

    if settings.col0_labels {
        for i in indices.clone() {
            if tokens[i].kind == TokenKind::Label && statements[i] == i {
                // The statement stays where it is
                let indent = line_indent(i);
                let breaks = gaps[i].len() - indent;
                gaps[i] = gaps[i][..breaks].to_string().into();
                if let Some(gap) = gaps.get_mut(i + 1) {
                    let blanks = indent.saturating_sub(tokens[i].range.len()).max(1);
                    *gap = " ".repeat(blanks).into();
                }
            }
        }
    }

    let crlf = source
        .split_once('\n')
        .is_some_and(|(line, _)| line.ends_with('\r'));
    let mut edits = vec![];
    let mut add_edit = |range: Range<usize>, text: &str| {
        if source[range.clone()] == *text {
            return;
        }
        let text = match crlf {
            true => text.replace("\r\n", "\n").replace('\n', "\r\n"),
            false => text.to_string(),
        };
        if source[range.clone()] != text {
            edits.push(Edit { range, text });
        }
    };
    for i in indices.clone() {
        add_edit(gap(i), &gaps[i]);
        add_edit(tokens[i].range.clone(), &texts[i]);
    }

    // Blank lines at the end of the window
    if indices.is_empty() {
        let blank = !blank_before && !nothing_after;
        if window.start < window.end {
            add_edit(window.clone(), if blank { "\n" } else { "" });
        }
    } else {
        let last = &tokens[indices.end - 1];
        let rest = last.range.end..window.end;
        let text = &source[rest.clone()];
        // A '&' may be there if the end of the statement is missing
        if !last.keep_gap_after && text.trim().is_empty() {
            let blank = !nothing_after && text.matches('\n').count() > 1;
            add_edit(rest, if blank { "\n\n" } else { "\n" });
        }
    }
    edits
}

/// The text of a continued string whose statement is moved from one column to
/// another. The continuation lines keep their indentation relative to the
/// statement, or are joined if `join`. Only the blanks before a '&' at the start of
/// a line can be changed, others are part of the string.
fn continued_string(text: &str, moved: (usize, usize), join: bool) -> String {
    let mut result = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        let line = line.trim_end_matches('\r');
        let code = line.trim_start_matches([' ', '\t']);
        if i == 0 {
            result.push_str(line);
        } else if !code.starts_with('&') {
            result.push('\n');
            result.push_str(line);
        } else if join && result.trim_end().ends_with('&') {
            result.truncate(result.trim_end().len() - 1);
            result.push_str(&code[1..]);
        } else {
            let indent = moved.1 + (line.len() - code.len()).saturating_sub(moved.0);
            result.push('\n');
            result.push_str(&" ".repeat(indent));
            result.push_str(code);
        }
    }
    result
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
pub fn apply_edits(source: &str, edits: &[Edit]) -> String {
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

    use crate::format_text;

    /// Without breaking long lines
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
        format_text(source, settings)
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

    fn wrap_settings() -> Vec<FormatSettings> {
        let mut result = vec![];
        for line_length in [20, 40, 60, 72, 100] {
            for split in [false, true] {
                result.push(FormatSettings {
                    line_length,
                    split_comments: split,
                    split_strings: split,
                    ..FormatSettings::default()
                });
            }
        }
        result
    }

    #[test]
    fn wrapping_idempotent() {
        for settings in wrap_settings() {
            for (name, source) in fixtures() {
                let formatted = format_with(&source, &settings);
                let name = format!("{name} ({})", settings.line_length);
                assert_unchanged(&name, &formatted, &format_with(&formatted, &settings));
            }
        }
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

    /// The blanks at the end of a Hollerith constant are part of it
    #[test]
    fn hollerith_constants_kept() {
        let source = "\
program p
write (*, 10) n
10 format (1H ,5HN  = ,I4,3H   )
end program p
";
        assert_snapshot!(format(source), @"
        program p
          write(*, 10) n
          10 format(1H , 5HN  = , I4, 3H   )
        end program p
        ");
    }

    /// It can't be parsed, and blanks have another meaning in it
    #[test]
    fn fixed_form_unchanged() {
        let source = "\
C
C  Print the data, i.e. all of it.
C
      SUBROUTINE PRT(N)
      WRITE(*,10) N,
     &            N
   10 FORMAT(1H ,I4)
      END
";
        assert_eq!(format(source), source);
    }

    #[test]
    fn not_before_continued_bracket() {
        let source = "program p\na = .not. &\n  & (b .and. c)\nend program p\n";
        assert_snapshot!(format(source), @"
        program p
          a = .not. (b .and. c)
        end program p
        ");
    }

    /// Lines are broken neither after 'call' nor at a '%', even if they are too long
    #[test]
    fn call_not_broken_before_name() {
        let source = "\
program p
call object%a_long_component%a_long_procedure
call object%a_long_component%a_long_procedure(a, b)
if (a_condition) call a_procedure_with_a_long_name
if (a_condition) call a_procedure_with_a_long_name(a, b)
end program p
";
        let settings = FormatSettings {
            line_length: 40,
            ..FormatSettings::default()
        };
        assert_snapshot!(format_with(source, &settings), @"
        program p
          call object%a_long_component%a_long_procedure
          call object%a_long_component%a_long_procedure( &
            a, &
            b)
          if (a_condition) call a_procedure_with_a_long_name
          if (a_condition) call a_procedure_with_a_long_name( &
            a, &
            b)
        end program p
        ");
    }

    /// Operators of the lowest precedence are broken first, and those within their
    /// operands are indented further if they are broken too
    #[test]
    fn broken_by_precedence() {
        let source = "\
program p
x = 1 + 2*3*4 + 5 - 6*7*8 + 9 + 1*2/3 + 4
x = alpha*beta + gamma*delta*(epsilon + zeta) - theta/iota**2
x = long_name_one*long_name_two*long_name_three + other
x = a_matrix .times. b_matrix .times. c_matrix
if (a == 1 .and. b == 2 .or. c == 3 .AND. d == 4 .or. .not. e) then
end if
end program p
";
        let settings = FormatSettings {
            line_length: 40,
            ..FormatSettings::default()
        };
        let formatted = format_with(source, &settings);
        assert_eq!(format_with(&formatted, &settings), formatted);
        assert_snapshot!(formatted, @"
        program p
          x = 1 &
            + 2 * 3 * 4 &
            + 5 &
            - 6 * 7 * 8 &
            + 9 &
            + 1 * 2 / 3 &
            + 4
          x = alpha * beta &
            + gamma * delta * (epsilon + zeta) &
            - theta / iota**2
          x = long_name_one &
              * long_name_two &
              * long_name_three &
            + other
          x = a_matrix &
            .times. b_matrix &
            .times. c_matrix
          if (a == 1 .and. b == 2 &
            .or. c == 3 .AND. d == 4 &
            .or. .not. e) then
          end if
        end program p
        ");
    }

    /// Breaking the code wouldn't make the comment fit
    #[test]
    fn long_comments_on_continued_lines() {
        let source = "\
program p
integer, allocatable :: &
first(:), & ! a comment which is too long to fit on the line
second(:) ! short
x = call_me(argument_one, argument_two, (argument_three), other(1, 2)) + & ! why
y
end program p
";
        let settings = FormatSettings {
            line_length: 40,
            ..FormatSettings::default()
        };
        let formatted = format_with(source, &settings);
        assert_eq!(format_with(&formatted, &settings), formatted);
        assert_snapshot!(formatted, @"
        program p
          integer, allocatable :: &
            first(:), & ! a comment which is too long to fit on the line
            second(:) ! short
          x = call_me( &
            argument_one, &
            argument_two, &
            (argument_three), &
            other(1, 2)) &
            + & ! why
            y
        end program p
        ");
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
    fn include_lines_not_broken() {
        let settings = FormatSettings {
            line_length: 20,
            split_strings: true,
            ..settings()
        };
        let source = "program p\n  include \"a_long_file_name.inc\"\nend program\n";
        assert_eq!(format_with(source, &settings), source);
    }

    /// Text without a leaf node of its own in the tree
    #[test]
    fn text_without_nodes_kept() {
        let source = "\
subroutine s
  implicit real (a-z)
  character c*4
  common /c1/ i, j /c2/ x
  x = 2 .plus. 3
end subroutine
";
        assert_eq!(format(source), source);
    }

    /// A continued string without a '&' at the start of the next line isn't valid,
    /// but compilers accept it
    #[test]
    fn invalid_continued_string() {
        let source = "program p\nx=1\nprint *, 'a &\n  ! b'\nend program\n";
        assert_snapshot!(format(source), @"
        program p
          x = 1
          print *, 'a &
          ! b'
        end program
        ");
    }
}
