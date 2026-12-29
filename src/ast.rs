//! Abstract syntax tree for AVNGR.

use crate::error::Span;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// An AVNGR type.
///
/// `Pool` and `Response` are internal helper types used only by the compiler.
/// They cannot be written in source code, but may show up during type
/// inference inside codegen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Int,
    Float,
    Bool,
    String,
    Json,
    List(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Named(String),
    Unit,
    /// Internal: a `sqlx::PgPool` returned by `sql.connect(...)`.
    Pool,
    /// Internal: an Axum HTTP response returned by the `http.*` helpers.
    Response,
}

impl Type {
    pub fn is_unit(&self) -> bool {
        matches!(self, Type::Unit)
    }

    /// Human readable AVNGR name (used in diagnostics).
    pub fn display_name(&self) -> String {
        match self {
            Type::Int => "int".to_string(),
            Type::Float => "float".to_string(),
            Type::Bool => "bool".to_string(),
            Type::String => "string".to_string(),
            Type::Json => "json".to_string(),
            Type::List(inner) => format!("list<{}>", inner.display_name()),
            Type::Map(k, v) => format!("map<{}, {}>", k.display_name(), v.display_name()),
            Type::Named(name) => name.clone(),
            Type::Unit => "void".to_string(),
            Type::Pool => "PgPool".to_string(),
            Type::Response => "Response".to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Program & top-level items
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub imports: Vec<Import>,
    pub heroes: Vec<Hero>,
    pub missions: Vec<Mission>,
    pub portals: Vec<Portal>,
}

impl Program {
    pub fn new() -> Self {
        Program {
            imports: Vec::new(),
            heroes: Vec::new(),
            missions: Vec::new(),
            portals: Vec::new(),
        }
    }

    pub fn has_import(&self, import: &Import) -> bool {
        self.imports.iter().any(|i| i.kind() == import.kind())
    }
}

impl Default for Program {
    fn default() -> Self {
        Program::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    Http(Span),
    Sql(Span),
    Local {
        path: String,
        alias: Option<String>,
        span: Span,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
    Http,
    Sql,
    Local,
}

impl Import {
    pub fn kind(&self) -> ImportKind {
        match self {
            Import::Http(_) => ImportKind::Http,
            Import::Sql(_) => ImportKind::Sql,
            Import::Local { .. } => ImportKind::Local,
        }
    }

    pub fn span(&self) -> &Span {
        match self {
            Import::Http(span) => span,
            Import::Sql(span) => span,
            Import::Local { span, .. } => span,
        }
    }
}

/// `hero Name { fields... mission methods... }` — a struct plus its impl block.
#[derive(Debug, Clone, PartialEq)]
pub struct Hero {
    pub name: String,
    pub fields: Vec<Field>,
    pub methods: Vec<Mission>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    pub is_self: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mission {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Type,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
}

impl HttpMethod {
    pub fn from_ident(name: &str) -> Option<Self> {
        match name {
            "GET" => Some(HttpMethod::Get),
            "POST" => Some(HttpMethod::Post),
            "PUT" => Some(HttpMethod::Put),
            "DELETE" => Some(HttpMethod::Delete),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Delete => "DELETE",
        }
    }

    /// Name of the matching `axum::routing` function.
    pub fn axum_fn(&self) -> &'static str {
        match self {
            HttpMethod::Get => "get",
            HttpMethod::Post => "post",
            HttpMethod::Put => "put",
            HttpMethod::Delete => "delete",
        }
    }
}

/// `portal GET "/users/:id" (id: int) query (verbose: bool) { ... }`
#[derive(Debug, Clone, PartialEq)]
pub struct Portal {
    pub method: HttpMethod,
    pub path: String,
    /// Path and JSON body parameters.
    pub params: Vec<Param>,
    /// Typed URL query parameters exposed through `axum::extract::Query`.
    pub query_params: Vec<Param>,
    /// Bare `query` clause: expose all query pairs as `query: map<string, string>`.
    pub query_map: bool,
    pub body: Block,
    pub span: Span,
}

// ---------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElseBranch {
    Block(Block),
    If(Box<Stmt>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `stark name = value` / `banner name = value`
    Let {
        mutable: bool,
        name: String,
        ty: Option<Type>,
        value: Expr,
        span: Span,
    },
    /// `jarvis("fmt", args...)` or `jarvis expr`
    Print {
        format: Option<String>,
        args: Vec<Expr>,
        span: Span,
    },
    /// `extract expr`
    Return {
        value: Option<Expr>,
        span: Span,
    },
    /// `worth cond { } snap { }` / `snap worth cond { }`
    If {
        cond: Expr,
        then_block: Block,
        else_branch: Option<ElseBranch>,
        span: Span,
    },
    /// `patrol x in list { }` or `patrol (key, value) in map { }`.
    ///
    /// For destructuring loops `var` is the key variable and `value_var` is
    /// `Some(value_name)`.
    For {
        var: String,
        value_var: Option<String>,
        iter: Expr,
        body: Block,
        span: Span,
    },
    /// `endgame cond { }`
    While {
        cond: Expr,
        body: Block,
        span: Span,
    },
    /// `break` — exit the innermost enclosing loop.
    Break {
        span: Span,
    },
    /// `continue` — skip to the next iteration of the innermost enclosing loop.
    Continue {
        span: Span,
    },
    /// `shield expr as ok { } breach err { }`
    Shield {
        expr: Expr,
        ok_name: String,
        ok_body: Block,
        err_name: String,
        err_body: Block,
        span: Span,
    },
    /// Any expression used as a statement (usually a call or assignment).
    Expr {
        expr: Expr,
        span: Span,
    },
}

impl Stmt {
    pub fn span(&self) -> &Span {
        match self {
            Stmt::Let { span, .. }
            | Stmt::Print { span, .. }
            | Stmt::Return { span, .. }
            | Stmt::If { span, .. }
            | Stmt::For { span, .. }
            | Stmt::While { span, .. }
            | Stmt::Break { span }
            | Stmt::Continue { span }
            | Stmt::Shield { span, .. }
            | Stmt::Expr { span, .. } => span,
        }
    }
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Expr { kind, span }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructFieldInit {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Null,
    Ident(String),
    ListLit(Vec<Expr>),
    StructLit {
        name: String,
        fields: Vec<StructFieldInit>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        target: Box<Expr>,
        op: AssignOp,
        value: Box<Expr>,
    },
    Call {
        callee: String,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
    },
    Field {
        receiver: Box<Expr>,
        field: String,
    },
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
    },
    Cerebro {
        pool: String,
        op: CerebroOp,
        /// Optional generic return type, e.g. `query_one<Hero>(...)`.
        type_arg: Option<Type>,
        query: Box<Expr>,
        params: Vec<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

impl UnaryOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            UnaryOp::Neg => "-",
            UnaryOp::Not => "!",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinaryOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::And => "&&",
            BinaryOp::Or => "||",
        }
    }

    /// Rust operator precedence (higher binds tighter).
    pub fn precedence(&self) -> u8 {
        match self {
            BinaryOp::Or => 1,
            BinaryOp::And => 2,
            BinaryOp::Eq | BinaryOp::Ne => 3,
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => 4,
            BinaryOp::Add | BinaryOp::Sub => 5,
            BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => 6,
        }
    }

    pub fn is_comparison(&self) -> bool {
        matches!(
            self,
            BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
        )
    }

    pub fn is_arithmetic(&self) -> bool {
        matches!(
            self,
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
}

impl AssignOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            AssignOp::Assign => "=",
            AssignOp::AddAssign => "+=",
            AssignOp::SubAssign => "-=",
            AssignOp::MulAssign => "*=",
            AssignOp::DivAssign => "/=",
            AssignOp::RemAssign => "%=",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CerebroOp {
    QueryOne,
    QueryAll,
    Exec,
}

impl CerebroOp {
    pub fn method_name(&self) -> &'static str {
        match self {
            CerebroOp::QueryOne => "query_one",
            CerebroOp::QueryAll => "query_all",
            CerebroOp::Exec => "exec",
        }
    }
}
