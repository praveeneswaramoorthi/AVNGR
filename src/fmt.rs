//! Source formatter for AVNGR (`avngr fmt`).
//!
//! The formatter is deliberately self-contained (zero external crates). It
//! tokenizes source without discarding comments or blank-line information,
//! normalizes indentation and operator/brace spacing, and preserves comments.

use crate::error::{CompileError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
enum FmtKind {
    Word,
    Number,
    String,
    LineComment,
    BlockComment,
    Punct,
    Op,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FmtToken {
    text: String,
    kind: FmtKind,
    newlines_before: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    Block,
    Struct,
}

/// Format AVNGR source with 4-space indentation, normalized spacing, and
/// preserved comments/blank lines.
pub fn format_source(source: &str) -> Result<String> {
    let tokens = tokenize(source)?;
    if tokens.is_empty() {
        return Ok(String::new());
    }
    let mut formatter = Formatter::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        let inside_struct = matches!(formatter.braces.last(), Some(BraceKind::Struct));
        let is_comment = matches!(token.kind, FmtKind::LineComment | FmtKind::BlockComment);

        let join_snap = formatter.last_closed_block
            && matches!(token.text.as_str(), "snap" | "breach")
            && token.newlines_before < 2;
        let join_comment = formatter.last_closed_block
            && is_comment
            && token.newlines_before == 0;
        let collapse_struct_newline = inside_struct && !is_comment;

        if token.text != "}" {
            formatter.last_closed_block = false;
        }

        if !join_snap && !join_comment && !collapse_struct_newline {
            if token.newlines_before >= 2 {
                formatter.ensure_newline();
                if !formatter.out.is_empty() {
                    for _ in 1..token.newlines_before {
                        formatter.out.push('\n');
                    }
                }
            } else if token.newlines_before >= 1 {
                formatter.ensure_newline();
            }
        }

        match token.kind {
            FmtKind::LineComment => {
                if !formatter.at_line_start {
                    formatter.out.push(' ');
                }
                formatter.write_line_indent();
                formatter.out.push_str(&token.text);
                formatter.ensure_newline();
            }
            FmtKind::BlockComment => {
                let need_space = !formatter.at_line_start && formatter.need_space_before(token);
                formatter.begin_token(need_space);
                formatter.out.push_str(&token.text);
                formatter.after_token(token, false);
            }
            _ if token.text == "{" => {
                let kind = if formatter.is_block_brace() {
                    BraceKind::Block
                } else {
                    BraceKind::Struct
                };
                let need_space = !formatter.at_line_start
                    && !matches!(
                        formatter.prev.as_ref().map(|p| p.text.as_str()),
                        Some("(" | "[" | ".")
                    );
                formatter.begin_token(need_space);
                formatter.out.push('{');
                formatter.braces.push(kind);
                formatter.after_token(token, false);
                if kind == BraceKind::Block {
                    formatter.indent += 1;
                    let next_inline_comment = tokens
                        .get(index + 1)
                        .map(|next| {
                            matches!(next.kind, FmtKind::LineComment | FmtKind::BlockComment)
                                && next.newlines_before == 0
                        })
                        .unwrap_or(false);
                    if !next_inline_comment {
                        formatter.ensure_newline();
                    }
                }
            }
            _ if token.text == "}" => {
                let kind = formatter.braces.pop().unwrap_or(BraceKind::Block);
                if kind == BraceKind::Block {
                    formatter.ensure_newline();
                    formatter.indent = formatter.indent.saturating_sub(1);
                    formatter.write_line_indent();
                    formatter.out.push('}');
                    formatter.after_token(token, false);
                    let next = tokens.get(index + 1);
                    let join_snap_next = next
                        .map(|next| {
                            matches!(next.text.as_str(), "snap" | "breach")
                                && next.newlines_before < 2
                        })
                        .unwrap_or(false);
                    let join_comment_next = next
                        .map(|next| {
                            matches!(
                                next.kind,
                                FmtKind::LineComment | FmtKind::BlockComment
                            ) && next.newlines_before == 0
                        })
                        .unwrap_or(false);
                    if join_snap_next || join_comment_next {
                        formatter.last_closed_block = true;
                    } else {
                        formatter.last_closed_block = false;
                        formatter.ensure_newline();
                    }
                } else {
                    let need_space = !formatter.at_line_start
                        && formatter
                            .prev
                            .as_ref()
                            .map(|prev| prev.text.as_str())
                            != Some("{");
                    formatter.begin_token(need_space);
                    formatter.out.push('}');
                    formatter.after_token(token, false);
                }
            }
            FmtKind::Punct if token.text == "," => {
                formatter.begin_token(false);
                formatter.out.push(',');
                formatter.after_token(token, false);
            }
            FmtKind::Punct if token.text == ";" => {
                formatter.begin_token(false);
                formatter.out.push(';');
                formatter.after_token(token, false);
                let next_inline_comment = tokens
                    .get(index + 1)
                    .map(|next| {
                        matches!(next.kind, FmtKind::LineComment | FmtKind::BlockComment)
                            && next.newlines_before == 0
                    })
                    .unwrap_or(false);
                if !next_inline_comment {
                    formatter.ensure_newline();
                }
            }
            FmtKind::Op
                if token.text == "<"
                    && (formatter.generic_depth > 0
                        || matches!(
                            formatter.prev.as_ref().map(|p| p.text.as_str()),
                            Some("map" | "list" | "query_one" | "query_all")
                        )) =>
            {
                formatter.begin_token(false);
                formatter.out.push('<');
                formatter.after_token(token, false);
                formatter.generic_depth += 1;
            }
            FmtKind::Op if token.text == ">" && formatter.generic_depth > 0 => {
                formatter.begin_token(false);
                formatter.out.push('>');
                formatter.after_token(token, false);
                formatter.generic_depth -= 1;
            }
            FmtKind::Op => {
                let unary = formatter.is_unary_operator(token);
                let need_space = formatter.need_space_before(token);
                formatter.begin_token(need_space);
                formatter.out.push_str(&token.text);
                formatter.after_token(token, unary);
            }
            _ => {
                let need_space = formatter.need_space_before(token);
                formatter.begin_token(need_space);
                formatter.out.push_str(&token.text);
                formatter.after_token(token, false);
            }
        }
        if matches!(token.text.as_str(), "snap" | "breach") {
            formatter.last_closed_block = false;
        }
        index += 1;
    }

    let mut out = formatter.out;
    while out.ends_with("\n\n") {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

const BLOCK_STARTERS: &[&str] = &[
    "mission", "hero", "portal", "worth", "snap", "endgame", "patrol", "shield", "breach",
];

const VALUE_KEYWORDS_BEFORE_BRACKET: &[&str] = &[
    "in", "extract", "worth", "snap", "jarvis", "stark", "banner", "breach", "shield", "patrol",
    "endgame",
];

struct Formatter {
    out: String,
    indent: usize,
    at_line_start: bool,
    line_tokens: Vec<String>,
    prev: Option<FmtToken>,
    prev_unary: bool,
    braces: Vec<BraceKind>,
    last_closed_block: bool,
    generic_depth: usize,
}

impl Formatter {
    fn new() -> Formatter {
        Formatter {
            out: String::new(),
            indent: 0,
            at_line_start: true,
            line_tokens: Vec::new(),
            prev: None,
            prev_unary: false,
            braces: Vec::new(),
            last_closed_block: false,
            generic_depth: 0,
        }
    }

    fn ensure_newline(&mut self) {
        if !self.at_line_start {
            self.out.push('\n');
            self.at_line_start = true;
            self.line_tokens.clear();
            self.prev = None;
            self.prev_unary = false;
            self.last_closed_block = false;
        }
    }

    fn write_line_indent(&mut self) {
        if self.at_line_start {
            for _ in 0..self.indent {
                self.out.push_str("    ");
            }
            self.at_line_start = false;
        }
    }

    fn begin_token(&mut self, need_space: bool) {
        if self.at_line_start {
            self.write_line_indent();
        } else if need_space {
            self.out.push(' ');
        }
    }

    fn after_token(&mut self, token: &FmtToken, unary: bool) {
        if !matches!(token.kind, FmtKind::LineComment | FmtKind::BlockComment) {
            self.line_tokens.push(token.text.clone());
        }
        self.prev = Some(token.clone());
        self.prev_unary = unary;
    }

    fn is_block_brace(&self) -> bool {
        self.line_tokens
            .iter()
            .any(|token| BLOCK_STARTERS.contains(&token.as_str()))
    }

    fn is_unary_operator(&self, token: &FmtToken) -> bool {
        if !matches!(token.text.as_str(), "-" | "!") {
            return false;
        }
        let Some(prev) = &self.prev else {
            return true;
        };
        if self.prev_unary {
            return false;
        }
        if prev.kind == FmtKind::Op {
            return true;
        }
        if matches!(
            prev.text.as_str(),
            "(" | "[" | "{" | "," | ":" | ";" | "="
        ) {
            return true;
        }
        if prev.kind == FmtKind::Word
            && matches!(
                prev.text.as_str(),
                "worth"
                    | "snap"
                    | "extract"
                    | "in"
                    | "as"
                    | "breach"
                    | "shield"
                    | "patrol"
                    | "endgame"
                    | "mission"
                    | "hero"
                    | "portal"
                    | "stark"
                    | "banner"
                    | "jarvis"
            )
        {
            return true;
        }
        false
    }

    fn need_space_before(&self, token: &FmtToken) -> bool {
        let Some(prev) = &self.prev else {
            return false;
        };
        if self.at_line_start {
            return false;
        }
        let p = prev.text.as_str();
        if matches!(token.text.as_str(), "," | ";" | ")" | "]" | ":" | ".") {
            return false;
        }
        if matches!(token.kind, FmtKind::LineComment | FmtKind::BlockComment) {
            return true;
        }
        if token.text == "(" {
            return matches!(
                p,
                "worth" | "patrol" | "snap" | "shield" | "endgame" | "breach"
            );
        }
        if token.text == "[" {
            if prev.kind == FmtKind::Word {
                return VALUE_KEYWORDS_BEFORE_BRACKET.contains(&p);
            }
            if matches!(p, ")" | "]" | "}") || matches!(prev.kind, FmtKind::Number | FmtKind::String)
            {
                return false;
            }
            return !matches!(p, "(" | "[" | ".");
        }
        if token.kind == FmtKind::Op {
            if self.is_unary_operator(token) {
                if matches!(p, "(" | "[" | "{" | "." | "-" | "!") {
                    return false;
                }
                return true;
            }
            return !matches!(p, "(" | "[" | "{" | "." | "!");
        }
        if self.prev_unary {
            return false;
        }
        if p == "<" && self.generic_depth > 0 {
            return false;
        }
        if p == "{" {
            return true;
        }
        if p == "." || p == "(" || p == "[" {
            return false;
        }
        if p == "}" || p == ")" || p == "]" {
            return true;
        }
        if p == "," || p == ":" {
            return true;
        }
        if prev.kind == FmtKind::Op {
            return true;
        }
        matches!(
            prev.kind,
            FmtKind::Word | FmtKind::Number | FmtKind::String
        )
    }
}

fn tokenize(source: &str) -> Result<Vec<FmtToken>> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut pending_newlines = 0usize;

    while index < chars.len() {
        let c = chars[index];
        if c == '\n' {
            pending_newlines += 1;
            index += 1;
            continue;
        }
        if c == '\r' || c.is_whitespace() {
            index += 1;
            continue;
        }

        let start_newlines = pending_newlines;
        pending_newlines = 0;

        if c == '/' && chars.get(index + 1) == Some(&'/') {
            let start = index;
            index += 2;
            while index < chars.len() && chars[index] != '\n' && chars[index] != '\r' {
                index += 1;
            }
            let text: String = chars[start..index].iter().collect();
            tokens.push(FmtToken {
                text,
                kind: FmtKind::LineComment,
                newlines_before: start_newlines,
            });
            continue;
        }

        if c == '/' && chars.get(index + 1) == Some(&'*') {
            let start = index;
            index += 2;
            let mut closed = false;
            while index + 1 < chars.len() {
                if chars[index] == '*' && chars[index + 1] == '/' {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                return Err(CompileError::plain("unterminated block comment"));
            }
            let text: String = chars[start..index].iter().collect();
            tokens.push(FmtToken {
                text,
                kind: FmtKind::BlockComment,
                newlines_before: start_newlines,
            });
            continue;
        }

        if c == '"' {
            let start = index;
            index += 1;
            let mut closed = false;
            while index < chars.len() {
                match chars[index] {
                    '\\' => {
                        index += 2;
                    }
                    '"' => {
                        index += 1;
                        closed = true;
                        break;
                    }
                    '\n' => {
                        return Err(CompileError::plain("unterminated string literal"));
                    }
                    _ => index += 1,
                }
            }
            if !closed {
                return Err(CompileError::plain("unterminated string literal"));
            }
            let text: String = chars[start..index].iter().collect();
            tokens.push(FmtToken {
                text,
                kind: FmtKind::String,
                newlines_before: start_newlines,
            });
            continue;
        }

        if c.is_ascii_digit() {
            let start = index;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            if chars.get(index) == Some(&'.')
                && chars
                    .get(index + 1)
                    .map(|d| d.is_ascii_digit())
                    .unwrap_or(false)
            {
                index += 1;
                while index < chars.len() && chars[index].is_ascii_digit() {
                    index += 1;
                }
            }
            if matches!(chars.get(index), Some('e' | 'E')) {
                let mut look = index + 1;
                if matches!(chars.get(look), Some('+' | '-')) {
                    look += 1;
                }
                if chars
                    .get(look)
                    .map(|d| d.is_ascii_digit())
                    .unwrap_or(false)
                {
                    index = look + 1;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                }
            }
            let text: String = chars[start..index].iter().collect();
            tokens.push(FmtToken {
                text,
                kind: FmtKind::Number,
                newlines_before: start_newlines,
            });
            continue;
        }

        if c.is_alphabetic() || c == '_' {
            let start = index;
            index += 1;
            while index < chars.len()
                && (chars[index].is_alphanumeric() || chars[index] == '_')
            {
                index += 1;
            }
            let text: String = chars[start..index].iter().collect();
            tokens.push(FmtToken {
                text,
                kind: FmtKind::Word,
                newlines_before: start_newlines,
            });
            continue;
        }

        let rest: String = chars[index..].iter().take(3).collect();
        let mut matched_op: Option<&str> = None;
        for candidate in [
            "->", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=",
        ] {
            if rest.starts_with(candidate) {
                matched_op = Some(candidate);
                break;
            }
        }
        if let Some(op) = matched_op {
            index += op.chars().count();
            tokens.push(FmtToken {
                text: op.to_string(),
                kind: FmtKind::Op,
                newlines_before: start_newlines,
            });
            continue;
        }

        if matches!(c, '+' | '-' | '*' | '/' | '%' | '<' | '>' | '=' | '!') {
            index += 1;
            tokens.push(FmtToken {
                text: c.to_string(),
                kind: FmtKind::Op,
                newlines_before: start_newlines,
            });
            continue;
        }

        if matches!(c, '(' | ')' | '{' | '}' | '[' | ']' | ',' | ':' | ';' | '.') {
            index += 1;
            tokens.push(FmtToken {
                text: c.to_string(),
                kind: FmtKind::Punct,
                newlines_before: start_newlines,
            });
            continue;
        }

        return Err(CompileError::plain(format!(
            "unsupported character `{c}` in formatter"
        )));
    }

    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_indentation_spacing_preserving_comments_and_blank_lines() {
        let source = "\
mission   main(){
stark x=1+2 // add
// note

worth x>2{
jarvis(\"x={x}\")
}snap{
jarvis(\"small\")
}
}
";
        let formatted = format_source(source).unwrap();
        let expected = "\
mission main() {
    stark x = 1 + 2 // add
    // note

    worth x > 2 {
        jarvis(\"x={x}\")
    } snap {
        jarvis(\"small\")
    }
}
";
        assert_eq!(formatted, expected);
        assert_eq!(format_source(&formatted).unwrap(), formatted);
    }

    #[test]
    fn formats_struct_literals_map_indexing_and_operators() {
        let source = "\
assemble \"./lib.avngr\" as lib
hero User{
id:int
name:string
mission new(id:int)->User{
extract User{id:id,name:\"x\"}
}
}
mission main(){
banner u=lib.User{id:1,name:\"Tony\"}
banner counts:map<string,int> = map.new()
counts[\"a\"]=1
counts[\"a\"]+=1
stark ok=!false&&u.id>=0
jarvis(\"{}\",ok)
}
";
        let formatted = format_source(source).unwrap();
        let expected = "\
assemble \"./lib.avngr\" as lib
hero User {
    id: int
    name: string
    mission new(id: int) -> User {
        extract User { id: id, name: \"x\" }
    }
}
mission main() {
    banner u = lib.User { id: 1, name: \"Tony\" }
    banner counts: map<string, int> = map.new()
    counts[\"a\"] = 1
    counts[\"a\"] += 1
    stark ok = !false && u.id >= 0
    jarvis(\"{}\", ok)
}
";
        assert_eq!(formatted, expected);
    }

    #[test]
    fn formats_map_loop_destructuring_and_semicolons() {
        let source = "\
mission main(){
banner counts:map<string,int>=map.new()
counts[\"a\"]=1
banner total=0
patrol(k,v)in counts{
total+=v
}
stark a=1;stark b=2
jarvis(\"{} {}\",a,b)
}
";
        let formatted = format_source(source).unwrap();
        assert!(formatted.contains("patrol (k, v) in counts {"));
        assert!(formatted.contains("total += v"));
        assert!(formatted.contains("stark a = 1;\n    stark b = 2"));
    }

    #[test]
    fn preserves_strings_and_block_comments() {
        let source = "mission main(){/* keep  { x } */ jarvis(\"a  b {name}\")}\n";
        let formatted = format_source(source).unwrap();
        assert!(formatted.contains("/* keep  { x } */"));
        assert!(formatted.contains("jarvis(\"a  b {name}\")"));
    }
}
