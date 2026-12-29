//! Lexer for AVNGR source files.

use crate::error::{CompileError, Result, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Literals
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Null,
    Ident(String),

    // Keywords
    Stark,
    Banner,
    Jarvis,
    Mission,
    Extract,
    Hero,
    Worth,
    Snap,
    Patrol,
    Endgame,
    Assemble,
    Shield,
    Breach,
    Portal,
    Cerebro,
    As,
    In,
    Break,
    Continue,

    // Punctuation and operators
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Dot,
    Semicolon,
    Arrow,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    Bang,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,

    Eof,
}

impl TokenKind {
    /// Human readable description used in parser error messages.
    pub fn describe(&self) -> String {
        match self {
            TokenKind::Int(_) => "integer literal".to_string(),
            TokenKind::Float(_) => "float literal".to_string(),
            TokenKind::Str(_) => "string literal".to_string(),
            TokenKind::Bool(_) => "boolean literal".to_string(),
            TokenKind::Null => "`null`".to_string(),
            TokenKind::Ident(name) => format!("identifier `{name}`"),
            TokenKind::Stark => "`stark`".to_string(),
            TokenKind::Banner => "`banner`".to_string(),
            TokenKind::Jarvis => "`jarvis`".to_string(),
            TokenKind::Mission => "`mission`".to_string(),
            TokenKind::Extract => "`extract`".to_string(),
            TokenKind::Hero => "`hero`".to_string(),
            TokenKind::Worth => "`worth`".to_string(),
            TokenKind::Snap => "`snap`".to_string(),
            TokenKind::Patrol => "`patrol`".to_string(),
            TokenKind::Endgame => "`endgame`".to_string(),
            TokenKind::Assemble => "`assemble`".to_string(),
            TokenKind::Shield => "`shield`".to_string(),
            TokenKind::Breach => "`breach`".to_string(),
            TokenKind::Portal => "`portal`".to_string(),
            TokenKind::Cerebro => "`cerebro`".to_string(),
            TokenKind::As => "`as`".to_string(),
            TokenKind::In => "`in`".to_string(),
            TokenKind::Break => "`break`".to_string(),
            TokenKind::Continue => "`continue`".to_string(),
            TokenKind::LParen => "`(`".to_string(),
            TokenKind::RParen => "`)`".to_string(),
            TokenKind::LBrace => "`{`".to_string(),
            TokenKind::RBrace => "`}`".to_string(),
            TokenKind::LBracket => "`[`".to_string(),
            TokenKind::RBracket => "`]`".to_string(),
            TokenKind::Comma => "`,`".to_string(),
            TokenKind::Colon => "`:`".to_string(),
            TokenKind::Dot => "`.`".to_string(),
            TokenKind::Semicolon => "`;`".to_string(),
            TokenKind::Arrow => "`->`".to_string(),
            TokenKind::Plus => "`+`".to_string(),
            TokenKind::Minus => "`-`".to_string(),
            TokenKind::Star => "`*`".to_string(),
            TokenKind::Slash => "`/`".to_string(),
            TokenKind::Percent => "`%`".to_string(),
            TokenKind::Eq => "`=`".to_string(),
            TokenKind::EqEq => "`==`".to_string(),
            TokenKind::Bang => "`!`".to_string(),
            TokenKind::BangEq => "`!=`".to_string(),
            TokenKind::Lt => "`<`".to_string(),
            TokenKind::LtEq => "`<=`".to_string(),
            TokenKind::Gt => "`>`".to_string(),
            TokenKind::GtEq => "`>=`".to_string(),
            TokenKind::AndAnd => "`&&`".to_string(),
            TokenKind::OrOr => "`||`".to_string(),
            TokenKind::PlusEq => "`+=`".to_string(),
            TokenKind::MinusEq => "`-=`".to_string(),
            TokenKind::StarEq => "`*=`".to_string(),
            TokenKind::SlashEq => "`/=`".to_string(),
            TokenKind::PercentEq => "`%=`".to_string(),
            TokenKind::Eof => "end of file".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Token { kind, span }
    }
}

/// Tokenize `source`. `file` is only used in spans / diagnostics.
pub fn lex(source: &str, file: &str) -> Result<Vec<Token>> {
    let mut lexer = Lexer {
        chars: source.chars().collect(),
        pos: 0,
        line: 1,
        col: 1,
        file: file.to_string(),
    };
    lexer.tokenize()
}

struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
    file: String,
}

impl Lexer {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn span_here(&self) -> Span {
        Span::new(self.file.clone(), self.line, self.col)
    }

    fn error<T>(&self, span: Span, message: impl Into<String>) -> Result<T> {
        Err(CompileError::new(span, message))
    }

    fn tokenize(&mut self) -> Result<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            self.skip_trivia()?;
            let span = self.span_here();
            let Some(c) = self.peek() else {
                tokens.push(Token::new(TokenKind::Eof, span));
                break;
            };
            let token = match c {
                '0'..='9' => self.lex_number(span)?,
                '"' => self.lex_string(span)?,
                c if is_ident_start(c) => self.lex_ident_or_keyword(span),
                _ => self.lex_punct(span)?,
            };
            tokens.push(token);
        }
        Ok(tokens)
    }

    fn skip_trivia(&mut self) -> Result<()> {
        loop {
            while matches!(self.peek(), Some(c) if c.is_whitespace()) {
                self.advance();
            }
            // Line comment: // ...
            if self.peek() == Some('/') && self.peek_at(1) == Some('/') {
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        break;
                    }
                    self.advance();
                }
                continue;
            }
            // Block comment: /* ... */
            if self.peek() == Some('/') && self.peek_at(1) == Some('*') {
                let span = self.span_here();
                self.advance();
                self.advance();
                let mut closed = false;
                while let Some(c) = self.advance() {
                    if c == '*' && self.peek() == Some('/') {
                        self.advance();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return self.error(span, "unterminated block comment");
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn lex_ident_or_keyword(&mut self, span: Span) -> Token {
        let mut text = String::new();
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                text.push(c);
                self.advance();
            } else {
                break;
            }
        }
        let kind = match text.as_str() {
            "stark" => TokenKind::Stark,
            "banner" => TokenKind::Banner,
            "jarvis" => TokenKind::Jarvis,
            "mission" => TokenKind::Mission,
            "extract" => TokenKind::Extract,
            "hero" => TokenKind::Hero,
            "worth" => TokenKind::Worth,
            "snap" => TokenKind::Snap,
            "patrol" => TokenKind::Patrol,
            "endgame" => TokenKind::Endgame,
            "assemble" => TokenKind::Assemble,
            "shield" => TokenKind::Shield,
            "breach" => TokenKind::Breach,
            "portal" => TokenKind::Portal,
            "cerebro" => TokenKind::Cerebro,
            "as" => TokenKind::As,
            "in" => TokenKind::In,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "true" => TokenKind::Bool(true),
            "false" => TokenKind::Bool(false),
            "null" => TokenKind::Null,
            _ => TokenKind::Ident(text),
        };
        Token::new(kind, span)
    }

    fn lex_number(&mut self, span: Span) -> Result<Token> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.advance();
        }
        let mut is_float = false;
        if self.peek() == Some('.') && matches!(self.peek_at(1), Some(c) if c.is_ascii_digit()) {
            is_float = true;
            self.advance(); // '.'
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.advance();
            }
        }
        // Optional exponent: 1e9, 2.5e-3, 1E+2
        if matches!(self.peek(), Some('e') | Some('E')) {
            let next = self.peek_at(1);
            let exponent_ok = match next {
                Some(c) if c.is_ascii_digit() => true,
                Some('+') | Some('-') => matches!(self.peek_at(2), Some(c) if c.is_ascii_digit()),
                _ => false,
            };
            if exponent_ok {
                is_float = true;
                self.advance(); // e / E
                if matches!(self.peek(), Some('+') | Some('-')) {
                    self.advance();
                }
                while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                    self.advance();
                }
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        if is_float {
            match text.parse::<f64>() {
                Ok(value) => Ok(Token::new(TokenKind::Float(value), span)),
                Err(_) => self.error(span, format!("invalid float literal `{text}`")),
            }
        } else {
            match text.parse::<i64>() {
                Ok(value) => Ok(Token::new(TokenKind::Int(value), span)),
                Err(_) => self.error(
                    span,
                    format!("integer literal `{text}` is out of range for `int` (i64)"),
                ),
            }
        }
    }

    fn lex_string(&mut self, span: Span) -> Result<Token> {
        self.advance(); // opening quote
        let mut value = String::new();
        loop {
            let Some(c) = self.advance() else {
                return self.error(span, "unterminated string literal");
            };
            match c {
                '"' => break,
                '\n' => {
                    return self.error(
                        span,
                        "unterminated string literal (strings cannot span lines)",
                    );
                }
                '\\' => {
                    let escape_span = Span::new(self.file.clone(), self.line, self.col);
                    let Some(escaped) = self.advance() else {
                        return self.error(span, "unterminated string literal");
                    };
                    match escaped {
                        'n' => value.push('\n'),
                        'r' => value.push('\r'),
                        't' => value.push('\t'),
                        '0' => value.push('\0'),
                        '\\' => value.push('\\'),
                        '"' => value.push('"'),
                        '\'' => value.push('\''),
                        other => {
                            return self.error(
                                escape_span,
                                format!("invalid escape sequence `\\{other}` in string literal"),
                            );
                        }
                    }
                }
                other => value.push(other),
            }
        }
        Ok(Token::new(TokenKind::Str(value), span))
    }

    fn lex_punct(&mut self, span: Span) -> Result<Token> {
        let c = self.peek().unwrap();
        let next = self.peek_at(1);
        // Two-character tokens first.
        let two = match (c, next) {
            ('-', Some('>')) => Some(TokenKind::Arrow),
            ('=', Some('=')) => Some(TokenKind::EqEq),
            ('!', Some('=')) => Some(TokenKind::BangEq),
            ('<', Some('=')) => Some(TokenKind::LtEq),
            ('>', Some('=')) => Some(TokenKind::GtEq),
            ('&', Some('&')) => Some(TokenKind::AndAnd),
            ('|', Some('|')) => Some(TokenKind::OrOr),
            ('+', Some('=')) => Some(TokenKind::PlusEq),
            ('-', Some('=')) => Some(TokenKind::MinusEq),
            ('*', Some('=')) => Some(TokenKind::StarEq),
            ('/', Some('=')) => Some(TokenKind::SlashEq),
            ('%', Some('=')) => Some(TokenKind::PercentEq),
            _ => None,
        };
        if let Some(kind) = two {
            self.advance();
            self.advance();
            return Ok(Token::new(kind, span));
        }
        let kind = match c {
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            '.' => TokenKind::Dot,
            ';' => TokenKind::Semicolon,
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '=' => TokenKind::Eq,
            '!' => TokenKind::Bang,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            other => {
                return self.error(span, format!("unexpected character `{other}`"));
            }
        };
        self.advance();
        Ok(Token::new(kind, span))
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        lex(source, "test.avngr")
            .unwrap()
            .into_iter()
            .map(|t| t.kind)
            .collect()
    }

    #[test]
    fn lexes_all_keywords() {
        let source = "stark banner jarvis mission extract hero worth snap patrol endgame assemble shield breach portal cerebro";
        let expected = vec![
            TokenKind::Stark,
            TokenKind::Banner,
            TokenKind::Jarvis,
            TokenKind::Mission,
            TokenKind::Extract,
            TokenKind::Hero,
            TokenKind::Worth,
            TokenKind::Snap,
            TokenKind::Patrol,
            TokenKind::Endgame,
            TokenKind::Assemble,
            TokenKind::Shield,
            TokenKind::Breach,
            TokenKind::Portal,
            TokenKind::Cerebro,
            TokenKind::Eof,
        ];
        assert_eq!(kinds(source), expected);
    }

    #[test]
    fn lexes_break_and_continue_keywords() {
        assert_eq!(
            kinds("break continue"),
            vec![TokenKind::Break, TokenKind::Continue, TokenKind::Eof]
        );
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn lexes_literals_and_identifiers() {
        let result = kinds(r#"42 3.14 "hi\n" true false null score_1"#);
        assert_eq!(
            result,
            vec![
                TokenKind::Int(42),
                TokenKind::Float(3.14),
                TokenKind::Str("hi\n".to_string()),
                TokenKind::Bool(true),
                TokenKind::Bool(false),
                TokenKind::Null,
                TokenKind::Ident("score_1".to_string()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_operators_and_punctuation() {
        let source = "+ - * / % == != < <= > >= && || = += -= *= /= %= -> ( ) { } [ ] , : . ;";
        let expected = vec![
            TokenKind::Plus,
            TokenKind::Minus,
            TokenKind::Star,
            TokenKind::Slash,
            TokenKind::Percent,
            TokenKind::EqEq,
            TokenKind::BangEq,
            TokenKind::Lt,
            TokenKind::LtEq,
            TokenKind::Gt,
            TokenKind::GtEq,
            TokenKind::AndAnd,
            TokenKind::OrOr,
            TokenKind::Eq,
            TokenKind::PlusEq,
            TokenKind::MinusEq,
            TokenKind::StarEq,
            TokenKind::SlashEq,
            TokenKind::PercentEq,
            TokenKind::Arrow,
            TokenKind::LParen,
            TokenKind::RParen,
            TokenKind::LBrace,
            TokenKind::RBrace,
            TokenKind::LBracket,
            TokenKind::RBracket,
            TokenKind::Comma,
            TokenKind::Colon,
            TokenKind::Dot,
            TokenKind::Semicolon,
            TokenKind::Eof,
        ];
        assert_eq!(kinds(source), expected);
    }

    #[test]
    fn tracks_line_and_column_and_skips_comments() {
        let source = "stark x = 1\n// a comment\n/* block\n comment */\nmission main() {}";
        let tokens = lex(source, "test.avngr").unwrap();
        let mission = tokens
            .iter()
            .find(|t| t.kind == TokenKind::Mission)
            .expect("mission token");
        assert_eq!(mission.span.line, 5);
        assert_eq!(mission.span.col, 1);
        let main_ident = tokens
            .iter()
            .find(|t| t.kind == TokenKind::Ident("main".to_string()))
            .unwrap();
        assert_eq!(main_ident.span.line, 5);
        assert_eq!(main_ident.span.col, 9);
    }

    #[test]
    fn reports_unterminated_string_with_position() {
        let err = lex("stark s = \"oops\n", "test.avngr").unwrap_err();
        assert!(err.message.contains("unterminated string"));
        let span = err.span.unwrap();
        assert_eq!((span.line, span.col), (1, 11));
    }

    #[test]
    fn reports_invalid_escape() {
        let err = lex(r#"stark s = "a\qb""#, "test.avngr").unwrap_err();
        assert!(err.message.contains("invalid escape sequence"));
        let span = err.span.unwrap();
        assert_eq!(span.line, 1);
    }

    #[test]
    fn reports_unexpected_character() {
        let err = lex("stark x = @", "test.avngr").unwrap_err();
        assert!(err.message.contains("unexpected character"));
        let span = err.span.unwrap();
        assert_eq!((span.line, span.col), (1, 11));
    }
}
