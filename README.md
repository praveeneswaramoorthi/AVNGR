# AVNGR

**AVNGR** is a small, statically shaped language that compiles `.avngr` source to clean Rust.
It is not interpreted and has no VM, garbage collector, HTTP stack, or SQL driver of its own:
the transpiler emits ordinary Rust code built on **Tokio + Axum + sqlx (PostgreSQL) + serde**,
with `tower-http` for CORS and `dotenvy` for `.env` loading when a program opts in, then uses
`cargo` to produce a native binary.

```
example.avngr  ──►  lexer  ──►  parser  ──►  AST  ──►  codegen  ──►  Rust project (Cargo.toml + src/main.rs)
                                                                          │
                                                                          ▼
                                                      cargo build [--release] (CLI)
                                                                          │
                                                                          ▼
                                                                  native binary
```

## Contents

- [Requirements](#requirements)
- [Quick start](#quick-start)
- [CLI reference](#cli-reference)
- [Language guide](#language-guide)
- [Generated Rust project](#generated-rust-project)
- [Errors](#errors)
- [Limits and notes](#limits-and-notes)
- [Compiler layout and tests](#compiler-layout-and-tests)

## Requirements

- A recent stable **Rust** toolchain (`rustup`, `cargo`, `rustc`) on `PATH`.
- A **C compiler** when building programs that use `assemble sql`: sqlx's `tls-rustls` feature
  builds the `ring` crate's C/assembly sources during `cargo build`.
- A **PostgreSQL** database only if your program uses `assemble sql` / `cerebro`.
- The compiler crate itself has **zero dependencies**; the generated project pulls its own
  dependencies (`tokio`, `axum`, `serde`, `serde_json`, `sqlx`, plus `tower-http` for
  `http.cors()` and `dotenvy` for `assemble sql`) when `avngr build` runs `cargo`.

> **Windows note:** with the `x86_64-pc-windows-gnu` toolchain, building the generated project needs
> `dlltool.exe` from MinGW binutils on `PATH` (for example from MSYS2's `mingw-w64-x86_64-binutils`).
> SQL-enabled programs also need MinGW GCC (`mingw-w64-x86_64-gcc` and its dependencies) on `PATH`
> so `ring` can compile its C/assembly code. Alternatively use the `x86_64-pc-windows-msvc`
> toolchain with Visual Studio Build Tools installed, which provides the C compiler as well.

## Quick start

### 1. Install Rust (required on a new machine)

If running `cargo` prints `'cargo' is not recognized as an internal or external command`, install
Rust first from [https://rustup.rs/](https://rustup.rs/) (run `rustup-init.exe` on Windows and accept
the defaults), then **close and reopen** your terminal.

### 2. Install `avngr`

**From crates.io (recommended):**

```
cargo install avngr
```

**Or from GitHub:**

```
cargo install --git https://github.com/praveeneswaramoorthi/AVNGR.git
```

**Or from a local clone:**

```
cargo build --release
# binary at target/release/avngr (target\release\avngr.exe on Windows)
# or install globally:
cargo install --path .
```

**Prebuilt binaries & VS Code extension:** Download `avngr-windows-x86_64.zip`,
`avngr-linux-x86_64.tar.gz`, `avngr-macos-arm64.tar.gz`, or `avngr-vscode.vsix` from the
[GitHub Releases](https://github.com/praveeneswaramoorthi/AVNGR/releases) page. (Rust is still
needed on the machine to run `avngr build` / `avngr run`.)

Verify the install:

```
avngr version
```

### 3. Validate a program

```
avngr check examples/server.avngr
# OK: examples/server.avngr is valid AVNGR
```

### 3. Build a native binary

```
avngr build examples/server.avngr
```

This writes `avngr-build/server/Cargo.toml` and `avngr-build/server/src/main.rs`, runs
`cargo build --release` inside that directory, and leaves the executable at
`avngr-build/server/target/release/server.exe` (or `server` on Unix). `build` always produces an
optimized release binary; the `--release` flag is accepted as a no-op.

Use `--out <dir>` to choose another output directory:

```
avngr build examples/server.avngr --out build/server-api
```

### 4. Run the example server

Create the table used by the example (any PostgreSQL client):

```sql
CREATE TABLE users (
    id    BIGSERIAL PRIMARY KEY,
    name  TEXT    NOT NULL,
    score BIGINT  NOT NULL
);
```

Point `DATABASE_URL` at your database and run. Programs with `assemble sql` load a `.env` file in
the working directory automatically at startup, or you can set the variable in your shell:

```
# .env (loaded automatically when assemble sql is present)
DATABASE_URL=postgres://user:password@localhost:5432/avngr
```

```bash
export DATABASE_URL="postgres://user:password@localhost:5432/avngr"   # bash
avngr run examples/server.avngr
```

```powershell
$env:DATABASE_URL = "postgres://user:password@localhost:5432/avngr"   # PowerShell
avngr run examples/server.avngr
```

`avngr run` compiles a **debug** build (`cargo build`) by default for fast edit/run cycles and runs
`avngr-build/server/target/debug/server.exe`. For a production run with an optimized binary, add
`--release`:

```
avngr run examples/server.avngr --release
```

The program prints its demo lines, then serves on `0.0.0.0:8080`:

```
AVNGR demo: boosted score = 15, top score = 15
AVNGR server listening on http://0.0.0.0:8080
```

```bash
curl http://localhost:8080/users/1

curl -X POST http://localhost:8080/users \
  -H "Content-Type: application/json" \
  -d '{"id":0,"name":"Steve Rogers","score":25}'
```

The POST portal waits for all `User` fields because Axum deserializes the body into
`struct User`; `id` is ignored by the `INSERT ... RETURNING` statement.

## CLI reference

| Command | Description |
| --- | --- |
| `avngr check <file.avngr>` | Lex, parse, resolve local imports, and validate without generating code. Does **not** require `mission main()`. |
| `avngr build <file.avngr> [--out <dir>]` | Generate the Rust project and run `cargo build --release`. Always produces `target/release/<stem>`. Requires `mission main()`. |
| `avngr run <file.avngr> [--out <dir>] [--release]` | Build the project, then run the resulting binary and propagate its exit code. Uses a debug `cargo build` (`target/debug/<stem>`) by default; `--release` uses `cargo build --release` (`target/release/<stem>`). |
| `avngr fmt <file.avngr>` | Format an `.avngr` file in place: 4-space indentation, normalized spacing around operators and braces, with comments and blank lines preserved. |
| `avngr watch <file.avngr> [--out <dir>] [--release]` | Poll file timestamps and rebuild/rerun automatically on save. Uses a debug build by default; `--release` uses release. |
| `avngr help` | Show usage. |
| `avngr version` | Print the compiler version. |

- Default output directory: `avngr-build/<file-stem>`.
- `-o` is a short alias for `--out`.
- `--release` builds with `cargo build --release`. `run` defaults to a debug build; `build` always
  builds release (the flag is accepted for symmetry). `check` rejects `--out` and `--release`.
- Generated projects are standalone Cargo packages named after the source file stem.
- Programs generated from a file with `assemble sql` load `.env` at startup before `sql.connect`
  reads `DATABASE_URL` or any other named environment variable.
- `check` reports AVNGR syntax and semantic errors with source locations. It is not a full type
  checker for every expression; `build` / `run` compile the generated Rust with `rustc`, which
  reports the remaining type, ownership, or borrow errors. Codegen tracks a line map, and
  `build` / `run` parse `cargo --message-format=json` diagnostics and rewrite locations in the
  generated `src/main.rs` back to the corresponding `.avngr` file and line when available.

## Language guide

### Program structure

An AVNGR file contains top-level `assemble`, `hero`, `mission`, and `portal` declarations in any
order. Execution starts at `mission main()`.

- Comments: `// line comment` and `/* block comment */`.
- Statements end at the end of a line or after an optional `;` (semicolons are never required).
- Identifiers follow the usual `[A-Za-z_][A-Za-z0-9_]*` rules.
- `avngr` keeps `self` for hero receivers.

### Keyword cheat sheet

| AVNGR | Meaning | Emitted Rust |
| --- | --- | --- |
| `stark x = ...` | immutable variable | `let x = ...;` |
| `banner x = ...` | mutable variable | `let mut x = ...;` |
| `jarvis("...", ...)` | print with a format string | `println!("...", ...);` |
| `jarvis expr` | print a single value | `println!("{}", expr);` |
| `mission` | function or hero method | `fn` |
| `extract expr` | return a value | `return expr;` |
| `hero` | struct + `impl` block | `struct` / `impl` with `#[derive(Debug, Clone, Serialize, Deserialize)]` |
| `worth` / `snap` | if / else if / else | `if` / `else if` / `else` |
| `patrol x in list` | for-each loop | `for x in list` |
| `endgame cond` | while loop | `while cond` |
| `break` | exit the innermost loop | `break;` |
| `continue` | skip to the next loop iteration | `continue;` |
| `assemble` | import a module | `use` / compile-time merge |
| `shield` / `breach` | handle `cerebro` results and errors | `match` on `Ok` / `Err` |
| `portal` | HTTP route | Axum handler + `.route(...)` |
| `cerebro` | run a SQLx query | `sqlx::query(...).bind(...).fetch_*/execute(...)` |

### Modules and imports

```
assemble http    // Axum / http.* / portal support
assemble sql     // sql.connect and cerebro support
assemble "./lib.avngr"
assemble "./auth.avngr" as auth   // namespaced local import
```

- `assemble http` is required to use `portal`, `http.listen`, `http.cors`, `http.json`,
  `http.status`, or `http.error`. Using them without it is a compile error.
- `assemble sql` is required to use `sql.connect` or `cerebro`. It also makes the generated
  program load `.env` automatically at startup (see [SQL](#sql-sqlconnect-cerebro-and-shield)).
- `assemble "./lib.avngr"` loads another AVNGR file at compile time, relative to the importing
  file. Its heroes, missions, portals, and imports are merged into one program. Paths must end in
  `.avngr`. Import cycles are loaded once; duplicate hero or mission names are compile errors.
- `assemble "./lib.avngr"` without an alias merges definitions directly, so every definition is
  visible everywhere. With `as <alias>`, definitions are namespaced under the alias and are
  called as `alias.Name` (for example `auth.User` or `auth.verify(...)`), so two files can define
  helpers with the same name without collisions. References inside the imported file are
  qualified automatically, and generated Rust names use the alias prefix (`AuthUser`,
  `auth_verify`).

### Types

| AVNGR | Rust |
| --- | --- |
| `int` | `i64` |
| `float` | `f64` |
| `bool` | `bool` |
| `string` | `String` |
| `json` | `serde_json::Value` |
| `list<T>` | `Vec<T>` |
| `map<K, V>` | `HashMap<K, V>` |
| Hero name (e.g. `User`) | `User` |

Literals: `42`, `3.14` (or `1e9`, `2.5e-3`), `true`, `false`, `null`, `[1, 2, 3]` (list literal),
and `"text"` (escapes `\n`, `\r`, `\t`, `\0`, `\\`, `\"`, `\'`; other characters, including
Unicode, are taken literally and strings may not span lines). Comments and trailing commas in
lists, arguments, parameters, and struct literals are allowed.

Double-quoted strings support `{ident}` interpolation:

```
stark name = "Tony"
banner score = 42
stark greeting = "Hello, {name}! Score: {score}"
// Rust: let greeting = format!("Hello, {}! Score: {}", name, score);
```

- `{ident}` is replaced by the value of a variable or parameter (formatted with `Display`), and the
  string expression is emitted as a `format!` call. A string with no `{ident}` placeholder stays a
  plain string literal.
- Literal braces in an interpolated string are written `{{` and `}}`, e.g.
  `"{{note}}: {name}"` becomes `format!("{{note}}: {}", name)`.
- Only simple identifiers are interpolated (`{user.name}`, `{items[0]}`, and format specs such as
  `{score:?}` are not supported).
- Interpolation applies to string **expressions**. Syntax positions stay literal: the format string
  of a multi-argument `jarvis("fmt {}", x)`, `sql.connect("ENV_VAR")` names, `cerebro` SQL query
  literals, portal paths, and `assemble` module paths are not interpolated. A lone string passed to
  `jarvis`, such as `jarvis("Hello, {name}")`, is an ordinary string expression and is interpolated.

Empty lists and maps need a type annotation to know their element/key/value types:

```
stark empty: list<int> = list.new()
banner scores: list<int> = list.new()
banner ages: map<string, int> = map.new()
```

### Variables and assignment

```
stark name = "Avengers"          // let name = "Avengers".to_string();
banner count = 0                 // let mut count = 0;
stark total: float = 0.0         // let total: f64 = 0.0;
count += 1                       // count += 1;
```

- `stark` creates an immutable binding (Rust `let`). Mutating it is an error when Rust compiles
  the generated project.
- `banner` creates a mutable binding (Rust `let mut`). Use it for any variable you later assign
  to, or mutate through a method such as `push`, `insert`, `clear`, or `push_str`.
- Assignment operators: `=`, `+=`, `-=`, `*=`, `/=`, `%=`.
- Targets can be variables, fields (`self.score = 10`), or indexes (`scores[0] = 3`).
- `+=` on a `string` appends via `push_str`; on numbers it is numeric addition.

### Operators

```
+  -  *  /  %  ==  !=  <  <=  >  >=  &&  ||  !
```

- Precedence matches Rust: `||` < `&&` < comparisons/equality < `+ -` < `* / %` < unary `- !` <
  calls/fields/indexes. Parentheses are allowed and preserved where needed.
- Unary `-` and `!` are supported; there is no `++`, `--`, `**`, or bitwise operator.
- `+` where either side is a `string` concatenates into a new `string`
  (`"count: " + count` becomes a `format!` call).
- Mixing `int` and `float` in arithmetic or comparisons promotes the `int` side to `float`
  (`(x) as f64`; integer literals become float literals like `2.0`).
- Division of two `int`s is integer division. To get float division, make one side a float, for
  example `stark avg: float = total * 1.0 / count` or `stark half: float = x / 2` (the annotated
  `float` target makes the expression float).

### Printing

```
jarvis("hello {}, count = {}", name, count)   // println!("hello {}, count = {}", name, count);
jarvis("hello {name}, count = {count}")       // println!("{}", format!("hello {}, count = {}", name, count));
jarvis count                                  // println!("{}", count);
```

The first form uses Rust format-string syntax: the number of extra arguments must match the `{}`
placeholders (this form is left untouched by AVNGR interpolation). A single string argument is an
ordinary string expression, so `{ident}` interpolation works directly in it. The single-expression
form prints any value implementing `Display`.

### Missions (functions)

```
mission add(a: int, b: int) -> int {
    extract a + b
}

mission greet(name: string) {
    jarvis("Hello, {}", name)
}
```

- Parameters require types; `-> Type` is omitted for functions that return nothing.
- `extract expr` returns a value; `extract` alone returns early.
- Functions whose body uses `cerebro`, `sql.connect`, `http.listen`, or calls another async
  mission or method become `async fn` automatically; call sites get `.await` automatically.
- `mission main()` must take no parameters and return nothing. It becomes `#[tokio::main] async fn
  main()` when it needs to await anything, and a plain `fn main()` otherwise.

### Heroes (structs, methods, constructors)

```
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

    mission label(self) -> string {
        extract "User: " + self.name
    }
}
```

- A `hero` emits a `struct` and an `impl` block. Fields are `name: type`.
- Methods are `mission` declarations inside the hero.
- A method whose first parameter is `self` becomes an instance method with `&self`. If the body
  assigns to `self`/a field, or calls a mutating method on something rooted at `self`, it becomes
  `&mut self` automatically.
- Methods without `self` are associated functions: call them as `User.new(...)` in AVNGR, which
  emits `User::new(...)`.
- `new` is the conventional constructor, but any associated function works.
- For a method returning the hero's own type, the return type is emitted as `Self`.
- Construct a hero value with a struct literal `User { id: 1, name: "Tony", score: 0 }` or the
  shorthand `User { id, name, score }` (the field name is used as the value). Every field must be
  present and unknown fields are compile errors.
- Every hero derives `Debug, Clone, Serialize, Deserialize`, so heroes can be used directly as
  `Json<T>` portal bodies and with `http.json(...)`.
- Reading a non-`Copy` field (such as `self.name` or `user.tags`) clones it where Rust would
  otherwise move out of borrowed data.

### Control flow

```
worth score > best {
    best = score
} snap worth score < 0 {
    jarvis("negative")
} snap {
    jarvis("score = {}", score)
}

patrol score in scores {
    worth score < 0 {
        continue
    }
    worth score > 100 {
        break
    }
    total += score
}

endgame i < 3 {
    i += 1
}
```

- `worth` / `snap worth` / `snap` are `if` / `else if` / `else`; chains can be arbitrarily long.
- `patrol x in list` iterates over a `list<T>` (or any Rust iterable expression).
- `endgame cond` is a `while` loop.
- `break` exits the innermost enclosing `patrol` or `endgame` loop; `continue` skips to its next
  iteration. Either keyword outside a loop is a compile error. There are no loop labels, and
  `extract` remains the only way to return from a mission early.

### Built-in types and methods

All method calls map 1:1 to Rust methods, with small AVNGR conveniences for the common cases.
`len()` returns an `int` (`len() as i64`).

**Lists (`list<T>`, Rust `Vec<T>`)**

| Method | Notes |
| --- | --- |
| `push(v)` | requires a mutable list |
| `pop()` | returns `Option<T>` |
| `insert(index, v)` | index is cast to `usize` |
| `remove(index)` | returns the removed element |
| `get(index)` | returns `Option<&T>`; chain `.cloned().unwrap_or(default)` |
| `first()`, `last()` | `Option` results |
| `contains(v)` | compares by reference |
| `len()`, `is_empty()`, `clear()` | |
| `join(separator)` | joins strings |
| `sort()`, `reverse()` | require `banner` |
| `clone()` | deep copy |

**Maps (`map<K, V>`, Rust `HashMap<K, V>`)**

| Method | Notes |
| --- | --- |
| `insert(k, v)` | requires a mutable map |
| `get(k)` | returns `Option<&V>`; chain `.cloned().unwrap_or(default)` |
| `contains_key(k)` | returns `bool` |
| `remove(k)` | returns `Option<V>` |
| `len()`, `is_empty()`, `clear()` | |
| `clone()` | deep copy |

Maps support read/write indexing: `counts[key]`, `counts[key] = value`, and `counts[key] += 1`.
String keys and string literals are auto-borrowed where needed (`counts["a"]`,
`counts[&(key)]`). Use `map.get(key)` when you want an `Option` for a missing key.

**Map iteration**

```
patrol (key, value) in counts {
    total += value
}
```

`patrol (k, v) in map_expr` destructures a `map<K, V>` into its key and value.

**Strings (`string`, Rust `String`)**

| Method | Notes |
| --- | --- |
| `len()`, `is_empty()` | |
| `trim()`, `trim_start()`, `trim_end()` | return a new `string` |
| `as_str()` | returns a new `string` copy (useful for passing as `&str` arguments) |
| `clone()`, `to_string()`, `to_lowercase()`, `to_uppercase()` | |
| `push_str(s)` | appends in place; requires `banner` |
| `starts_with`, `ends_with`, `contains`, `find`, `rfind`, `replace`, `replacen`, `trim_matches`, `trim_start_matches`, `trim_end_matches`, `strip_prefix`, `strip_suffix`, `split`, `splitn`, `rsplit`, `rsplitn`, `split_whitespace`, `split_terminator`, `rsplit_terminator`, `matches`, `match_indices`, `insert_str` | arguments that are `string` expressions are borrowed automatically; string literals are passed directly |

Other methods on strings fall through as plain Rust method calls.

**JSON (`json`, Rust `serde_json::Value`)**

- `null` is the JSON null value.
- A `json`-typed slot (an annotated variable, parameter, return value, or `list<json>` element)
  accepts any serializable value such as a string, number, list, map, or hero; it is converted
  with `serde_json::to_value`.
- `value["key"]` and `value[index]` index into objects/arrays. The resulting value is cloned.
- `as_str()` returns the string or `""`; `.as_i64()` / `.as_f64()` / `.as_bool()` return the number
  or `false` when the value has a different type.
- `get(key)` returns a cloned child value, or `null` if missing. Chain `.as_str()`,
  `.as_i64()`, etc.
- `is_null()`, `is_object()`, `is_array()`, `is_string()`, `is_number()`, `is_boolean()`.
- `to_string()`, `clone()`.

**`list.new()` / `map.new()`** create empty `Vec::new()` / `HashMap::new()` values.

## HTTP: portals and `http.*`

```
assemble http

portal GET "/users/:id" (id: int) {
    extract http.json("...")
}

portal POST "/users" (payload: User) {
    extract http.status(201, payload)
}

portal PUT "/users/:id" (id: int, payload: User) {
    extract http.error(400, "not implemented")
}

portal DELETE "/users/:id" (id: int) {
    extract http.status(204, "deleted")
}
```

- Methods are uppercase `GET`, `POST`, `PUT`, `DELETE`; the path must start with `/`. Duplicate
  method + path pairs are compile errors.
- A path segment of the form `:name` is a path parameter. Every `:name` must have a matching
  parameter `name: type` in the portal's parameter list. Path parameters are extracted in the
  order they appear in the path (`Path(id): Path<i64>`, or `Path((a, b)): Path<(i64, String)>` for
  multiple).
- At most **one** remaining parameter (one whose name does not appear in the path and is not a
  query parameter) is allowed; it becomes the JSON request body (`Json(payload): Json<T>`). Its
  type can be a hero, `json`, `list<...>`, `map<...>`, or a primitive. Invalid JSON bodies are
  rejected by Axum's `Json` extractor before your handler runs.
- Query parameters are optional and can be combined with path parameters and a JSON body:
  - On `GET` and `DELETE` routes, any non-path parameter with scalar type `string`, `int`,
    `float`, or `bool` is automatically a typed query parameter:
    ```
    portal GET "/users" (role: string, limit: int) {
        extract http.json(role)
    }
    ```
  - Any method can add an explicit `query (name: type, ...)` clause (before or after the normal
    parameter list). This also supports query parameters alongside a JSON body:
    ```
    portal POST "/users/:id" (id: int, payload: User) query (dry_run: bool) {
        extract http.json(payload)
    }
    ```
    The compiler generates a `#[derive(Debug, serde::Deserialize)]` query struct for the portal,
    extracts it with `Query(__avngr_query): Query<...>`, and binds each declared name as a local
    variable. A missing or invalid typed query value is rejected by Axum with `400 Bad Request`
    before the handler runs. Query fields must be `string`, `int`, `float`, or `bool`.
  - A bare `query` clause exposes all query pairs as a `map<string, string>` variable named
    `query`; use this when parameters are optional or inspected dynamically:
    ```
    portal GET "/search" query {
        extract http.json(query.get("q").cloned().unwrap_or("all"))
    }
    ```
    It emits `Query(query): Query<HashMap<String, String>>`. As a shorthand on `GET`/`DELETE`,
    `portal GET "/search" (query: map<string, string>)` is treated the same way. A bare `query`
    map cannot be combined with typed query parameters.
  - Typed parameters take precedence over the JSON body in the Axum signature
    (`State`, `Path`, `Query`, then `Json` last), and duplicate names across path/body/query
    parameters are compile errors.
- `http.cors()` enables permissive CORS for every `portal` route. It takes no arguments, requires
  `assemble http`, and must be a standalone statement; call it before `http.listen`:
  ```
  mission main() {
      http.cors()
      stark db = sql.connect("DATABASE_URL")
      http.listen(8080)
  }
  ```
  The generated `Router` gets `.layer(tower_http::cors::CorsLayer::permissive())`, which allows
  cross-origin browser requests (including `OPTIONS` preflight) from any origin with standard
  methods and headers. `tower-http` is added to the generated `Cargo.toml` only when `http.cors()`
  is used.
- A portal returns an `AvngrResponse` (`(StatusCode, Json<serde_json::Value>)`). Build responses
  with:
  - `http.json(data)` → `200 OK` with `data` serialized as JSON.
  - `http.status(code, message)` → status `code` with `message` serialized as JSON.
  - `http.error(code, message)` → status `code` with `{"error": message}`.
- `http.listen(port)` and `http.cors()` may only be used as standalone statements.
  `http.listen(port)` builds the `Router` from every `portal` in the program, binds
  `0.0.0.0:<port>`, and serves until the process is stopped. If a portal uses `cerebro` with a
  pool that is not created inside the portal itself, the pool is injected through a shared
  `AppState`; every such pool must be in scope with type `PgPool` at the `http.listen` call
  (create it first with `stark db = sql.connect("DATABASE_URL")`).

`GET`/`DELETE` portals with no body parameter take path and query parameters. `POST`/`PUT` portals
usually take a hero or `json` body, and can add a `query (...)` or bare `query` clause when the
route also needs query-string parameters.

## SQL: `sql.connect`, `cerebro`, and `shield`

```
assemble sql

stark db = sql.connect("DATABASE_URL")
```

- `sql.connect("ENV_VAR_NAME")` reads the environment variable and connects a `sqlx::PgPool`
  (`__avngr_sql_connect("...").await`). The generated helper panics with a clear message if the
  variable is missing or the connection fails.
- A pool variable is tracked by the compiler so `cerebro db....` can verify the name and
  automatically inject it into portal state when needed.

### `.env` loading

When `assemble sql` is present anywhere in the program, the generated `main` starts with
`dotenvy::dotenv().ok();` before any user statements and before every `sql.connect` call. This
loads `.env` from the current working directory (dotenvy also searches parent directories) so
`DATABASE_URL`, additional pool variable names such as `REPORTING_DATABASE_URL`, and any other
environment values are available to the program:

```
DATABASE_URL=postgres://user:password@localhost:5432/avngr
```

- Variables already set in the process environment take precedence over `.env`; dotenvy does not
  overwrite them.
- A missing or malformed `.env` is ignored (`.ok()`), so shell/CI environment configuration keeps
  working unchanged.
- Standard dotenvy syntax is supported, including comments, blank lines, `export KEY=value`, and
  single- or double-quoted values.
- The generated `Cargo.toml` includes `dotenvy = "0.15"` only for programs with `assemble sql`.
  Programs without `assemble sql` do not load `.env` and do not depend on dotenvy.

`cerebro` runs one of three operations on a pool:

| Call | Result | Rust |
| --- | --- | --- |
| `cerebro db.query_one(sql, [params])` | one row as `json` | `sqlx::query(sql).bind(...).fetch_one(&db).await`, converted to a JSON object |
| `cerebro db.query_all(sql, [params])` | `list<json>` of rows | `sqlx::query(sql).bind(...).fetch_all(&db).await`, each row converted to a JSON object |
| `cerebro db.query_one<Hero>(sql, [params])` | one typed `Hero` row | `sqlx::query_as::<_, Hero>(sql).bind(...).fetch_one(&db).await` |
| `cerebro db.query_all<Hero>(sql, [params])` | `list<Hero>` of typed rows | `sqlx::query_as::<_, Hero>(sql).bind(...).fetch_all(&db).await` |
| `cerebro db.exec(sql, [params])` | number of affected rows (`int`) | `sqlx::query(sql).bind(...).execute(&db).await` → `rows_affected() as i64` |

- Typed `query_one<Hero>` / `query_all<Hero>` derive `sqlx::FromRow` on the `hero` struct and
  return the hero type directly (`Hero` / `list<Hero>`). `sqlx::FromRow` is derived only on
  heroes referenced by a typed query, so non-SQL builds stay zero-overhead. Untyped
  `query_one` / `query_all` keep returning `json` / `list<json>`. Generic types are not allowed
  on `exec` or on non-hero types.

- `sql` is a string literal or a `string` expression; `params` is an optional list literal
  `[a, b, ...]` whose elements are bound in order with `.bind(...)`. Use PostgreSQL placeholders
  `$1`, `$2`, ...
- Query text is emitted verbatim (`sqlx::query`, runtime-checked by PostgreSQL; there is no
  compile-time SQL validation). Non-`Copy` bind arguments (such as `String` fields) are cloned.
- `cerebro` may only appear as the expression of a `shield` statement, and a `shield` statement
  must wrap a `cerebro` call:

```
shield cerebro db.query_one(
    "SELECT id, name, score FROM users WHERE id = $1",
    [id]
) as user {
    extract http.json(user)
} breach err {
    extract http.error(404, "User not found")
}
```

- On success the `as` name (`user`) is bound inside the first block; on error the `breach` name
  (`err`) is bound inside the second block. Either name may be `_` if unused.
- For `query_one`, an empty result or any database error goes to the `breach` branch. For
  `exec`, the `as` binding is an `int`. The error value is the `sqlx::Error`.
- Rows become JSON objects keyed by column name. Column types are converted as `BOOL`, `INT2`,
  `INT4`, `INT8`, `FLOAT4`, `FLOAT8`, `TEXT`/`VARCHAR`/`BPCHAR`/`NAME`, `JSON`/`JSONB`; SQL `NULL`
  becomes JSON `null`. Unrecognized column types are tried as `i64`, `i32`, `f64`, `String`, then
  `bool`, falling back to `null`.

`shield` blocks can contain any statements; both branches must produce a response in a portal,
so every portal path should `extract` inside each branch.

### Ownership and cloning rules

AVNGR keeps Rust's value semantics visible:

- Strings, lists, maps, JSON values, pools, and heroes are moved when passed by value. Use
  `.clone()` to keep using a value after passing it, e.g. `find_top_score(scores.clone())`.
- Parameters in a `mission` or hero method are plain Rust parameters; there is no hidden
  reference passing. Parameters are automatically made `mut` when the body mutates them.
- Fields and indexes read from borrowed data (for example inside a `self` method) are cloned
  automatically when they are not `Copy`. Assignment targets stay places, so
  `self.score = ...`, `self.tags.push(...)`, and `scores[0] += 1` update the original storage.

## Generated Rust project

`avngr build` produces a standalone Cargo binary package:

```
avngr-build/<stem>/
├── Cargo.toml
└── src/
    └── main.rs
```

`src/main.rs` contains:

1. A short header and `#![allow(dead_code, unused_variables, unused_mut)]`.
2. Only the imports the program needs (`axum::{...}` including `Path`, `Query`, and `State` as
   required, `serde::{Deserialize, Serialize}`, `std::collections::HashMap`).
3. Small `__avngr_*` helper functions for `http.json` / `http.status` / `http.error`,
   `sql.connect`, JSON row conversion, and any `AppState` struct.
4. Your `hero` structs and `impl` blocks, generated `__AvngrQuery*` structs for typed query
   parameters, missions, one `async fn` per portal, and `main`.

`Cargo.toml` declares only the crates actually referenced by the generated code:

| Crate | Version / features | When emitted |
| --- | --- | --- |
| `tokio` | `1`, `features = ["full"]` | generated code uses `tokio::` |
| `axum` | `0.8` | generated code uses `axum::` |
| `tower-http` | `0.6`, `features = ["cors"]` | `http.cors()` is used |
| `serde` | `1`, `features = ["derive"]` | heroes or generated query structs need serde |
| `serde_json` | `1` | generated code uses `serde_json` |
| `sqlx` | `0.8`, `features = ["runtime-tokio", "postgres", "json", "tls-rustls"]` | `assemble sql` code uses `sqlx::` |
| `dotenvy` | `0.15` | `assemble sql` is present (automatic `.env` loading) |

Path parameters use Axum 0.8 syntax: AVNGR `"/users/:id"` becomes `"/users/{id}"`.
Generated handlers have readable names such as `__avngr_portal_get_users_id`; typed query portals
also get a `__AvngrQueryGetUsers`-style deserialization struct and a
`Query(__avngr_query): Query<...>` extractor, while bare `query` portals use
`Query(query): Query<HashMap<String, String>>`. The router is built in `main`, with the CORS layer
added when `http.cors()` is present:

```rust
let __app = Router::new()
    .route("/users/{id}", get(__avngr_portal_get_users_id))
    .route("/users", post(__avngr_portal_post_users))
    .with_state(AppState { db: db.clone() })
    .layer(tower_http::cors::CorsLayer::permissive());
```

`sqlx` is configured with the `tls-rustls` feature (Rustls with ring and webpki roots), so
PostgreSQL connections can use TLS when the database or connection string requires it, without
editing the generated `Cargo.toml`. The TLS dependencies are only pulled in by programs that use
`assemble sql` / `cerebro`, and may make the first SQL-enabled build take a little longer.

Because `main` awaits `sql.connect` and `http.listen`, it is emitted as:

```rust
#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok(); // emitted when `assemble sql` is present
    // ...
}
```

Programs without HTTP, SQL, or async calls compile to a plain `fn main()` with no dependencies.

## Errors

Every lexer, parser, loader, and semantic error carries a message and, when available, a source
location. The CLI renders it with the source line and a caret:

```
error: expected `{`, found `jarvis`
 --> examples/bad.avngr:4:9
  |
4 |         jarvis("hi")
  |         ^
```

Examples of compile-time checks performed by `avngr check` and `avngr build`:

- unknown types, unknown missions, wrong argument counts
- missing `assemble http` / `assemble sql` for HTTP / SQL features
- `http.listen` / `http.cors` used anywhere other than a standalone statement, or wrong
  `http.*` argument counts
- `cerebro` outside a `shield`, or a `shield` that does not wrap `cerebro`
- `break` or `continue` outside a `patrol` / `endgame` loop
- unknown keys in hero struct literals, duplicate fields/methods/parameters
- unknown `http.*` / `sql.*` functions, invalid `sql.connect` argument, `map.new` / `list.new`
  with arguments
- portal paths that do not start with `/`, undeclared path parameters, duplicate path
  parameters, more than one body parameter, duplicate method + path routes
- unsupported query parameter types (only `string`, `int`, `float`, `bool` are allowed),
  duplicate names across path/body/query parameters, mixing a bare `query` map with typed query
  parameters, or a `query` parameter name that conflicts with a cerebro pool or bare `query` map
- missing/unknown database pools in `cerebro`, pools missing at `http.listen`
- duplicate hero or mission names across unaliased local imports (aliased imports are namespaced)
- invalid `cerebro` generic return types (only hero types on `query_one` / `query_all`)
- `main` parameter/return requirements for `build`/`run`

Errors in the generated Rust (immutability, moves, unsupported Rust method signatures, etc.) are
reported by `cargo` when building, with file and line references into the generated `src/main.rs`.
Generated code keeps a one-to-one shape with the AVNGR source so those messages are easy to trace
back.

## Limits and notes

AVNGR intentionally stays small. It does **not** include classes/inheritance, generics (except the
`cerebro` return type and built-in `list<T>` / `map<K, V>`), enums, traits, closures/lambdas,
ranges, pattern matching beyond `shield`, macros, nullable types, loop labels, or non-PostgreSQL
databases. Local modules can be namespaced with `assemble "./file.avngr" as alias`. String interpolation is limited
to simple `{ident}` placeholders (no expressions or format specs). Portals support path
parameters, scalar typed query parameters (or a `map<string, string>` query map), one JSON body,
and JSON responses; they do **not** support custom headers, cookies, forms, multipart uploads, or
per-origin CORS configuration (`http.cors()` is permissive). Query parameters themselves must be
scalars (`string`, `int`, `float`, `bool`), not heroes, lists, maps, or JSON values. The built-in
method tables above are the supported convenience layer; unknown method calls fall through to Rust
as plain `value.method(...)` calls.

SQL queries are executed at runtime with `sqlx::query`, so SQL syntax, column names, and types are
checked by PostgreSQL and the row-to-JSON converter, not by the AVNGR compiler. `.env` loading uses
`dotenvy` when `assemble sql` is present; it is ignored for programs that do not import SQL.

## Compiler layout and tests

```
src/
├── main.rs      CLI (build / run / check / fmt / watch / help / version) and Cargo.toml writer
├── lib.rs       module exports and parse/transpile helpers
├── error.rs     Span, CompileError, diagnostics formatting
├── lexer.rs     tokenizer (keywords, literals, operators, comments, spans)
├── ast.rs       Program, declarations, statements, expressions, types
├── parser.rs    recursive-descent parser + hero-name pre-scan
├── loader.rs    local import resolution, parsing, duplicate checks, merging
├── codegen.rs   validation, async/mutability/state analysis, Rust emission + line map
├── sourcemap.rs generated-line map and rustc JSON diagnostic rewriting
└── fmt.rs       source formatter (4-space indent, spacing, comments/blank lines preserved)
editors/
└── vscode/      minimal VS Code extension (syntax highlighting + language configuration)
examples/
└── server.avngr HTTP + SQL example used above
```

Run the unit tests:

```
cargo test
```

The test suite covers lexing, parsing (operators, heroes, control flow, `break`/`continue`,
portals, typed and map query parameters, shields, error locations), local module loading (merge,
cycles, missing files, duplicates), CLI options (`run` debug default, `--release`, `check` option
rejection, sqlx TLS feature, conditional CORS/dotenv/query dependencies), and code generation for
variables, heroes, `patrol`, `worth`/`snap`, loops with `break`/`continue`, string interpolation
and escaped braces, portals, query extractors, `http.cors()` layers, automatic `.env` loading,
`cerebro`, float coercion, ownership cloning, and built-in list/map/JSON helpers. The generated
`examples/server.avngr` project and a v3 HTTP/SQL project are also built with `cargo build
--release` to verify they compile against Tokio, Axum, sqlx (with `tls-rustls`), serde, and
`tower-http`/`dotenvy` when selected; runtime smoke tests exercise typed query extraction, the
query map, JSON body plus query extraction, CORS preflight, and `.env` loading. `avngr run` uses a
debug build by default.
