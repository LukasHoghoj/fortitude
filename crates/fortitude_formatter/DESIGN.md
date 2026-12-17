# Formatter engine

The formatter runs tree-sitter queries (`fortran.scm`, `wrap.scm`) directly on a
single syntax tree, and only changes the whitespace between its tokens.

It replaces a formatter that ran topiary on the text and patched its output with
text-level passes. That was slow on large files and hard to extend, which is what
the comparisons with topiary and "the current formatter" below refer to.

## Goals

1. **One parse.** A format request parses the source at most once (except for
   [conditionals the grammar can't parse](#branches)), and can use
   a tree it is given (the linter's, or the language server's) instead. No
   re-parsing to break lines, find no-split ranges or select range slices.

2. **Incremental updates.** The language server keeps the tree of a document,
   updates it with `Tree::edit` and re-parses incrementally. The cost of
   formatting depends on the region formatted, not on the size of the file.

3. **Native range formatting.** Formatting a range only computes the
   whitespace between the tokens in that range. The levels of indentation come
   from the tree (the indentation captures of the ancestors), and their columns
   from the code around the range. No slices wrapped in a fake module, and no
   diffing.

4. **Minimal edits.** The result is a list of edits to the gaps between
   tokens, so that unchanged code produces no edits. Whole-file formatting is
   the special case of the range being the whole file.

5. **Tokens are kept by construction.** The engine only decides what goes
   between tokens: spaces, line breaks, indentation and `&` continuations.
   Changes to tokens (splitting long strings and comments) are separate,
   explicit rewrites.

6. **Native line continuations.** Continuation lines, the `&` at their start
   and end, and comments on continued lines are part of the gaps between
   tokens. There is no joining before formatting and restoring afterwards.

7. **Native line breaking.** `wrap.scm` (`@root`, `@break-after`,
   `@break-to-fit`, `@no-break`, `@no-split`) is applied once, while the lines
   are laid out, with line widths known from the gaps. No loop of breaking and
   re-parsing.

8. **Comments, labels and errors are first class.** Trailing comments,
   comments in the first column, statement labels (`col0-labels`) and parse
   errors are handled in the model, not hidden behind text markers. An `ERROR`
   node is kept exactly as in the source, as a single token, and the code
   around it, also on the same line, is formatted as usual. A parse error
   never makes formatting fail.

   Line structure doesn't depend on which kinds of nodes are statements. A
   macro call such as `_LOG_(...)` is parsed as a `call_expression`, which is
   missing from the `@append_hardline` lists of the topiary query (and can't
   simply be added, as it is mostly part of an expression). Topiary then joins
   it with the next line, giving a syntax error. With statement boundaries
   taken from the source,

   ```fortran
   a = 1; _LOG_("initialized a = " // str(1)); a = a + 1;
   _LOG_("done")
   a = 2
   ```

   keeps its three lines, and only whitespace within the statements may
   change.

9. **Preprocessor directives are in the tree.** Directives are parsed as far
   as the grammar allows (`#if`, `#ifdef`, ..., and the others the grammar
   supports), instead of being split out of the source. Directive lines keep
   their position in the source (usually the first column), and directive
   nodes are transparent for indentation: code within `#ifdef` is indented
   like the code around it. Where the grammar can't make sense of the code, as
   with branches holding alternative halves of a construct, the
   [branches are parsed individually](#branches).

10. **The rules stay in queries, and only say what is a style choice.**
   Formatting rules are written in tree-sitter queries, with a small set of
   captures of our own (see [Query vocabulary](#query-vocabulary)). What
   follows from the language or the source (keeping tokens apart, statement
   boundaries, blank lines) is done by the engine, not by rules. The old and
   new engine are compared on their output.

11. **Same output.** Formatting is idempotent, and the new engine gives the
    same output as the current formatter on the snapshot tests, apart from
    differences we decide are improvements.

12. **Fast.** Formatting time grows linearly with the size of the file. A
    target for a large file is to be set once there are measurements of the
    current formatter.

## Non-goals

- A general formatter for other languages, or compatibility with topiary's
  queries.
- Changing the spelling of keywords, such as `endif` to `end if`. These are
  single tokens, so this is a lint rule with a fix, not formatting.

## Query vocabulary

Topiary drops all whitespace of the input and rebuilds the text from the leaf
nodes, so every space, line break and indentation must be added by a rule,
and rules that add too much are cancelled by others. Most of `fortran.scm` is
there for that reason. The engine only changes whitespace between the tokens
of the source, which makes most of it unnecessary:

| Topiary capture | Why it was needed | Replaced by |
|---|---|---|
| `@append_hardline`, and the statement lists after `then`, `else`, `case`, ... | Line breaks of the input are dropped, so every kind of statement must be listed (a statement-level `call_expression`, as for macro calls, isn't) | Statement boundaries of the source (a line break that isn't a continuation, or `;`) |
| `";" @append_hardline` and `rejoin_statements` | Same | Statements separated by `;` stay on one line |
| `@allow_blank_line_before`, `@append_input_softline` | Same | Blank lines (at most one in a row) and lines with errors are kept from the source |
| `@leaf` on `number_literal`, `character_length` | Text not in any leaf node would be lost | Nothing: gaps only contain whitespace |
| `"end" @append_space . "if"`, `"go" . "to"`, `"double"`, `"in" . "out"`, `procedure_kind` with `#not-eq?`, ... | Keywords would be glued together | A lexical rule in the engine: a space is kept between tokens that would otherwise read differently (`end if`, `0 .and.`, `/ /`, `* *`) |
| `@append_antispace`, `@prepend_antispace` | Cancel spaces added by broad rules like `(name) @prepend_space @append_space` | No space by default, with spaces only from the lexical rule and narrow style rules. `@nospace` for the rare exceptions |
| Indentation captures on `(`, `argument_list`, `parameters`, `included_items`, the right-hand side of assignments | Only affect continuation lines | The indentation of continuation lines is part of line breaking (`wrap.scm`) |
| `@append_indent_start`, `@prepend_indent_end` on blocks | Indentation is counted along the token stream from the start of the file | Line-based indentation computed from the ancestors of a line: `@indent.begin` (block constructs), `@indent.branch` (`else`, `case`, `contains`, ...), `@indent.end` (`end` statements). This is what range formatting needs. |

The captures of the new engine:

- `@space.before`, `@space.after`, `@nospace.before`, `@nospace.after`:
  spacing as a style choice (around operators, `=`, `::`, after `,`, between
  a keyword and `(`, ...). `@nospace` wins over `@space`. Other gaps within a
  line are empty unless the lexical rule requires a space.
- `@indent.begin`, `@indent.branch`, `@indent.end`: indentation of the lines
  of block constructs.
- `@verbatim`: nodes kept exactly as in the source (work-arounds for parse
  problems, such as `end block data`).
- `@single-line`: statements that are never broken (`include`).
- `wrap.scm` is unchanged: `@root`, `@break-after`, `@break-to-fit`,
  `@no-break`, `@no-split`.

No predicates are needed so far. The exact semantics of the indentation
captures (relative to the line where the `@indent.begin` node starts, as in
the indentation queries of Neovim and Helix) are to be checked against the
grammar, e.g. that the body of an `else` is within the `else_clause` node.

## Model

- **Tokens**: the leaf nodes of the tree in order (and `@leaf` nodes, which
  are kept as whole tokens), each with its source text.
- **Gaps**: what is between two consecutive tokens. The formatting query sets
  flags on gaps (space, antispace, hardline, indent change, blank line
  allowed). Comments and the source's line breaks and continuations are
  recorded in the gap they are in.
- **Layout**: gaps are resolved to `""`, `" "`, or a line break with an
  indentation level. Line breaking then turns some gaps within a statement
  into continuations (`" &\n" + indent`).
- **Output**: an edit for each gap whose resolved text differs from the
  source.

### Branches

If the tree has errors and the source has directives, the source is parsed again
with one branch of each conditional at a time, and without the directive lines
(`branches.rs`). There are as many of these variants as needed for each branch to
be in one of them. The n-th branches of several conditionals are in the same
variant, as their conditions are often the same. This also handles fypp.

The parser reads the parts of the source in a variant with
`Parser::set_included_ranges`, so that positions in each tree are positions in
the source. The tokens of a branch are taken from the first variant it is in, and
the directives are tokens as well. From there on, there is a single list of
tokens for the whole source, and gaps and layout don't know about variants. The
code after a conditional is indented as following its first branch.

## Plan

1. Prototype the gap model, the lexical rule, and the new spacing and
   indentation captures (a new, much smaller `fortran.scm`), without line
   breaking. Compare it with the current output on the snapshot inputs.
2. Make continuations, comments, labels, parse errors and preprocessor
   directives native.
3. Make line breaking native with `wrap.scm`.
4. Range formatting and edits; use them in the CLI and the language server.
5. Reuse the language server's tree, with incremental re-parsing.
6. Remove topiary and the text passes it needed.

Status: all but step 5 are done, and the old formatter is removed. Formatting a
few lines of a large file now takes little longer than parsing it, so step 5 is
what makes it depend on the size of the range.

Step 5 is postponed until there is a need for it. The language server only stores
the text of a document, so it would have to keep a tree and update it with each
edit. Parsing takes about 0.8 s for 91,000 lines, which is hardly noticeable for
files of a common size. It becomes worthwhile when formatting while typing, or if
the linter uses the same tree. It only concerns the tree of the whole source: the
variants of a source whose branches are parsed individually are still parsed from
scratch, see the open questions.

## Findings

- The bodies of `else`, `case`, `elsewhere`, ... are within the nodes of these
  clauses, so `@indent.branch` only affects the line starting with the clause.
  `@indent.end` ends the indentation of its parent node, rather than removing a
  level, as a comment after the `end` statement may still be in that node.
- The grammar supports `#if`, `#ifdef`, `#ifndef`, `#elif`, `#elifdef`, `#else`,
  `#define` and `#include`, and any other `#` directive as a `preproc_call`. The
  branches of a conditional are nested: `#else` and `#elif` are children of the
  `#if` before them. fypp isn't supported.

## Open questions

- Each variant is parsed from scratch. As the text is the same and only the
  included ranges differ, the tree of the previous variant (or the given tree)
  can be passed to the parser as the old tree, without any `Tree::edit`.
  Tree-sitter then reuses the nodes outside the ranges that differ. How much that
  saves is to be measured, as nodes with errors aren't reused.

- The style of lists broken over several lines: one item per line or filled lines,
  and how they are indented. Until that is decided, `wrap.scm` has no rules for
  the names in `public`, `private`, `external`, ... statements and the values of a
  `case`, which are only broken at blanks as a last resort.
- Whether the first operand of a broken expression stays after the `=` or `(`, as it
  does now, or moves to a line of its own, so that all operands line up.

## Decided differences

- Formatted ranges are indented like the code around them: like the closest
  statement of the same level in the same block, or else a step further than the
  block. Continuation lines are indented by the width of the settings.
- A string continued without a `&` at the start of the next line isn't in the
  grammar. If the source has errors, it is parsed with the `&` and the line break
  replaced by blanks, which keeps all positions. The string itself is kept, where
  the old formatter added the `&`.

- No blank before the `(` in `assignment(=)`, `procedure(x), deferred`,
  `matrix(k, d)` and `entry f(x)`. Topiary's rules for names and `=` added one.
- `selectcase (y)` and `selecttype (x)` are spaced like `select case (y)`.
- A `;` at the end of a line is kept, as it is a token.
- The `&` at the start of a continuation line is removed if it isn't needed.
- A label before the `end` statement of a block is indented like the `end`
  statement, not like the body.
- A trailing comment after e.g. `then` that doesn't fit on the line is indented
  like the body. The current formatter only does so when formatting again.
- The trailing comment of a statement with comments on its continued lines is also
  moved if the line is too long.
- Expressions are broken at the operators of the lowest precedence first, and only
  within their operands if those are still too long.
- Lines are never broken at the `%` of a component or after `call`, even if they
  remain too long. After a condition, a block `if` is the way to shorten the line.
- `include` lines are never broken, as they can't be continued.
- Comments on continued lines don't count towards the line length, as breaking
  the code before them doesn't make them fit.
- A source in fixed form isn't changed, whatever its extension. It is recognised
  by having parse errors and `C` comment lines.
