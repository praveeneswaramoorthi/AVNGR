//! Recursive-descent parser for AVNGR.

use std::collections::HashSet;

use crate::ast::*;
use crate::error::{CompileError, Result, Span};
use crate::lexer::{Token, TokenKind};

/// Collect every `hero <Name>` declared in a token stream.
///
/// The loader runs this over all files before parsing so the parser can tell
/// struct literals (`User { id: 1 }`) apart from block-opening conditions
/// (`endgame running { ... }`), even for heroes declared later or imported.
pub fn collect_hero_names(tokens: &[Token]) -> HashSet<String> {
    let mut names = HashSet::new();
    for pair in tokens.windows(2) {
        if pair[0].kind == TokenKind::Hero {
            if let TokenKind::Ident(name) = &pair[1].kind {
                names.insert(name.clone());
            }
        }
    }
    names
}

fn is_scalar_query_type(ty: &Type) -> bool {
    matches!(ty, Type::String | Type::Int | Type::Float | Type::Bool)
}

pub fn parse_program(
    tokens: Vec<Token>,
    _file: &str,
    hero_names: HashSet<String>,
) -> Result<Program> {
    let mut parser = Parser {
        tokens,
        pos: 0,
        hero_names,
    };
    parser.parse_program_inner()
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    hero_names: HashSet<String>,
}

impl Parser {
    // ------------------------------------------------------------------
    // Token helpers
    // ------------------------------------------------------------------

    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn bump(&mut self) -> Token {
        let token = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn check(&self, kind: &TokenKind) -> bool {
        self.peek_kind() == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> Option<Token> {
        if self.check(kind) {
            Some(self.bump())
        } else {
            None
        }
    }

    fn expected_error(&self, expected: &str) -> CompileError {
        CompileError::new(
            self.peek().span.clone(),
            format!("expected {expected}, found {}", self.peek_kind().describe()),
        )
    }

    fn expect(&mut self, kind: &TokenKind, expected: &str) -> Result<Token> {
        if self.check(kind) {
            Ok(self.bump())
        } else {
            Err(self.expected_error(expected))
        }
    }

    fn expect_ident(&mut self, expected: &str) -> Result<(String, Span)> {
        if let TokenKind::Ident(name) = self.peek_kind().clone() {
            let token = self.bump();
            Ok((name, token.span))
        } else {
            Err(self.expected_error(expected))
        }
    }

    // ------------------------------------------------------------------
    // Program & declarations
    // ------------------------------------------------------------------

    fn parse_program_inner(&mut self) -> Result<Program> {
        let mut program = Program::new();
        while !self.at_eof() {
            match self.peek_kind().clone() {
                TokenKind::Semicolon => {
                    self.bump();
                }
                TokenKind::Assemble => program.imports.push(self.parse_import()?),
                TokenKind::Hero => program.heroes.push(self.parse_hero()?),
                TokenKind::Mission => program.missions.push(self.parse_mission(false)?),
                TokenKind::Portal => program.portals.push(self.parse_portal()?),
                _ => {
                    return Err(self.expected_error(
                        "a top-level declaration (`assemble`, `hero`, `mission`, or `portal`)",
                    ));
                }
            }
        }
        Ok(program)
    }

    fn parse_import(&mut self) -> Result<Import> {
        let kw = self.expect(&TokenKind::Assemble, "`assemble`")?;
        match self.peek_kind().clone() {
            TokenKind::Ident(name) if name == "http" => {
                self.bump();
                Ok(Import::Http(kw.span))
            }
            TokenKind::Ident(name) if name == "sql" => {
                self.bump();
                Ok(Import::Sql(kw.span))
            }
            TokenKind::Ident(name) => Err(CompileError::new(
                self.peek().span.clone(),
                format!(
                    "unknown module `{name}`; expected `http`, `sql`, or a local `.avngr` file"
                ),
            )),
            TokenKind::Str(path) => {
                let token = self.bump();
                if !path.ends_with(".avngr") {
                    return Err(CompileError::new(
                        token.span,
                        "local module imports must be paths to `.avngr` files",
                    ));
                }
                let alias = if self.eat(&TokenKind::As).is_some() {
                    let (alias, alias_span) = self.expect_ident("module alias after `as`")?;
                    if alias == "_" {
                        return Err(CompileError::new(
                            alias_span,
                            "`_` is not a valid module alias",
                        ));
                    }
                    Some(alias)
                } else {
                    None
                };
                Ok(Import::Local {
                    path,
                    alias,
                    span: kw.span,
                })
            }
            _ => Err(self.expected_error("a module name (`http`, `sql`) or a `.avngr` file path")),
        }
    }

    fn parse_hero(&mut self) -> Result<Hero> {
        let kw = self.expect(&TokenKind::Hero, "`hero`")?;
        let (name, _) = self.expect_ident("hero name")?;
        self.expect(&TokenKind::LBrace, "`{` after hero name")?;

        let mut fields: Vec<Field> = Vec::new();
        let mut methods: Vec<Mission> = Vec::new();

        loop {
            if self.check(&TokenKind::RBrace) {
                self.bump();
                break;
            }
            if self.at_eof() {
                return Err(CompileError::new(
                    kw.span,
                    format!("unterminated hero `{name}`: expected `}}` before end of file"),
                ));
            }
            match self.peek_kind() {
                TokenKind::Semicolon => {
                    self.bump();
                }
                TokenKind::Mission => {
                    let method = self.parse_mission(true)?;
                    if let Some(previous) = methods.iter().find(|m| m.name == method.name) {
                        return Err(CompileError::new(
                            method.span,
                            format!(
                                "duplicate method `{}` in hero `{name}` (first defined at {}:{}:{})",
                                method.name,
                                previous.span.file,
                                previous.span.line,
                                previous.span.col
                            ),
                        ));
                    }
                    methods.push(method);
                }
                TokenKind::Ident(_) => {
                    let (field_name, field_span) = self.expect_ident("field name")?;
                    self.expect(&TokenKind::Colon, "`:` after field name")?;
                    let ty = self.parse_type()?;
                    if let Some(previous) = fields.iter().find(|f| f.name == field_name) {
                        return Err(CompileError::new(
                            field_span,
                            format!(
                                "duplicate field `{field_name}` in hero `{name}` (first defined at {}:{}:{})",
                                previous.span.file, previous.span.line, previous.span.col
                            ),
                        ));
                    }
                    fields.push(Field {
                        name: field_name,
                        ty,
                        span: field_span,
                    });
                    // Optional separator between fields.
                    self.eat(&TokenKind::Comma);
                    self.eat(&TokenKind::Semicolon);
                }
                _ => {
                    return Err(
                        self.expected_error("a field (`name: type`) or `mission` inside hero")
                    );
                }
            }
        }

        Ok(Hero {
            name,
            fields,
            methods,
            span: kw.span,
        })
    }

    fn parse_mission(&mut self, allow_self: bool) -> Result<Mission> {
        let kw = self.expect(&TokenKind::Mission, "`mission`")?;
        let (name, _) = self.expect_ident("mission name")?;
        let open = self.expect(&TokenKind::LParen, "`(` after mission name")?;
        let params = self.parse_params(allow_self, &open)?;
        let ret = if self.eat(&TokenKind::Arrow).is_some() {
            self.parse_type()?
        } else {
            Type::Unit
        };
        let body = self.parse_block()?;
        Ok(Mission {
            name,
            params,
            ret,
            body,
            span: kw.span,
        })
    }

    fn parse_portal(&mut self) -> Result<Portal> {
        let kw = self.expect(&TokenKind::Portal, "`portal`")?;
        let (method_name, method_span) =
            self.expect_ident("HTTP method (GET, POST, PUT, or DELETE)")?;
        let method = HttpMethod::from_ident(&method_name).ok_or_else(|| {
            CompileError::new(
                method_span,
                format!("unknown HTTP method `{method_name}`; expected GET, POST, PUT, or DELETE"),
            )
        })?;
        let path_token = match self.peek_kind().clone() {
            TokenKind::Str(_) => self.bump(),
            _ => return Err(self.expected_error("a route path string, e.g. \"/users/:id\"")),
        };
        let path = match path_token.kind {
            TokenKind::Str(path) => path,
            _ => unreachable!(),
        };
        if !path.starts_with('/') {
            return Err(CompileError::new(
                path_token.span,
                "route path must start with `/`",
            ));
        }
        let mut params: Vec<Param> = Vec::new();
        let mut query_params: Vec<Param> = Vec::new();
        let mut query_map = false;
        let mut seen_params = false;
        let mut seen_query = false;
        loop {
            if self.check(&TokenKind::LParen) {
                if seen_params {
                    return Err(CompileError::new(
                        self.peek().span.clone(),
                        "portal may only declare one parameter list",
                    ));
                }
                let open = self.bump();
                params = self.parse_params(false, &open)?;
                seen_params = true;
            } else if matches!(self.peek_kind(), TokenKind::Ident(name) if name == "query") {
                if seen_query {
                    return Err(CompileError::new(
                        self.peek().span.clone(),
                        "portal may only declare one `query` clause",
                    ));
                }
                let query_token = self.bump();
                seen_query = true;
                if self.check(&TokenKind::LParen) {
                    let open = self.bump();
                    query_params = self.parse_params(false, &open)?;
                    if query_params.is_empty() {
                        return Err(CompileError::new(
                            query_token.span,
                            "`query (...)` requires at least one parameter; use bare `query` for a `map<string, string>` of all query pairs",
                        ));
                    }
                } else {
                    query_map = true;
                }
            } else {
                break;
            }
        }

        // For GET and DELETE, scalar non-path parameters are convenient query
        // parameters, and `(query: map<string, string>)` is the map extractor.
        // POST/PUT keep their existing JSON body behavior; all methods can use
        // an explicit `query (...)` or bare `query` clause.
        if matches!(method, HttpMethod::Get | HttpMethod::Delete) {
            let path_names: HashSet<String> = path
                .split('/')
                .filter_map(|segment| segment.strip_prefix(':'))
                .filter(|segment| !segment.is_empty())
                .map(str::to_string)
                .collect();
            let mut remaining = Vec::new();
            for param in params {
                let is_path_param = path_names.contains(&param.name);
                if !is_path_param && is_scalar_query_type(&param.ty) {
                    query_params.push(param);
                } else if !is_path_param
                    && param.name == "query"
                    && matches!(
                        &param.ty,
                        Type::Map(key, value)
                            if **key == Type::String && **value == Type::String
                    )
                {
                    if query_map {
                        return Err(CompileError::new(
                            param.span.clone(),
                            "portal declares more than one query map extractor",
                        ));
                    }
                    query_map = true;
                } else {
                    remaining.push(param);
                }
            }
            params = remaining;
        }

        let body = self.parse_block()?;
        Ok(Portal {
            method,
            path,
            params,
            query_params,
            query_map,
            body,
            span: kw.span,
        })
    }

    fn parse_params(&mut self, allow_self: bool, open: &Token) -> Result<Vec<Param>> {
        let mut params: Vec<Param> = Vec::new();
        loop {
            if self.check(&TokenKind::RParen) {
                self.bump();
                break;
            }
            if self.at_eof() {
                return Err(CompileError::new(
                    open.span.clone(),
                    "unterminated parameter list: expected `)`",
                ));
            }
            let (name, span) = self.expect_ident("parameter name")?;
            if name == "_" {
                return Err(CompileError::new(span, "`_` is not a valid parameter name"));
            }
            if name == "self" {
                if !allow_self {
                    return Err(CompileError::new(
                        span,
                        "`self` is only allowed as the first parameter of a hero method",
                    ));
                }
                if !params.is_empty() {
                    return Err(CompileError::new(
                        span,
                        "`self` must be the first parameter",
                    ));
                }
                params.push(Param {
                    name: "self".to_string(),
                    ty: Type::Named("Self".to_string()),
                    is_self: true,
                    span,
                });
            } else {
                self.expect(&TokenKind::Colon, "`:` after parameter name")?;
                let ty = self.parse_type()?;
                if params.iter().any(|p| p.name == name) {
                    return Err(CompileError::new(
                        span,
                        format!("duplicate parameter `{name}`"),
                    ));
                }
                params.push(Param {
                    name,
                    ty,
                    is_self: false,
                    span,
                });
            }
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            if self.check(&TokenKind::RParen) {
                self.bump();
                break;
            }
            return Err(self.expected_error("`,` or `)` after parameter"));
        }
        Ok(params)
    }

    fn parse_type(&mut self) -> Result<Type> {
        let (name, span) = match self.peek_kind().clone() {
            TokenKind::Ident(name) => {
                let token = self.bump();
                (name, token.span)
            }
            _ => return Err(self.expected_error("a type")),
        };
        let ty = match name.as_str() {
            "int" => Type::Int,
            "float" => Type::Float,
            "bool" => Type::Bool,
            "string" => Type::String,
            "json" => Type::Json,
            "list" => {
                self.expect(&TokenKind::Lt, "`<` after `list`")?;
                let inner = self.parse_type()?;
                self.expect(&TokenKind::Gt, "`>` after list element type")?;
                Type::List(Box::new(inner))
            }
            "map" => {
                self.expect(&TokenKind::Lt, "`<` after `map`")?;
                let key = self.parse_type()?;
                self.expect(&TokenKind::Comma, "`,` between map key and value types")?;
                let value = self.parse_type()?;
                self.expect(&TokenKind::Gt, "`>` after map value type")?;
                Type::Map(Box::new(key), Box::new(value))
            }
            _ => {
                let mut full = name;
                while self.eat(&TokenKind::Dot).is_some() {
                    let (segment, _) = self.expect_ident("type name after `.`")?;
                    full.push('.');
                    full.push_str(&segment);
                }
                if full == "void" {
                    return Err(CompileError::new(
                        span,
                        "`void` is not a type in AVNGR; omit the return type for missions that return nothing",
                    ));
                }
                Type::Named(full)
            }
        };
        Ok(ty)
    }

    // ------------------------------------------------------------------
    // Blocks & statements
    // ------------------------------------------------------------------

    fn parse_block(&mut self) -> Result<Block> {
        let open = self.expect(&TokenKind::LBrace, "`{`")?;
        let mut stmts = Vec::new();
        loop {
            if self.check(&TokenKind::RBrace) {
                self.bump();
                break;
            }
            if self.at_eof() {
                return Err(CompileError::new(
                    open.span.clone(),
                    "unterminated block: expected `}` before end of file",
                ));
            }
            if self.eat(&TokenKind::Semicolon).is_some() {
                continue;
            }
            stmts.push(self.parse_stmt()?);
            // Semicolons are optional statement terminators.
            self.eat(&TokenKind::Semicolon);
        }
        Ok(Block {
            stmts,
            span: open.span,
        })
    }

    fn parse_stmt(&mut self) -> Result<Stmt> {
        match self.peek_kind() {
            TokenKind::Stark | TokenKind::Banner => self.parse_let(),
            TokenKind::Jarvis => self.parse_print(),
            TokenKind::Extract => self.parse_return(),
            TokenKind::Worth => self.parse_if(),
            TokenKind::Patrol => self.parse_for(),
            TokenKind::Endgame => self.parse_while(),
            TokenKind::Break => {
                let kw = self.bump();
                Ok(Stmt::Break { span: kw.span })
            }
            TokenKind::Continue => {
                let kw = self.bump();
                Ok(Stmt::Continue { span: kw.span })
            }
            TokenKind::Shield => self.parse_shield(),
            _ => {
                let expr = self.parse_expr()?;
                let span = expr.span.clone();
                Ok(Stmt::Expr { expr, span })
            }
        }
    }

    fn parse_let(&mut self) -> Result<Stmt> {
        let kw = self.bump();
        let mutable = kw.kind == TokenKind::Banner;
        let keyword = if mutable { "banner" } else { "stark" };
        let (name, span) = self.expect_ident("variable name")?;
        if name == "_" {
            return Err(CompileError::new(
                span,
                format!("`_` cannot be used as a variable name in `{keyword}`"),
            ));
        }
        let ty = if self.eat(&TokenKind::Colon).is_some() {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "`=` after variable name")?;
        let value = self.parse_expr()?;
        Ok(Stmt::Let {
            mutable,
            name,
            ty,
            value,
            span: kw.span,
        })
    }

    fn parse_print(&mut self) -> Result<Stmt> {
        let kw = self.expect(&TokenKind::Jarvis, "`jarvis`")?;
        if self.check(&TokenKind::LParen) {
            let open = self.bump();
            let mut args = self.parse_args_after_open(&open)?;
            if args.is_empty() {
                return Err(CompileError::new(
                    kw.span,
                    "jarvis requires at least one argument",
                ));
            }
            let first = args.remove(0);
            if let ExprKind::Str(format) = first.kind {
                Ok(Stmt::Print {
                    format: Some(format),
                    args,
                    span: kw.span,
                })
            } else if args.is_empty() {
                Ok(Stmt::Print {
                    format: None,
                    args: vec![first],
                    span: kw.span,
                })
            } else {
                Err(CompileError::new(
                    first.span,
                    "when jarvis(...) has multiple arguments, the first one must be a string literal format (e.g. `jarvis(\"score = {}\", score)`)",
                ))
            }
        } else {
            let value = self.parse_expr()?;
            match value {
                Expr {
                    kind: ExprKind::Str(format),
                    ..
                } => Ok(Stmt::Print {
                    format: Some(format),
                    args: Vec::new(),
                    span: kw.span,
                }),
                other => Ok(Stmt::Print {
                    format: None,
                    args: vec![other],
                    span: kw.span,
                }),
            }
        }
    }

    fn parse_return(&mut self) -> Result<Stmt> {
        let kw = self.expect(&TokenKind::Extract, "`extract`")?;
        if self.check(&TokenKind::RBrace) || self.check(&TokenKind::Semicolon) || self.at_eof() {
            Ok(Stmt::Return {
                value: None,
                span: kw.span,
            })
        } else {
            let value = self.parse_expr()?;
            Ok(Stmt::Return {
                value: Some(value),
                span: kw.span,
            })
        }
    }

    fn parse_if(&mut self) -> Result<Stmt> {
        let kw = self.expect(&TokenKind::Worth, "`worth`")?;
        self.parse_if_after_worth(kw.span)
    }

    fn parse_if_after_worth(&mut self, span: Span) -> Result<Stmt> {
        let cond = self.parse_expr()?;
        let then_block = self.parse_block()?;
        let else_branch = if self.eat(&TokenKind::Snap).is_some() {
            if let Some(worth) = self.eat(&TokenKind::Worth) {
                let inner = self.parse_if_after_worth(worth.span)?;
                Some(ElseBranch::If(Box::new(inner)))
            } else {
                let block = self.parse_block()?;
                Some(ElseBranch::Block(block))
            }
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then_block,
            else_branch,
            span,
        })
    }

    fn parse_for(&mut self) -> Result<Stmt> {
        let kw = self.expect(&TokenKind::Patrol, "`patrol`")?;
        let (var, value_var) = if self.eat(&TokenKind::LParen).is_some() {
            let (key, key_span) = self.expect_ident("map key variable name")?;
            if key == "_" {
                return Err(CompileError::new(
                    key_span,
                    "`_` is not a valid loop variable name",
                ));
            }
            self.expect(
                &TokenKind::Comma,
                "`,` between map key and value loop variables",
            )?;
            let (value, value_span) = self.expect_ident("map value variable name")?;
            if value == "_" {
                return Err(CompileError::new(
                    value_span,
                    "`_` is not a valid loop variable name",
                ));
            }
            self.expect(&TokenKind::RParen, "`)` after map loop variables")?;
            if key == value {
                return Err(CompileError::new(
                    key_span,
                    "map loop key and value variables must have different names",
                ));
            }
            (key, Some(value))
        } else {
            let (var, var_span) = self.expect_ident("loop variable name")?;
            if var == "_" {
                return Err(CompileError::new(
                    var_span,
                    "`_` is not a valid loop variable name",
                ));
            }
            (var, None)
        };
        self.expect(&TokenKind::In, "`in` after loop variable")?;
        let iter = self.parse_expr()?;
        let body = self.parse_block()?;
        Ok(Stmt::For {
            var,
            value_var,
            iter,
            body,
            span: kw.span,
        })
    }

    fn parse_while(&mut self) -> Result<Stmt> {
        let kw = self.expect(&TokenKind::Endgame, "`endgame`")?;
        let cond = self.parse_expr()?;
        let body = self.parse_block()?;
        Ok(Stmt::While {
            cond,
            body,
            span: kw.span,
        })
    }

    fn parse_shield(&mut self) -> Result<Stmt> {
        let kw = self.expect(&TokenKind::Shield, "`shield`")?;
        let expr = self.parse_expr()?;
        self.expect(&TokenKind::As, "`as` after shield expression")?;
        let (ok_name, _) = self.expect_ident("success binding name after `as`")?;
        let ok_body = self.parse_block()?;
        self.expect(&TokenKind::Breach, "`breach` after success block")?;
        let (err_name, _) = self.expect_ident("error binding name after `breach`")?;
        let err_body = self.parse_block()?;
        Ok(Stmt::Shield {
            expr,
            ok_name,
            ok_body,
            err_name,
            err_body,
            span: kw.span,
        })
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_assignment()
    }

    fn parse_assignment(&mut self) -> Result<Expr> {
        let left = self.parse_or()?;
        let op = match self.peek_kind() {
            TokenKind::Eq => Some(AssignOp::Assign),
            TokenKind::PlusEq => Some(AssignOp::AddAssign),
            TokenKind::MinusEq => Some(AssignOp::SubAssign),
            TokenKind::StarEq => Some(AssignOp::MulAssign),
            TokenKind::SlashEq => Some(AssignOp::DivAssign),
            TokenKind::PercentEq => Some(AssignOp::RemAssign),
            _ => None,
        };
        if let Some(op) = op {
            let op_token = self.bump();
            if !is_assignable(&left) {
                return Err(CompileError::new(
                    left.span,
                    "invalid assignment target; expected a variable, field, or index expression",
                ));
            }
            let value = self.parse_assignment()?;
            Ok(Expr::new(
                ExprKind::Assign {
                    target: Box::new(left),
                    op,
                    value: Box::new(value),
                },
                op_token.span,
            ))
        } else {
            Ok(left)
        }
    }

    fn parse_or(&mut self) -> Result<Expr> {
        let mut left = self.parse_and()?;
        while self.check(&TokenKind::OrOr) {
            let op = self.bump();
            let right = self.parse_and()?;
            left = binary(BinaryOp::Or, left, right, op.span);
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut left = self.parse_equality()?;
        while self.check(&TokenKind::AndAnd) {
            let op = self.bump();
            let right = self.parse_equality()?;
            left = binary(BinaryOp::And, left, right, op.span);
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr> {
        let mut left = self.parse_comparison()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::BangEq => BinaryOp::Ne,
                _ => break,
            };
            let op_token = self.bump();
            let right = self.parse_comparison()?;
            left = binary(op, left, right, op_token.span);
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<Expr> {
        let mut left = self.parse_term()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::LtEq => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::GtEq => BinaryOp::Ge,
                _ => break,
            };
            let op_token = self.bump();
            let right = self.parse_term()?;
            left = binary(op, left, right, op_token.span);
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<Expr> {
        let mut left = self.parse_factor()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            let op_token = self.bump();
            let right = self.parse_factor()?;
            left = binary(op, left, right, op_token.span);
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            let op_token = self.bump();
            let right = self.parse_unary()?;
            left = binary(op, left, right, op_token.span);
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        let op = match self.peek_kind() {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang => Some(UnaryOp::Not),
            _ => None,
        };
        if let Some(op) = op {
            let token = self.bump();
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
                token.span,
            ));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.check(&TokenKind::Dot) {
                self.bump();
                let (name, _) = self.expect_ident("field or method name after `.`")?;
                let receiver_span = expr.span.clone();
                if self.check(&TokenKind::LParen) {
                    let open = self.bump();
                    let args = self.parse_args_after_open(&open)?;
                    expr = Expr::new(
                        ExprKind::MethodCall {
                            receiver: Box::new(expr),
                            method: name,
                            args,
                        },
                        receiver_span,
                    );
                } else {
                    expr = Expr::new(
                        ExprKind::Field {
                            receiver: Box::new(expr),
                            field: name,
                        },
                        receiver_span,
                    );
                }
            } else if self.check(&TokenKind::LBracket) {
                let open = self.bump();
                let index = self.parse_expr()?;
                self.expect(&TokenKind::RBracket, "`]` after index expression")
                    .map_err(|mut err| {
                        if self.at_eof() {
                            err.span = Some(open.span.clone());
                            err.message = "unterminated index expression: expected `]`".to_string();
                        }
                        err
                    })?;
                let receiver_span = expr.span.clone();
                expr = Expr::new(
                    ExprKind::Index {
                        receiver: Box::new(expr),
                        index: Box::new(index),
                    },
                    receiver_span,
                );
            } else if self.check(&TokenKind::LParen) {
                return Err(CompileError::new(
                    self.peek().span.clone(),
                    "unexpected `(`; only named functions and methods can be called",
                ));
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let token = self.peek().clone();
        match token.kind {
            TokenKind::Int(value) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(value), token.span))
            }
            TokenKind::Float(value) => {
                self.bump();
                Ok(Expr::new(ExprKind::Float(value), token.span))
            }
            TokenKind::Str(value) => {
                self.bump();
                Ok(Expr::new(ExprKind::Str(value), token.span))
            }
            TokenKind::Bool(value) => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(value), token.span))
            }
            TokenKind::Null => {
                self.bump();
                Ok(Expr::new(ExprKind::Null, token.span))
            }
            TokenKind::Cerebro => self.parse_cerebro(),
            TokenKind::Ident(_) => self.parse_ident_or_struct_literal(),
            TokenKind::LParen => {
                self.bump();
                let expr = self.parse_expr()?;
                self.expect(&TokenKind::RParen, "`)` to close parenthesized expression")?;
                Ok(expr)
            }
            TokenKind::LBracket => {
                let open = self.bump();
                let items = self.parse_list_items(&open)?;
                Ok(Expr::new(ExprKind::ListLit(items), open.span))
            }
            _ => Err(self.expected_error("an expression")),
        }
    }

    fn parse_ident_or_struct_literal(&mut self) -> Result<Expr> {
        let (name, span) = self.expect_ident("identifier")?;

        // Function call: name(args)
        if self.check(&TokenKind::LParen) {
            let open = self.bump();
            let args = self.parse_args_after_open(&open)?;
            return Ok(Expr::new(ExprKind::Call { callee: name, args }, span));
        }

        // Struct literal: HeroName { field: value, ... }
        if self.check(&TokenKind::LBrace) && self.hero_names.contains(&name) {
            return self.parse_struct_literal(name, span);
        }

        // Qualified struct literal: module.Hero { field: value, ... }
        if self.check(&TokenKind::Dot) {
            let mut qualified = name.clone();
            let mut look = self.pos;
            loop {
                if !matches!(self.tokens.get(look).map(|t| &t.kind), Some(TokenKind::Dot)) {
                    break;
                }
                let Some(Token {
                    kind: TokenKind::Ident(segment),
                    ..
                }) = self.tokens.get(look + 1)
                else {
                    break;
                };
                qualified.push('.');
                qualified.push_str(segment);
                look += 2;
                if matches!(
                    self.tokens.get(look).map(|t| &t.kind),
                    Some(TokenKind::LBrace)
                ) && self.hero_names.contains(&qualified)
                {
                    while self.pos < look {
                        self.bump();
                    }
                    return self.parse_struct_literal(qualified, span);
                }
            }
        }

        Ok(Expr::new(ExprKind::Ident(name), span))
    }

    fn parse_struct_literal(&mut self, name: String, span: Span) -> Result<Expr> {
        let open = self.expect(&TokenKind::LBrace, "`{` after hero name")?;
        let mut fields: Vec<StructFieldInit> = Vec::new();
        loop {
            if self.check(&TokenKind::RBrace) {
                self.bump();
                break;
            }
            if self.at_eof() {
                return Err(CompileError::new(
                    open.span.clone(),
                    format!("unterminated struct literal `{name} {{ ... }}`: expected `}}`"),
                ));
            }
            let (field_name, field_span) = self.expect_ident("field name in struct literal")?;
            let value = if self.eat(&TokenKind::Colon).is_some() {
                self.parse_expr()?
            } else {
                Expr::new(ExprKind::Ident(field_name.clone()), field_span.clone())
            };
            if fields.iter().any(|f| f.name == field_name) {
                return Err(CompileError::new(
                    field_span,
                    format!("duplicate field `{field_name}` in struct literal"),
                ));
            }
            fields.push(StructFieldInit {
                name: field_name,
                value,
                span: field_span,
            });
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            if self.check(&TokenKind::RBrace) {
                self.bump();
                break;
            }
            return Err(self.expected_error("`,` or `}` in struct literal"));
        }
        Ok(Expr::new(ExprKind::StructLit { name, fields }, span))
    }

    fn parse_cerebro(&mut self) -> Result<Expr> {
        let kw = self.expect(&TokenKind::Cerebro, "`cerebro`")?;
        let (pool, _) = self.expect_ident("database pool name after `cerebro`")?;
        self.expect(&TokenKind::Dot, "`.` after database pool name")?;
        let (op_name, op_span) =
            self.expect_ident("cerebro operation (query_one, query_all, or exec)")?;
        let op = match op_name.as_str() {
            "query_one" => CerebroOp::QueryOne,
            "query_all" => CerebroOp::QueryAll,
            "exec" => CerebroOp::Exec,
            other => {
                return Err(CompileError::new(
                    op_span,
                    format!(
                        "unknown cerebro operation `{other}`; expected `query_one`, `query_all`, or `exec`"
                    ),
                ));
            }
        };
        let type_arg = if self.eat(&TokenKind::Lt).is_some() {
            let ty = self.parse_type()?;
            self.expect(&TokenKind::Gt, "`>` after cerebro return type")?;
            Some(ty)
        } else {
            None
        };
        let open = self.expect(&TokenKind::LParen, "`(` after cerebro operation")?;
        if self.check(&TokenKind::RParen) {
            return Err(CompileError::new(
                open.span,
                format!("cerebro `{}` requires a SQL query string", op.method_name()),
            ));
        }
        let query = self.parse_expr()?;
        let mut params = Vec::new();
        if self.eat(&TokenKind::Comma).is_some() {
            if !self.check(&TokenKind::LBracket) {
                return Err(CompileError::new(
                    self.peek().span.clone(),
                    "cerebro parameters must be a list literal like `[id, name]`",
                ));
            }
            let list_open = self.bump();
            params = self.parse_list_items(&list_open)?;
            self.eat(&TokenKind::Comma);
        }
        self.expect(&TokenKind::RParen, "`)` after cerebro arguments")
            .map_err(|mut err| {
                if self.at_eof() {
                    err.span = Some(open.span.clone());
                    err.message = "unterminated cerebro call: expected `)`".to_string();
                }
                err
            })?;
        Ok(Expr::new(
            ExprKind::Cerebro {
                pool,
                op,
                type_arg,
                query: Box::new(query),
                params,
            },
            kw.span,
        ))
    }

    fn parse_list_items(&mut self, open: &Token) -> Result<Vec<Expr>> {
        let mut items = Vec::new();
        loop {
            if self.check(&TokenKind::RBracket) {
                self.bump();
                break;
            }
            if self.at_eof() {
                return Err(CompileError::new(
                    open.span.clone(),
                    "unterminated list literal: expected `]`",
                ));
            }
            items.push(self.parse_expr()?);
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            if self.check(&TokenKind::RBracket) {
                self.bump();
                break;
            }
            return Err(self.expected_error("`,` or `]` in list literal"));
        }
        Ok(items)
    }

    fn parse_args_after_open(&mut self, open: &Token) -> Result<Vec<Expr>> {
        let mut args = Vec::new();
        loop {
            if self.check(&TokenKind::RParen) {
                self.bump();
                break;
            }
            if self.at_eof() {
                return Err(CompileError::new(
                    open.span.clone(),
                    "unterminated argument list: expected `)`",
                ));
            }
            args.push(self.parse_expr()?);
            if self.eat(&TokenKind::Comma).is_some() {
                continue;
            }
            if self.check(&TokenKind::RParen) {
                self.bump();
                break;
            }
            return Err(self.expected_error("`,` or `)` after argument"));
        }
        Ok(args)
    }
}

fn binary(op: BinaryOp, left: Expr, right: Expr, span: Span) -> Expr {
    Expr::new(
        ExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
        span,
    )
}

fn is_assignable(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Ident(name) => name != "self" && name != "_",
        ExprKind::Field { .. } | ExprKind::Index { .. } => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn parse_ok(source: &str) -> Program {
        let tokens = lex(source, "test.avngr").unwrap();
        let hero_names = collect_hero_names(&tokens);
        parse_program(tokens, "test.avngr", hero_names).unwrap()
    }

    fn parse_err(source: &str) -> CompileError {
        let tokens = lex(source, "test.avngr").unwrap();
        let hero_names = collect_hero_names(&tokens);
        parse_program(tokens, "test.avngr", hero_names).unwrap_err()
    }

    #[test]
    fn parses_variables_print_and_assignments() {
        let program = parse_ok(
            r#"
            mission main() {
                stark x = 1
                banner total: int = 0
                total += x * 2
                jarvis("total = {}", total)
                jarvis total
            }
            "#,
        );
        assert_eq!(program.missions.len(), 1);
        let body = &program.missions[0].body.stmts;
        assert_eq!(body.len(), 5);
        assert!(matches!(
            &body[0],
            Stmt::Let {
                mutable: false,
                name,
                ty: None,
                ..
            } if name == "x"
        ));
        assert!(matches!(
            &body[1],
            Stmt::Let {
                mutable: true,
                name,
                ty: Some(Type::Int),
                ..
            } if name == "total"
        ));
        match &body[2] {
            Stmt::Expr {
                expr:
                    Expr {
                        kind:
                            ExprKind::Assign {
                                target,
                                op: AssignOp::AddAssign,
                                value,
                            },
                        ..
                    },
                ..
            } => {
                assert!(matches!(&target.kind, ExprKind::Ident(n) if n == "total"));
                assert!(matches!(
                    value.kind,
                    ExprKind::Binary {
                        op: BinaryOp::Mul,
                        ..
                    }
                ));
            }
            other => panic!("expected assignment, got {other:?}"),
        }
        assert!(matches!(
            &body[3],
            Stmt::Print {
                format: Some(fmt),
                args,
                ..
            } if fmt == "total = {}" && args.len() == 1
        ));
        assert!(matches!(
            &body[4],
            Stmt::Print {
                format: None,
                args,
                ..
            } if args.len() == 1
        ));
    }

    #[test]
    fn parses_hero_with_fields_and_methods() {
        let program = parse_ok(
            r#"
            hero User {
                id: int
                name: string
                score: int

                mission new(id: int, name: string, score: int) -> User {
                    extract User { id: id, name: name, score: score }
                }

                mission boost(self, amount: int) -> int {
                    self.score = self.score + amount
                    extract self.score
                }
            }
            "#,
        );
        assert_eq!(program.heroes.len(), 1);
        let hero = &program.heroes[0];
        assert_eq!(hero.name, "User");
        assert_eq!(
            hero.fields
                .iter()
                .map(|f| (f.name.as_str(), &f.ty))
                .collect::<Vec<_>>(),
            vec![
                ("id", &Type::Int),
                ("name", &Type::String),
                ("score", &Type::Int),
            ]
        );
        assert_eq!(hero.methods.len(), 2);
        assert_eq!(hero.methods[0].name, "new");
        assert_eq!(hero.methods[0].ret, Type::Named("User".to_string()));
        assert!(hero.methods[0].params.iter().all(|p| !p.is_self));
        let boost = &hero.methods[1];
        assert_eq!(boost.name, "boost");
        assert!(boost.params[0].is_self);
        assert_eq!(boost.params[1].name, "amount");
        assert_eq!(boost.ret, Type::Int);

        let new_body = &hero.methods[0].body.stmts;
        match &new_body[0] {
            Stmt::Return {
                value:
                    Some(Expr {
                        kind: ExprKind::StructLit { name, fields },
                        ..
                    }),
                ..
            } => {
                assert_eq!(name, "User");
                assert_eq!(fields.len(), 3);
            }
            other => panic!("expected return struct literal, got {other:?}"),
        }
    }

    #[test]
    fn parses_worth_snap_patrol_and_endgame() {
        let program = parse_ok(
            r#"
            mission find_top_score(scores: list<int>) -> int {
                banner best = 0
                patrol score in scores {
                    worth score > best {
                        best = score
                    } snap worth score == 0 {
                        best = best
                    } snap {
                        best = best
                    }
                }
                endgame best < 100 {
                    best += 1
                }
                extract best
            }
            "#,
        );
        let stmts = &program.missions[0].body.stmts;
        match &stmts[1] {
            Stmt::For {
                var, iter, body, ..
            } => {
                assert_eq!(var, "score");
                assert!(matches!(&iter.kind, ExprKind::Ident(n) if n == "scores"));
                match &body.stmts[0] {
                    Stmt::If {
                        else_branch: Some(ElseBranch::If(inner)),
                        ..
                    } => match inner.as_ref() {
                        Stmt::If { else_branch, .. } => {
                            assert!(matches!(else_branch, Some(ElseBranch::Block(_))));
                        }
                        other => panic!("expected nested if, got {other:?}"),
                    },
                    other => panic!("expected if with else-if, got {other:?}"),
                }
            }
            other => panic!("expected for loop, got {other:?}"),
        }
        assert!(matches!(&stmts[2], Stmt::While { .. }));
        assert!(matches!(&stmts[3], Stmt::Return { value: Some(_), .. }));
    }

    #[test]
    fn parses_portals_with_path_and_body_params() {
        let program = parse_ok(
            r#"
            assemble http
            assemble sql

            portal GET "/users/:id" (id: int) {
                shield cerebro db.query_one("SELECT * FROM users WHERE id = $1", [id]) as row {
                    extract http.json(row)
                } breach err {
                    extract http.error(404, "User not found")
                }
            }

            portal POST "/users" (payload: User) {
                shield cerebro db.exec("INSERT INTO users (name) VALUES ($1)", [payload.name]) as _ {
                    extract http.status(201, "created")
                } breach err {
                    extract http.error(500, "db error")
                }
            }

            hero User { name: string }
            "#,
        );
        assert_eq!(program.imports.len(), 2);
        assert!(matches!(program.imports[0], Import::Http(_)));
        assert!(matches!(program.imports[1], Import::Sql(_)));
        assert_eq!(program.portals.len(), 2);

        let get = &program.portals[0];
        assert_eq!(get.method, HttpMethod::Get);
        assert_eq!(get.path, "/users/:id");
        assert_eq!(get.params.len(), 1);
        assert_eq!(get.params[0].name, "id");
        match &get.body.stmts[0] {
            Stmt::Shield {
                expr,
                ok_name,
                ok_body,
                err_name,
                err_body,
                ..
            } => {
                assert_eq!(ok_name, "row");
                assert_eq!(err_name, "err");
                assert!(matches!(
                    &expr.kind,
                    ExprKind::Cerebro {
                        pool,
                        op: CerebroOp::QueryOne,
                        params,
                        ..
                    } if pool == "db" && params.len() == 1
                ));
                assert_eq!(ok_body.stmts.len(), 1);
                assert_eq!(err_body.stmts.len(), 1);
            }
            other => panic!("expected shield statement, got {other:?}"),
        }

        let post = &program.portals[1];
        assert_eq!(post.method, HttpMethod::Post);
        assert_eq!(post.params[0].ty, Type::Named("User".to_string()));
    }

    #[test]
    fn parses_query_parameters_and_query_maps() {
        let program = parse_ok(
            r#"
            assemble http
            assemble sql

            hero Filter { role: string }

            portal GET "/users" (role: string, limit: int) {
                extract http.json(role)
            }

            portal POST "/users" (payload: Filter) query (dry_run: bool) {
                extract http.json(payload)
            }

            portal DELETE "/users/:id" (id: int, reason: string) {
                extract http.json(reason)
            }

            portal GET "/search" query {
                extract http.json(query)
            }

            portal GET "/lookup" (query: map<string, string>) {
                extract http.json(query)
            }
            "#,
        );
        assert_eq!(program.portals.len(), 5);

        let get_users = &program.portals[0];
        assert!(get_users.params.is_empty());
        assert_eq!(
            get_users
                .query_params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            vec!["role", "limit"]
        );
        assert!(!get_users.query_map);

        let post_user = &program.portals[1];
        assert_eq!(post_user.params.len(), 1);
        assert_eq!(post_user.params[0].name, "payload");
        assert_eq!(post_user.query_params.len(), 1);
        assert_eq!(post_user.query_params[0].name, "dry_run");
        assert_eq!(post_user.query_params[0].ty, Type::Bool);

        let delete_user = &program.portals[2];
        assert_eq!(delete_user.params.len(), 1);
        assert_eq!(delete_user.params[0].name, "id");
        assert_eq!(delete_user.query_params.len(), 1);
        assert_eq!(delete_user.query_params[0].name, "reason");

        let search = &program.portals[3];
        assert!(search.params.is_empty());
        assert!(search.query_params.is_empty());
        assert!(search.query_map);

        let lookup = &program.portals[4];
        assert!(lookup.params.is_empty());
        assert!(lookup.query_params.is_empty());
        assert!(lookup.query_map);
    }

    #[test]
    fn binary_operators_respect_precedence() {
        let program = parse_ok(
            r#"
            mission calc() -> int {
                extract 1 + 2 * 3 - 4
            }
            "#,
        );
        let stmts = &program.missions[0].body.stmts;
        match &stmts[0] {
            Stmt::Return {
                value:
                    Some(Expr {
                        kind:
                            ExprKind::Binary {
                                op: BinaryOp::Sub,
                                left,
                                right,
                            },
                        ..
                    }),
                ..
            } => {
                assert!(matches!(&right.kind, ExprKind::Int(4)));
                match &left.kind {
                    ExprKind::Binary {
                        op: BinaryOp::Add,
                        right,
                        ..
                    } => {
                        assert!(matches!(
                            &right.kind,
                            ExprKind::Binary {
                                op: BinaryOp::Mul,
                                ..
                            }
                        ));
                    }
                    other => panic!("expected addition on the left, got {other:?}"),
                }
            }
            other => panic!("expected subtraction at the root, got {other:?}"),
        }
    }

    #[test]
    fn reports_missing_brace_with_line_and_column() {
        let err = parse_err("mission main() {\n    stark x = 1\n    worth x > 0\n}\n");
        assert!(
            err.message.contains("expected `{`"),
            "unexpected message: {}",
            err.message
        );
        let span = err.span.unwrap();
        assert_eq!(span.file, "test.avngr");
        // The parser reaches the closing brace on line 4 before finding `{`.
        assert_eq!((span.line, span.col), (4, 1));
    }

    #[test]
    fn parses_break_and_continue_statements() {
        let program = parse_ok(
            r#"
            mission main() {
                patrol score in [1, 2, 3] {
                    worth score == 2 {
                        continue
                    }
                    worth score == 3 {
                        break
                    }
                }
                endgame true {
                    break
                }
            }
            "#,
        );
        let body = &program.missions[0].body.stmts;
        match &body[0] {
            Stmt::For { body, .. } => {
                match &body.stmts[0] {
                    Stmt::If { then_block, .. } => {
                        assert!(matches!(then_block.stmts[0], Stmt::Continue { .. }));
                    }
                    other => panic!("expected if statement, got {other:?}"),
                }
                match &body.stmts[1] {
                    Stmt::If { then_block, .. } => {
                        assert!(matches!(then_block.stmts[0], Stmt::Break { .. }));
                    }
                    other => panic!("expected if statement, got {other:?}"),
                }
            }
            other => panic!("expected for loop, got {other:?}"),
        }
        match &body[1] {
            Stmt::While { body, .. } => {
                assert!(matches!(body.stmts[0], Stmt::Break { .. }));
            }
            other => panic!("expected while loop, got {other:?}"),
        }
    }

    #[test]
    fn reports_bad_shield_syntax() {
        let err = parse_err("mission main() { shield cerebro db.exec(\"x\") as row { } }\n");
        assert!(err.message.contains("expected `breach`"));
        let span = err.span.unwrap();
        assert_eq!(span.line, 1);
    }
}
