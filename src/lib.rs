//! AVNGR — a small transpiled language that compiles to Rust
//! (Tokio + Axum + sqlx + serde).
//!
//! Pipeline: source -> [`lexer`] -> [`parser`] -> [`ast`] -> [`codegen`] -> Rust.

pub mod ast;
pub mod codegen;
pub mod error;
pub mod fmt;
pub mod lexer;
pub mod loader;
pub mod parser;
pub mod sourcemap;

use crate::error::Result;

/// Convenience helper: lex and parse a single in-memory source string.
pub fn parse_source(source: &str, file: &str) -> Result<ast::Program> {
    let tokens = lexer::lex(source, file)?;
    let hero_names = parser::collect_hero_names(&tokens);
    parser::parse_program(tokens, file, hero_names)
}

/// Convenience helper: transpile a single in-memory source string to Rust.
pub fn transpile_source(source: &str, file: &str) -> Result<String> {
    let program = parse_source(source, file)?;
    codegen::generate_rust(&program)
}
