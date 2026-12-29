//! Lightweight source maps and `rustc` JSON diagnostic rewriting.
//!
//! Codegen records which generated lines correspond to AVNGR statements and
//! items. The CLI then asks Cargo for JSON diagnostics (`--message-format=json`)
//! and rewrites references to the generated `src/main.rs` back to the original
//! `.avngr` file and line when a mapping is available.

use crate::error::Span;

/// One generated-line to AVNGR-source mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMapping {
    pub generated_line: usize,
    pub file: String,
    pub line: usize,
    pub col: usize,
}

/// Sorted collection of generated-line to AVNGR-source mappings.
#[derive(Debug, Clone, Default)]
pub struct SourceMap {
    mappings: Vec<SourceMapping>,
}

impl SourceMap {
    pub fn new() -> SourceMap {
        SourceMap {
            mappings: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.mappings.is_empty()
    }

    /// Record that `generated_line` (1-based) came from `span`.
    pub fn record(&mut self, generated_line: usize, span: &Span) {
        let mapping = SourceMapping {
            generated_line,
            file: span.file.clone(),
            line: span.line,
            col: span.col.max(1),
        };
        if let Some(last) = self.mappings.last_mut() {
            if last.generated_line == generated_line {
                *last = mapping;
                return;
            }
            if last.generated_line > generated_line {
                // Keep the list sorted even if callers record out of order.
                if let Some(existing) = self
                    .mappings
                    .iter_mut()
                    .find(|entry| entry.generated_line == generated_line)
                {
                    *existing = mapping;
                } else {
                    self.mappings.push(mapping);
                    self.mappings
                        .sort_by_key(|entry| entry.generated_line);
                }
                return;
            }
        }
        self.mappings.push(mapping);
    }

    pub fn mappings(&self) -> &[SourceMapping] {
        &self.mappings
    }

    /// Return the most recent mapping at or before `generated_line`.
    pub fn lookup(&self, generated_line: usize) -> Option<&SourceMapping> {
        let index = self
            .mappings
            .partition_point(|entry| entry.generated_line <= generated_line);
        if index == 0 {
            None
        } else {
            self.mappings.get(index - 1)
        }
    }

    /// Parse lightweight `// @avngr:<file>:<line>` markers from generated
    /// source, useful as a fallback or for externally generated files.
    pub fn from_markers(source: &str) -> SourceMap {
        let mut map = SourceMap::new();
        for (index, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix("// @avngr:") else {
                continue;
            };
            let Some((file, line_text)) = rest.rsplit_once(':') else {
                continue;
            };
            let file = file.trim();
            if file.is_empty() {
                continue;
            }
            let Ok(source_line) = line_text.trim().parse::<usize>() else {
                continue;
            };
            if source_line == 0 {
                continue;
            }
            let generated_line = index + 1;
            if let Some(last) = map.mappings.last_mut() {
                if last.generated_line == generated_line {
                    last.file = file.to_string();
                    last.line = source_line;
                    last.col = 1;
                    continue;
                }
            }
            map.mappings.push(SourceMapping {
                generated_line,
                file: file.to_string(),
                line: source_line,
                col: 1,
            });
        }
        map
    }
}

/// A diagnostic emitted by `cargo --message-format=json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustcDiagnostic {
    pub level: String,
    pub message: String,
    pub rendered: Option<String>,
}

/// Parse Cargo's JSON output and extract compiler diagnostics.
pub fn parse_rustc_diagnostics(cargo_stdout: &str) -> Vec<RustcDiagnostic> {
    let mut diagnostics = Vec::new();
    for line in cargo_stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(value) = JsonParser::new(line).parse() else {
            continue;
        };
        if json_get(&value, "reason").and_then(Json::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(message) = json_get(&value, "message") else {
            continue;
        };
        let level = json_get(message, "level")
            .and_then(Json::as_str)
            .unwrap_or("error")
            .to_string();
        let text = json_get(message, "message")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let rendered = json_get(message, "rendered")
            .and_then(Json::as_str)
            .map(str::to_string);
        diagnostics.push(RustcDiagnostic {
            level,
            message: text,
            rendered,
        });
    }
    diagnostics
}

/// Rewrite references to `generated_file` (for example `src/main.rs`) in a
/// diagnostic using `map`.
pub fn rewrite_generated_locations(
    text: &str,
    generated_file: &str,
    map: &SourceMap,
) -> String {
    if generated_file.is_empty() || map.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find(generated_file) {
        let start = cursor + relative;
        let after = start + generated_file.len();
        if let Some((generated_line, had_col, consumed)) = parse_location(&text[after..]) {
            if let Some(mapping) = map.lookup(generated_line) {
                out.push_str(&text[cursor..start]);
                out.push_str(&mapping.file);
                out.push(':');
                out.push_str(&mapping.line.to_string());
                if had_col {
                    out.push(':');
                    out.push_str(&mapping.col.to_string());
                }
                cursor = after + consumed;
                continue;
            }
        }
        out.push_str(&text[cursor..after]);
        cursor = after;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Parse location suffix after a file name: `:line` or `:line:col`.
fn parse_location(text: &str) -> Option<(usize, bool, usize)> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b':') {
        return None;
    }
    let mut index = 1;
    let line_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == line_start {
        return None;
    }
    let line: usize = text[line_start..index].parse().ok()?;
    let mut had_col = false;
    if index < bytes.len() && bytes[index] == b':' {
        let col_start = index + 1;
        let mut col_end = col_start;
        while col_end < bytes.len() && bytes[col_end].is_ascii_digit() {
            col_end += 1;
        }
        if col_end > col_start {
            had_col = true;
            index = col_end;
        }
    }
    Some((line, had_col, index))
}

/// Parse Cargo JSON output and return rewritten rendered diagnostics ready to
/// print to the user.
pub fn rewrite_rustc_output(
    cargo_stdout: &str,
    generated_file: &str,
    map: &SourceMap,
) -> Vec<String> {
    parse_rustc_diagnostics(cargo_stdout)
        .into_iter()
        .filter_map(|diagnostic| {
            let text = diagnostic.rendered.unwrap_or_else(|| {
                if diagnostic.message.is_empty() {
                    diagnostic.message
                } else {
                    format!("{}: {}", diagnostic.level, diagnostic.message)
                }
            });
            if text.trim().is_empty() {
                None
            } else {
                Some(rewrite_generated_locations(&text, generated_file, map))
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Minimal JSON parser (compiler crate has no external dependencies)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(value) => Some(value),
            _ => None,
        }
    }
}

fn json_get<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    match value {
        Json::Object(entries) => entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value),
        _ => None,
    }
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn new(text: &str) -> JsonParser {
        JsonParser {
            chars: text.chars().collect(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Option<Json> {
        let value = self.parse_value()?;
        self.skip_ws();
        if self.pos == self.chars.len() {
            Some(value)
        } else {
            None
        }
    }

    fn skip_ws(&mut self) {
        while matches!(
            self.chars.get(self.pos),
            Some(' ' | '\t' | '\r' | '\n')
        ) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Option<Json> {
        self.skip_ws();
        match self.chars.get(self.pos)? {
            '{' => self.parse_object(),
            '[' => self.parse_array(),
            '"' => self.parse_string().map(Json::String),
            't' => {
                self.expect_literal("true")?;
                Some(Json::Bool(true))
            }
            'f' => {
                self.expect_literal("false")?;
                Some(Json::Bool(false))
            }
            'n' => {
                self.expect_literal("null")?;
                Some(Json::Null)
            }
            '-' | '0'..='9' => self.parse_number(),
            _ => None,
        }
    }

    fn expect_literal(&mut self, literal: &str) -> Option<()> {
        for expected in literal.chars() {
            if self.chars.get(self.pos) != Some(&expected) {
                return None;
            }
            self.pos += 1;
        }
        Some(())
    }

    fn parse_object(&mut self) -> Option<Json> {
        self.pos += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.chars.get(self.pos) == Some(&'}') {
            self.pos += 1;
            return Some(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.chars.get(self.pos) != Some(&'"') {
                return None;
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.chars.get(self.pos) != Some(&':') {
                return None;
            }
            self.pos += 1;
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.chars.get(self.pos) {
                Some(',') => self.pos += 1,
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        Some(Json::Object(entries))
    }

    fn parse_array(&mut self) -> Option<Json> {
        self.pos += 1;
        let mut values = Vec::new();
        self.skip_ws();
        if self.chars.get(self.pos) == Some(&']') {
            self.pos += 1;
            return Some(Json::Array(values));
        }
        loop {
            let value = self.parse_value()?;
            values.push(value);
            self.skip_ws();
            match self.chars.get(self.pos) {
                Some(',') => self.pos += 1,
                Some(']') => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        Some(Json::Array(values))
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.chars.get(self.pos) != Some(&'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let c = *self.chars.get(self.pos)?;
            self.pos += 1;
            match c {
                '"' => return Some(out),
                '\\' => {
                    let escaped = *self.chars.get(self.pos)?;
                    self.pos += 1;
                    match escaped {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let code = self.parse_hex4()?;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            } else {
                                out.push('\u{fffd}');
                            }
                        }
                        _ => return None,
                    }
                }
                other => out.push(other),
            }
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let c = *self.chars.get(self.pos)?;
            self.pos += 1;
            let digit = c.to_digit(16)?;
            value = value * 16 + digit;
        }
        Some(value)
    }

    fn parse_number(&mut self) -> Option<Json> {
        let start = self.pos;
        if self.chars.get(self.pos) == Some(&'-') {
            self.pos += 1;
        }
        while matches!(self.chars.get(self.pos), Some('0'..='9')) {
            self.pos += 1;
        }
        if self.chars.get(self.pos) == Some(&'.') {
            self.pos += 1;
            while matches!(self.chars.get(self.pos), Some('0'..='9')) {
                self.pos += 1;
            }
        }
        if matches!(self.chars.get(self.pos), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.chars.get(self.pos), Some('+' | '-')) {
                self.pos += 1;
            }
            while matches!(self.chars.get(self.pos), Some('0'..='9')) {
                self.pos += 1;
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        Some(Json::Number(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_markers_into_a_source_map() {
        let generated = "\
// header
// @avngr:app.avngr:3
fn main() {
    let x = 1;
    // @avngr:lib.avngr:7
    let y = 2;
}
";
        let map = SourceMap::from_markers(generated);
        assert_eq!(map.lookup(3).unwrap().file, "app.avngr");
        assert_eq!(map.lookup(3).unwrap().line, 3);
        assert_eq!(map.lookup(4).unwrap().line, 3);
        assert_eq!(map.lookup(6).unwrap().file, "lib.avngr");
        assert_eq!(map.lookup(6).unwrap().line, 7);
    }

    #[test]
    fn rewrites_cargo_json_diagnostics_back_to_avngr() {
        let mut map = SourceMap::new();
        map.record(10, &Span::new("app.avngr", 3, 5));
        map.record(14, &Span::new("lib.avngr", 8, 2));
        let rendered = "error[E0425]: cannot find value `nope`\\n --> src/main.rs:10:9\\n  |\\n10 |     nope();\\n   |     ^^^^\\nnote: also at src/main.rs:14:1";
        let cargo_json = format!(
            "{{\"reason\":\"compiler-message\",\"message\":{{\"level\":\"error\",\"message\":\"cannot find value\",\"rendered\":\"{}\"}}}}",
            rendered
        );
        let diagnostics = rewrite_rustc_output(&cargo_json, "src/main.rs", &map);
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].contains("app.avngr:3:5"));
        assert!(diagnostics[0].contains("lib.avngr:8:2"));
        assert!(!diagnostics[0].contains("src/main.rs:10"));
    }

    #[test]
    fn leaves_unmapped_locations_untouched() {
        let map = SourceMap::new();
        let text = "error: x\n --> src/main.rs:2:1";
        assert_eq!(
            rewrite_generated_locations(text, "src/main.rs", &map),
            text
        );
    }

    #[test]
    fn parses_json_escapes_and_ignores_non_compiler_messages() {
        let output = "\
{\"reason\":\"compiler-artifact\",\"target\":{\"name\":\"app\"}}
{\"reason\":\"compiler-message\",\"message\":{\"level\":\"warning\",\"message\":\"unused \\\"x\\\"\",\"rendered\":\"warning: hi\\n --> src/main.rs:1:1\\n\"}}
not json
";
        let diagnostics = parse_rustc_diagnostics(output);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].level, "warning");
        assert_eq!(diagnostics[0].message, "unused \"x\"");
        assert!(diagnostics[0].rendered.as_ref().unwrap().contains("warning: hi"));
    }
}
