//! Recognising preprocessor directives (C preprocessor and fypp).

/// Kind of a preprocessor directive line
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Directive {
    If,
    Else,
    EndIf,
    Other,
}

/// Classify `line` if it is a preprocessor directive (C preprocessor or fypp)
pub(crate) fn directive_kind(line: &str) -> Option<Directive> {
    let trimmed = line.trim_start();
    // fypp inline eval and direct call directives
    if trimmed.starts_with("$:") || trimmed.starts_with("@:") {
        return Some(Directive::Other);
    }
    let rest = trimmed.strip_prefix('#')?;
    // fypp control directives start with '#:'
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    let keyword: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase();
    Some(match keyword.as_str() {
        "if" | "ifdef" | "ifndef" => Directive::If,
        "elif" | "else" => Directive::Else,
        "endif" => Directive::EndIf,
        _ => Directive::Other,
    })
}

/// A directive line is continued with a trailing '\' (C preprocessor) or '&' (fypp)
pub(crate) fn directive_continues(line: &str) -> bool {
    let line = line.trim_end();
    line.ends_with('\\') || line.ends_with('&')
}
