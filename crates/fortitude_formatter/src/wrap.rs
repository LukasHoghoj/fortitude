//! Breaking the long lines of a statement.
//!
//! Lines are first broken where `wrap.scm` says: of the nodes with breaks that
//! are on a long line, the outermost ones are broken at all of their breaks,
//! until all lines fit or there is nothing left to break. Then long strings are
//! split (if enabled), and as a last resort lines are broken at blanks.
//!
//! The query only runs once for a statement. Where lines start and end follows
//! from the texts of the tokens and of the gaps between them.

use std::{borrow::Cow, collections::HashMap, ops::Range, sync::LazyLock};

use fortitude_linter::settings::FormatSettings;
use tree_sitter::{Node, Query, QueryCursor, StreamingIterator, Tree};

use crate::{
    lines::scan_line,
    split::{find_blank_split, find_string_split, split_comment},
};

/// The query for breaking long lines, which is only built once
fn wrap_query() -> &'static Query {
    static QUERY: LazyLock<Query> = LazyLock::new(|| {
        Query::new(
            &tree_sitter_fortran::LANGUAGE.into(),
            include_str!("../resources/format/wrap.scm"),
        )
        .expect("building wrap query")
    });
    &QUERY
}

/// The tokens of a statement (or of several ones on a line separated by ';'),
/// with any lines it is continued on. `gaps[i]` is before `texts[i]`. Line breaks
/// are a '\n', and the first gap ends with the indentation of the statement.
pub(crate) struct Statement<'a, 's> {
    pub(crate) texts: &'a mut [Cow<'s, str>],
    pub(crate) gaps: &'a mut [Cow<'s, str>],
    /// Where the tokens are in the source
    pub(crate) ranges: Vec<Range<usize>>,
    /// Whether the lines the statement is continued on are kept, all with the same
    /// indentation
    pub(crate) keeps_breaks: bool,
    /// The indentation of the trailing comment on a line of its own, if the last
    /// token is a comment, which isn't followed by code
    pub(crate) trailing_comment: Option<usize>,
}

/// A node with breaks
#[derive(Debug)]
struct Breakable {
    range: Range<usize>,
    parent: Option<usize>,
    pattern: usize,
    breaks: Vec<Break>,
    /// The first and last token
    tokens: (usize, usize),
}

#[derive(Debug, Clone, Copy)]
struct Break {
    /// The first and last token of the node the line is broken after. The next
    /// line is indented relative to the one the node starts on.
    tokens: (usize, usize),
    /// Only break if both lines then fit
    to_fit: bool,
}

/// What the query says about a statement
#[derive(Debug, Default)]
struct Rules {
    nodes: Vec<Breakable>,
    /// The first and last token of nodes not to break at blanks within
    no_split: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy)]
struct Position {
    row: usize,
    column: usize,
}

/// The lines of a statement, and where each token is in them
struct Lines {
    lines: Vec<String>,
    tokens: Vec<(Position, Position)>,
}

impl Lines {
    fn push(&mut self, text: &str) {
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                self.lines.push(String::new());
            }
            if let Some(line) = self.lines.last_mut() {
                line.push_str(part);
            }
        }
    }

    fn end(&self) -> Position {
        Position {
            row: self.lines.len() - 1,
            column: self.lines.last().map_or(0, String::len),
        }
    }

    fn too_long(&self, rows: (usize, usize), line_length: usize) -> bool {
        self.lines[rows.0..=rows.1]
            .iter()
            .any(|line| line.len() > line_length)
    }

    fn indent(&self, row: usize) -> usize {
        let line = &self.lines[row];
        line.len() - line.trim_start().len()
    }

    /// The delimiter of the string that each line starts within, if any
    fn open_strings(&self) -> Vec<Option<char>> {
        let mut open = None;
        self.lines
            .iter()
            .map(|line| {
                let start = open;
                open = scan_line(line, start).open_string;
                start
            })
            .collect()
    }
}

impl Statement<'_, '_> {
    /// Number of tokens without the trailing comment
    fn code_len(&self) -> usize {
        self.texts.len() - usize::from(self.trailing_comment.is_some())
    }

    /// The lines without their comments: breaking the code of a line doesn't make
    /// the comment after it fit
    fn lines(&self) -> Lines {
        let mut lines = Lines {
            lines: vec![String::new()],
            tokens: Vec::with_capacity(self.code_len()),
        };
        for i in 0..self.code_len() {
            let gap = match i {
                0 => self.gaps[i].rsplit('\n').next().unwrap_or_default(),
                _ => &self.gaps[i],
            };
            let is_comment = self.texts[i].starts_with('!');
            lines.push(if is_comment {
                gap.trim_end_matches(' ')
            } else {
                gap
            });
            let start = lines.end();
            if !is_comment {
                lines.push(&self.texts[i]);
            }
            lines.tokens.push((start, lines.end()));
        }
        lines
    }

    pub(crate) fn wrap(&mut self, tree: &Tree, source: &str, settings: &FormatSettings) {
        let line_length = settings.line_length;
        if self.code_len() > 0 {
            let lines = self.lines();
            if lines.too_long((0, lines.end().row), line_length) {
                let rules = self.rules(tree, source);
                while self.break_nodes(&rules.nodes, settings) {}
                if settings.split_strings {
                    self.split_strings(settings);
                }
                self.break_at_blanks(&rules.no_split, settings);
            }
        }
        self.wrap_comments(settings);
    }

    /// The first and last token of `node`
    fn tokens(&self, node: Node) -> Option<(usize, usize)> {
        let first = self
            .ranges
            .partition_point(|token| token.start < node.start_byte());
        let end = self
            .ranges
            .partition_point(|token| token.end <= node.end_byte());
        (first < end).then(|| (first, end - 1))
    }

    fn rules(&self, tree: &Tree, source: &str) -> Rules {
        let (Some(first), Some(last)) = (self.ranges.first(), self.ranges.last()) else {
            return Rules::default();
        };
        let range = first.start..last.end;
        let query = wrap_query();
        let names = query.capture_names();

        let mut rules = Rules::default();
        let mut indices: HashMap<usize, usize> = HashMap::new();
        let mut no_break: Vec<Range<usize>> = vec![];
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.clone());
        let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
        while let Some(m) = matches.next() {
            let mut root = None;
            let mut breaks = vec![];
            for capture in m.captures {
                let node = capture.node;
                match names[capture.index as usize] {
                    "root" => root = Some(node),
                    "no-break" => no_break.push(node.byte_range()),
                    "no-split" => rules.no_split.extend(self.tokens(node)),
                    name @ ("break-after" | "break-to-fit") => {
                        breaks.extend(self.tokens(node).map(|tokens| Break {
                            tokens,
                            to_fit: name == "break-to-fit",
                        }));
                    }
                    name => unreachable!("unknown capture @{name}"),
                }
            }
            let Some(root) = root else { continue };
            let Some(tokens) = self.tokens(root) else {
                continue;
            };
            // Another line
            if root.start_byte() < range.start || range.end < root.end_byte() {
                continue;
            }
            let index = *indices.entry(root.id()).or_insert_with(|| {
                rules.nodes.push(Breakable {
                    range: root.byte_range(),
                    parent: root.parent().map(|parent| parent.id()),
                    pattern: m.pattern_index,
                    breaks: vec![],
                    tokens,
                });
                rules.nodes.len() - 1
            });
            rules.nodes[index].breaks.extend(breaks);
        }

        // Replace the ids of the parents by their indices
        for node in &mut rules.nodes {
            node.parent = node.parent.and_then(|id| indices.get(&id).copied());
        }
        for node in &mut rules.nodes {
            let within = |outer: &Range<usize>| {
                outer.start <= node.range.start && node.range.end <= outer.end
            };
            if no_break.iter().any(within) {
                node.breaks.clear();
            }
        }
        rules
    }

    /// Whether the line ends after token `i`, apart from a '&' and a comment
    fn ends_line(&self, i: usize) -> bool {
        match self.gaps.get(i + 1) {
            Some(gap) => {
                i + 1 == self.code_len() || gap.contains('\n') || self.texts[i + 1].starts_with('!')
            }
            None => true,
        }
    }

    /// Break the outermost nodes on long lines which can be broken and aren't yet.
    /// Returns whether there are any.
    fn break_nodes(&mut self, nodes: &[Breakable], settings: &FormatSettings) -> bool {
        let line_length = settings.line_length;
        let lines = self.lines();
        let rows =
            |(first, last): (usize, usize)| (lines.tokens[first].0.row, lines.tokens[last].1.row);
        let is_broken = |node: &Breakable| {
            !node.breaks.is_empty() && node.breaks.iter().all(|br| self.ends_line(br.tokens.1))
        };
        // Number of broken nodes of another kind that `node` is the start of, such as
        // the sum for 'a * b' in 'a * b + c'. It is indented further than them.
        let outer_levels = |node: &Breakable| {
            let mut levels = 0;
            let mut inner = node;
            while let Some(outer) = inner.parent.map(|i| &nodes[i])
                && outer.tokens.0 == node.tokens.0
            {
                levels += usize::from(outer.pattern != inner.pattern && is_broken(outer));
                inner = outer;
            }
            levels
        };
        let next_indent = |node: &Breakable, br: &Break| {
            let (row, levels) = match self.keeps_breaks {
                true => (0, 1),
                false => (lines.tokens[br.tokens.0].0.row, 1 + outer_levels(node)),
            };
            lines.indent(row) + levels * settings.indent_width
        };

        let fits = |node: &Breakable, br: &Break| {
            let (start, end) = rows(node.tokens);
            let position = lines.tokens[br.tokens.1].1;
            let rest = lines.lines[position.row][position.column..].trim();
            start == end
                && position.column + " &".len() <= line_length
                && next_indent(node, br) + rest.len() <= line_length
        };
        let can_break: Vec<bool> = nodes
            .iter()
            .map(|node| {
                !node.breaks.is_empty()
                    && node.tokens.1 < self.code_len()
                    && lines.too_long(rows(node.tokens), line_length)
                    && node
                        .breaks
                        .iter()
                        .all(|br| !self.ends_line(br.tokens.1) && (!br.to_fit || fits(node, br)))
            })
            .collect();
        let within = |inner: &Breakable, outer: &Breakable| {
            inner.range != outer.range
                && outer.range.start <= inner.range.start
                && inner.range.end <= outer.range.end
        };

        let mut selected: Vec<usize> = (0..nodes.len())
            .filter(|&i| {
                can_break[i]
                    && !(0..nodes.len()).any(|j| can_break[j] && within(&nodes[i], &nodes[j]))
            })
            .collect();
        // Nested nodes of the same kind are broken together, such as 'a + b + c'
        let mut next = 0;
        while next < selected.len() {
            let parent = selected[next];
            selected.extend((0..nodes.len()).filter(|&i| {
                can_break[i]
                    && nodes[i].parent == Some(parent)
                    && nodes[i].pattern == nodes[parent].pattern
            }));
            next += 1;
        }

        let breaks: Vec<(usize, usize)> = selected
            .iter()
            .flat_map(|&i| nodes[i].breaks.iter().map(move |br| (&nodes[i], br)))
            .map(|(node, br)| (br.tokens.1 + 1, next_indent(node, br)))
            .collect();
        for (i, indent) in &breaks {
            self.break_gap(*i, *indent);
        }
        !breaks.is_empty()
    }

    fn break_gap(&mut self, i: usize, indent: usize) {
        self.gaps[i] = format!(" &\n{}", " ".repeat(indent)).into();
    }

    /// Indentation of a line split off the one at `row`: the first line of a
    /// statement opens a new level of indentation
    fn split_indent(lines: &Lines, row: usize, settings: &FormatSettings) -> usize {
        lines.indent(row) + if row == 0 { settings.indent_width } else { 0 }
    }

    fn split_strings(&mut self, settings: &FormatSettings) {
        let mut row = 0;
        loop {
            let lines = self.lines();
            let Some(line) = lines.lines.get(row) else {
                return;
            };
            if line.len() > settings.line_length
                && let Some(column) = find_string_split(
                    line,
                    settings.line_length.saturating_sub(1),
                    lines.open_strings()[row],
                )
                && let Some(i) = lines.tokens.iter().position(|(start, end)| {
                    (start.row, start.column) < (row, column)
                        && (row, column) < (end.row, end.column)
                })
            {
                let indent = Self::split_indent(&lines, row, settings);
                // Where the line is split in the text of the token
                let start = lines.tokens[i].0;
                let before: usize = lines.lines[start.row..row]
                    .iter()
                    .map(|l| l.len() + 1)
                    .sum();
                let offset = before + column - start.column;
                let (first, rest) = self.texts[i].split_at(offset);
                self.texts[i] = format!("{first}&\n{}&{rest}", " ".repeat(indent)).into();
            }
            row += 1;
        }
    }

    fn break_at_blanks(&mut self, no_split: &[(usize, usize)], settings: &FormatSettings) {
        let mut row = 0;
        loop {
            let lines = self.lines();
            let Some(line) = lines.lines.get(row) else {
                return;
            };
            // The gap which is the blank at a column
            let gap_at = |column: usize| {
                (1..self.code_len()).find(|&i| {
                    let (before, after) = (lines.tokens[i - 1].1, lines.tokens[i].0);
                    before.row == row && after.row == row && before.column == column
                })
            };
            let allowed = |column: usize| {
                gap_at(column).is_some_and(|i| {
                    !no_split
                        .iter()
                        .any(|&(first, last)| first <= i && i <= last + 1)
                })
            };
            if line.len() > settings.line_length
                && !line.trim_start().starts_with('!')
                && let Some(column) = find_blank_split(
                    line,
                    settings.line_length,
                    lines.open_strings()[row],
                    allowed,
                )
                && let Some(i) = gap_at(column)
            {
                let indent = Self::split_indent(&lines, row, settings);
                self.break_gap(i, indent);
            }
            row += 1;
        }
    }

    /// Put a trailing comment that makes its line too long on a line of its own,
    /// and wrap long comments on lines of their own (if enabled)
    fn wrap_comments(&mut self, settings: &FormatSettings) {
        let line_length = settings.line_length;
        if let Some(indent) = self.trailing_comment
            && self.code_len() > 0
        {
            let lines = self.lines();
            let i = self.code_len();
            let comment = self.texts[i].len();
            if lines.end().column + 1 + comment > line_length
                && (settings.split_comments || indent + comment <= line_length)
            {
                self.gaps[i] = format!("\n{}", " ".repeat(indent)).into();
            }
        }
        if !settings.split_comments {
            return;
        }
        for i in 0..self.texts.len() {
            let own_line = i == 0 || self.gaps[i].contains('\n');
            if !own_line || !self.texts[i].starts_with('!') {
                continue;
            }
            let indent = self.gaps[i].rsplit('\n').next().unwrap_or_default();
            let line = format!("{indent}{}", self.texts[i]);
            if line.len() > line_length
                && let Some(parts) = split_comment(&line, line_length)
            {
                self.texts[i] = parts.join("\n")[indent.len()..].to_string().into();
            }
        }
    }
}
