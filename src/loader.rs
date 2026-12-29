//! Loads an AVNGR source file together with its local `.avngr` imports,
//! parses every file, and merges them into a single [`Program`].
//!
//! Local imports may be namespaced with `as alias`. Definitions from a
//! namespaced file are stored under canonical names such as `auth.User` and
//! `auth.verify`, and references inside that file are qualified as well.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::ast::*;
use crate::error::{CompileError, Result, Span};
use crate::lexer::{self, Token, TokenKind};
use crate::parser;

pub struct LoadedProgram {
    /// Merged program (root file first, then imported files in import order).
    pub program: Program,
    /// Source text keyed by the display path used in spans.
    pub sources: HashMap<String, String>,
}

/// Load, lex, parse and merge `path` (plus any local imports).
///
/// `display` is the path used in spans and diagnostics (usually the path as
/// typed by the user on the command line).
pub fn load_file(path: &Path, display: &str) -> Result<LoadedProgram> {
    let mut loader = Loader {
        units: Vec::new(),
        visited: HashSet::new(),
        active: Vec::new(),
        sources: HashMap::new(),
    };
    loader.load_recursive(path, display, Vec::new())?;

    // Collect every possible hero name, both unqualified (for files that refer
    // to their own heroes) and namespaced (for `auth.User` struct literals in
    // importers), so the parser can distinguish struct literals from blocks.
    let mut hero_names = HashSet::new();
    for unit in &loader.units {
        for name in parser::collect_hero_names(&unit.tokens) {
            hero_names.insert(name.clone());
            hero_names.insert(qualify(&unit.namespace, &name));
        }
    }

    let mut program = Program::new();
    let mut hero_spans: HashMap<String, Span> = HashMap::new();
    let mut mission_spans: HashMap<String, Span> = HashMap::new();

    for unit in &loader.units {
        let mut parsed =
            parser::parse_program(unit.tokens.clone(), &unit.display, hero_names.clone())?;

        let own_heroes: HashMap<String, String> = parsed
            .heroes
            .iter()
            .map(|hero| (hero.name.clone(), qualify(&unit.namespace, &hero.name)))
            .collect();
        let own_missions: HashMap<String, String> = parsed
            .missions
            .iter()
            .map(|mission| {
                (
                    mission.name.clone(),
                    qualify(&unit.namespace, &mission.name),
                )
            })
            .collect();
        let mut aliases: HashMap<String, String> = HashMap::new();
        for import in &parsed.imports {
            if let Import::Local {
                alias: Some(alias), ..
            } = import
            {
                aliases.insert(alias.clone(), qualify(&unit.namespace, alias));
            }
        }
        let ctx = RewriteCtx {
            own_heroes,
            own_missions,
            aliases,
        };

        for hero in &mut parsed.heroes {
            rewrite_hero(hero, &ctx);
        }
        for mission in &mut parsed.missions {
            rewrite_mission(mission, &ctx);
        }
        for portal in &mut parsed.portals {
            rewrite_portal(portal, &ctx);
        }

        program.imports.extend(parsed.imports);

        for hero in parsed.heroes {
            register_name(&mut hero_spans, &hero.name, &hero.span, "hero")?;
            program.heroes.push(hero);
        }
        for mission in parsed.missions {
            register_name(&mut mission_spans, &mission.name, &mission.span, "mission")?;
            program.missions.push(mission);
        }
        for portal in parsed.portals {
            program.portals.push(portal);
        }
    }

    Ok(LoadedProgram {
        program,
        sources: loader.sources,
    })
}

fn register_name(
    seen: &mut HashMap<String, Span>,
    name: &str,
    span: &Span,
    kind: &str,
) -> Result<()> {
    if let Some(previous) = seen.get(name) {
        return Err(CompileError::new(
            span.clone(),
            format!(
                "duplicate {kind} `{name}` (first defined at {}:{}:{})",
                previous.file, previous.line, previous.col
            ),
        ));
    }
    seen.insert(name.to_string(), span.clone());
    Ok(())
}

fn qualify(namespace: &[String], name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{}.{}", namespace.join("."), name)
    }
}

// ---------------------------------------------------------------------------
// AST qualification for namespaced imports
// ---------------------------------------------------------------------------

struct RewriteCtx {
    own_heroes: HashMap<String, String>,
    own_missions: HashMap<String, String>,
    aliases: HashMap<String, String>,
}

impl RewriteCtx {
    fn resolve_alias_path(&self, path: &str) -> Option<String> {
        let (first, rest) = path.split_once('.')?;
        self.aliases
            .get(first)
            .map(|prefix| format!("{prefix}.{rest}"))
    }

    fn rewrite_type(&self, ty: &Type) -> Type {
        match ty {
            Type::List(inner) => Type::List(Box::new(self.rewrite_type(inner))),
            Type::Map(key, value) => Type::Map(
                Box::new(self.rewrite_type(key)),
                Box::new(self.rewrite_type(value)),
            ),
            Type::Named(name) => {
                if let Some(canonical) = self.own_heroes.get(name) {
                    Type::Named(canonical.clone())
                } else if let Some(resolved) = self.resolve_alias_path(name) {
                    Type::Named(resolved)
                } else {
                    Type::Named(name.clone())
                }
            }
            other => other.clone(),
        }
    }
}

fn rewrite_hero(hero: &mut Hero, ctx: &RewriteCtx) {
    if let Some(canonical) = ctx.own_heroes.get(&hero.name) {
        hero.name = canonical.clone();
    }
    for field in &mut hero.fields {
        field.ty = ctx.rewrite_type(&field.ty);
    }
    for method in &mut hero.methods {
        rewrite_mission(method, ctx);
    }
}

fn rewrite_mission(mission: &mut Mission, ctx: &RewriteCtx) {
    if let Some(canonical) = ctx.own_missions.get(&mission.name) {
        mission.name = canonical.clone();
    }
    for param in &mut mission.params {
        if !param.is_self {
            param.ty = ctx.rewrite_type(&param.ty);
        }
    }
    mission.ret = ctx.rewrite_type(&mission.ret);
    rewrite_block(&mut mission.body, ctx);
}

fn rewrite_portal(portal: &mut Portal, ctx: &RewriteCtx) {
    for param in &mut portal.params {
        param.ty = ctx.rewrite_type(&param.ty);
    }
    for param in &mut portal.query_params {
        param.ty = ctx.rewrite_type(&param.ty);
    }
    rewrite_block(&mut portal.body, ctx);
}

fn rewrite_block(block: &mut Block, ctx: &RewriteCtx) {
    for stmt in &mut block.stmts {
        rewrite_stmt(stmt, ctx);
    }
}

fn rewrite_stmt(stmt: &mut Stmt, ctx: &RewriteCtx) {
    match stmt {
        Stmt::Let { ty, value, .. } => {
            if let Some(ty) = ty {
                *ty = ctx.rewrite_type(ty);
            }
            rewrite_expr(value, ctx);
        }
        Stmt::Print { args, .. } => {
            for arg in args {
                rewrite_expr(arg, ctx);
            }
        }
        Stmt::Return { value, .. } => {
            if let Some(value) = value {
                rewrite_expr(value, ctx);
            }
        }
        Stmt::If {
            cond,
            then_block,
            else_branch,
            ..
        } => {
            rewrite_expr(cond, ctx);
            rewrite_block(then_block, ctx);
            match else_branch {
                Some(ElseBranch::Block(block)) => rewrite_block(block, ctx),
                Some(ElseBranch::If(inner)) => rewrite_stmt(inner, ctx),
                None => {}
            }
        }
        Stmt::For { iter, body, .. } => {
            rewrite_expr(iter, ctx);
            rewrite_block(body, ctx);
        }
        Stmt::While { cond, body, .. } => {
            rewrite_expr(cond, ctx);
            rewrite_block(body, ctx);
        }
        Stmt::Break { .. } | Stmt::Continue { .. } => {}
        Stmt::Shield {
            expr,
            ok_body,
            err_body,
            ..
        } => {
            rewrite_expr(expr, ctx);
            rewrite_block(ok_body, ctx);
            rewrite_block(err_body, ctx);
        }
        Stmt::Expr { expr, .. } => rewrite_expr(expr, ctx),
    }
}

fn rewrite_expr(expr: &mut Expr, ctx: &RewriteCtx) {
    match &mut expr.kind {
        ExprKind::Ident(name) => {
            if let Some(canonical) = ctx.own_missions.get(name) {
                *name = canonical.clone();
            }
        }
        ExprKind::ListLit(items) => {
            for item in items {
                rewrite_expr(item, ctx);
            }
        }
        ExprKind::StructLit { name, fields } => {
            if let Some(canonical) = ctx.own_heroes.get(name) {
                *name = canonical.clone();
            } else if let Some(resolved) = ctx.resolve_alias_path(name) {
                *name = resolved;
            }
            for field in fields {
                rewrite_expr(&mut field.value, ctx);
            }
        }
        ExprKind::Unary { expr, .. } => rewrite_expr(expr, ctx),
        ExprKind::Binary { left, right, .. } => {
            rewrite_expr(left, ctx);
            rewrite_expr(right, ctx);
        }
        ExprKind::Assign { target, value, .. } => {
            rewrite_expr(target, ctx);
            rewrite_expr(value, ctx);
        }
        ExprKind::Call { callee, args } => {
            for arg in args {
                rewrite_expr(arg, ctx);
            }
            if let Some(canonical) = ctx.own_missions.get(callee) {
                *callee = canonical.clone();
            } else if let Some(resolved) = ctx.resolve_alias_path(callee) {
                *callee = resolved;
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            for arg in args.iter_mut() {
                rewrite_expr(arg, ctx);
            }
            if let ExprKind::Ident(first) = &receiver.kind {
                if let Some(prefix) = ctx.aliases.get(first) {
                    // `alias.verify(...)` is a namespaced mission call, not a
                    // method call on a local variable.
                    let callee = format!("{prefix}.{method}");
                    let call_args = std::mem::take(args);
                    expr.kind = ExprKind::Call {
                        callee,
                        args: call_args,
                    };
                    return;
                }
            }
            rewrite_expr(receiver, ctx);
            if let ExprKind::Ident(name) = &mut receiver.kind {
                if let Some(canonical) = ctx.own_heroes.get(name) {
                    // `User.new(...)` inside a namespaced file.
                    *name = canonical.clone();
                }
            }
        }
        ExprKind::Field { receiver, field } => {
            if let ExprKind::Ident(first) = &receiver.kind {
                if let Some(prefix) = ctx.aliases.get(first) {
                    // `auth.User` in a static call receiver.
                    let qualified = format!("{prefix}.{field}");
                    expr.kind = ExprKind::Ident(qualified);
                    return;
                }
            }
            rewrite_expr(receiver, ctx);
        }
        ExprKind::Index { receiver, index } => {
            rewrite_expr(receiver, ctx);
            rewrite_expr(index, ctx);
        }
        ExprKind::Cerebro {
            type_arg,
            query,
            params,
            ..
        } => {
            if let Some(ty) = type_arg {
                *ty = ctx.rewrite_type(ty);
            }
            rewrite_expr(query, ctx);
            for param in params {
                rewrite_expr(param, ctx);
            }
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Bool(_)
        | ExprKind::Str(_)
        | ExprKind::Null => {}
    }
}

// ---------------------------------------------------------------------------
// Filesystem loading
// ---------------------------------------------------------------------------

struct Unit {
    display: String,
    tokens: Vec<Token>,
    namespace: Vec<String>,
}

struct Loader {
    units: Vec<Unit>,
    visited: HashSet<(PathBuf, Vec<String>)>,
    active: Vec<PathBuf>,
    sources: HashMap<String, String>,
}

impl Loader {
    fn load_recursive(
        &mut self,
        fs_path: &Path,
        display: &str,
        namespace: Vec<String>,
    ) -> Result<()> {
        let canonical = fs::canonicalize(fs_path)
            .map_err(|err| CompileError::plain(format!("cannot read `{display}`: {err}")))?;
        // Already loaded under this namespace, or a cycle in the active stack.
        if self.active.contains(&canonical) {
            return Ok(());
        }
        if !self.visited.insert((canonical.clone(), namespace.clone())) {
            return Ok(());
        }

        let source = fs::read_to_string(fs_path)
            .map_err(|err| CompileError::plain(format!("cannot read `{display}`: {err}")))?;
        self.sources.insert(display.to_string(), source.clone());

        let tokens = lexer::lex(&source, display)?;

        // Find local module imports: assemble "./file.avngr" [as alias]
        let local_imports = scan_local_imports(&tokens);

        self.units.push(Unit {
            display: display.to_string(),
            tokens,
            namespace: namespace.clone(),
        });

        self.active.push(canonical);
        let base_dir = fs_path.parent().unwrap_or_else(|| Path::new(""));
        for (relative, alias, span) in local_imports {
            let relative_path = Path::new(&relative);
            let child = if relative_path.is_absolute() {
                clean_path(relative_path)
            } else {
                clean_path(&base_dir.join(relative_path))
            };
            if !child.is_file() {
                self.active.pop();
                return Err(CompileError::new(
                    span,
                    format!(
                        "cannot find module `{relative}` (looked for `{}`)",
                        child.display()
                    ),
                ));
            }
            let mut child_namespace = namespace.clone();
            if let Some(alias) = alias {
                child_namespace.push(alias);
            }
            let child_display = child.to_string_lossy().into_owned();
            self.load_recursive(&child, &child_display, child_namespace)?;
        }
        self.active.pop();

        Ok(())
    }
}

fn scan_local_imports(tokens: &[Token]) -> Vec<(String, Option<String>, Span)> {
    let mut imports = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].kind == TokenKind::Assemble {
            if let Some(Token {
                kind: TokenKind::Str(relative),
                span,
            }) = tokens.get(i + 1)
            {
                if relative.ends_with(".avngr") {
                    let alias = match (tokens.get(i + 2), tokens.get(i + 3)) {
                        (
                            Some(Token {
                                kind: TokenKind::As,
                                ..
                            }),
                            Some(Token {
                                kind: TokenKind::Ident(alias),
                                ..
                            }),
                        ) => Some(alias.clone()),
                        _ => None,
                    };
                    imports.push((relative.clone(), alias, span.clone()));
                }
            }
        }
        i += 1;
    }
    imports
}

/// Lexically normalize `.` and `..` components without touching the filesystem.
fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> TempDir {
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "avngr-loader-test-{}-{}-{}",
                std::process::id(),
                label,
                id
            ));
            fs::create_dir_all(&path).unwrap();
            TempDir { path }
        }

        fn write(&self, name: &str, contents: &str) -> String {
            let file = self.path.join(name);
            fs::write(&file, contents).unwrap();
            file.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn loads_local_imports_and_merges_definitions() {
        let dir = TempDir::new("merge");
        let lib = dir.write(
            "lib.avngr",
            "mission double(n: int) -> int { extract n * 2 }\nhero Point { x: int }\n",
        );
        let main = dir.write(
            "main.avngr",
            "assemble \"./lib.avngr\"\nmission main() { jarvis(\"{}\", double(21)) }\n",
        );

        let loaded = load_file(Path::new(&main), &main).unwrap();
        let mission_names: Vec<&str> = loaded
            .program
            .missions
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(mission_names, vec!["main", "double"]);
        assert_eq!(loaded.program.heroes.len(), 1);
        assert_eq!(loaded.program.heroes[0].name, "Point");
        assert!(matches!(
            loaded.program.imports[0],
            crate::ast::Import::Local { alias: None, .. }
        ));
        assert!(loaded.program.missions[0].span.file.ends_with("main.avngr"));
        assert!(loaded.program.missions[1].span.file.ends_with("lib.avngr"));
        assert!(loaded.sources.contains_key(&main));
        assert!(loaded.sources.contains_key(&lib));
    }

    #[test]
    fn cyclic_imports_are_loaded_once() {
        let dir = TempDir::new("cycle");
        let a = dir.write(
            "a.avngr",
            "assemble \"./b.avngr\"\nmission from_a() { jarvis(\"a\") }\nmission main() { from_a() }\n",
        );
        dir.write(
            "b.avngr",
            "assemble \"./a.avngr\"\nmission from_b() { jarvis(\"b\") }\n",
        );

        let loaded = load_file(Path::new(&a), &a).unwrap();
        let mission_names: Vec<&str> = loaded
            .program
            .missions
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(mission_names, vec!["from_a", "main", "from_b"]);
    }

    #[test]
    fn reports_missing_local_import_at_the_import_line() {
        let dir = TempDir::new("missing");
        let main = dir.write(
            "main.avngr",
            "// header\nassemble \"./nope.avngr\"\nmission main() { jarvis(\"hi\") }\n",
        );

        let err = load_file(Path::new(&main), &main).err().unwrap();
        assert!(err.message.contains("cannot find module `./nope.avngr`"));
        let span = err.span.unwrap();
        assert_eq!(span.line, 2);
        assert!(span.file.ends_with("main.avngr"));
    }

    #[test]
    fn rejects_duplicate_definitions_across_files() {
        let dir = TempDir::new("duplicate");
        dir.write("lib.avngr", "mission twice() -> int { extract 1 }\n");
        dir.write(
            "a.avngr",
            "assemble \"./lib.avngr\"\nmission twice() -> int { extract 2 }\nmission main() { jarvis(\"{}\", twice()) }\n",
        );
        let a = dir.path.join("a.avngr");
        let display = a.to_string_lossy().into_owned();

        let err = load_file(&a, &display).err().unwrap();
        assert!(
            err.message.contains("duplicate mission `twice`"),
            "{}",
            err.message
        );
        assert!(err.message.contains("first defined at"));
    }

    #[test]
    fn missing_root_file_is_reported_plainly() {
        let err = load_file(
            Path::new("definitely_missing_avngr_file.avngr"),
            "definitely_missing_avngr_file.avngr",
        )
        .err()
        .unwrap();
        assert!(err.message.contains("cannot read"));
        assert!(err.span.is_none());
    }

    #[test]
    fn aliased_imports_are_namespaced_without_collisions() {
        let dir = TempDir::new("namespaced");
        dir.write(
            "auth.avngr",
            "hero User { id: int }\nmission verify(token: string) -> bool { extract token == \"ok\" }\n",
        );
        dir.write(
            "billing.avngr",
            "hero User { total: int }\nmission verify(amount: int) -> bool { extract amount > 0 }\n",
        );
        let main = dir.write(
            "main.avngr",
            r#"
assemble "./auth.avngr" as auth
assemble "./billing.avngr" as billing

mission main() {
    stark a = auth.User { id: 1 }
    stark b = billing.User { total: 2 }
    stark ok = auth.verify("ok")
    stark paid = billing.verify(b.total)
    jarvis("{} {} {}", a.id, ok, paid)
}
"#,
        );

        let loaded = load_file(Path::new(&main), &main).unwrap();
        let hero_names: Vec<&str> = loaded
            .program
            .heroes
            .iter()
            .map(|h| h.name.as_str())
            .collect();
        assert!(hero_names.contains(&"auth.User"));
        assert!(hero_names.contains(&"billing.User"));
        let mission_names: Vec<&str> = loaded
            .program
            .missions
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert!(mission_names.contains(&"auth.verify"));
        assert!(mission_names.contains(&"billing.verify"));
        assert!(mission_names.contains(&"main"));

        let imports: Vec<Option<&str>> = loaded
            .program
            .imports
            .iter()
            .filter_map(|i| match i {
                Import::Local { alias, .. } => Some(alias.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(imports, vec![Some("auth"), Some("billing")]);

        let rust = crate::codegen::generate_rust(&loaded.program).unwrap();
        assert!(rust.contains("struct AuthUser"));
        assert!(rust.contains("struct BillingUser"));
        assert!(rust.contains("fn auth_verify"));
        assert!(rust.contains("fn billing_verify"));
    }

    #[test]
    fn namespaced_imports_rewrite_internal_references() {
        let dir = TempDir::new("namespaced-internal");
        dir.write(
            "helpers.avngr",
            r#"
hero Item { value: int }
mission make(value: int) -> Item {
    extract Item { value: helper(value) }
}
mission helper(n: int) -> int { extract n + 1 }
"#,
        );
        let main = dir.write(
            "main.avngr",
            r#"
assemble "./helpers.avngr" as h
mission main() {
    stark item = h.make(1)
    jarvis("{}", item.value)
}
"#,
        );
        let loaded = load_file(Path::new(&main), &main).unwrap();
        let make = loaded
            .program
            .missions
            .iter()
            .find(|m| m.name == "h.make")
            .unwrap();
        match &make.body.stmts[0] {
            Stmt::Return {
                value:
                    Some(Expr {
                        kind: ExprKind::StructLit { name, fields },
                        ..
                    }),
                ..
            } => {
                assert_eq!(name, "h.Item");
                assert!(matches!(
                    fields[0].value.kind,
                    ExprKind::Call { ref callee, .. } if callee == "h.helper"
                ));
            }
            other => panic!("unexpected make body: {other:?}"),
        }
    }
}
