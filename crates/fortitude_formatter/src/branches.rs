//! Parsing the branches of preprocessor conditionals individually.
//!
//! The branches of a conditional often hold alternatives for the same part of a
//! construct, such as two versions of a `subroutine` statement, so that the
//! source can't be parsed as a whole. It can be with only one branch of each
//! conditional, and without the directives. A [`Variant`] is such a selection.
//! There are as many variants as needed for each branch to be in one of them.
//!
//! The parser is given the whole source and the ranges to read, so positions in
//! the tree of a variant are positions in the source.

use std::{collections::HashSet, ops::Range};

use tree_sitter::{Parser, Point, Tree};

use crate::preprocessor::{Directive, directive_continues, directive_kind};

/// Lines of code between two directives
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub(crate) range: Range<usize>,
    /// Whether no earlier variant has this chunk
    pub(crate) new: bool,
}

/// The source with one branch of each conditional, in order
pub(crate) type Variant = Vec<Chunk>;

#[derive(Debug)]
enum Item {
    Code(Range<usize>),
    Conditional(Vec<Vec<Item>>),
}

/// The directives of a source, and the code between them
#[derive(Debug)]
pub(crate) struct Branches {
    pub(crate) directives: Vec<Range<usize>>,
    items: Vec<Item>,
}

/// End of the directive starting at `start`, which may be continued on the
/// following lines
pub(crate) fn directive_end(source: &str, start: usize) -> usize {
    let mut end = start;
    for line in source[start..].split_inclusive('\n') {
        end += line.len();
        if !directive_continues(line) {
            break;
        }
    }
    start + source[start..end].trim_end().len()
}

impl Branches {
    pub(crate) fn new(source: &str) -> Self {
        let mut directives = vec![];
        // The items at each level, with the finished branches of the
        // conditional around them
        let mut stack: Vec<(Vec<Vec<Item>>, Vec<Item>)> = vec![(vec![], vec![])];
        let mut position = 0;
        let mut code_start = 0;
        let close = |stack: &mut Vec<(Vec<Vec<Item>>, Vec<Item>)>| {
            if let Some((mut branches, branch)) = stack.pop() {
                branches.push(branch);
                if let Some((_, items)) = stack.last_mut() {
                    items.push(Item::Conditional(branches));
                }
            }
        };
        while position < source.len() {
            let line_end = source[position..]
                .find('\n')
                .map_or(source.len(), |i| position + i + 1);
            let line = &source[position..line_end];
            let Some(kind) = directive_kind(line) else {
                position = line_end;
                continue;
            };
            let start = position + (line.len() - line.trim_start().len());
            let end = directive_end(source, start);
            if let Some((_, items)) = stack.last_mut()
                && code_start < position
            {
                items.push(Item::Code(code_start..position));
            }
            directives.push(start..end);
            position = source[end..]
                .find('\n')
                .map_or(source.len(), |i| end + i + 1);
            code_start = position;

            let nested = stack.len() > 1;
            match kind {
                Directive::If => stack.push((vec![], vec![])),
                Directive::Else if nested => {
                    if let Some((branches, items)) = stack.last_mut() {
                        branches.push(std::mem::take(items));
                    }
                }
                Directive::EndIf if nested => close(&mut stack),
                _ => {}
            }
        }
        if let Some((_, items)) = stack.last_mut()
            && code_start < source.len()
        {
            items.push(Item::Code(code_start..source.len()));
        }
        // Conditionals without an '#endif'
        while stack.len() > 1 {
            close(&mut stack);
        }
        let items = stack.pop().map_or(vec![], |(_, items)| items);
        Self { directives, items }
    }

    /// The variants of the source. Corresponding branches of several
    /// conditionals are in the same variant, as their conditions are often the
    /// same.
    pub(crate) fn variants(&self) -> Vec<Variant> {
        let mut seen = HashSet::new();
        let mut variants = vec![];
        while variants.is_empty() || has_new(&self.items, &seen) {
            let mut variant = vec![];
            select(&self.items, &mut seen, &mut variant);
            variants.push(variant);
        }
        variants
    }
}

/// Whether some of the code in `items` isn't in `seen`, the starts of chunks
fn has_new(items: &[Item], seen: &HashSet<usize>) -> bool {
    items.iter().any(|item| match item {
        Item::Code(range) => !seen.contains(&range.start),
        Item::Conditional(branches) => branches.iter().any(|branch| has_new(branch, seen)),
    })
}

/// Add `items` to `variant`, with the first branch of each conditional that has
/// new code, or else its first branch
fn select(items: &[Item], seen: &mut HashSet<usize>, variant: &mut Variant) {
    for item in items {
        match item {
            Item::Code(range) => variant.push(Chunk {
                range: range.clone(),
                new: seen.insert(range.start),
            }),
            Item::Conditional(branches) => {
                let new = branches.iter().find(|branch| has_new(branch, seen));
                if let Some(branch) = new.or(branches.first()) {
                    select(branch, seen, variant);
                }
            }
        }
    }
}

/// Parse only the code of `source` in `variant`
pub(crate) fn parse_variant(source: &str, variant: &Variant) -> Option<Tree> {
    // Without any range, the parser reads the whole source
    if variant.is_empty() {
        return None;
    }
    let (mut position, mut point) = (0, Point::new(0, 0));
    let mut advance = |to: usize| {
        let text = &source[position..to];
        point = match text.rfind('\n') {
            Some(i) => Point::new(point.row + text.matches('\n').count(), text.len() - i - 1),
            None => Point::new(point.row, point.column + text.len()),
        };
        position = to;
        point
    };
    let ranges: Vec<tree_sitter::Range> = variant
        .iter()
        .map(|Chunk { range, .. }| tree_sitter::Range {
            start_byte: range.start,
            start_point: advance(range.start),
            end_byte: range.end,
            end_point: advance(range.end),
        })
        .collect();

    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_fortran::LANGUAGE.into())
        .expect("Error loading Fortran parser");
    parser
        .set_included_ranges(&ranges)
        .expect("chunks are in order");
    parser.parse(source, None)
}

#[cfg(test)]
mod tests {
    use super::Branches;

    /// The lines of each variant, the new ones marked with '+'
    fn variants(source: &str) -> Vec<String> {
        let source = source.replace(' ', "\n") + "\n";
        Branches::new(&source)
            .variants()
            .iter()
            .map(|variant| {
                let chunks: Vec<String> = variant
                    .iter()
                    .map(|chunk| {
                        let mark = if chunk.new { "+" } else { "" };
                        format!("{mark}{}", source[chunk.range.clone()].trim())
                    })
                    .collect();
                chunks.join(" ")
            })
            .collect()
    }

    #[test]
    fn corresponding_branches() {
        assert_eq!(
            variants("a #if b #else c #endif d #if e #elif f #else g #endif"),
            ["+a +b +d +e", "a +c d +f", "a b d +g"]
        );
    }

    #[test]
    fn nested() {
        assert_eq!(
            variants("#if #if a #else b #endif c #else d #endif e"),
            ["+a +c +e", "+b c e", "+d e"]
        );
    }

    #[test]
    fn incomplete() {
        assert_eq!(variants("a #else b #endif #if c"), ["+a +b +c"]);
        assert_eq!(variants("#if #else a #endif"), ["+a"]);
        assert_eq!(variants("#define"), [""]);
    }
}
