//! Shared source locations and compiler diagnostics.

use std::fmt;

/// A 1-based line / column location inside a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub file: String,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub fn new(file: impl Into<String>, line: usize, col: usize) -> Self {
        Span {
            file: file.into(),
            line,
            col,
        }
    }
}

/// An error produced by any compiler phase (lexer, parser, loader, codegen).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    pub message: String,
    pub span: Option<Span>,
}

impl CompileError {
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        CompileError {
            message: message.into(),
            span: Some(span),
        }
    }

    pub fn plain(message: impl Into<String>) -> Self {
        CompileError {
            message: message.into(),
            span: None,
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.span {
            Some(span) => write!(
                f,
                "{}:{}:{}: error: {}",
                span.file, span.line, span.col, self.message
            ),
            None => write!(f, "error: {}", self.message),
        }
    }
}

impl std::error::Error for CompileError {}

pub type Result<T> = std::result::Result<T, CompileError>;
