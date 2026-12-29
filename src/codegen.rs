//! Semantic validation, analysis and Rust code generation for AVNGR.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::error::{CompileError, Result, Span};
use crate::sourcemap::SourceMap;

// ===========================================================================
// Public API
// ===========================================================================

/// Validate an AVNGR program without emitting code.
///
/// When `require_main` is false (used by `avngr check`) a `mission main()` is
/// not required.
pub fn validate(program: &Program, require_main: bool) -> Result<()> {
    analyze(program, require_main).map(|_| ())
}

/// Validate and transpile a program to a single `main.rs` file.
pub fn generate_rust(program: &Program) -> Result<String> {
    let (rust, _) = generate_rust_with_source_map(program)?;
    Ok(rust)
}

/// Validate and transpile a program, also returning the generated-line to
/// AVNGR-source line map used to rewrite `rustc` diagnostics in the CLI.
pub fn generate_rust_with_source_map(program: &Program) -> Result<(String, SourceMap)> {
    let analysis = analyze(program, true)?;
    Codegen::with_analysis(program, &analysis).emit()
}

// ===========================================================================
// Analysis
// ===========================================================================

#[derive(Debug, Default, Clone)]
struct Usage {
    http_json: bool,
    http_status: bool,
    http_error: bool,
    http_listen: bool,
    http_cors: bool,
    sql_connect: bool,
    cerebro_query_one: bool,
    cerebro_query_all: bool,
    map_new: bool,
}

struct Analysis {
    usage: Usage,
    has_heroes: bool,
    has_sql_import: bool,
    uses_map: bool,
    /// Hero types referenced by typed `cerebro query_one<Hero>` / `query_all<Hero>`.
    typed_query_heroes: HashSet<String>,
    async_fns: HashSet<String>,
    async_method_names: HashSet<String>,
    mut_methods: HashSet<(String, String)>,
    /// For each portal (aligned with `program.portals`): database pool names
    /// the handler needs from shared `AppState`.
    portal_used_pools: Vec<Vec<String>>,
    /// Union of all portal pools, in first-use order.
    state_fields: Vec<String>,
}

fn analyze(program: &Program, require_main: bool) -> Result<Analysis> {
    let mut analyzer = Analyzer {
        program,
        has_http_import: program
            .imports
            .iter()
            .any(|i| matches!(i, Import::Http(_))),
        has_sql_import: program
            .imports
            .iter()
            .any(|i| matches!(i, Import::Sql(_))),
        usage: Usage::default(),
        uses_map: false,
        typed_query_heroes: HashSet::new(),
        loop_depth: 0,
    };

    for hero in &program.heroes {
        for field in &hero.fields {
            analyzer.check_type(&field.ty, &field.span)?;
        }
        for method in &hero.methods {
            for param in &method.params {
                if !param.is_self {
                    analyzer.check_type(&param.ty, &param.span)?;
                }
            }
            analyzer.check_type(&method.ret, &method.span)?;
            analyzer.check_block(&method.body)?;
        }
    }

    for mission in &program.missions {
        for param in &mission.params {
            if !param.is_self {
                analyzer.check_type(&param.ty, &param.span)?;
            }
        }
        analyzer.check_type(&mission.ret, &mission.span)?;
        analyzer.check_block(&mission.body)?;
    }

    let mut routes: HashMap<(String, String), Span> = HashMap::new();
    for portal in &program.portals {
        analyzer.require_http(&portal.span)?;
        for param in &portal.params {
            analyzer.check_type(&param.ty, &param.span)?;
        }
        for param in &portal.query_params {
            analyzer.check_type(&param.ty, &param.span)?;
            if !matches!(
                param.ty,
                Type::String | Type::Int | Type::Float | Type::Bool
            ) {
                return Err(CompileError::new(
                    param.span.clone(),
                    format!(
                        "query parameter `{}` has unsupported type `{}`; query parameters must be `string`, `int`, `float`, or `bool`",
                        param.name,
                        param.ty.display_name()
                    ),
                ));
            }
        }

        let mut declared_names = HashSet::new();
        for param in portal.params.iter().chain(portal.query_params.iter()) {
            if !declared_names.insert(param.name.clone()) {
                return Err(CompileError::new(
                    param.span.clone(),
                    format!(
                        "duplicate parameter `{}` in portal {} {}",
                        param.name,
                        portal.method.as_str(),
                        portal.path
                    ),
                ));
            }
        }
        if portal.query_map {
            if declared_names.contains("query") {
                return Err(CompileError::new(
                    portal.span.clone(),
                    "portal parameter `query` conflicts with the bare `query` map extractor; rename the parameter or use a typed `query (...)` clause",
                ));
            }
            if !portal.query_params.is_empty() {
                return Err(CompileError::new(
                    portal.span.clone(),
                    "a portal cannot combine the bare `query` map with typed query parameters",
                ));
            }
        }

        let path_params = parse_path_params(&portal.path, &portal.span)?;
        let mut seen_path = HashSet::new();
        for name in &path_params {
            if !seen_path.insert(name.clone()) {
                return Err(CompileError::new(
                    portal.span.clone(),
                    format!(
                        "route parameter `:{name}` appears more than once in path `{}`",
                        portal.path
                    ),
                ));
            }
            if !portal.params.iter().any(|p| &p.name == name) {
                return Err(CompileError::new(
                    portal.span.clone(),
                    format!(
                        "route `{} {}` uses path parameter `:{name}` but the portal does not declare `{name}: <type>`; add `({name}: <type>)` after the path",
                        portal.method.as_str(),
                        portal.path
                    ),
                ));
            }
        }

        let mut body_params = Vec::new();
        for param in &portal.params {
            if !seen_path.contains(&param.name) {
                body_params.push(param);
            }
        }
        if body_params.len() > 1 {
            return Err(CompileError::new(
                body_params[1].span.clone(),
                format!(
                    "portal {} {} has more than one JSON body parameter (`{}` and `{}`); Axum handlers support a single JSON body",
                    portal.method.as_str(),
                    portal.path,
                    body_params[0].name,
                    body_params[1].name
                ),
            ));
        }

        let key = (
            portal.method.as_str().to_string(),
            route_shape(&portal.path),
        );
        if let Some(previous) = routes.get(&key) {
            return Err(CompileError::new(
                portal.span.clone(),
                format!(
                    "duplicate portal route `{} {}` (first defined at {}:{}:{})",
                    portal.method.as_str(),
                    portal.path,
                    previous.file,
                    previous.line,
                    previous.col
                ),
            ));
        }
        routes.insert(key, portal.span.clone());

        analyzer.check_block(&portal.body)?;
    }

    if require_main {
        match program.missions.iter().find(|m| m.name == "main") {
            None => {
                return Err(CompileError::plain(
                    "no `mission main()` found; add a main mission as the program entry point",
                ));
            }
            Some(main) => {
                if !main.params.is_empty() {
                    return Err(CompileError::new(
                        main.span.clone(),
                        "mission main must not take parameters",
                    ));
                }
                if !main.ret.is_unit() {
                    return Err(CompileError::new(
                        main.span.clone(),
                        format!(
                            "mission main must not return a value (found return type `{}`)",
                            main.ret.display_name()
                        ),
                    ));
                }
            }
        }
    }

    let (async_fns, async_method_names) = compute_async(program);
    let mut_methods = compute_mutating_methods(program);
    let (portal_used_pools, state_fields) = compute_portal_state(program);

    let uses_map = analyzer.uses_map
        || analyzer.usage.map_new
        || program.portals.iter().any(|portal| portal.query_map);
    let has_sql_import = analyzer.has_sql_import;
    Ok(Analysis {
        usage: analyzer.usage,
        has_heroes: !program.heroes.is_empty(),
        has_sql_import,
        uses_map,
        typed_query_heroes: analyzer.typed_query_heroes,
        async_fns,
        async_method_names,
        mut_methods,
        portal_used_pools,
        state_fields,
    })
}

struct Analyzer<'a> {
    program: &'a Program,
    has_http_import: bool,
    has_sql_import: bool,
    usage: Usage,
    uses_map: bool,
    typed_query_heroes: HashSet<String>,
    /// Number of enclosing `patrol` / `endgame` loops while checking statements.
    loop_depth: usize,
}

impl<'a> Analyzer<'a> {
    fn hero(&self, name: &str) -> Option<&'a Hero> {
        let program = self.program;
        program.heroes.iter().find(|h| h.name == name)
    }

    fn require_http(&self, span: &Span) -> Result<()> {
        if self.has_http_import {
            Ok(())
        } else {
            Err(CompileError::new(
                span.clone(),
                "`http` is not imported; add `assemble http` at the top of your program",
            ))
        }
    }

    fn require_sql(&self, span: &Span) -> Result<()> {
        if self.has_sql_import {
            Ok(())
        } else {
            Err(CompileError::new(
                span.clone(),
                "`sql` is not imported; add `assemble sql` at the top of your program",
            ))
        }
    }

    fn check_type(&mut self, ty: &Type, span: &Span) -> Result<()> {
        match ty {
            Type::List(inner) => self.check_type(inner, span),
            Type::Map(key, value) => {
                self.uses_map = true;
                self.check_type(key, span)?;
                self.check_type(value, span)
            }
            Type::Named(name) => {
                if self.hero(name).is_none() {
                    return Err(CompileError::new(
                        span.clone(),
                        format!("unknown type `{name}`; define it with `hero {name} {{ ... }}`"),
                    ));
                }
                Ok(())
            }
            Type::Pool | Type::Response => Err(CompileError::new(
                span.clone(),
                "internal types cannot be written in AVNGR source",
            )),
            _ => Ok(()),
        }
    }

    fn check_block(&mut self, block: &Block) -> Result<()> {
        for stmt in &block.stmts {
            self.check_stmt(stmt)?;
        }
        Ok(())
    }

    fn check_stmt(&mut self, stmt: &Stmt) -> Result<()> {
        match stmt {
            Stmt::Let { ty, value, span, .. } => {
                if let Some(ty) = ty {
                    self.check_type(ty, span)?;
                }
                reject_http_standalone(value)?;
                self.check_expr(value, false)
            }
            Stmt::Print { args, .. } => {
                for arg in args {
                    reject_http_standalone(arg)?;
                    self.check_expr(arg, false)?;
                }
                Ok(())
            }
            Stmt::Return { value, .. } => {
                if let Some(value) = value {
                    reject_http_standalone(value)?;
                    self.check_expr(value, false)?;
                }
                Ok(())
            }
            Stmt::If {
                cond,
                then_block,
                else_branch,
                ..
            } => {
                reject_http_standalone(cond)?;
                self.check_expr(cond, false)?;
                self.check_block(then_block)?;
                match else_branch {
                    Some(ElseBranch::Block(block)) => self.check_block(block),
                    Some(ElseBranch::If(inner)) => self.check_stmt(inner),
                    None => Ok(()),
                }
            }
            Stmt::For { iter, body, .. } => {
                reject_http_standalone(iter)?;
                self.check_expr(iter, false)?;
                self.loop_depth += 1;
                let result = self.check_block(body);
                self.loop_depth -= 1;
                result
            }
            Stmt::While { cond, body, .. } => {
                reject_http_standalone(cond)?;
                self.check_expr(cond, false)?;
                self.loop_depth += 1;
                let result = self.check_block(body);
                self.loop_depth -= 1;
                result
            }
            Stmt::Break { span } | Stmt::Continue { span } => {
                if self.loop_depth == 0 {
                    let keyword = if matches!(stmt, Stmt::Break { .. }) {
                        "break"
                    } else {
                        "continue"
                    };
                    return Err(CompileError::new(
                        span.clone(),
                        format!(
                            "`{keyword}` can only be used inside a `patrol` or `endgame` loop"
                        ),
                    ));
                }
                Ok(())
            }
            Stmt::Shield {
                expr,
                ok_body,
                err_body,
                ..
            } => {
                if !matches!(expr.kind, ExprKind::Cerebro { .. }) {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        "shield expects a cerebro query, e.g. `shield cerebro db.query_one(...) as row { ... } breach err { ... }`",
                    ));
                }
                reject_http_standalone(expr)?;
                self.check_expr(expr, true)?;
                self.check_block(ok_body)?;
                self.check_block(err_body)
            }
            Stmt::Expr { expr, .. } => {
                // `http.listen(port)` and `http.cors()` are only valid as the
                // statement itself; they must not be nested in arguments,
                // operators, or calls.
                if is_direct_http_standalone(expr) {
                    if let ExprKind::MethodCall { args, .. } = &expr.kind {
                        for arg in args {
                            reject_http_standalone(arg)?;
                        }
                    }
                } else {
                    reject_http_standalone(expr)?;
                }
                self.check_expr(expr, false)
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr, allow_cerebro: bool) -> Result<()> {
        match &expr.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Null
            | ExprKind::Ident(_) => Ok(()),
            ExprKind::ListLit(items) => {
                for item in items {
                    self.check_expr(item, false)?;
                }
                Ok(())
            }
            ExprKind::StructLit { name, fields } => {
                let Some(hero) = self.hero(name) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("unknown hero type `{name}` in struct literal"),
                    ));
                };
                for field in fields {
                    if !hero.fields.iter().any(|f| f.name == field.name) {
                        return Err(CompileError::new(
                            field.span.clone(),
                            format!("hero `{name}` has no field `{}`", field.name),
                        ));
                    }
                    self.check_expr(&field.value, false)?;
                }
                let missing: Vec<String> = hero
                    .fields
                    .iter()
                    .filter(|f| !fields.iter().any(|init| init.name == f.name))
                    .map(|f| format!("`{}`", f.name))
                    .collect();
                if !missing.is_empty() {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!(
                            "missing field(s) {} in `{name}` struct literal",
                            missing.join(", ")
                        ),
                    ));
                }
                Ok(())
            }
            ExprKind::Unary { expr, .. } => self.check_expr(expr, false),
            ExprKind::Binary { left, right, .. } => {
                self.check_expr(left, false)?;
                self.check_expr(right, false)
            }
            ExprKind::Assign { target, value, .. } => {
                self.check_expr(target, false)?;
                self.check_expr(value, false)
            }
            ExprKind::Call { callee, args } => {
                let program = self.program;
                let Some(mission) = program.missions.iter().find(|m| m.name == *callee) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("unknown mission `{callee}`"),
                    ));
                };
                let expected = mission.params.iter().filter(|p| !p.is_self).count();
                if args.len() != expected {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!(
                            "mission `{callee}` expects {expected} argument(s), but {} {} given",
                            args.len(),
                            if args.len() == 1 { "was" } else { "were" }
                        ),
                    ));
                }
                for arg in args {
                    self.check_expr(arg, false)?;
                }
                Ok(())
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if let ExprKind::Ident(name) = &receiver.kind {
                    match name.as_str() {
                        "http" => return self.check_http_call(expr, method, args),
                        "sql" => return self.check_sql_call(expr, method, args),
                        "map" => {
                            if method != "new" {
                                return Err(CompileError::new(
                                    expr.span.clone(),
                                    format!(
                                        "unknown map function `{method}`; use `map.new()` to create an empty map"
                                    ),
                                ));
                            }
                            if !args.is_empty() {
                                return Err(CompileError::new(
                                    expr.span.clone(),
                                    "map.new() takes no arguments",
                                ));
                            }
                            self.usage.map_new = true;
                            return Ok(());
                        }
                        "list" => {
                            if method != "new" {
                                return Err(CompileError::new(
                                    expr.span.clone(),
                                    format!(
                                        "unknown list function `{method}`; use `list.new()` to create an empty list"
                                    ),
                                ));
                            }
                            if !args.is_empty() {
                                return Err(CompileError::new(
                                    expr.span.clone(),
                                    "list.new() takes no arguments",
                                ));
                            }
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                self.check_expr(receiver, false)?;
                for arg in args {
                    self.check_expr(arg, false)?;
                }
                Ok(())
            }
            ExprKind::Field { receiver, .. } => self.check_expr(receiver, false),
            ExprKind::Index { receiver, index } => {
                self.check_expr(receiver, false)?;
                self.check_expr(index, false)
            }
            ExprKind::Cerebro {
                pool,
                op,
                type_arg,
                query,
                params,
            } => {
                if !allow_cerebro {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        "cerebro queries must be handled inside a `shield ... as ... { ... } breach ... { ... }` block",
                    ));
                }
                self.require_sql(&expr.span)?;
                if pool.is_empty() {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        "cerebro requires a database pool name, e.g. `cerebro db.query_one(...)`",
                    ));
                }
                if let Some(ty) = type_arg {
                    if matches!(op, CerebroOp::Exec) {
                        return Err(CompileError::new(
                            expr.span.clone(),
                            "cerebro `exec` does not return rows; generic return types are only supported on `query_one<Hero>` and `query_all<Hero>`",
                        ));
                    }
                    self.check_type(ty, &expr.span)?;
                    match ty {
                        Type::Named(name) => {
                            self.typed_query_heroes.insert(name.clone());
                        }
                        _ => {
                            return Err(CompileError::new(
                                expr.span.clone(),
                                "cerebro generic return type must be a hero type, e.g. `query_one<Hero>(...)`",
                            ));
                        }
                    }
                } else {
                    match op {
                        CerebroOp::QueryOne => self.usage.cerebro_query_one = true,
                        CerebroOp::QueryAll => self.usage.cerebro_query_all = true,
                        CerebroOp::Exec => {}
                    }
                }
                self.check_expr(query, false)?;
                for param in params {
                    self.check_expr(param, false)?;
                }
                Ok(())
            }
        }
    }

    fn check_http_call(&mut self, expr: &Expr, method: &str, args: &[Expr]) -> Result<()> {
        self.require_http(&expr.span)?;
        let expected_args = match method {
            "listen" => {
                self.usage.http_listen = true;
                1
            }
            "cors" => {
                self.usage.http_cors = true;
                0
            }
            "json" => {
                self.usage.http_json = true;
                1
            }
            "status" => {
                self.usage.http_status = true;
                2
            }
            "error" => {
                self.usage.http_error = true;
                2
            }
            other => {
                return Err(CompileError::new(
                    expr.span.clone(),
                    format!(
                        "unknown http function `{other}`; available functions are `http.listen`, `http.cors`, `http.json`, `http.status`, and `http.error`"
                    ),
                ));
            }
        };
        if args.len() != expected_args {
            return Err(CompileError::new(
                expr.span.clone(),
                format!(
                    "http.{method} expects {expected_args} argument(s), but {} {} given",
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ),
            ));
        }
        for arg in args {
            self.check_expr(arg, false)?;
        }
        Ok(())
    }

    fn check_sql_call(&mut self, expr: &Expr, method: &str, args: &[Expr]) -> Result<()> {
        self.require_sql(&expr.span)?;
        if method != "connect" {
            return Err(CompileError::new(
                expr.span.clone(),
                format!(
                    "unknown sql function `{method}`; available function is `sql.connect(\"ENV_VAR_NAME\")`"
                ),
            ));
        }
        if args.len() != 1 {
            return Err(CompileError::new(
                expr.span.clone(),
                format!(
                    "sql.connect expects 1 argument (an environment variable name), but {} were given",
                    args.len()
                ),
            ));
        }
        if !matches!(args[0].kind, ExprKind::Str(_)) {
            return Err(CompileError::new(
                args[0].span.clone(),
                "sql.connect expects an environment variable name as a string literal, e.g. `sql.connect(\"DATABASE_URL\")`",
            ));
        }
        self.usage.sql_connect = true;
        Ok(())
    }
}

// ===========================================================================
// Shared path helpers
// ===========================================================================

/// Extract `:name` path parameters from a route path, validating each segment.
fn parse_path_params(path: &str, span: &Span) -> Result<Vec<String>> {
    let mut params = Vec::new();
    for segment in path.split('/') {
        if let Some(rest) = segment.strip_prefix(':') {
            if rest.is_empty() {
                return Err(CompileError::new(
                    span.clone(),
                    format!("empty route parameter in path `{path}`; write `:name` after `/`"),
                ));
            }
            if !rest.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return Err(CompileError::new(
                    span.clone(),
                    format!(
                        "invalid route parameter `:{rest}` in path `{path}`; parameter names may contain only letters, digits, and `_`"
                    ),
                ));
            }
            params.push(rest.to_string());
        }
    }
    Ok(params)
}

/// Route shape used for duplicate detection: parameter names do not matter, so
/// `/users/:id` and `/users/:name` are recognized as the same route.
fn route_shape(path: &str) -> String {
    path.split('/')
        .map(|segment| match segment.strip_prefix(':') {
            Some(name) if !name.is_empty() => ":".to_string(),
            _ => segment.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn direct_http_standalone_method(expr: &Expr) -> Option<&'static str> {
    if let ExprKind::MethodCall {
        receiver, method, ..
    } = &expr.kind
    {
        if matches!(&receiver.kind, ExprKind::Ident(n) if n == "http") {
            return match method.as_str() {
                "listen" => Some("listen"),
                "cors" => Some("cors"),
                _ => None,
            };
        }
    }
    None
}

fn is_direct_http_standalone(expr: &Expr) -> bool {
    direct_http_standalone_method(expr).is_some()
}

fn find_http_standalone(expr: &Expr) -> Option<(Span, &'static str)> {
    if let Some(method) = direct_http_standalone_method(expr) {
        return Some((expr.span.clone(), method));
    }
    match &expr.kind {
        ExprKind::MethodCall { receiver, args, .. } => find_http_standalone(receiver)
            .or_else(|| args.iter().find_map(find_http_standalone)),
        ExprKind::ListLit(items) => items.iter().find_map(find_http_standalone),
        ExprKind::StructLit { fields, .. } => {
            fields.iter().find_map(|f| find_http_standalone(&f.value))
        }
        ExprKind::Unary { expr, .. } => find_http_standalone(expr),
        ExprKind::Binary { left, right, .. } => {
            find_http_standalone(left).or_else(|| find_http_standalone(right))
        }
        ExprKind::Assign { target, value, .. } => {
            find_http_standalone(target).or_else(|| find_http_standalone(value))
        }
        ExprKind::Call { args, .. } => args.iter().find_map(find_http_standalone),
        ExprKind::Field { receiver, .. } => find_http_standalone(receiver),
        ExprKind::Index { receiver, index } => {
            find_http_standalone(receiver).or_else(|| find_http_standalone(index))
        }
        ExprKind::Cerebro { query, params, .. } => {
            find_http_standalone(query).or_else(|| params.iter().find_map(find_http_standalone))
        }
        _ => None,
    }
}

fn reject_http_standalone(expr: &Expr) -> Result<()> {
    match find_http_standalone(expr) {
        Some((span, method)) => Err(CompileError::new(
            span,
            format!("http.{method} can only be used as a standalone statement"),
        )),
        None => Ok(()),
    }
}

/// Convert AVNGR route paths (`/users/:id`) to Axum 0.8 syntax (`/users/{id}`).
fn axum_route_path(path: &str) -> String {
    path.split('/')
        .map(|segment| match segment.strip_prefix(':') {
            Some(name) if !name.is_empty() => format!("{{{name}}}"),
            _ => segment.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn sanitize_path_for_fn(path: &str) -> String {
    let mut out = String::new();
    let mut last_underscore = false;
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_underscore = false;
        } else if c == '_' {
            if !last_underscore {
                out.push('_');
                last_underscore = true;
            }
        } else if !last_underscore && !out.is_empty() {
            out.push('_');
            last_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "root".to_string()
    } else {
        trimmed
    }
}

/// Stable Rust type name for a portal's generated typed query struct.
fn portal_query_struct_name(fn_name: &str) -> String {
    let stem = fn_name
        .strip_prefix("__avngr_portal_")
        .unwrap_or(fn_name);
    let mut name = String::from("__AvngrQuery");
    let mut capitalize = true;
    for c in stem.chars() {
        if c == '_' {
            capitalize = true;
            continue;
        }
        if capitalize {
            for upper in c.to_uppercase() {
                name.push(upper);
            }
            capitalize = false;
        } else {
            name.push(c);
        }
    }
    name
}

// ===========================================================================
// Async / mutation analysis
// ===========================================================================

fn compute_async(program: &Program) -> (HashSet<String>, HashSet<String>) {
    let mut async_fns: HashSet<String> = HashSet::new();
    let mut async_method_names: HashSet<String> = HashSet::new();
    loop {
        let mut changed = false;
        for mission in &program.missions {
            if !async_fns.contains(&mission.name)
                && block_needs_await(&mission.body, &async_fns, &async_method_names)
            {
                async_fns.insert(mission.name.clone());
                changed = true;
            }
        }
        for hero in &program.heroes {
            for method in &hero.methods {
                if !async_method_names.contains(&method.name)
                    && block_needs_await(&method.body, &async_fns, &async_method_names)
                {
                    async_method_names.insert(method.name.clone());
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    (async_fns, async_method_names)
}

fn block_needs_await(
    block: &Block,
    async_fns: &HashSet<String>,
    async_methods: &HashSet<String>,
) -> bool {
    block.stmts.iter().any(|s| stmt_needs_await(s, async_fns, async_methods))
}

fn stmt_needs_await(
    stmt: &Stmt,
    async_fns: &HashSet<String>,
    async_methods: &HashSet<String>,
) -> bool {
    match stmt {
        Stmt::Let { value, .. } => expr_needs_await(value, async_fns, async_methods),
        Stmt::Print { args, .. } => args.iter().any(|a| expr_needs_await(a, async_fns, async_methods)),
        Stmt::Return { value, .. } => value
            .as_ref()
            .map(|v| expr_needs_await(v, async_fns, async_methods))
            .unwrap_or(false),
        Stmt::If {
            cond,
            then_block,
            else_branch,
            ..
        } => {
            expr_needs_await(cond, async_fns, async_methods)
                || block_needs_await(then_block, async_fns, async_methods)
                || match else_branch {
                    Some(ElseBranch::Block(b)) => block_needs_await(b, async_fns, async_methods),
                    Some(ElseBranch::If(inner)) => stmt_needs_await(inner, async_fns, async_methods),
                    None => false,
                }
        }
        Stmt::For { iter, body, .. } => {
            expr_needs_await(iter, async_fns, async_methods)
                || block_needs_await(body, async_fns, async_methods)
        }
        Stmt::While { cond, body, .. } => {
            expr_needs_await(cond, async_fns, async_methods)
                || block_needs_await(body, async_fns, async_methods)
        }
        Stmt::Break { .. } | Stmt::Continue { .. } => false,
        Stmt::Shield {
            expr,
            ok_body,
            err_body,
            ..
        } => {
            expr_needs_await(expr, async_fns, async_methods)
                || block_needs_await(ok_body, async_fns, async_methods)
                || block_needs_await(err_body, async_fns, async_methods)
        }
        Stmt::Expr { expr, .. } => expr_needs_await(expr, async_fns, async_methods),
    }
}

fn expr_needs_await(
    expr: &Expr,
    async_fns: &HashSet<String>,
    async_methods: &HashSet<String>,
) -> bool {
    match &expr.kind {
        ExprKind::Cerebro { .. } => true,
        ExprKind::Call { callee, args } => {
            async_fns.contains(callee)
                || args.iter().any(|a| expr_needs_await(a, async_fns, async_methods))
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            let is_builtin_http_or_sql = matches!(&receiver.kind, ExprKind::Ident(n) if n == "http" || n == "sql");
            let call_awaits = if is_builtin_http_or_sql {
                (matches!(&receiver.kind, ExprKind::Ident(n) if n == "http") && method == "listen")
                    || (matches!(&receiver.kind, ExprKind::Ident(n) if n == "sql")
                        && method == "connect")
            } else {
                async_methods.contains(method)
            };
            call_awaits
                || expr_needs_await(receiver, async_fns, async_methods)
                || args.iter().any(|a| expr_needs_await(a, async_fns, async_methods))
        }
        ExprKind::ListLit(items) => items.iter().any(|i| expr_needs_await(i, async_fns, async_methods)),
        ExprKind::StructLit { fields, .. } => fields
            .iter()
            .any(|f| expr_needs_await(&f.value, async_fns, async_methods)),
        ExprKind::Unary { expr, .. } => expr_needs_await(expr, async_fns, async_methods),
        ExprKind::Binary { left, right, .. } => {
            expr_needs_await(left, async_fns, async_methods)
                || expr_needs_await(right, async_fns, async_methods)
        }
        ExprKind::Assign { target, value, .. } => {
            expr_needs_await(target, async_fns, async_methods)
                || expr_needs_await(value, async_fns, async_methods)
        }
        ExprKind::Field { receiver, .. } => expr_needs_await(receiver, async_fns, async_methods),
        ExprKind::Index { receiver, index } => {
            expr_needs_await(receiver, async_fns, async_methods)
                || expr_needs_await(index, async_fns, async_methods)
        }
        _ => false,
    }
}

const MUTATING_METHODS: &[&str] = &[
    "push",
    "pop",
    "insert",
    "remove",
    "clear",
    "push_str",
    "extend",
    "truncate",
    "sort",
    "reverse",
    "resize",
    "retain",
    "drain",
    "append",
    "entry",
    "get_or_insert",
    "get_or_insert_with",
    "split_off",
    "swap",
    "dedup",
    "fill",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
];

fn compute_mutating_methods(program: &Program) -> HashSet<(String, String)> {
    let mut mutating: HashSet<(String, String)> = HashSet::new();
    loop {
        let mut changed = false;
        for hero in &program.heroes {
            for method in &hero.methods {
                if !method.params.iter().any(|p| p.is_self) {
                    continue;
                }
                let key = (hero.name.clone(), method.name.clone());
                if !mutating.contains(&key) && block_mutates_self(&method.body, &mutating) {
                    mutating.insert(key);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    mutating
}

fn block_mutates_self(block: &Block, mutating: &HashSet<(String, String)>) -> bool {
    block.stmts.iter().any(|s| stmt_mutates_self(s, mutating))
}

fn stmt_mutates_self(stmt: &Stmt, mutating: &HashSet<(String, String)>) -> bool {
    match stmt {
        Stmt::Let { value, .. } => expr_mutates_self(value, mutating),
        Stmt::Print { args, .. } => args.iter().any(|a| expr_mutates_self(a, mutating)),
        Stmt::Return { value, .. } => value
            .as_ref()
            .map(|v| expr_mutates_self(v, mutating))
            .unwrap_or(false),
        Stmt::If {
            cond,
            then_block,
            else_branch,
            ..
        } => {
            expr_mutates_self(cond, mutating)
                || block_mutates_self(then_block, mutating)
                || match else_branch {
                    Some(ElseBranch::Block(b)) => block_mutates_self(b, mutating),
                    Some(ElseBranch::If(inner)) => stmt_mutates_self(inner, mutating),
                    None => false,
                }
        }
        Stmt::For { iter, body, .. } => {
            expr_mutates_self(iter, mutating) || block_mutates_self(body, mutating)
        }
        Stmt::While { cond, body, .. } => {
            expr_mutates_self(cond, mutating) || block_mutates_self(body, mutating)
        }
        Stmt::Break { .. } | Stmt::Continue { .. } => false,
        Stmt::Shield {
            expr,
            ok_body,
            err_body,
            ..
        } => {
            expr_mutates_self(expr, mutating)
                || block_mutates_self(ok_body, mutating)
                || block_mutates_self(err_body, mutating)
        }
        Stmt::Expr { expr, .. } => expr_mutates_self(expr, mutating),
    }
}

fn expr_mutates_self(expr: &Expr, mutating: &HashSet<(String, String)>) -> bool {
    match &expr.kind {
        ExprKind::Assign { target, value, .. } => {
            root_ident(target).as_deref() == Some("self") || expr_mutates_self(target, mutating) || expr_mutates_self(value, mutating)
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            let on_self = root_ident(receiver).as_deref() == Some("self");
            let mutates = on_self
                && (MUTATING_METHODS.contains(&method.as_str())
                    || mutating.iter().any(|(_, name)| name == method));
            mutates
                || expr_mutates_self(receiver, mutating)
                || args.iter().any(|a| expr_mutates_self(a, mutating))
        }
        ExprKind::Index { receiver, index } => {
            expr_mutates_self(receiver, mutating) || expr_mutates_self(index, mutating)
        }
        ExprKind::Field { receiver, .. } => expr_mutates_self(receiver, mutating),
        ExprKind::Unary { expr, .. } => expr_mutates_self(expr, mutating),
        ExprKind::Binary { left, right, .. } => {
            expr_mutates_self(left, mutating) || expr_mutates_self(right, mutating)
        }
        ExprKind::Call { args, .. } => args.iter().any(|a| expr_mutates_self(a, mutating)),
        ExprKind::ListLit(items) => items.iter().any(|i| expr_mutates_self(i, mutating)),
        ExprKind::StructLit { fields, .. } => fields
            .iter()
            .any(|f| expr_mutates_self(&f.value, mutating)),
        ExprKind::Cerebro { query, params, .. } => {
            expr_mutates_self(query, mutating) || params.iter().any(|p| expr_mutates_self(p, mutating))
        }
        _ => false,
    }
}

fn compute_portal_state(program: &Program) -> (Vec<Vec<String>>, Vec<String>) {
    let mut portal_used = Vec::new();
    let mut state_fields: Vec<String> = Vec::new();
    for portal in &program.portals {
        let mut local = Vec::new();
        collect_sql_connect_lets_block(&portal.body, &mut local);
        let mut used = Vec::new();
        collect_cerebro_pools_block(&portal.body, &mut used);
        let mut filtered: Vec<String> = Vec::new();
        for pool in used {
            if !local.contains(&pool) && !filtered.contains(&pool) {
                filtered.push(pool);
            }
        }
        for pool in &filtered {
            if !state_fields.contains(pool) {
                state_fields.push(pool.clone());
            }
        }
        portal_used.push(filtered);
    }
    (portal_used, state_fields)
}

fn is_sql_connect(expr: &Expr) -> bool {
    matches!(
        &expr.kind,
        ExprKind::MethodCall { receiver, method, .. }
            if method == "connect" && matches!(&receiver.kind, ExprKind::Ident(n) if n == "sql")
    )
}

fn collect_sql_connect_lets_block(block: &Block, out: &mut Vec<String>) {
    for stmt in &block.stmts {
        collect_sql_connect_lets_stmt(stmt, out);
    }
}

fn collect_sql_connect_lets_stmt(stmt: &Stmt, out: &mut Vec<String>) {
    match stmt {
        Stmt::Let { name, value, .. } => {
            if is_sql_connect(value) && !out.contains(name) {
                out.push(name.clone());
            }
        }
        Stmt::If {
            then_block,
            else_branch,
            ..
        } => {
            collect_sql_connect_lets_block(then_block, out);
            match else_branch {
                Some(ElseBranch::Block(b)) => collect_sql_connect_lets_block(b, out),
                Some(ElseBranch::If(inner)) => collect_sql_connect_lets_stmt(inner, out),
                None => {}
            }
        }
        Stmt::For { body, .. } | Stmt::While { body, .. } => {
            collect_sql_connect_lets_block(body, out)
        }
        Stmt::Shield {
            ok_body, err_body, ..
        } => {
            collect_sql_connect_lets_block(ok_body, out);
            collect_sql_connect_lets_block(err_body, out);
        }
        _ => {}
    }
}

fn collect_cerebro_pools_block(block: &Block, out: &mut Vec<String>) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { value, .. } => collect_cerebro_pools_expr(value, out),
            Stmt::Print { args, .. } => {
                for a in args {
                    collect_cerebro_pools_expr(a, out);
                }
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    collect_cerebro_pools_expr(v, out);
                }
            }
            Stmt::If {
                cond,
                then_block,
                else_branch,
                ..
            } => {
                collect_cerebro_pools_expr(cond, out);
                collect_cerebro_pools_block(then_block, out);
                match else_branch {
                    Some(ElseBranch::Block(b)) => collect_cerebro_pools_block(b, out),
                    Some(ElseBranch::If(inner)) => collect_cerebro_pools_stmt(inner, out),
                    None => {}
                }
            }
            Stmt::For { iter, body, .. } => {
                collect_cerebro_pools_expr(iter, out);
                collect_cerebro_pools_block(body, out);
            }
            Stmt::While { cond, body, .. } => {
                collect_cerebro_pools_expr(cond, out);
                collect_cerebro_pools_block(body, out);
            }
            Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Shield {
                expr,
                ok_body,
                err_body,
                ..
            } => {
                collect_cerebro_pools_expr(expr, out);
                collect_cerebro_pools_block(ok_body, out);
                collect_cerebro_pools_block(err_body, out);
            }
            Stmt::Expr { expr, .. } => collect_cerebro_pools_expr(expr, out),
        }
    }
}

fn collect_cerebro_pools_stmt(stmt: &Stmt, out: &mut Vec<String>) {
    // Helper so else-if chains can be walked with the same logic.
    let block = Block {
        stmts: vec![stmt.clone()],
        span: stmt.span().clone(),
    };
    collect_cerebro_pools_block(&block, out);
}

fn collect_cerebro_pools_expr(expr: &Expr, out: &mut Vec<String>) {
    match &expr.kind {
        ExprKind::Cerebro {
            pool,
            query,
            params,
            ..
        } => {
            if !out.contains(pool) {
                out.push(pool.clone());
            }
            collect_cerebro_pools_expr(query, out);
            for p in params {
                collect_cerebro_pools_expr(p, out);
            }
        }
        ExprKind::ListLit(items) => {
            for i in items {
                collect_cerebro_pools_expr(i, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for f in fields {
                collect_cerebro_pools_expr(&f.value, out);
            }
        }
        ExprKind::Unary { expr, .. } => collect_cerebro_pools_expr(expr, out),
        ExprKind::Binary { left, right, .. } => {
            collect_cerebro_pools_expr(left, out);
            collect_cerebro_pools_expr(right, out);
        }
        ExprKind::Assign { target, value, .. } => {
            collect_cerebro_pools_expr(target, out);
            collect_cerebro_pools_expr(value, out);
        }
        ExprKind::Call { args, .. } => {
            for a in args {
                collect_cerebro_pools_expr(a, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_cerebro_pools_expr(receiver, out);
            for a in args {
                collect_cerebro_pools_expr(a, out);
            }
        }
        ExprKind::Field { receiver, .. } => collect_cerebro_pools_expr(receiver, out),
        ExprKind::Index { receiver, index } => {
            collect_cerebro_pools_expr(receiver, out);
            collect_cerebro_pools_expr(index, out);
        }
        _ => {}
    }
}

// ===========================================================================
// AST helpers used by codegen
// ===========================================================================

fn root_ident(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(name.clone()),
        ExprKind::Field { receiver, .. } => root_ident(receiver),
        ExprKind::Index { receiver, .. } => root_ident(receiver),
        _ => None,
    }
}

/// Names of variables (parameters, etc.) that are assigned to or mutated
/// through a `&mut` method anywhere in the block.
fn mutated_variables(block: &Block) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_mutated_block(block, &mut out);
    out
}

fn collect_mutated_block(block: &Block, out: &mut HashSet<String>) {
    for stmt in &block.stmts {
        collect_mutated_stmt(stmt, out);
    }
}

fn collect_mutated_stmt(stmt: &Stmt, out: &mut HashSet<String>) {
    match stmt {
        Stmt::Let { value, .. } => collect_mutated_expr(value, out),
        Stmt::Print { args, .. } => {
            for a in args {
                collect_mutated_expr(a, out);
            }
        }
        Stmt::Return { value, .. } => {
            if let Some(v) = value {
                collect_mutated_expr(v, out);
            }
        }
        Stmt::If {
            cond,
            then_block,
            else_branch,
            ..
        } => {
            collect_mutated_expr(cond, out);
            collect_mutated_block(then_block, out);
            match else_branch {
                Some(ElseBranch::Block(b)) => collect_mutated_block(b, out),
                Some(ElseBranch::If(inner)) => collect_mutated_stmt(inner, out),
                None => {}
            }
        }
        Stmt::For { iter, body, .. } => {
            collect_mutated_expr(iter, out);
            collect_mutated_block(body, out);
        }
        Stmt::While { cond, body, .. } => {
            collect_mutated_expr(cond, out);
            collect_mutated_block(body, out);
        }
        Stmt::Break { .. } | Stmt::Continue { .. } => {}
        Stmt::Shield {
            expr,
            ok_body,
            err_body,
            ..
        } => {
            collect_mutated_expr(expr, out);
            collect_mutated_block(ok_body, out);
            collect_mutated_block(err_body, out);
        }
        Stmt::Expr { expr, .. } => collect_mutated_expr(expr, out),
    }
}

fn collect_mutated_expr(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Assign { target, value, .. } => {
            if let Some(name) = root_ident(target) {
                out.insert(name);
            }
            collect_mutated_expr(target, out);
            collect_mutated_expr(value, out);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            if let Some(name) = root_ident(receiver) {
                if MUTATING_METHODS.contains(&method.as_str()) {
                    out.insert(name);
                }
            }
            collect_mutated_expr(receiver, out);
            for a in args {
                collect_mutated_expr(a, out);
            }
        }
        ExprKind::Unary { expr, .. } => collect_mutated_expr(expr, out),
        ExprKind::Binary { left, right, .. } => {
            collect_mutated_expr(left, out);
            collect_mutated_expr(right, out);
        }
        ExprKind::Call { args, .. } => {
            for a in args {
                collect_mutated_expr(a, out);
            }
        }
        ExprKind::ListLit(items) => {
            for i in items {
                collect_mutated_expr(i, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for f in fields {
                collect_mutated_expr(&f.value, out);
            }
        }
        ExprKind::Field { receiver, .. } => collect_mutated_expr(receiver, out),
        ExprKind::Index { receiver, index } => {
            collect_mutated_expr(receiver, out);
            collect_mutated_expr(index, out);
        }
        ExprKind::Cerebro { query, params, .. } => {
            collect_mutated_expr(query, out);
            for p in params {
                collect_mutated_expr(p, out);
            }
        }
        _ => {}
    }
}

// ===========================================================================
// Codegen
// ===========================================================================

const HEADER: &str = "// Generated by AVNGR v0.1.0. Do not edit by hand.\n#![allow(dead_code, unused_variables, unused_mut)]\n";

const HTTP_JSON_HELPER: &str = r#"fn __avngr_http_json<T: serde::Serialize>(data: T) -> AvngrResponse {
    let value = serde_json::to_value(data).unwrap_or(serde_json::Value::Null);
    (StatusCode::OK, Json(value))
}"#;

const HTTP_STATUS_HELPER: &str = r#"fn __avngr_http_status<T: serde::Serialize>(code: i64, message: T) -> AvngrResponse {
    let status = StatusCode::from_u16(code as u16).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let value = serde_json::to_value(message).unwrap_or(serde_json::Value::Null);
    (status, Json(value))
}"#;

const HTTP_ERROR_HELPER: &str = r#"fn __avngr_http_error<T: serde::Serialize>(code: i64, message: T) -> AvngrResponse {
    let status = StatusCode::from_u16(code as u16).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(serde_json::json!({ "error": message })))
}"#;

const SQL_CONNECT_HELPER: &str = r#"async fn __avngr_sql_connect(env_var: &str) -> sqlx::PgPool {
    let database_url =
        std::env::var(env_var).unwrap_or_else(|_| panic!("{env_var} environment variable is not set"));
    sqlx::PgPool::connect(&database_url)
        .await
        .unwrap_or_else(|err| panic!("failed to connect to PostgreSQL: {err}"))
}"#;

const ROW_TO_JSON_HELPER: &str = r#"fn __avngr_row_to_json(row: &sqlx::postgres::PgRow) -> serde_json::Value {
    use sqlx::{Column, Row, TypeInfo, ValueRef};

    let mut object = serde_json::Map::new();
    for (index, column) in row.columns().iter().enumerate() {
        let name = column.name().to_string();
        let raw = match row.try_get_raw(index) {
            Ok(raw) => raw,
            Err(_) => {
                object.insert(name, serde_json::Value::Null);
                continue;
            }
        };
        if raw.is_null() {
            object.insert(name, serde_json::Value::Null);
            continue;
        }
        let type_name = raw.type_info().name().to_string();
        let value = match type_name.as_str() {
            "BOOL" => row
                .try_get::<bool, _>(index)
                .map(serde_json::Value::Bool)
                .unwrap_or(serde_json::Value::Null),
            "INT2" => row
                .try_get::<i16, _>(index)
                .map(|v| serde_json::json!(v))
                .unwrap_or(serde_json::Value::Null),
            "INT4" => row
                .try_get::<i32, _>(index)
                .map(|v| serde_json::json!(v))
                .unwrap_or(serde_json::Value::Null),
            "INT8" => row
                .try_get::<i64, _>(index)
                .map(|v| serde_json::json!(v))
                .unwrap_or(serde_json::Value::Null),
            "FLOAT4" => row
                .try_get::<f32, _>(index)
                .map(|v| serde_json::json!(v))
                .unwrap_or(serde_json::Value::Null),
            "FLOAT8" => row
                .try_get::<f64, _>(index)
                .map(|v| serde_json::json!(v))
                .unwrap_or(serde_json::Value::Null),
            "TEXT" | "VARCHAR" | "BPCHAR" | "NAME" | "UNKNOWN" => row
                .try_get::<String, _>(index)
                .map(serde_json::Value::String)
                .unwrap_or(serde_json::Value::Null),
            "JSON" | "JSONB" => row
                .try_get::<serde_json::Value, _>(index)
                .unwrap_or(serde_json::Value::Null),
            _ => row
                .try_get::<i64, _>(index)
                .map(|v| serde_json::json!(v))
                .or_else(|_| row.try_get::<i32, _>(index).map(|v| serde_json::json!(v)))
                .or_else(|_| row.try_get::<f64, _>(index).map(|v| serde_json::json!(v)))
                .or_else(|_| row.try_get::<String, _>(index).map(serde_json::Value::String))
                .or_else(|_| row.try_get::<bool, _>(index).map(serde_json::Value::Bool))
                .unwrap_or(serde_json::Value::Null),
        };
        object.insert(name, value);
    }
    serde_json::Value::Object(object)
}"#;

const STRING_BORROW_METHODS: &[&str] = &[
    "starts_with",
    "ends_with",
    "contains",
    "find",
    "rfind",
    "split",
    "splitn",
    "rsplit",
    "rsplitn",
    "split_terminator",
    "rsplit_terminator",
    "matches",
    "match_indices",
    "trim_matches",
    "trim_start_matches",
    "trim_end_matches",
    "strip_prefix",
    "strip_suffix",
    "push_str",
    "insert_str",
    "replace",
    "replacen",
];

struct Codegen<'a> {
    program: &'a Program,
    analysis: &'a Analysis,
    out: String,
    source_map: SourceMap,
    indent: usize,
    scopes: Vec<HashMap<String, Option<Type>>>,
    current_hero: Option<String>,
    current_return: Type,
    first_item: bool,
    portal_fn_names: Vec<String>,
    route_entries: Vec<(String, HttpMethod, String)>,
}

impl<'a> Codegen<'a> {
    fn with_analysis(program: &'a Program, analysis: &'a Analysis) -> Codegen<'a> {
        let mut used_names: HashSet<String> = HashSet::new();
        let mut portal_fn_names = Vec::new();
        let mut route_entries = Vec::new();
        for portal in &program.portals {
            let base = format!(
                "__avngr_portal_{}_{}",
                portal.method.as_str().to_ascii_lowercase(),
                sanitize_path_for_fn(&portal.path)
            );
            let mut name = base.clone();
            let mut counter = 2;
            while !used_names.insert(name.clone()) {
                name = format!("{base}_{counter}");
                counter += 1;
            }
            portal_fn_names.push(name.clone());
            route_entries.push((axum_route_path(&portal.path), portal.method, name));
        }
        Codegen {
            program,
            analysis,
            out: String::new(),
            source_map: SourceMap::new(),
            indent: 0,
            scopes: Vec::new(),
            current_hero: None,
            current_return: Type::Unit,
            first_item: true,
            portal_fn_names,
            route_entries,
        }
    }

    /// Record that the next generated line corresponds to `span` in AVNGR.
    fn mark_source(&mut self, span: &Span) {
        let next_line = self.out.bytes().filter(|b| *b == b'\n').count() + 1;
        self.source_map.record(next_line, span);
    }

    // ------------------------------------------------------------------
    // Emission helpers
    // ------------------------------------------------------------------

    fn line_at(&mut self, indent: usize, text: &str) {
        if !text.is_empty() {
            for _ in 0..indent {
                self.out.push_str("    ");
            }
            self.out.push_str(text);
        }
        self.out.push('\n');
    }

    fn line(&mut self, text: &str) {
        let indent = self.indent;
        self.line_at(indent, text);
    }

    fn begin_item(&mut self) {
        if !self.first_item {
            self.out.push('\n');
        }
        self.first_item = false;
    }

    fn push_raw_item(&mut self, code: &str) {
        self.begin_item();
        self.out.push_str(code);
        self.out.push('\n');
    }

    fn type_str(&self, ty: &Type) -> String {
        match ty {
            Type::Int => "i64".to_string(),
            Type::Float => "f64".to_string(),
            Type::Bool => "bool".to_string(),
            Type::String => "String".to_string(),
            Type::Json => "serde_json::Value".to_string(),
            Type::List(inner) => format!("Vec<{}>", self.type_str(inner)),
            Type::Map(key, value) => format!("HashMap<{}, {}>", self.type_str(key), self.type_str(value)),
            Type::Named(name) => rust_type_name(name),
            Type::Unit => "()".to_string(),
            Type::Pool => "sqlx::PgPool".to_string(),
            Type::Response => "AvngrResponse".to_string(),
        }
    }

    fn return_type_str(&self, ty: &Type, hero: Option<&str>) -> String {
        if let (Type::Named(name), Some(hero_name)) = (ty, hero) {
            if name == hero_name {
                return "Self".to_string();
            }
        }
        self.type_str(ty)
    }

    fn lookup(&self, name: &str) -> Option<Option<Type>> {
        for scope in self.scopes.iter().rev() {
            if let Some(value) = scope.get(name) {
                return Some(value.clone());
            }
        }
        None
    }

    fn insert_var(&mut self, name: &str, ty: Option<Type>) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), ty);
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn reset_fn(&mut self, hero: Option<String>, ret: Type, params: &[Param]) {
        self.scopes = vec![HashMap::new()];
        self.current_hero = hero;
        self.current_return = ret;
        for param in params {
            if !param.is_self {
                self.insert_var(&param.name, Some(param.ty.clone()));
            }
        }
    }

    fn hero(&self, name: &str) -> Option<&'a Hero> {
        let program = self.program;
        program.heroes.iter().find(|h| h.name == name)
    }

    fn mission(&self, name: &str) -> Option<&'a Mission> {
        let program = self.program;
        program.missions.iter().find(|m| m.name == name)
    }

    // ------------------------------------------------------------------
    // Program emission
    // ------------------------------------------------------------------

    fn emit(mut self) -> Result<(String, SourceMap)> {
        self.out.push_str(HEADER);
        self.emit_imports();
        self.out.push('\n');

        self.emit_helpers();
        self.emit_state_struct();

        let program = self.program;
        for hero in &program.heroes {
            self.gen_hero(hero)?;
        }
        for mission in &program.missions {
            if mission.name != "main" {
                self.gen_mission(mission)?;
            }
        }
        for (index, portal) in program.portals.iter().enumerate() {
            self.gen_portal(portal, index)?;
        }
        let main = program
            .missions
            .iter()
            .find(|m| m.name == "main")
            .expect("main validated");
        self.gen_main(main)?;

        Ok((self.out, self.source_map))
    }

    fn emit_imports(&mut self) {
        let usage = &self.analysis.usage;
        let portals = &self.program.portals;
        let alias_needed =
            !portals.is_empty() || usage.http_json || usage.http_status || usage.http_error;
        let needs_path = portals
            .iter()
            .any(|p| parse_path_params(&p.path, &p.span).map(|v| !v.is_empty()).unwrap_or(false));
        let needs_query = portals
            .iter()
            .any(|p| p.query_map || !p.query_params.is_empty());
        let needs_state = !self.analysis.state_fields.is_empty();

        let mut axum_parts: Vec<String> = Vec::new();
        let mut extract = Vec::new();
        if needs_path {
            extract.push("Path");
        }
        if needs_query {
            extract.push("Query");
        }
        if needs_state {
            extract.push("State");
        }
        if !extract.is_empty() {
            axum_parts.push(format!("extract::{{{}}}", extract.join(", ")));
        }
        if alias_needed {
            axum_parts.push("http::StatusCode".to_string());
        }
        if usage.http_listen && !portals.is_empty() {
            let mut routing: Vec<&str> = Vec::new();
            for (name, method) in [
                ("delete", HttpMethod::Delete),
                ("get", HttpMethod::Get),
                ("post", HttpMethod::Post),
                ("put", HttpMethod::Put),
            ] {
                if portals.iter().any(|p| p.method == method) {
                    routing.push(name);
                }
            }
            axum_parts.push(format!("routing::{{{}}}", routing.join(", ")));
        }
        if alias_needed {
            axum_parts.push("Json".to_string());
        }
        if usage.http_listen {
            axum_parts.push("Router".to_string());
        }

        if !axum_parts.is_empty() {
            self.out.push_str("use axum::{\n");
            for part in &axum_parts {
                self.out.push_str("    ");
                self.out.push_str(part);
                self.out.push_str(",\n");
            }
            self.out.push_str("};\n");
        }
        if self.analysis.has_heroes {
            self.out.push_str("use serde::{Deserialize, Serialize};\n");
        }
        if self.analysis.uses_map {
            self.out.push_str("use std::collections::HashMap;\n");
        }
    }

    fn emit_helpers(&mut self) {
        let usage = self.analysis.usage.clone();
        let portals = &self.program.portals;
        let alias_needed =
            !portals.is_empty() || usage.http_json || usage.http_status || usage.http_error;
        if alias_needed {
            self.push_raw_item("type AvngrResponse = (StatusCode, Json<serde_json::Value>);");
        }
        if usage.http_json {
            self.push_raw_item(HTTP_JSON_HELPER);
        }
        if usage.http_status {
            self.push_raw_item(HTTP_STATUS_HELPER);
        }
        if usage.http_error {
            self.push_raw_item(HTTP_ERROR_HELPER);
        }
        if usage.sql_connect {
            self.push_raw_item(SQL_CONNECT_HELPER);
        }
        if usage.cerebro_query_one || usage.cerebro_query_all {
            self.push_raw_item(ROW_TO_JSON_HELPER);
        }
    }

    fn emit_state_struct(&mut self) {
        if self.analysis.state_fields.is_empty() {
            return;
        }
        self.begin_item();
        self.line_at(0, "#[derive(Clone)]");
        self.line_at(0, "struct AppState {");
        let fields: Vec<String> = self
            .analysis
            .state_fields
            .iter()
            .map(|f| format!("{}: sqlx::PgPool,", rust_ident(f)))
            .collect();
        for field in fields {
            self.line_at(1, &field);
        }
        self.line_at(0, "}");
    }

    // ------------------------------------------------------------------
    // Heroes & methods
    // ------------------------------------------------------------------

    fn gen_hero(&mut self, hero: &Hero) -> Result<()> {
        self.begin_item();
        self.mark_source(&hero.span);
        if self.analysis.typed_query_heroes.contains(&hero.name) {
            self.line_at(0, "#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]");
        } else {
            self.line_at(0, "#[derive(Debug, Clone, Serialize, Deserialize)]");
        }
        self.line_at(0, &format!("struct {} {{", rust_type_name(&hero.name)));
        for field in &hero.fields {
            self.line_at(
                1,
                &format!(
                    "{}: {},",
                    rust_ident(&field.name),
                    self.type_str(&field.ty)
                ),
            );
        }
        self.line_at(0, "}");

        if !hero.methods.is_empty() {
            self.line_at(0, "");
            self.line_at(0, &format!("impl {} {{", rust_type_name(&hero.name)));
            for (index, method) in hero.methods.iter().enumerate() {
                if index > 0 {
                    self.line_at(0, "");
                }
                self.gen_method(hero, method)?;
            }
            self.line_at(0, "}");
        }
        Ok(())
    }

    fn gen_method(&mut self, hero: &Hero, method: &Mission) -> Result<()> {
        self.reset_fn(
            Some(hero.name.clone()),
            method.ret.clone(),
            &method.params,
        );
        let is_async = self.analysis.async_method_names.contains(&method.name);
        let mutated = mutated_variables(&method.body);

        let mut params: Vec<String> = Vec::new();
        for param in &method.params {
            if param.is_self {
                let mutates_self = self
                    .analysis
                    .mut_methods
                    .contains(&(hero.name.clone(), method.name.clone()));
                params.push(if mutates_self {
                    "&mut self".to_string()
                } else {
                    "&self".to_string()
                });
            } else {
                let mutable = if mutated.contains(&param.name) {
                    "mut "
                } else {
                    ""
                };
                params.push(format!(
                    "{}{}: {}",
                    mutable,
                    rust_ident(&param.name),
                    self.type_str(&param.ty)
                ));
            }
        }
        let signature = format!(
            "{}fn {}({}){} {{",
            if is_async { "async " } else { "" },
            rust_ident(&method.name),
            params.join(", "),
            if method.ret.is_unit() {
                String::new()
            } else {
                format!(" -> {}", self.return_type_str(&method.ret, Some(&hero.name)))
            }
        );
        self.indent = 1;
        self.mark_source(&method.span);
        self.line(&signature);
        self.indent = 2;
        self.gen_block_body(&method.body)?;
        self.indent = 1;
        self.line("}");
        self.scopes.clear();
        Ok(())
    }

    fn gen_mission(&mut self, mission: &Mission) -> Result<()> {
        self.begin_item();
        self.reset_fn(None, mission.ret.clone(), &mission.params);
        let is_async = self.analysis.async_fns.contains(&mission.name);
        let mutated = mutated_variables(&mission.body);
        let mut params: Vec<String> = Vec::new();
        for param in &mission.params {
            if param.is_self {
                continue;
            }
            let mutable = if mutated.contains(&param.name) {
                "mut "
            } else {
                ""
            };
            params.push(format!(
                "{}{}: {}",
                mutable,
                rust_ident(&param.name),
                self.type_str(&param.ty)
            ));
        }
        let signature = format!(
            "{}fn {}({}){} {{",
            if is_async { "async " } else { "" },
            rust_fn_name(&mission.name),
            params.join(", "),
            if mission.ret.is_unit() {
                String::new()
            } else {
                format!(" -> {}", self.type_str(&mission.ret))
            }
        );
        self.indent = 0;
        self.mark_source(&mission.span);
        self.line(&signature);
        self.indent = 1;
        self.gen_block_body(&mission.body)?;
        self.indent = 0;
        self.line("}");
        self.scopes.clear();
        Ok(())
    }

    fn gen_main(&mut self, main: &Mission) -> Result<()> {
        self.begin_item();
        self.mark_source(&main.span);
        self.reset_fn(None, Type::Unit, &[]);
        let is_async = self.analysis.async_fns.contains(&main.name);
        if is_async {
            self.line_at(0, "#[tokio::main]");
            self.line_at(0, "async fn main() {");
        } else {
            self.line_at(0, "fn main() {");
        }
        self.indent = 1;
        if self.analysis.has_sql_import {
            self.line("dotenvy::dotenv().ok();");
        }
        self.gen_block_body(&main.body)?;
        self.indent = 0;
        self.line_at(0, "}");
        self.scopes.clear();
        Ok(())
    }

    // ------------------------------------------------------------------
    // Portals
    // ------------------------------------------------------------------

    fn gen_portal(&mut self, portal: &Portal, index: usize) -> Result<()> {
        let query_struct_name = if !portal.query_params.is_empty() {
            let name = portal_query_struct_name(&self.portal_fn_names[index]);
            self.begin_item();
            self.line_at(0, "#[derive(Debug, serde::Deserialize)]");
            self.line_at(0, &format!("struct {name} {{"));
            for param in &portal.query_params {
                let field = format!(
                    "{}: {},",
                    rust_ident(&param.name),
                    self.type_str(&param.ty)
                );
                self.line_at(1, &field);
            }
            self.line_at(0, "}");
            Some(name)
        } else {
            None
        };

        self.begin_item();
        self.scopes = vec![HashMap::new()];
        self.current_hero = None;
        self.current_return = Type::Response;

        let path_params = parse_path_params(&portal.path, &portal.span)?;
        let state_pools = self
            .analysis
            .portal_used_pools
            .get(index)
            .cloned()
            .unwrap_or_default();
        let mutated = mutated_variables(&portal.body);

        for pool in &state_pools {
            if portal.params.iter().any(|p| p.name == *pool)
                || portal.query_params.iter().any(|p| p.name == *pool)
                || (portal.query_map && pool == "query")
            {
                return Err(CompileError::new(
                    portal.span.clone(),
                    format!(
                        "portal parameter `{pool}` conflicts with the database pool named `{pool}` used by cerebro in this portal; rename one of them"
                    ),
                ));
            }
        }

        let mut sig_params: Vec<String> = Vec::new();
        if !state_pools.is_empty() {
            sig_params.push("State(__state): State<AppState>".to_string());
        }
        if !path_params.is_empty() {
            let ordered: Vec<&Param> = path_params
                .iter()
                .map(|name| {
                    portal
                        .params
                        .iter()
                        .find(|p| &p.name == name)
                        .expect("path params validated")
                })
                .collect();
            if ordered.len() == 1 {
                let param = ordered[0];
                let mutable = if mutated.contains(&param.name) { "mut " } else { "" };
                sig_params.push(format!(
                    "Path({}{}): Path<{}>",
                    mutable,
                    rust_ident(&param.name),
                    self.type_str(&param.ty)
                ));
            } else {
                let pattern = ordered
                    .iter()
                    .map(|param| {
                        format!(
                            "{}{}",
                            if mutated.contains(&param.name) { "mut " } else { "" },
                            rust_ident(&param.name)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let types = ordered
                    .iter()
                    .map(|param| self.type_str(&param.ty))
                    .collect::<Vec<_>>()
                    .join(", ");
                sig_params.push(format!("Path(({})): Path<({})>", pattern, types));
            }
        }
        if portal.query_map {
            let mutable = if mutated.contains("query") { "mut " } else { "" };
            sig_params.push(format!(
                "Query({}query): Query<HashMap<String, String>>",
                mutable
            ));
        } else if let Some(query_struct) = &query_struct_name {
            sig_params.push(format!("Query(__avngr_query): Query<{query_struct}>"));
        }
        if let Some(body_param) = portal
            .params
            .iter()
            .find(|p| !path_params.contains(&p.name))
        {
            let mutable = if mutated.contains(&body_param.name) {
                "mut "
            } else {
                ""
            };
            sig_params.push(format!(
                "Json({}{}): Json<{}>",
                mutable,
                rust_ident(&body_param.name),
                self.type_str(&body_param.ty)
            ));
        }

        for param in &portal.params {
            self.insert_var(&param.name, Some(param.ty.clone()));
        }
        for param in &portal.query_params {
            self.insert_var(&param.name, Some(param.ty.clone()));
        }
        if portal.query_map {
            self.insert_var(
                "query",
                Some(Type::Map(
                    Box::new(Type::String),
                    Box::new(Type::String),
                )),
            );
        }
        for pool in &state_pools {
            self.insert_var(pool, Some(Type::Pool));
        }

        let fn_name = self.portal_fn_names[index].clone();
        let single_line = format!("async fn {}({}) -> AvngrResponse {{", fn_name, sig_params.join(", "));
        if sig_params.is_empty() || single_line.len() <= 92 {
            self.line_at(0, &single_line);
        } else {
            self.line_at(0, &format!("async fn {fn_name}("));
            for param in &sig_params {
                self.line_at(1, &format!("{param},"));
            }
            self.line_at(0, ") -> AvngrResponse {");
        }
        self.indent = 1;
        for pool in &state_pools {
            self.line(&format!(
                "let {} = __state.{}.clone();",
                rust_ident(pool),
                rust_ident(pool)
            ));
        }
        if query_struct_name.is_some() && !portal.query_params.is_empty() {
            for param in &portal.query_params {
                let mutable = if mutated.contains(&param.name) { "mut " } else { "" };
                self.line(&format!(
                    "let {}{} = __avngr_query.{};",
                    mutable,
                    rust_ident(&param.name),
                    rust_ident(&param.name)
                ));
            }
        }
        self.gen_block_body(&portal.body)?;
        self.indent = 0;
        self.line_at(0, "}");
        self.scopes.clear();
        Ok(())
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    /// Generate the statements of a block with a fresh nested scope.
    fn gen_block_body(&mut self, block: &Block) -> Result<()> {
        self.push_scope();
        for stmt in &block.stmts {
            self.gen_stmt(stmt)?;
        }
        self.pop_scope();
        Ok(())
    }

    fn gen_stmt(&mut self, stmt: &Stmt) -> Result<()> {
        self.mark_source(stmt.span());
        match stmt {
            Stmt::Let {
                mutable,
                name,
                ty,
                value,
                ..
            } => {
                let code = self.gen_expr(value, ty.as_ref())?;
                let annotation = match ty {
                    Some(ty) => format!(": {}", self.type_str(ty)),
                    None => String::new(),
                };
                self.line(&format!(
                    "let {}{}{} = {};",
                    if *mutable { "mut " } else { "" },
                    rust_ident(name),
                    annotation,
                    code
                ));
                let inferred = ty.clone().or_else(|| self.infer_type(value));
                self.insert_var(name, inferred);
                Ok(())
            }
            Stmt::Print { format, args, .. } => {
                let rendered = if let Some(format) = format {
                    if args.is_empty() {
                        // A lone string literal in `jarvis` is an ordinary string
                        // expression, so `{ident}` interpolation applies. Format
                        // strings with extra arguments keep Rust `println!` syntax.
                        match parse_interpolation(format) {
                            Some((template, idents)) => format!(
                                "\"{{}}\", {}",
                                render_interpolation(&template, &idents)
                            ),
                            None => escape_rust_string(format),
                        }
                    } else {
                        let mut rendered_args = Vec::new();
                        for arg in args {
                            rendered_args.push(self.gen_expr(arg, None)?);
                        }
                        format!("{}, {}", escape_rust_string(format), rendered_args.join(", "))
                    }
                } else {
                    let arg = args
                        .first()
                        .ok_or_else(|| CompileError::new(stmt.span().clone(), "jarvis requires an argument"))?;
                    format!("\"{{}}\", {}", self.gen_expr(arg, None)?)
                };
                self.line(&format!("println!({});", rendered));
                Ok(())
            }
            Stmt::Return { value, .. } => {
                match value {
                    Some(value) => {
                        let expected = if self.current_return.is_unit() {
                            None
                        } else {
                            Some(self.current_return.clone())
                        };
                        let code = self.gen_expr(value, expected.as_ref())?;
                        self.line(&format!("return {};", code));
                    }
                    None => self.line("return;"),
                }
                Ok(())
            }
            Stmt::If {
                cond,
                then_block,
                else_branch,
                ..
            } => self.gen_if(cond, then_block, else_branch.as_ref()),
            Stmt::For {
                var,
                value_var,
                iter,
                body,
                ..
            } => {
                let iter_type = self.infer_type(iter);
                let code = self.gen_expr(iter, None)?;
                let mutated = mutated_variables(body);
                let var_pattern = if mutated.contains(var) {
                    format!("mut {}", rust_ident(var))
                } else {
                    rust_ident(var)
                };
                if let Some(value_var) = value_var {
                    let value_pattern = if mutated.contains(value_var) {
                        format!("mut {}", rust_ident(value_var))
                    } else {
                        rust_ident(value_var)
                    };
                    self.line(&format!(
                        "for ({}, {}) in {} {{",
                        var_pattern, value_pattern, code
                    ));
                } else {
                    self.line(&format!("for {} in {} {{", var_pattern, code));
                }
                self.indent += 1;
                self.push_scope();
                let (var_type, value_type) = match iter_type {
                    Some(Type::List(inner)) => (Some(*inner), None),
                    Some(Type::Map(key, value)) => (Some(*key), Some(*value)),
                    _ => (None, None),
                };
                self.insert_var(var, var_type);
                if let Some(value_var) = value_var {
                    self.insert_var(value_var, value_type);
                }
                for inner in &body.stmts {
                    self.gen_stmt(inner)?;
                }
                self.pop_scope();
                self.indent -= 1;
                self.line("}");
                Ok(())
            }
            Stmt::While { cond, body, .. } => {
                let code = self.gen_expr(cond, None)?;
                self.line(&format!("while {} {{", code));
                self.indent += 1;
                self.gen_block_body(body)?;
                self.indent -= 1;
                self.line("}");
                Ok(())
            }
            Stmt::Break { .. } => {
                self.line("break;");
                Ok(())
            }
            Stmt::Continue { .. } => {
                self.line("continue;");
                Ok(())
            }
            Stmt::Shield {
                expr,
                ok_name,
                ok_body,
                err_name,
                err_body,
                ..
            } => {
                let (code, ok_type) = match &expr.kind {
                    ExprKind::Cerebro {
                        pool,
                        op,
                        type_arg,
                        query,
                        params,
                    } => (
                        self.gen_cerebro(pool, *op, type_arg.as_ref(), query, params, &expr.span)?,
                        cerebro_value_type(*op, type_arg.as_ref()),
                    ),
                    _ => {
                        return Err(CompileError::new(
                            expr.span.clone(),
                            "shield expects a cerebro query, e.g. `shield cerebro db.query_one(...) as row { ... } breach err { ... }`",
                        ));
                    }
                };
                self.line(&format!("match {} {{", code));
                let base = self.indent;
                self.indent = base + 1;
                self.line(&format!("Ok({}) => {{", rust_ident(ok_name)));
                self.indent = base + 2;
                self.push_scope();
                if ok_name != "_" {
                    self.insert_var(ok_name, Some(ok_type));
                }
                for inner in &ok_body.stmts {
                    self.gen_stmt(inner)?;
                }
                self.pop_scope();
                self.indent = base + 1;
                self.line("}");
                self.line(&format!("Err({}) => {{", rust_ident(err_name)));
                self.indent = base + 2;
                self.push_scope();
                if err_name != "_" {
                    self.insert_var(err_name, None);
                }
                for inner in &err_body.stmts {
                    self.gen_stmt(inner)?;
                }
                self.pop_scope();
                self.indent = base + 1;
                self.line("}");
                self.indent = base;
                self.line("}");
                Ok(())
            }
            Stmt::Expr { expr, .. } => {
                if self.is_http_listen(expr) {
                    return self.gen_listen(expr);
                }
                if self.is_http_cors(expr) {
                    // CORS is emitted as a Router layer inside `gen_listen`.
                    return Ok(());
                }
                let code = self.gen_expr(expr, None)?;
                self.line(&format!("{};", code));
                Ok(())
            }
        }
    }

    fn gen_if(
        &mut self,
        cond: &Expr,
        then_block: &Block,
        else_branch: Option<&ElseBranch>,
    ) -> Result<()> {
        let cond_code = self.gen_expr(cond, None)?;
        self.line(&format!("if {} {{", cond_code));
        self.indent += 1;
        self.gen_block_body(then_block)?;
        self.indent -= 1;
        self.gen_else_tail(else_branch)
    }

    fn gen_else_tail(&mut self, else_branch: Option<&ElseBranch>) -> Result<()> {
        match else_branch {
            None => {
                self.line("}");
                Ok(())
            }
            Some(ElseBranch::Block(block)) => {
                self.line("} else {");
                self.indent += 1;
                self.gen_block_body(block)?;
                self.indent -= 1;
                self.line("}");
                Ok(())
            }
            Some(ElseBranch::If(inner)) => {
                if let Stmt::If {
                    cond,
                    then_block,
                    else_branch: inner_else,
                    ..
                } = inner.as_ref()
                {
                    let cond_code = self.gen_expr(cond, None)?;
                    self.line(&format!("}} else if {} {{", cond_code));
                    self.indent += 1;
                    self.gen_block_body(then_block)?;
                    self.indent -= 1;
                    self.gen_else_tail(inner_else.as_ref())
                } else {
                    self.line("}");
                    Ok(())
                }
            }
        }
    }

    fn is_http_listen(&self, expr: &Expr) -> bool {
        matches!(
            &expr.kind,
            ExprKind::MethodCall { receiver, method, .. }
                if method == "listen" && matches!(&receiver.kind, ExprKind::Ident(n) if n == "http")
        )
    }

    fn is_http_cors(&self, expr: &Expr) -> bool {
        matches!(
            &expr.kind,
            ExprKind::MethodCall { receiver, method, .. }
                if method == "cors" && matches!(&receiver.kind, ExprKind::Ident(n) if n == "http")
        )
    }

    fn gen_listen(&mut self, expr: &Expr) -> Result<()> {
        let ExprKind::MethodCall { args, .. } = &expr.kind else {
            unreachable!()
        };
        let port = args
            .first()
            .ok_or_else(|| CompileError::new(expr.span.clone(), "http.listen requires a port"))?;
        let state_fields = self.analysis.state_fields.clone();
        for field in &state_fields {
            if self.lookup(field) != Some(Some(Type::Pool)) {
                return Err(CompileError::new(
                    expr.span.clone(),
                    format!(
                        "cannot start the HTTP server: portal handlers use database pool `{field}`, but no pool named `{field}` is in scope here; initialize it with `stark {field} = sql.connect(\"...\")` before calling http.listen"
                    ),
                ));
            }
        }
        let port_code = self.gen_expr(port, None)?;

        // Build the Router chain.
        let mut chain: Vec<String> = Vec::new();
        if self.route_entries.is_empty() {
            if state_fields.is_empty() {
                chain.push("Router::new()".to_string());
            } else {
                chain.push("Router::new()".to_string());
            }
        } else {
            chain.push("Router::new()".to_string());
            for (path, method, fn_name) in &self.route_entries {
                chain.push(format!(
                    ".route({}, {}({}))",
                    escape_rust_string(path),
                    method.axum_fn(),
                    fn_name
                ));
            }
        }
        if !state_fields.is_empty() {
            let fields = state_fields
                .iter()
                .map(|field| format!("{}: {}.clone()", rust_ident(field), rust_ident(field)))
                .collect::<Vec<_>>()
                .join(", ");
            chain.push(format!(".with_state(AppState {{ {fields} }})"));
        }
        if self.analysis.usage.http_cors {
            chain.push(".layer(tower_http::cors::CorsLayer::permissive())".to_string());
        }

        if chain.len() == 1 {
            self.line(&format!("let __app = {};", chain[0]));
        } else {
            for (index, part) in chain.iter().enumerate() {
                let suffix = if index + 1 == chain.len() { ";" } else { "" };
                if index == 0 {
                    self.line(&format!("let __app = {part}{suffix}"));
                } else {
                    let indent = self.indent + 1;
                    self.line_at(indent, &format!("{part}{suffix}"));
                }
            }
        }
        self.line(&format!(
            "let __addr = std::net::SocketAddr::from(([0, 0, 0, 0], ({port_code}) as u16));"
        ));
        let indent = self.indent;
        self.line("let __listener = tokio::net::TcpListener::bind(__addr)");
        self.line_at(indent + 1, ".await");
        self.line_at(indent + 1, ".expect(\"failed to bind HTTP server\");");
        self.line("axum::serve(__listener, __app)");
        self.line_at(indent + 1, ".await");
        self.line_at(indent + 1, ".expect(\"HTTP server failed\");");
        Ok(())
    }

    // ------------------------------------------------------------------
    // Type inference
    // ------------------------------------------------------------------

    fn infer_type(&self, expr: &Expr) -> Option<Type> {
        match &expr.kind {
            ExprKind::Int(_) => Some(Type::Int),
            ExprKind::Float(_) => Some(Type::Float),
            ExprKind::Bool(_) => Some(Type::Bool),
            ExprKind::Str(_) => Some(Type::String),
            ExprKind::Null => Some(Type::Json),
            ExprKind::Ident(name) => {
                if name == "self" {
                    return self.current_hero.clone().map(Type::Named);
                }
                self.lookup(name).flatten()
            }
            ExprKind::ListLit(items) => {
                if items.is_empty() {
                    return None;
                }
                let first = self.infer_type(&items[0])?;
                for item in items.iter().skip(1) {
                    match self.infer_type(item) {
                        Some(ty) if ty == first => {}
                        None => {}
                        _ => return None,
                    }
                }
                Some(Type::List(Box::new(first)))
            }
            ExprKind::StructLit { name, .. } => Some(Type::Named(name.clone())),
            ExprKind::Unary { op, expr } => match op {
                UnaryOp::Not => Some(Type::Bool),
                UnaryOp::Neg => self.infer_type(expr),
            },
            ExprKind::Binary { op, left, right } => {
                if matches!(op, BinaryOp::And | BinaryOp::Or) || op.is_comparison() {
                    return Some(Type::Bool);
                }
                let lt = self.infer_type(left);
                let rt = self.infer_type(right);
                if *op == BinaryOp::Add
                    && (matches!(lt, Some(Type::String))
                        || matches!(rt, Some(Type::String))
                        || matches!(left.kind, ExprKind::Str(_))
                        || matches!(right.kind, ExprKind::Str(_)))
                {
                    return Some(Type::String);
                }
                match (lt, rt) {
                    (Some(Type::Float), _) | (_, Some(Type::Float)) => Some(Type::Float),
                    (Some(Type::Int), Some(Type::Int)) => Some(Type::Int),
                    _ => None,
                }
            }
            ExprKind::Assign { .. } => Some(Type::Unit),
            ExprKind::Call { callee, .. } => self.mission(callee).map(|m| m.ret.clone()),
            ExprKind::MethodCall {
                receiver, method, ..
            } => self.infer_method_type(receiver, method),
            ExprKind::Field { receiver, field } => {
                let receiver_type = self.infer_type(receiver)?;
                match receiver_type {
                    Type::Named(hero_name) => self
                        .hero(&hero_name)?
                        .fields
                        .iter()
                        .find(|f| f.name == *field)
                        .map(|f| f.ty.clone()),
                    _ => None,
                }
            }
            ExprKind::Index { receiver, .. } => match self.infer_type(receiver)? {
                Type::List(inner) => Some(*inner),
                Type::Json => Some(Type::Json),
                Type::Map(_, value) => Some(*value),
                _ => None,
            },
            ExprKind::Cerebro { op, type_arg, .. } => {
                Some(cerebro_value_type(*op, type_arg.as_ref()))
            }
        }
    }

    fn infer_method_type(&self, receiver: &Expr, method: &str) -> Option<Type> {
        if let ExprKind::Ident(name) = &receiver.kind {
            match name.as_str() {
                "http" => {
                    return match method {
                        "json" | "status" | "error" => Some(Type::Response),
                        "listen" | "cors" => Some(Type::Unit),
                        _ => None,
                    };
                }
                "sql" => {
                    return if method == "connect" {
                        Some(Type::Pool)
                    } else {
                        None
                    };
                }
                "map" | "list" if method == "new" => return None,
                _ => {}
            }
            if let Some(hero) = self.hero(name) {
                if let Some(method_def) = hero.methods.iter().find(|m| m.name == method) {
                    return Some(method_def.ret.clone());
                }
            }
        }
        let receiver_type = self.infer_type(receiver)?;
        match receiver_type {
            Type::String => match method {
                "len" => Some(Type::Int),
                "is_empty" | "starts_with" | "ends_with" | "contains" => Some(Type::Bool),
                "trim" | "trim_start" | "trim_end" | "as_str" | "to_string" | "to_lowercase"
                | "to_uppercase" | "replace" | "clone" => Some(Type::String),
                _ => None,
            },
            Type::List(inner) => match method {
                "len" => Some(Type::Int),
                "is_empty" | "contains" => Some(Type::Bool),
                "join" => Some(Type::String),
                "remove" => Some(*inner),
                "clone" => Some(Type::List(inner)),
                _ => None,
            },
            Type::Map(key, value) => match method {
                "len" => Some(Type::Int),
                "is_empty" | "contains_key" => Some(Type::Bool),
                "clone" => Some(Type::Map(key, value)),
                _ => None,
            },
            Type::Json => match method {
                "as_str" | "to_string" => Some(Type::String),
                "as_i64" => Some(Type::Int),
                "as_f64" => Some(Type::Float),
                "as_bool" | "is_null" | "is_object" | "is_array" | "is_string" | "is_number"
                | "is_boolean" => Some(Type::Bool),
                "get" | "clone" => Some(Type::Json),
                _ => None,
            },
            Type::Named(hero_name) => self
                .hero(&hero_name)?
                .methods
                .iter()
                .find(|m| m.name == method)
                .map(|m| m.ret.clone()),
            _ => None,
        }
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    fn gen_expr(&mut self, expr: &Expr, expected: Option<&Type>) -> Result<String> {
        let inferred = self.infer_type(expr);
        let wants_float = matches!(expected, Some(Type::Float)) && matches!(inferred, Some(Type::Int));
        if wants_float {
            // Rust does not coerce integer literals in `f64` arithmetic
            // (`1.5 + 2` fails), so emit an explicit float literal instead.
            if let ExprKind::Int(value) = &expr.kind {
                return Ok(format!("{value}.0"));
            }
        }
        let code = self.gen_expr_inner(expr, expected)?;
        if wants_float
            && !matches!(expr.kind, ExprKind::Int(_))
            && !matches!(&expr.kind, ExprKind::Binary { op, .. } if op.is_arithmetic())
        {
            return Ok(format!("({}) as f64", code));
        }
        // A `json`-typed slot accepts any serializable value (strings, numbers,
        // heroes, lists, maps, ...). Convert those to serde_json::Value.
        if matches!(expected, Some(Type::Json))
            && matches!(&inferred, Some(ty) if *ty != Type::Json)
        {
            return Ok(format!(
                "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
                code
            ));
        }
        Ok(code)
    }

    /// Generate an expression that denotes a place (a local, field access, or
    /// index) without cloning or moving out of it. Used for assignment targets
    /// and method receivers so mutating calls such as `self.items.push(x)` or
    /// `scores[0] += 1` operate on the original storage.
    fn gen_place(&mut self, expr: &Expr) -> Result<String> {
        match &expr.kind {
            ExprKind::Ident(name) => Ok(rust_ident(name)),
            ExprKind::Field { receiver, field } => {
                let receiver_code = self.gen_place_receiver(receiver)?;
                Ok(format!("{}.{}", receiver_code, rust_ident(field)))
            }
            ExprKind::Index { receiver, index } => {
                if let Some(Type::Map(key_type, _)) = self.infer_type(receiver) {
                    let receiver_code = self.gen_place_receiver(receiver)?;
                    let index_code = self.gen_map_key(index, &key_type)?;
                    return Ok(format!("{}[{}]", receiver_code, index_code));
                }
                let receiver_code = self.gen_place_receiver(receiver)?;
                let index_code = self.gen_index(index)?;
                Ok(format!("{}[{}]", receiver_code, index_code))
            }
            _ => self.gen_expr(expr, None),
        }
    }

    /// Receiver of a field access or index inside a place chain. Falls back to
    /// an ordinary expression for rvalues such as `get_user().name`.
    fn gen_place_receiver(&mut self, receiver: &Expr) -> Result<String> {
        if matches!(
            &receiver.kind,
            ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }
        ) {
            self.gen_place(receiver)
        } else {
            self.gen_receiver(receiver)
        }
    }

    fn gen_receiver(&mut self, receiver: &Expr) -> Result<String> {
        if matches!(
            &receiver.kind,
            ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }
        ) {
            return self.gen_place(receiver);
        }
        let code = self.gen_expr(receiver, None)?;
        if matches!(
            &receiver.kind,
            ExprKind::Binary { .. } | ExprKind::Unary { .. } | ExprKind::Assign { .. }
        ) {
            Ok(format!("({})", code))
        } else {
            Ok(code)
        }
    }

    fn gen_expr_inner(&mut self, expr: &Expr, expected: Option<&Type>) -> Result<String> {
        match &expr.kind {
            ExprKind::Int(value) => Ok(value.to_string()),
            ExprKind::Float(value) => Ok(format!("{:?}", value)),
            ExprKind::Bool(value) => Ok(value.to_string()),
            ExprKind::Str(value) => match parse_interpolation(value) {
                Some((template, idents)) => Ok(render_interpolation(&template, &idents)),
                None => Ok(format!("{}.to_string()", escape_rust_string(value))),
            },
            ExprKind::Null => Ok("serde_json::Value::Null".to_string()),
            ExprKind::Ident(name) => Ok(rust_ident(name)),
            ExprKind::ListLit(items) => {
                let elem_expected = match expected {
                    Some(Type::List(inner)) => Some(inner.as_ref()),
                    _ => None,
                };
                let mut rendered = Vec::new();
                for item in items {
                    rendered.push(self.gen_expr(item, elem_expected)?);
                }
                if rendered.is_empty() {
                    Ok("vec![]".to_string())
                } else {
                    Ok(format!("vec![{}]", rendered.join(", ")))
                }
            }
            ExprKind::StructLit { name, fields } => {
                let Some(hero) = self.hero(name) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("unknown hero type `{name}`"),
                    ));
                };
                let mut rendered = Vec::new();
                for field in fields {
                    let field_type = hero
                        .fields
                        .iter()
                        .find(|f| f.name == field.name)
                        .map(|f| f.ty.clone());
                    let value_code = self.gen_expr(&field.value, field_type.as_ref())?;
                    rendered.push(format!("{}: {}", rust_ident(&field.name), value_code));
                }
                Ok(format!(
                    "{} {{ {} }}",
                    rust_type_name(name),
                    rendered.join(", ")
                ))
            }
            ExprKind::Unary { op, expr: operand } => {
                let operand_code = self.gen_expr(operand, None)?;
                let wrapped = if matches!(
                    &operand.kind,
                    ExprKind::Binary { .. } | ExprKind::Assign { .. } | ExprKind::Unary { .. }
                ) {
                    format!("({})", operand_code)
                } else {
                    operand_code
                };
                Ok(format!("{}{}", op.as_str(), wrapped))
            }
            ExprKind::Binary { op, left, right } => self.gen_binary(*op, left, right, expected),
            ExprKind::Assign { target, op, value } => {
                let target_code = self.gen_place(target)?;
                let target_type = self.infer_type(target);
                if *op == AssignOp::AddAssign && matches!(target_type, Some(Type::String)) {
                    let value_code = self.gen_expr(value, None)?;
                    return Ok(format!(
                        "{}.push_str(&format!(\"{{}}\", {}))",
                        target_code, value_code
                    ));
                }
                let value_code = match op {
                    AssignOp::Assign => self.gen_expr(value, target_type.as_ref())?,
                    _ => {
                        let expected = if matches!(target_type, Some(Type::Float)) {
                            Some(Type::Float)
                        } else {
                            None
                        };
                        self.gen_expr(value, expected.as_ref())?
                    }
                };
                Ok(format!(
                    "{} {} {}",
                    target_code,
                    op.as_str(),
                    value_code
                ))
            }
            ExprKind::Call { callee, args } => {
                let Some(mission) = self.mission(callee) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("unknown mission `{callee}`"),
                    ));
                };
                let mut rendered = Vec::new();
                for (arg, param) in args.iter().zip(mission.params.iter()) {
                    rendered.push(self.gen_expr(arg, Some(&param.ty))?);
                }
                let suffix = if self.analysis.async_fns.contains(callee) {
                    ".await"
                } else {
                    ""
                };
                Ok(format!(
                    "{}({}){}",
                    rust_fn_name(callee),
                    rendered.join(", "),
                    suffix
                ))
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.gen_method_call(expr, receiver, method, args),
            ExprKind::Field { receiver, field } => {
                let receiver_type = self.infer_type(receiver);
                let mut field_type: Option<Type> = None;
                if let Some(Type::Named(hero_name)) = &receiver_type {
                    if let Some(hero) = self.hero(hero_name) {
                        match hero.fields.iter().find(|f| f.name == *field) {
                            Some(found) => field_type = Some(found.ty.clone()),
                            None => {
                                return Err(CompileError::new(
                                    expr.span.clone(),
                                    format!("hero `{hero_name}` has no field `{field}`"),
                                ));
                            }
                        }
                    }
                }
                let receiver_code = self.gen_receiver(receiver)?;
                let access = format!("{}.{}", receiver_code, rust_ident(field));
                // Reading an owned field out of `&self` or an indexed element
                // would move it; clone non-Copy values. Place contexts
                // (assignment targets, method receivers) go through gen_place.
                if field_type.as_ref().map(|ty| !is_copy_type(ty)).unwrap_or(false) {
                    Ok(format!("{}.clone()", access))
                } else {
                    Ok(access)
                }
            }
            ExprKind::Index { receiver, index } => {
                let receiver_type = self.infer_type(receiver);
                if let Some(Type::Map(key_type, value_type)) = &receiver_type {
                    let receiver_code = self.gen_receiver(receiver)?;
                    let index_code = self.gen_map_key(index, key_type)?;
                    let indexed = format!("{}[{}]", receiver_code, index_code);
                    if !is_copy_type(value_type) {
                        return Ok(format!("{}.clone()", indexed));
                    }
                    return Ok(indexed);
                }
                let element_type = match &receiver_type {
                    Some(Type::List(inner)) => Some((**inner).clone()),
                    Some(Type::Json) => Some(Type::Json),
                    _ => None,
                };
                let receiver_code = self.gen_receiver(receiver)?;
                let index_code = self.gen_index(index)?;
                let indexed = format!("{}[{}]", receiver_code, index_code);
                if element_type.as_ref().map(|ty| !is_copy_type(ty)).unwrap_or(false) {
                    Ok(format!("{}.clone()", indexed))
                } else {
                    Ok(indexed)
                }
            }
            ExprKind::Cerebro { .. } => Err(CompileError::new(
                expr.span.clone(),
                "cerebro queries must be handled inside a `shield ... as ... { ... } breach ... { ... }` block",
            )),
        }
    }

    fn gen_binary(
        &mut self,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
        expected: Option<&Type>,
    ) -> Result<String> {
        let lt = self.infer_type(left);
        let rt = self.infer_type(right);

        // String concatenation uses format! so String + String, String + &str,
        // and string + number all work uniformly.
        if op == BinaryOp::Add
            && (matches!(lt, Some(Type::String))
                || matches!(rt, Some(Type::String))
                || matches!(left.kind, ExprKind::Str(_))
                || matches!(right.kind, ExprKind::Str(_)))
        {
            let l = self.gen_expr(left, None)?;
            let r = self.gen_expr(right, None)?;
            return Ok(format!("format!(\"{{}}{{}}\", {}, {})", l, r));
        }

        // Describe what was inferred before generating (gen_expr borrows self mutably).
        let float_mix = matches!(lt, Some(Type::Float)) && matches!(rt, Some(Type::Int))
            || matches!(lt, Some(Type::Int)) && matches!(rt, Some(Type::Float));
        let force_float = float_mix || (matches!(expected, Some(Type::Float)) && op.is_arithmetic());
        let left_expected_float = force_float && matches!(lt, Some(Type::Int));
        let right_expected_float = force_float && matches!(rt, Some(Type::Int));

        let mut left_code = if left_expected_float {
            self.gen_expr(left, Some(&Type::Float))?
        } else {
            self.gen_expr(left, None)?
        };
        let mut right_code = if right_expected_float {
            self.gen_expr(right, Some(&Type::Float))?
        } else {
            self.gen_expr(right, None)?
        };

        let precedence = op.precedence();
        if expr_precedence(left) < precedence {
            left_code = format!("({})", left_code);
        }
        if expr_precedence(right) < precedence
            || (expr_precedence(right) == precedence && matches!(right.kind, ExprKind::Binary { .. }))
        {
            right_code = format!("({})", right_code);
        }
        Ok(format!("{} {} {}", left_code, op.as_str(), right_code))
    }

    fn gen_map_key(&mut self, index: &Expr, key_type: &Type) -> Result<String> {
        if matches!(key_type, Type::String) {
            if let ExprKind::Str(value) = &index.kind {
                if parse_interpolation(value).is_none() {
                    return Ok(escape_rust_string(value));
                }
            }
        }
        let code = self.gen_expr(index, None)?;
        Ok(format!("&({})", code))
    }

    fn gen_index(&mut self, index: &Expr) -> Result<String> {
        if let ExprKind::Str(value) = &index.kind {
            if parse_interpolation(value).is_none() {
                return Ok(escape_rust_string(value));
            }
        }
        let index_type = self.infer_type(index);
        let code = self.gen_expr(index, None)?;
        match index_type {
            Some(Type::String) => Ok(format!("({}).as_str()", code)),
            Some(Type::Int) => {
                if matches!(index.kind, ExprKind::Int(_)) {
                    Ok(code)
                } else {
                    Ok(format!("({}) as usize", code))
                }
            }
            Some(Type::Float) => Ok(format!("({}) as usize", code)),
            _ => {
                if matches!(index.kind, ExprKind::Int(_)) {
                    Ok(code)
                } else {
                    Ok(format!("({}) as usize", code))
                }
            }
        }
    }

    fn gen_method_call(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
    ) -> Result<String> {
        // ---- Built-in modules and constructors -------------------------
        if let ExprKind::Ident(name) = &receiver.kind {
            match name.as_str() {
                "http" => {
                    let call = match method {
                        "json" => {
                            let arg = self.gen_expr(&args[0], None)?;
                            format!("__avngr_http_json({})", arg)
                        }
                        "status" => {
                            let code = self.gen_expr(&args[0], Some(&Type::Int))?;
                            let message = self.gen_expr(&args[1], None)?;
                            format!("__avngr_http_status({}, {})", code, message)
                        }
                        "error" => {
                            let code = self.gen_expr(&args[0], Some(&Type::Int))?;
                            let message = self.gen_expr(&args[1], None)?;
                            format!("__avngr_http_error({}, {})", code, message)
                        }
                        "listen" => {
                            return Err(CompileError::new(
                                expr.span.clone(),
                                "http.listen can only be used as a standalone statement",
                            ));
                        }
                        "cors" => {
                            return Err(CompileError::new(
                                expr.span.clone(),
                                "http.cors can only be used as a standalone statement",
                            ));
                        }
                        other => {
                            return Err(CompileError::new(
                                expr.span.clone(),
                                format!("unknown http function `{other}`"),
                            ));
                        }
                    };
                    return Ok(call);
                }
                "sql" => {
                    if method == "connect" {
                        if let ExprKind::Str(env_var) = &args[0].kind {
                            return Ok(format!(
                                "__avngr_sql_connect({}).await",
                                escape_rust_string(env_var)
                            ));
                        }
                        return Err(CompileError::new(
                            args[0].span.clone(),
                            "sql.connect expects an environment variable name as a string literal",
                        ));
                    }
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("unknown sql function `{method}`"),
                    ));
                }
                "map" if method == "new" => return Ok("HashMap::new()".to_string()),
                "list" if method == "new" => return Ok("Vec::new()".to_string()),
                _ => {}
            }

            // Static call on a hero type: User.new(...)
            if let Some(hero) = self.hero(name) {
                let Some(method_def) = hero.methods.iter().find(|m| m.name == method) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("hero `{name}` has no method `{method}`"),
                    ));
                };
                if method_def.params.iter().any(|p| p.is_self) {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!(
                            "`{name}.{method}` requires a receiver value; call it on a value, e.g. `value.{method}(...)`"
                        ),
                    ));
                }
                let expected_params: Vec<&Param> = method_def
                    .params
                    .iter()
                    .filter(|p| !p.is_self)
                    .collect();
                self.check_arity(method, args, expected_params.len(), &expr.span)?;
                let mut rendered = Vec::new();
                for (arg, param) in args.iter().zip(expected_params.iter()) {
                    rendered.push(self.gen_expr(arg, Some(&param.ty))?);
                }
                let suffix = if self.analysis.async_method_names.contains(method) {
                    ".await"
                } else {
                    ""
                };
                return Ok(format!(
                    "{}::{}({}){}",
                    rust_type_name(name),
                    rust_ident(method),
                    rendered.join(", "),
                    suffix
                ));
            }
        }

        // ---- Instance methods ------------------------------------------
        let receiver_type = self.infer_type(receiver);
        let receiver_code = self.gen_receiver(receiver)?;
        match receiver_type.as_ref() {
            Some(Type::Map(key_type, value_type)) => match method {
                "insert" => {
                    self.check_arity(method, args, 2, &expr.span)?;
                    let key = self.gen_expr(&args[0], Some(key_type))?;
                    let value = self.gen_expr(&args[1], Some(value_type))?;
                    Ok(format!(
                        "{}.insert({}, {})",
                        receiver_code, key, value
                    ))
                }
                "get" | "contains_key" | "remove" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let key = self.gen_expr(&args[0], Some(key_type))?;
                    Ok(format!("{}.{}(&({}))", receiver_code, method, key))
                }
                "len" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.len() as i64", receiver_code))
                }
                "is_empty" | "clear" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.{}()", receiver_code, method))
                }
                "clone" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.clone()", receiver_code))
                }
                _ => self.gen_generic_method_call(&receiver_code, None, method, args),
            },
            Some(Type::List(elem_type)) => match method {
                "push" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let value = self.gen_expr(&args[0], Some(elem_type))?;
                    Ok(format!("{}.push({})", receiver_code, value))
                }
                "contains" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let value = self.gen_expr(&args[0], Some(elem_type))?;
                    Ok(format!("{}.contains(&({}))", receiver_code, value))
                }
                "get" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let index = self.gen_index(&args[0])?;
                    Ok(format!("{}.get({})", receiver_code, index))
                }
                "remove" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let index = self.gen_index(&args[0])?;
                    Ok(format!("{}.remove({})", receiver_code, index))
                }
                "insert" => {
                    self.check_arity(method, args, 2, &expr.span)?;
                    let index = self.gen_index(&args[0])?;
                    let value = self.gen_expr(&args[1], Some(elem_type))?;
                    Ok(format!("{}.insert({}, {})", receiver_code, index, value))
                }
                "join" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let separator = self.gen_string_borrow_arg(&args[0])?;
                    Ok(format!("{}.join({})", receiver_code, separator))
                }
                "len" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.len() as i64", receiver_code))
                }
                "is_empty" | "clear" | "pop" | "first" | "last" | "sort" | "reverse" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.{}()", receiver_code, method))
                }
                "clone" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.clone()", receiver_code))
                }
                _ => self.gen_generic_method_call(&receiver_code, None, method, args),
            },
            Some(Type::String) => match method {
                "len" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.len() as i64", receiver_code))
                }
                "is_empty" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.is_empty()", receiver_code))
                }
                "trim" | "trim_start" | "trim_end" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.{}().to_string()", receiver_code, method))
                }
                "as_str" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.as_str().to_string()", receiver_code))
                }
                "clone" | "to_string" | "to_lowercase" | "to_uppercase" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.{}()", receiver_code, method))
                }
                m if STRING_BORROW_METHODS.contains(&m) => {
                    let mut rendered = Vec::new();
                    for arg in args {
                        rendered.push(self.gen_string_borrow_arg(arg)?);
                    }
                    Ok(format!(
                        "{}.{}({})",
                        receiver_code,
                        method,
                        rendered.join(", ")
                    ))
                }
                _ => self.gen_generic_method_call(&receiver_code, None, method, args),
            },
            Some(Type::Json) => match method {
                "as_str" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!(
                        "{}.as_str().unwrap_or(\"\").to_string()",
                        receiver_code
                    ))
                }
                "as_i64" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.as_i64().unwrap_or(0)", receiver_code))
                }
                "as_f64" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.as_f64().unwrap_or(0.0)", receiver_code))
                }
                "as_bool" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.as_bool().unwrap_or(false)", receiver_code))
                }
                "get" => {
                    self.check_arity(method, args, 1, &expr.span)?;
                    let key = self.gen_json_key(&args[0])?;
                    Ok(format!(
                        "{}.get({}).cloned().unwrap_or(serde_json::Value::Null)",
                        receiver_code, key
                    ))
                }
                "is_null" | "is_object" | "is_array" | "is_string" | "is_number"
                | "is_boolean" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.{}()", receiver_code, method))
                }
                "to_string" | "clone" => {
                    self.check_arity(method, args, 0, &expr.span)?;
                    Ok(format!("{}.{}()", receiver_code, method))
                }
                _ => self.gen_generic_method_call(&receiver_code, None, method, args),
            },
            Some(Type::Named(hero_name)) => {
                let Some(hero) = self.hero(hero_name) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("unknown type `{hero_name}`"),
                    ));
                };
                let Some(method_def) = hero.methods.iter().find(|m| m.name == method) else {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!("hero `{hero_name}` has no method `{method}`"),
                    ));
                };
                if !method_def.params.iter().any(|p| p.is_self) {
                    return Err(CompileError::new(
                        expr.span.clone(),
                        format!(
                            "`{hero_name}.{method}` is an associated function; call it as `{hero_name}.{method}(...)`"
                        ),
                    ));
                }
                let expected_params: Vec<&Param> = method_def
                    .params
                    .iter()
                    .filter(|p| !p.is_self)
                    .collect();
                self.check_arity(method, args, expected_params.len(), &expr.span)?;
                let mut rendered = Vec::new();
                for (arg, param) in args.iter().zip(expected_params.iter()) {
                    rendered.push(self.gen_expr(arg, Some(&param.ty))?);
                }
                let suffix = if self.analysis.async_method_names.contains(method) {
                    ".await"
                } else {
                    ""
                };
                Ok(format!(
                    "{}.{}({}){}",
                    receiver_code,
                    rust_ident(method),
                    rendered.join(", "),
                    suffix
                ))
            }
            _ => {
                // Unknown receiver type (Option, iterator, generic Rust value...).
                let async_suffix = if self.analysis.async_method_names.contains(method) {
                    ".await"
                } else {
                    ""
                };
                self.gen_generic_method_call(&receiver_code, Some(async_suffix), method, args)
            }
        }
    }

    fn gen_generic_method_call(
        &mut self,
        receiver_code: &str,
        async_suffix: Option<&str>,
        method: &str,
        args: &[Expr],
    ) -> Result<String> {
        let mut rendered = Vec::new();
        for arg in args {
            rendered.push(self.gen_expr(arg, None)?);
        }
        Ok(format!(
            "{}.{}({}){}",
            receiver_code,
            rust_ident(method),
            rendered.join(", "),
            async_suffix.unwrap_or("")
        ))
    }

    fn gen_string_borrow_arg(&mut self, arg: &Expr) -> Result<String> {
        if let ExprKind::Str(value) = &arg.kind {
            if parse_interpolation(value).is_none() {
                return Ok(escape_rust_string(value));
            }
        }
        let ty = self.infer_type(arg);
        let code = self.gen_expr(arg, None)?;
        if matches!(ty, Some(Type::String)) {
            Ok(format!("({}).as_str()", code))
        } else {
            Ok(code)
        }
    }

    fn gen_json_key(&mut self, arg: &Expr) -> Result<String> {
        if let ExprKind::Str(value) = &arg.kind {
            if parse_interpolation(value).is_none() {
                return Ok(escape_rust_string(value));
            }
        }
        let ty = self.infer_type(arg);
        let code = self.gen_expr(arg, None)?;
        if matches!(ty, Some(Type::String)) {
            Ok(format!("&({})", code))
        } else {
            Ok(code)
        }
    }

    fn gen_cerebro(
        &mut self,
        pool: &str,
        op: CerebroOp,
        type_arg: Option<&Type>,
        query: &Expr,
        params: &[Expr],
        span: &Span,
    ) -> Result<String> {
        match self.lookup(pool) {
            Some(Some(Type::Pool)) => {}
            Some(_) => {
                return Err(CompileError::new(
                    span.clone(),
                    format!(
                        "`{pool}` is not a database pool; initialize it with `sql.connect(\"ENV_VAR_NAME\")`"
                    ),
                ));
            }
            None => {
                return Err(CompileError::new(
                    span.clone(),
                    format!(
                        "undefined database pool `{pool}`; initialize it with `stark {pool} = sql.connect(\"ENV_VAR_NAME\")`"
                    ),
                ));
            }
        }

        // The query itself must be a &str. String literals stay raw literals;
        // any other expression is borrowed.
        let query_code = match &query.kind {
            ExprKind::Str(sql) => escape_rust_string(sql),
            _ => {
                let code = self.gen_expr(query, None)?;
                format!("&({})", code)
            }
        };

        let mut call = if let Some(ty) = type_arg {
            format!("sqlx::query_as::<_, {}>({})", self.type_str(ty), query_code)
        } else {
            format!("sqlx::query({})", query_code)
        };
        for param in params {
            let inferred = self.infer_type(param);
            let is_place = matches!(
                &param.kind,
                ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }
            );
            // Place expressions must not be moved out of; `sqlx::query(...).bind`
            // consumes its argument, so clone non-Copy values (e.g. String
            // hero fields) exactly once.
            let code = if is_place {
                self.gen_place(param)?
            } else {
                self.gen_expr(param, None)?
            };
            let is_copy = inferred.as_ref().map(is_copy_type).unwrap_or(false);
            let bind_arg = if is_place && !is_copy {
                format!("{}.clone()", code)
            } else {
                code
            };
            call.push_str(&format!(".bind({})", bind_arg));
        }

        let pool_ident = rust_ident(pool);
        let typed = type_arg.is_some();
        let result = match op {
            CerebroOp::QueryOne if typed => {
                format!("{}.fetch_one(&{}).await", call, pool_ident)
            }
            CerebroOp::QueryAll if typed => {
                format!("{}.fetch_all(&{}).await", call, pool_ident)
            }
            CerebroOp::QueryOne => format!(
                "{}.fetch_one(&{}).await.map(|row| __avngr_row_to_json(&row))",
                call, pool_ident
            ),
            CerebroOp::QueryAll => format!(
                "{}.fetch_all(&{}).await.map(|__rows| __rows.iter().map(__avngr_row_to_json).collect::<Vec<serde_json::Value>>())",
                call, pool_ident
            ),
            CerebroOp::Exec => format!(
                "{}.execute(&{}).await.map(|__result| __result.rows_affected() as i64)",
                call, pool_ident
            ),
        };
        Ok(result)
    }

    fn check_arity(&self, name: &str, args: &[Expr], expected: usize, span: &Span) -> Result<()> {
        if args.len() != expected {
            return Err(CompileError::new(
                span.clone(),
                format!(
                    "`{name}` expects {expected} argument(s), but {} {} given",
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ),
            ));
        }
        Ok(())
    }
}

fn cerebro_value_type(op: CerebroOp, type_arg: Option<&Type>) -> Type {
    match op {
        CerebroOp::QueryOne => type_arg.cloned().unwrap_or(Type::Json),
        CerebroOp::QueryAll => {
            Type::List(Box::new(type_arg.cloned().unwrap_or(Type::Json)))
        }
        CerebroOp::Exec => Type::Int,
    }
}

/// Rust `Copy` scalars can be read through references and indexes without
/// cloning. Everything else (`String`, `serde_json::Value`, `Vec`, `HashMap`,
/// heroes, `PgPool`) is moved on plain assignment and needs `.clone()` when
/// read out of borrowed or indexed storage.
fn is_copy_type(ty: &Type) -> bool {
    matches!(ty, Type::Int | Type::Float | Type::Bool | Type::Unit)
}

fn expr_precedence(expr: &Expr) -> u8 {
    match &expr.kind {
        ExprKind::Binary { op, .. } => op.precedence(),
        ExprKind::Unary { .. } => 7,
        ExprKind::Assign { .. } => 0,
        _ => 8,
    }
}

/// Parse AVNGR `{ident}` interpolation in a string literal.
///
/// Returns `None` when the string has no interpolation placeholders, so plain
/// strings keep their exact v1 behavior. Otherwise returns a Rust `format!`
/// template (literal braces doubled as `{{` / `}}`) and the interpolated
/// identifiers in placeholder order.
fn parse_interpolation(value: &str) -> Option<(String, Vec<String>)> {
    let chars: Vec<char> = value.chars().collect();
    let mut template = String::new();
    let mut idents: Vec<String> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '{' {
            if chars.get(index + 1) == Some(&'{') {
                template.push_str("{{");
                index += 2;
                continue;
            }
            let mut end = index + 1;
            if matches!(chars.get(end), Some(c) if c.is_alphabetic() || *c == '_') {
                end += 1;
                while matches!(chars.get(end), Some(c) if c.is_alphanumeric() || *c == '_') {
                    end += 1;
                }
                if chars.get(end) == Some(&'}') {
                    let ident: String = chars[index + 1..end].iter().collect();
                    idents.push(ident);
                    template.push_str("{}");
                    index = end + 1;
                    continue;
                }
            }
            // A lone `{` is a literal brace in an interpolated string.
            template.push_str("{{");
            index += 1;
        } else if c == '}' {
            if chars.get(index + 1) == Some(&'}') {
                template.push_str("}}");
                index += 2;
                continue;
            }
            // A lone `}` is a literal brace in an interpolated string.
            template.push_str("}}");
            index += 1;
        } else {
            template.push(c);
            index += 1;
        }
    }
    if idents.is_empty() {
        None
    } else {
        Some((template, idents))
    }
}

/// Render a parsed interpolation as a Rust `format!` expression.
fn render_interpolation(template: &str, idents: &[String]) -> String {
    let args: Vec<String> = idents.iter().map(|ident| rust_ident(ident)).collect();
    format!(
        "format!({}, {})",
        escape_rust_string(template),
        args.join(", ")
    )
}

/// Escape a string as a Rust string literal (double quoted).
fn escape_rust_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Convert a possibly namespaced hero name (`auth.User`) into a Rust type name
/// (`AuthUser`). Unqualified hero names keep their existing spelling.
fn rust_type_name(name: &str) -> String {
    if !name.contains('.') {
        return rust_ident(name);
    }
    let mut out = String::new();
    for segment in name.split('.') {
        let mut capitalize = true;
        for c in segment.chars() {
            if c == '_' {
                capitalize = true;
                continue;
            }
            if capitalize {
                for upper in c.to_uppercase() {
                    out.push(upper);
                }
                capitalize = false;
            } else {
                out.push(c);
            }
        }
    }
    if out.is_empty() {
        "Namespace".to_string()
    } else {
        rust_ident(&out)
    }
}

/// Convert a possibly namespaced mission name (`auth.verify`) into a Rust
/// function name (`auth_verify`). Unqualified mission names keep their spelling.
fn rust_fn_name(name: &str) -> String {
    if !name.contains('.') {
        return rust_ident(name);
    }
    let joined = name.replace('.', "_");
    rust_ident(&joined)
}

/// Escape an AVNGR identifier for use as a Rust identifier.
fn rust_ident(name: &str) -> String {
    match name {
        "_" => return "_".to_string(),
        "self" => return "self".to_string(),
        "Self" => return "Self".to_string(),
        "super" | "crate" => return format!("__avngr_{name}"),
        _ => {}
    }
    const RUST_KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern",
        "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
        "pub", "ref", "return", "static", "struct", "trait", "true", "type", "unsafe", "use",
        "where", "while", "abstract", "become", "box", "do", "final", "macro", "override",
        "priv", "typeof", "unsized", "virtual", "yield", "try", "union",
    ];
    if RUST_KEYWORDS.contains(&name) {
        format!("r#{name}")
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CompileError;

    fn gen(source: &str) -> String {
        let program = crate::parse_source(source, "test.avngr").expect("source should parse");
        generate_rust(&program).expect("program should generate")
    }

    fn gen_err(source: &str) -> CompileError {
        let program = crate::parse_source(source, "test.avngr").expect("source should parse");
        generate_rust(&program).expect_err("codegen should fail")
    }

    const HERO_USER: &str = r#"
        hero User {
            id: int
            name: string
            score: int

            mission new(id: int, name: string, score: int) -> User {
                extract User {
                    id: id,
                    name: name,
                    score: score,
                }
            }

            mission boost(self, amount: int) -> int {
                self.score = self.score + amount
                extract self.score
            }
        }
    "#;

    #[test]
    fn generates_variables_assignment_and_print() {
        let rust = gen(
            r#"
            mission main() {
                stark name = "Avengers"
                banner count = 0
                count += 1
                jarvis("hello {}, count = {}", name, count)
            }
            "#,
        );

        assert!(rust.contains("fn main() {"));
        assert!(!rust.contains("#[tokio::main]"), "non-async main should stay plain");
        assert!(rust.contains("let name = \"Avengers\".to_string();"));
        assert!(rust.contains("let mut count = 0;"));
        assert!(rust.contains("count += 1;"));
        assert!(rust.contains("println!(\"hello {}, count = {}\", name, count);"));
    }

    #[test]
    fn generates_hero_struct_impl_and_method_mutability() {
        let rust = gen(&format!(
            "{HERO_USER}\nmission main() {{\n    banner user = User.new(1, \"Tony\", 10)\n    stark boosted = user.boost(5)\n    jarvis(\"boosted = {{}}\", boosted)\n}}\n"
        ));

        assert!(rust.contains("use serde::{Deserialize, Serialize};"));
        assert!(rust.contains("#[derive(Debug, Clone, Serialize, Deserialize)]\nstruct User {"));
        assert!(rust.contains("    id: i64,\n    name: String,\n    score: i64,"));
        assert!(rust.contains("impl User {"));
        assert!(rust.contains("fn new(id: i64, name: String, score: i64) -> Self {"));
        assert!(rust.contains("        return User { id: id, name: name, score: score };"));
        assert!(rust.contains("fn boost(&mut self, amount: i64) -> i64 {"));
        assert!(rust.contains("self.score = self.score + amount;"));
        assert!(rust.contains("return self.score;"));
        assert!(rust.contains("let mut user = User::new(1, \"Tony\".to_string(), 10);"));
        assert!(rust.contains("let boosted = user.boost(5);"));
    }

    #[test]
    fn generates_patrol_worth_snap_and_dsa_function() {
        let rust = gen(
            r#"
            mission find_top_score(scores: list<int>) -> int {
                banner best = 0
                patrol score in scores {
                    worth score > best {
                        best = score
                    } snap worth score < 0 {
                        jarvis("negative score")
                    } snap {
                        jarvis("score = {}", score)
                    }
                }
                extract best
            }

            mission main() {
                jarvis("{}", find_top_score([3, 9, 4]))
            }
            "#,
        );

        assert!(rust.contains("fn find_top_score(scores: Vec<i64>) -> i64 {"));
        assert!(rust.contains("    let mut best = 0;"));
        assert!(rust.contains("    for score in scores {"));
        assert!(rust.contains("        if score > best {"));
        assert!(rust.contains("        } else if score < 0 {"));
        assert!(rust.contains("            println!(\"negative score\");"));
        assert!(rust.contains("        } else {"));
        assert!(rust.contains("    return best;"));
        assert!(rust.contains("find_top_score(vec![3, 9, 4])"));
    }

    #[test]
    fn generates_while_loops() {
        let rust = gen(
            r#"
            mission main() {
                banner i = 0
                endgame i < 3 {
                    i += 1
                }
                jarvis("{}", i)
            }
            "#,
        );
        assert!(rust.contains("let mut i = 0;"));
        assert!(rust.contains("while i < 3 {"));
        assert!(rust.contains("i += 1;"));
    }

    #[test]
    fn generates_portal_cerebro_and_axum_server() {
        let rust = gen(&format!(
            r#"
            assemble http
            assemble sql
            {HERO_USER}

            portal GET "/users/:id" (id: int) {{
                shield cerebro db.query_one("SELECT id, name, score FROM users WHERE id = $1", [id]) as user {{
                    extract http.json(user)
                }} breach err {{
                    extract http.error(404, "User not found")
                }}
            }}

            portal POST "/users" (payload: User) {{
                shield cerebro db.query_one(
                    "INSERT INTO users (name, score) VALUES ($1, $2) RETURNING id, name, score",
                    [payload.name, payload.score]
                ) as user {{
                    extract http.status(201, user)
                }} breach err {{
                    extract http.error(500, "Failed to create user")
                }}
            }}

            mission main() {{
                stark db = sql.connect("DATABASE_URL")
                http.listen(8080)
            }}
            "#
        ));

        assert!(rust.contains("use axum::{"));
        assert!(rust.contains("extract::{Path, State},"));
        assert!(rust.contains("routing::{get, post},"));
        assert!(rust.contains("type AvngrResponse = (StatusCode, Json<serde_json::Value>);"));
        assert!(rust.contains("struct AppState {\n    db: sqlx::PgPool,\n}"));

        assert!(rust.contains("async fn __avngr_portal_get_users_id("));
        assert!(rust.contains("State(__state): State<AppState>,"));
        assert!(rust.contains("Path(id): Path<i64>,"));
        assert!(rust.contains("let db = __state.db.clone();"));
        assert!(rust.contains(
            "match sqlx::query(\"SELECT id, name, score FROM users WHERE id = $1\").bind(id).fetch_one(&db).await.map(|row| __avngr_row_to_json(&row)) {"
        ));
        assert!(rust.contains("Ok(user) => {"));
        assert!(rust.contains("return __avngr_http_json(user);"));
        assert!(rust.contains("Err(err) => {"));
        assert!(rust.contains("return __avngr_http_error(404, \"User not found\".to_string());"));

        assert!(rust.contains("async fn __avngr_portal_post_users("));
        assert!(rust.contains("Json(payload): Json<User>,"));
        assert!(rust.contains(".bind(payload.name.clone())"));
        assert!(rust.contains(".bind(payload.score)"));
        assert!(rust.contains("return __avngr_http_status(201, user);"));

        assert!(rust.contains("#[tokio::main]"));
        assert!(rust.contains("async fn main() {"));
        assert!(rust.contains("let db = __avngr_sql_connect(\"DATABASE_URL\").await;"));
        assert!(rust.contains(".route(\"/users/{id}\", get(__avngr_portal_get_users_id))"));
        assert!(rust.contains(".route(\"/users\", post(__avngr_portal_post_users))"));
        assert!(rust.contains(".with_state(AppState { db: db.clone() })"));
        assert!(rust.contains("axum::serve(__listener, __app)"));
    }

    #[test]
    fn generates_cerebro_query_all_and_exec() {
        let rust = gen(
            r#"
            assemble http
            assemble sql

            portal GET "/users" {
                shield cerebro db.query_all("SELECT id, name FROM users") as users {
                    extract http.json(users)
                } breach err {
                    extract http.error(500, "db error")
                }
            }

            portal DELETE "/users/:id" (id: int) {
                shield cerebro db.exec("DELETE FROM users WHERE id = $1", [id]) as _ {
                    extract http.status(204, "deleted")
                } breach err {
                    extract http.error(500, "db error")
                }
            }

            mission main() {
                stark db = sql.connect("DATABASE_URL")
                http.listen(9000)
            }
            "#,
        );

        // The GET /users portal does not use db locally, so it still needs state.
        assert!(rust.contains(".fetch_all(&db).await.map(|__rows| __rows.iter().map(__avngr_row_to_json).collect::<Vec<serde_json::Value>>())"));
        assert!(rust.contains(".execute(&db).await.map(|__result| __result.rows_affected() as i64)"));
        assert!(rust.contains("Ok(_) => {"));
        assert!(rust.contains("fn __avngr_row_to_json(row: &sqlx::postgres::PgRow) -> serde_json::Value {"));
        assert!(rust.contains("routing::{delete, get},"));
        assert!(rust.contains("Path(id): Path<i64>,"));
    }

    #[test]
    fn cerebro_can_use_a_pool_declared_locally_in_a_portal() {
        let rust = gen(
            r#"
            assemble http
            assemble sql

            portal GET "/ping" {
                stark local_db = sql.connect("LOCAL_DATABASE_URL")
                shield cerebro local_db.exec("SELECT 1") as _ {
                    extract http.json("ok")
                } breach err {
                    extract http.error(500, "db error")
                }
            }

            mission main() {
                http.listen(8080)
            }
            "#,
        );
        assert!(!rust.contains("struct AppState"));
        assert!(rust.contains("async fn __avngr_portal_get_ping() -> AvngrResponse {"));
        assert!(rust.contains("let local_db = __avngr_sql_connect(\"LOCAL_DATABASE_URL\").await;"));
        assert!(rust.contains(".execute(&local_db).await"));
        assert!(rust.contains("axum::serve(__listener, __app)"));
    }

    #[test]
    fn coerces_string_literals_in_typed_positions() {
        let rust = gen(&format!(
            r#"
            {HERO_USER}

            mission greet(name: string) -> string {{
                extract "Hello, " + name
            }}

            mission main() {{
                stark msg: string = "hi"
                banner user = User.new(1, "Tony", 0)
                jarvis("{{}}", greet("World"))
            }}
            "#
        ));
        assert!(rust.contains("let msg: String = \"hi\".to_string();"));
        assert!(rust.contains("return format!(\"{}{}\", \"Hello, \".to_string(), name);"));
        assert!(rust.contains("greet(\"World\".to_string())"));
    }

    #[test]
    fn coerces_float_arithmetic_and_comparisons() {
        let rust = gen(
            r#"
            mission compute(x: int) -> float {
                stark half: float = x / 2
                banner ratio: float = 1.5
                ratio += x
                worth ratio > 0 && x != 0 {
                    extract half
                } snap {
                    extract ratio
                }
            }

            mission main() {
                stark whole: float = 5
                jarvis("{}", compute(5) + whole)
            }
            "#,
        );
        assert!(rust.contains("let half: f64 = (x) as f64 / 2.0;"));
        assert!(rust.contains("let mut ratio: f64 = 1.5;"));
        assert!(rust.contains("ratio += (x) as f64;"));
        assert!(rust.contains("if ratio > 0.0 && x != 0 {"));
        assert!(rust.contains("let whole: f64 = 5.0;"));
        assert!(rust.contains("compute(5) + whole"));
    }

    #[test]
    fn supports_lists_and_maps() {
        let rust = gen(
            r#"
            mission main() {
                banner scores: list<int> = list.new()
                scores.push(10)
                scores.push(20)
                scores.insert(0, 5)
                stark removed = scores.remove(1)
                stark second = scores.get(1).cloned().unwrap_or(0)
                stark has = scores.contains(10)
                stark first = scores[0]

                banner ages: map<string, int> = map.new()
                ages.insert("tony", 48)
                stark known = ages.contains_key("tony")
                stark age = ages.get("tony").cloned().unwrap_or(0)
                jarvis("{} {} {} {}", has, first, known, age)
            }
            "#,
        );
        assert!(rust.contains("use std::collections::HashMap;"));
        assert!(rust.contains("let mut scores: Vec<i64> = Vec::new();"));
        assert!(rust.contains("scores.push(10);"));
        assert!(rust.contains("scores.insert(0, 5);"));
        assert!(rust.contains("let removed = scores.remove(1);"));
        assert!(rust.contains("let second = scores.get(1).cloned().unwrap_or(0);"));
        assert!(rust.contains("let has = scores.contains(&(10));"));
        assert!(rust.contains("let first = scores[0];"));
        assert!(rust.contains("let mut ages: HashMap<String, i64> = HashMap::new();"));
        assert!(rust.contains("ages.insert(\"tony\".to_string(), 48);"));
        assert!(rust.contains("let known = ages.contains_key(&(\"tony\".to_string()));"));
        assert!(rust.contains("let age = ages.get(&(\"tony\".to_string())).cloned().unwrap_or(0);"));
    }

    #[test]
    fn clones_non_copy_fields_and_indexes_when_read() {
        let rust = gen(
            r#"
            hero Profile {
                name: string
                tags: list<string>
                level: int

                mission label(self) -> string {
                    extract "Player: " + self.name
                }

                mission add_tag(self, tag: string) {
                    self.tags.push(tag)
                }

                mission describe(self) -> string {
                    stark first = self.tags[0]
                    stark label = self.name
                    extract label + first + self.name
                }
            }

            mission main() {
                banner p = Profile { name: "Tony", tags: ["hero"], level: 1 }
                banner names = ["a", "b"]
                stark first = names[0]
                names[0] = "z"
                stark upper = names[1].to_uppercase()
                p.add_tag(upper)
                stark label = p.label()
                stark lvl = p.level
                jarvis("{} {} {}", first, lvl, label)
            }
            "#,
        );

        // `label` only reads self, so it takes `&self` and clones the String field.
        assert!(rust.contains("fn label(&self) -> String {"));
        assert!(rust.contains(
            "return format!(\"{}{}\", \"Player: \".to_string(), self.name.clone());"
        ));
        // `add_tag` mutates self.tags, so it takes `&mut self` and pushes through a place.
        assert!(rust.contains("fn add_tag(&mut self, tag: String) {"));
        assert!(rust.contains("self.tags.push(tag);"));
        // Reads of non-Copy place data clone; assignment targets do not.
        assert!(rust.contains("let first = self.tags[0].clone();"));
        assert!(rust.contains("let label = self.name.clone();"));
        assert!(rust.contains(
            "return format!(\"{}{}\", format!(\"{}{}\", label, first), self.name.clone());"
        ));
        assert!(rust.contains(
            "let mut p = Profile { name: \"Tony\".to_string(), tags: vec![\"hero\".to_string()], level: 1 };"
        ));
        assert!(rust.contains(
            "let mut names = vec![\"a\".to_string(), \"b\".to_string()];"
        ));
        assert!(rust.contains("let first = names[0].clone();"));
        assert!(rust.contains("names[0] = \"z\".to_string();"));
        // Method call on an indexed element autoborrows the place; no clone.
        assert!(rust.contains("let upper = names[1].to_uppercase();"));
        // Copy field reads and method calls are left untouched.
        assert!(rust.contains("let lvl = p.level;"));
        assert!(rust.contains("p.add_tag(upper);"));
        assert!(rust.contains("let label = p.label();"));
    }

    #[test]
    fn supports_map_indexing_and_iteration_destructuring() {
        let rust = gen(
            r#"
            mission main() {
                banner ages: map<string, int> = map.new()
                ages.insert("tony", 48)
                stark key = "tony"
                stark age = ages[key]
                ages["tony"] = 49
                ages[key] += 1
                banner total = 0
                patrol (name, value) in ages {
                    jarvis("{} = {}", name, value)
                    total += value
                }
                jarvis("{} {}", age, total)
            }
            "#,
        );
        assert!(rust.contains("let age = ages[&(key)];"));
        assert!(rust.contains("ages[\"tony\"] = 49;"));
        assert!(rust.contains("ages[&(key)] += 1;"));
        assert!(rust.contains("for (name, value) in ages {"));
        assert!(rust.contains("total += value;"));
    }

    #[test]
    fn typed_cerebro_queries_derive_from_row_only_when_referenced() {
        let rust = gen(
            r#"
            assemble http
            assemble sql

            hero Hero { id: int, name: string }
            hero Unused { id: int }

            portal GET "/heroes/:id" (id: int) {
                shield cerebro db.query_one<Hero>("SELECT id, name FROM heroes WHERE id = $1", [id]) as found {
                    extract http.json(found)
                } breach err {
                    extract http.error(404, "missing")
                }
            }

            portal GET "/heroes" {
                shield cerebro db.query_all<Hero>("SELECT id, name FROM heroes") as heroes {
                    extract http.json(heroes)
                } breach err {
                    extract http.error(500, "db error")
                }
            }

            mission main() {
                stark db = sql.connect("DATABASE_URL")
                http.listen(8080)
            }
            "#,
        );
        assert!(rust.contains("#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]\nstruct Hero {"));
        assert!(rust.contains("#[derive(Debug, Clone, Serialize, Deserialize)]\nstruct Unused {"));
        assert!(rust.contains(
            "sqlx::query_as::<_, Hero>(\"SELECT id, name FROM heroes WHERE id = $1\").bind(id).fetch_one(&db).await"
        ));
        assert!(rust.contains(
            "sqlx::query_as::<_, Hero>(\"SELECT id, name FROM heroes\").fetch_all(&db).await"
        ));
        assert!(!rust.contains("__avngr_row_to_json"));
        assert!(rust.contains("Ok(heroes) => {"));
    }

    #[test]
    fn source_map_maps_generated_statement_lines_to_avngr() {
        let source = "mission main() {\n    stark x = 1\n    x = 2\n    jarvis(\"done\")\n}\n";
        let program = crate::parse_source(source, "sample.avngr").unwrap();
        let (rust, map) = generate_rust_with_source_map(&program).unwrap();
        let generated_line = rust
            .lines()
            .position(|line| line.trim() == "x = 2;")
            .expect("assignment line")
            + 1;
        let mapped = map.lookup(generated_line).expect("mapping");
        assert_eq!(mapped.file, "sample.avngr");
        assert_eq!(mapped.line, 3);
    }

    #[test]
    fn converts_values_in_json_typed_slots() {
        let rust = gen(
            r#"
            mission echo(value: json) -> json {
                extract value
            }

            mission label() -> json {
                extract "hello"
            }

            mission main() {
                stark text: json = "hello"
                stark number: json = 42
                stark list = echo([1, 2, 3])
                jarvis("{} {} {}", text, number, list)
            }
            "#,
        );
        assert!(rust.contains(
            "let text: serde_json::Value = serde_json::to_value(\"hello\".to_string()).unwrap_or(serde_json::Value::Null);"
        ));
        assert!(rust.contains(
            "let number: serde_json::Value = serde_json::to_value(42).unwrap_or(serde_json::Value::Null);"
        ));
        assert!(rust.contains(
            "echo(serde_json::to_value(vec![1, 2, 3]).unwrap_or(serde_json::Value::Null))"
        ));
        assert!(rust.contains(
            "return serde_json::to_value(\"hello\".to_string()).unwrap_or(serde_json::Value::Null);"
        ));
    }

    #[test]
    fn supports_json_field_access() {
        let rust = gen(
            r#"
            mission main() {
                stark body: json = null
                stark name = body["name"].as_str()
                stark score = body["score"].as_i64()
                stark ok = body.get("ok").as_bool()
                jarvis("{} {} {}", name, score, ok)
            }
            "#,
        );
        assert!(rust.contains("let body: serde_json::Value = serde_json::Value::Null;"));
        assert!(rust.contains("let name = body[\"name\"].as_str().unwrap_or(\"\").to_string();"));
        assert!(rust.contains("let score = body[\"score\"].as_i64().unwrap_or(0);"));
        assert!(rust.contains("body.get(\"ok\").cloned().unwrap_or(serde_json::Value::Null).as_bool().unwrap_or(false)"));
    }

    #[test]
    fn async_functions_propagate_await_to_callers() {
        let rust = gen(
            r#"
            assemble http
            assemble sql

            mission load() -> int {
                stark db = sql.connect("DATABASE_URL")
                shield cerebro db.exec("DELETE FROM logs") as count {
                    extract count
                } breach err {
                    extract 0
                }
            }

            mission main() {
                stark count = load()
                jarvis("deleted {}", count)
                http.listen(8080)
            }
            "#,
        );
        assert!(rust.contains("async fn load() -> i64 {"));
        assert!(rust.contains("let count = load().await;"));
    }

    #[test]
    fn rejects_missing_main_on_build() {
        let err = gen_err("mission helper() { jarvis(\"hi\") }\n");
        assert!(err.message.contains("no `mission main()` found"));
        // `check` does not require a main.
        let program = crate::parse_source("mission helper() { jarvis(\"hi\") }\n", "test.avngr").unwrap();
        assert!(validate(&program, false).is_ok());
    }

    #[test]
    fn rejects_cerebro_outside_shield() {
        let err = gen_err(
            r#"
            assemble sql
            mission main() {
                stark db = sql.connect("DATABASE_URL")
                stark rows = cerebro db.query_all("SELECT 1")
            }
            "#,
        );
        assert!(err.message.contains("shield"));
        assert_eq!(err.span.unwrap().line, 5);
    }

    #[test]
    fn requires_assemble_modules() {
        let err = gen_err(
            r#"
            mission main() {
                http.listen(8080)
            }
            "#,
        );
        assert!(err.message.contains("assemble http"));

        let err = gen_err(
            r#"
            mission main() {
                stark db = sql.connect("DATABASE_URL")
            }
            "#,
        );
        assert!(err.message.contains("assemble sql"));
    }

    #[test]
    fn rejects_unknown_types_missions_and_fields() {
        let err = gen_err(
            r#"
            mission main() {
                stark x: widget = 1
            }
            "#,
        );
        assert!(err.message.contains("unknown type `widget`"));

        let err = gen_err(
            r#"
            mission main() {
                missing(1)
            }
            "#,
        );
        assert!(err.message.contains("unknown mission `missing`"));

        let err = gen_err(
            r#"
            hero Ghost { id: int }
            mission main() {
                stark g = Ghost { id: 1 }
                jarvis("{}", g.missing)
            }
            "#,
        );
        assert!(err.message.contains("hero `Ghost` has no field `missing`"));
    }

    #[test]
    fn validates_portal_path_params_and_duplicate_routes() {
        let err = gen_err(
            r#"
            assemble http
            portal GET "/users/:id" {
                extract http.json("x")
            }
            mission main() { http.listen(8080) }
            "#,
        );
        assert!(err.message.contains(":id"));

        let err = gen_err(
            r#"
            assemble http
            portal GET "/users" { extract http.json("a") }
            portal GET "/users" { extract http.json("b") }
            mission main() { http.listen(8080) }
            "#,
        );
        assert!(err.message.contains("duplicate portal route"));

        // Parameter names are irrelevant: both routes match GET /users/{param}.
        let err = gen_err(
            r#"
            assemble http
            portal GET "/users/:id" (id: int) { extract http.json(id) }
            portal GET "/users/:name" (name: string) { extract http.json(name) }
            mission main() { http.listen(8080) }
            "#,
        );
        assert!(err.message.contains("duplicate portal route"));
    }

    #[test]
    fn http_listen_must_be_a_standalone_statement() {
        let cases = [
            "assemble http\nmission main() { stark x = http.listen(8080) }\n",
            "assemble http\nmission main() { jarvis(\"{}\", http.listen(8080)) }\n",
            "assemble http\nmission main() { worth true { http.listen(8080) } }\n",
        ];
        let program = crate::parse_source(cases[0], "test.avngr").unwrap();
        let err = validate(&program, false).unwrap_err();
        assert!(err.message.contains("standalone statement"));

        let program = crate::parse_source(cases[1], "test.avngr").unwrap();
        let err = validate(&program, false).unwrap_err();
        assert!(err.message.contains("standalone statement"));

        // A standalone call in a nested block is fine.
        let program = crate::parse_source(cases[2], "test.avngr").unwrap();
        assert!(validate(&program, false).is_ok());
    }

    #[test]
    fn reports_missing_database_pool_with_location() {
        let err = gen_err(
            r#"
            assemble http
            assemble sql
            portal GET "/users" {
                shield cerebro db.query_all("SELECT 1") as rows {
                    extract http.json(rows)
                } breach err {
                    extract http.error(500, "db error")
                }
            }
            mission main() {
                http.listen(8080)
            }
            "#,
        );
        assert!(err.message.contains("no pool named `db` is in scope"));
        assert_eq!(err.span.unwrap().line, 12);
    }

    #[test]
    fn generates_break_and_continue_in_loops() {
        let rust = gen(
            r#"
            mission main() {
                banner total = 0
                patrol score in [1, 2, 3, 4] {
                    worth score == 2 {
                        continue
                    }
                    worth score == 4 {
                        break
                    }
                    total += score
                }
                endgame total < 10 {
                    total += 1
                    worth total == 5 {
                        break
                    }
                }
                jarvis("{}", total)
            }
            "#,
        );
        assert!(rust.contains("if score == 2 {\n            continue;\n        }"));
        assert!(rust.contains("if score == 4 {\n            break;\n        }"));
        assert!(rust.contains("if total == 5 {\n            break;\n        }"));
        assert!(rust.contains("total += score;"));
    }

    #[test]
    fn rejects_break_and_continue_outside_loops() {
        let err = gen_err("mission main() {\n    break\n}\n");
        assert!(err.message.contains("`break` can only be used inside"));
        assert_eq!(err.span.unwrap().line, 2);

        let err = gen_err("mission main() {\n    continue\n}\n");
        assert!(err.message.contains("`continue` can only be used inside"));
        assert_eq!(err.span.unwrap().line, 2);

        // Nested inside an `if` that is itself inside a loop is allowed.
        let rust = gen(
            r#"
            mission main() {
                endgame false {
                    worth true {
                        continue
                    }
                    break
                }
            }
            "#,
        );
        assert!(rust.contains("continue;"));
        assert!(rust.contains("break;"));
    }

    #[test]
    fn interpolates_identifiers_in_string_literals() {
        let rust = gen(
            r#"
            mission main() {
                stark name = "Tony"
                banner score = 42
                stark greeting = "Hello, {name}! Score: {score}"
                stark escaped = "{{literal}} {name}"
                jarvis("greeting = {greeting}")
                jarvis("{name} scored {score}")
                jarvis("plain {}", name)
            }
            "#,
        );
        assert!(rust.contains(
            "let greeting = format!(\"Hello, {}! Score: {}\", name, score);"
        ));
        assert!(rust.contains("let escaped = format!(\"{{literal}} {}\", name);"));
        assert!(rust.contains("println!(\"{}\", format!(\"greeting = {}\", greeting));"));
        assert!(rust.contains("println!(\"{}\", format!(\"{} scored {}\", name, score));"));
        assert!(rust.contains("println!(\"plain {}\", name);"));
    }

    #[test]
    fn parse_interpolation_handles_braces_and_plain_strings() {
        assert_eq!(parse_interpolation("no placeholders"), None);
        assert_eq!(parse_interpolation("{}"), None);
        assert_eq!(parse_interpolation("{{name}}"), None);
        assert_eq!(parse_interpolation("{not an ident}"), None);
        assert_eq!(
            parse_interpolation("Hi {name}, {{literal}} {score}"),
            Some((
                "Hi {}, {{literal}} {}".to_string(),
                vec!["name".to_string(), "score".to_string()]
            ))
        );
        assert_eq!(
            parse_interpolation("{a} {a}"),
            Some(("{} {}".to_string(), vec!["a".to_string(), "a".to_string()]))
        );
        assert_eq!(
            parse_interpolation("brace { and } stay {name}"),
            Some(("brace {{ and }} stay {}".to_string(), vec!["name".to_string()]))
        );
    }

    #[test]
    fn interpolation_works_in_string_helpers_and_json_keys() {
        let rust = gen(
            r#"
            mission main() {
                stark key = "name"
                stark parts = ["a", "b"]
                stark joined = parts.join("{key}-")
                stark body: json = null
                stark value = body.get("{key}").as_str()
                stark has = "hello".starts_with("{key}")
                jarvis("{} {} {}", joined, value, has)
            }
            "#,
        );
        assert!(rust.contains("let joined = parts.join((format!(\"{}-\", key)).as_str());"));
        assert!(rust.contains(
            "let value = body.get(&(format!(\"{}\", key))).cloned().unwrap_or(serde_json::Value::Null).as_str()"
        ));
        assert!(rust.contains(
            "\"hello\".to_string().starts_with((format!(\"{}\", key)).as_str())"
        ));
    }

    #[test]
    fn interpolation_skips_format_sql_and_configuration_literals() {
        let rust = gen(
            r#"
            assemble http
            assemble sql

            portal GET "/users/:id" (id: int) {
                shield cerebro db.query_one("SELECT '{raw}' FROM users WHERE id = $1", [id]) as row {
                    extract http.json("{id}")
                } breach err {
                    extract http.error(404, "missing user {id}")
                }
            }

            mission main() {
                stark name = "dev"
                stark db = sql.connect("DB_{name}")
                jarvis("raw format {name} {}", name)
                http.listen(8080)
            }
            "#,
        );
        assert!(rust.contains("sqlx::query(\"SELECT '{raw}' FROM users WHERE id = $1\")"));
        assert!(rust.contains("__avngr_sql_connect(\"DB_{name}\").await"));
        assert!(rust.contains("println!(\"raw format {name} {}\", name);"));
        assert!(rust.contains("return __avngr_http_json(format!(\"{}\", id));"));
        assert!(rust.contains("return __avngr_http_error(404, format!(\"missing user {}\", id));"));
        assert!(rust.contains(".route(\"/users/{id}\", get(__avngr_portal_get_users_id))"));
    }

    #[test]
    fn generates_typed_and_map_query_extractors() {
        let rust = gen(
            r#"
            assemble http
            assemble sql

            hero User { id: int, name: string }

            portal GET "/users/:id" (id: int, verbose: bool) {
                shield cerebro db.query_one("SELECT id, name FROM users WHERE id = $1", [id]) as user {
                    extract http.json(user)
                } breach err {
                    extract http.error(404, "missing")
                }
            }

            portal POST "/users/:id" (id: int, payload: User) query (dry_run: bool, limit: int) {
                extract http.json(dry_run)
            }

            portal GET "/search" query {
                extract http.json(query.get("q").cloned().unwrap_or("all"))
            }

            mission main() {
                stark db = sql.connect("DATABASE_URL")
                http.listen(8080)
            }
            "#,
        );

        assert!(rust.contains("use axum::{"));
        assert!(rust.contains("extract::{Path, Query, State},"));
        assert!(rust.contains("use std::collections::HashMap;"));

        assert!(rust.contains("#[derive(Debug, serde::Deserialize)]"));
        assert!(rust.contains("struct __AvngrQueryGetUsersId {\n    verbose: bool,\n}"));
        assert!(rust.contains("Path(id): Path<i64>,"));
        assert!(rust.contains("Query(__avngr_query): Query<__AvngrQueryGetUsersId>,"));
        assert!(rust.contains("let verbose = __avngr_query.verbose;"));

        assert!(rust.contains(
            "struct __AvngrQueryPostUsersId {\n    dry_run: bool,\n    limit: i64,\n}"
        ));
        let post_sig = rust
            .split("async fn __avngr_portal_post_users_id(")
            .nth(1)
            .expect("post handler should be generated");
        let query_pos = post_sig.find("Query(__avngr_query)").unwrap();
        let json_pos = post_sig.find("Json(payload)").unwrap();
        assert!(query_pos < json_pos, "Query must come before the JSON body extractor");
        assert!(rust.contains("let dry_run = __avngr_query.dry_run;"));
        assert!(rust.contains("let limit = __avngr_query.limit;"));

        assert!(rust.contains("Query(query): Query<HashMap<String, String>>,"));
        assert!(rust.contains(
            "__avngr_http_json(query.get(&(\"q\".to_string())).cloned().unwrap_or(\"all\".to_string()))"
        ));
    }

    #[test]
    fn cors_and_dotenv_are_conditional() {
        let with_features = gen(
            r#"
            assemble http
            assemble sql

            portal GET "/ping" {
                extract http.json("pong")
            }

            mission main() {
                http.cors()
                stark db = sql.connect("DATABASE_URL")
                http.listen(8080)
            }
            "#,
        );
        assert!(with_features.contains(
            "async fn main() {\n    dotenvy::dotenv().ok();\n    let db = __avngr_sql_connect(\"DATABASE_URL\").await;"
        ));
        assert!(with_features.contains(".route(\"/ping\", get(__avngr_portal_get_ping))"));
        assert!(with_features.contains(".layer(tower_http::cors::CorsLayer::permissive())"));
        assert!(!with_features.contains("http.cors();"));

        let plain = gen(
            r#"
            assemble http

            portal GET "/ping" {
                extract http.json("pong")
            }

            mission main() {
                http.listen(8080)
            }
            "#,
        );
        assert!(!plain.contains("dotenvy::"));
        assert!(!plain.contains("CorsLayer"));
        assert!(!plain.contains(".layer("));

        let sql_project = gen(
            r#"
            assemble sql

            mission main() {
                stark db = sql.connect("DATABASE_URL")
            }
            "#,
        );
        assert!(sql_project.contains("dotenvy::dotenv().ok();"));
        assert!(!sql_project.contains("CorsLayer"));
    }

    #[test]
    fn validates_query_parameters_and_cors_usage() {
        let err = gen_err(
            r#"
            assemble http

            portal GET "/users" query (ids: list<int>) {
                extract http.json("ok")
            }

            mission main() { http.listen(8080) }
            "#,
        );
        assert!(err.message.contains("unsupported type `list<int>`"));

        let err = gen_err(
            r#"
            assemble http

            portal GET "/users/:id" (id: int) query (id: string) {
                extract http.json(id)
            }

            mission main() { http.listen(8080) }
            "#,
        );
        assert!(err.message.contains("duplicate parameter `id`"));

        let err = gen_err(
            r#"
            assemble http

            portal GET "/users" (q: string) query {
                extract http.json(q)
            }

            mission main() { http.listen(8080) }
            "#,
        );
        assert!(err.message.contains("cannot combine the bare `query` map"));

        let err = gen_err(
            r#"
            mission main() {
                http.cors()
            }
            "#,
        );
        assert!(err.message.contains("`http` is not imported"));

        let err = gen_err(
            r#"
            assemble http

            mission main() {
                http.cors(1)
                http.listen(8080)
            }
            "#,
        );
        assert!(err.message.contains("http.cors expects 0 argument"));

        let err = gen_err(
            r#"
            assemble http

            mission main() {
                stark enabled = http.cors()
                http.listen(8080)
            }
            "#,
        );
        assert!(err.message.contains("http.cors can only be used as a standalone statement"));
    }

    #[test]
    fn local_imports_are_merged() {
        // Build an in-memory merged program: parse both files and concatenate,
        // mirroring what the loader does.
        let lib = crate::parse_source(
            "mission double(n: int) -> int { extract n * 2 }\n",
            "lib.avngr",
        )
        .unwrap();
        let mut main_prog = crate::parse_source(
            "assemble \"./lib.avngr\"\nmission main() { jarvis(\"{}\", double(21)) }\n",
            "main.avngr",
        )
        .unwrap();
        main_prog.missions.extend(lib.missions);
        let rust = generate_rust(&main_prog).unwrap();
        assert!(rust.contains("fn double(n: i64) -> i64 {"));
        assert!(rust.contains("double(21)"));
        // Local imports do not emit a Rust `use` statement.
        assert!(!rust.contains("lib.avngr"));
    }
}
