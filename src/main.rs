//! AVNGR command line interface.
//!
//!   avngr build <file.avngr> [--out <dir>]   transpile + cargo build --release
//!   avngr run <file.avngr> [--out <dir>] [--release]
//!                                            transpile + build (debug) + run
//!   avngr check <file.avngr>                 syntax + semantic validation
//!   avngr fmt <file.avngr>                   format source in place
//!   avngr watch <file.avngr> [--release]     rebuild + rerun on save

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

use avngr::codegen;
use avngr::error::CompileError;
use avngr::fmt;
use avngr::loader;
use avngr::sourcemap;

const HELP: &str = "\
AVNGR - transpile .avngr programs to Rust (Tokio + Axum + sqlx + serde)

USAGE:
    avngr build <file.avngr> [--out <dir>] [--release]
        Generate a Rust project and run `cargo build --release`
        Rust compiler diagnostics are mapped back to .avngr files/lines when possible
    avngr run <file.avngr> [--out <dir>] [--release]
        Generate, build, and run the native binary (debug build by default)
    avngr check <file.avngr>                 Validate syntax and semantics without generating code
    avngr fmt <file.avngr>                   Format an .avngr file in place
    avngr watch <file.avngr> [--out <dir>] [--release]
        Poll file timestamps and rebuild/rerun on save (debug build by default)
    avngr init <dir>                         Scaffold a new AVNGR project
    avngr doctor                             Check required tools (cargo, rustc, C compiler)
    avngr help                               Show this help
    avngr version                            Show the compiler version

OPTIONS:
    -o, --out <dir>    Directory for the generated Rust project
                       (default: avngr-build/<file-stem>)
    --release          Build an optimized release binary with `cargo build --release`.
                       `run` and `watch` use a debug build by default; `build` is always release.

ENVIRONMENT (for generated programs using `assemble sql`):
    .env               Loaded automatically at startup before sql.connect reads env vars
    DATABASE_URL       PostgreSQL connection string, read by sql.connect(\"DATABASE_URL\")";

#[derive(Debug)]
enum CliError {
    Compile(CompileError),
    Message(String),
}

impl From<CompileError> for CliError {
    fn from(err: CompileError) -> Self {
        CliError::Compile(err)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(code) => ExitCode::from(code as u8),
        Err(CliError::Compile(err)) => {
            print_diagnostic(&err);
            ExitCode::from(1)
        }
        Err(CliError::Message(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

fn dispatch(args: &[String]) -> Result<i32, CliError> {
    match args.first().map(String::as_str) {
        None => {
            eprintln!("{HELP}");
            Ok(1)
        }
        Some("help" | "--help" | "-h") => {
            println!("{HELP}");
            Ok(0)
        }
        Some("version" | "--version" | "-V") => {
            println!("avngr {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some("check") => cmd_check(&args[1..]),
        Some("build") => cmd_build(&args[1..], false),
        Some("run") => cmd_build(&args[1..], true),
        Some("fmt") => cmd_fmt(&args[1..]),
        Some("watch") => cmd_watch(&args[1..]),
        Some("init") => cmd_init(&args[1..]),
        Some("doctor") => cmd_doctor(),
        Some(other) => Err(CliError::Message(format!(
            "unknown command `{other}`\n\n{HELP}"
        ))),
    }
}

#[derive(Debug)]
struct ParsedArgs {
    file: String,
    out_dir: Option<PathBuf>,
    release: bool,
}

fn parse_args(
    args: &[String],
    allow_out: bool,
    allow_release: bool,
) -> Result<ParsedArgs, CliError> {
    let mut file: Option<String> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut release = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-o" | "--out" => {
                if !allow_out {
                    return Err(CliError::Message(format!(
                        "option `{}` is not supported for this command",
                        args[index]
                    )));
                }
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(CliError::Message(
                        "`--out` requires a directory path".to_string(),
                    ));
                };
                out_dir = Some(PathBuf::from(value));
            }
            "--release" => {
                if !allow_release {
                    return Err(CliError::Message(format!(
                        "option `{}` is not supported for this command",
                        args[index]
                    )));
                }
                release = true;
            }
            arg if arg.starts_with('-') && arg.len() > 1 => {
                return Err(CliError::Message(format!("unknown option `{arg}`")));
            }
            arg => {
                if file.is_some() {
                    return Err(CliError::Message(format!(
                        "unexpected extra argument `{arg}`"
                    )));
                }
                file = Some(arg.to_string());
            }
        }
        index += 1;
    }
    let Some(file) = file else {
        return Err(CliError::Message(
            "missing <file.avngr> argument (try `avngr help`)".to_string(),
        ));
    };
    Ok(ParsedArgs {
        file,
        out_dir,
        release,
    })
}

fn cmd_check(args: &[String]) -> Result<i32, CliError> {
    let parsed = parse_args(args, false, false)?;
    let loaded = loader::load_file(Path::new(&parsed.file), &parsed.file)?;
    codegen::validate(&loaded.program, false)?;
    println!("OK: {} is valid AVNGR", parsed.file);
    Ok(0)
}

fn cmd_fmt(args: &[String]) -> Result<i32, CliError> {
    let parsed = parse_args(args, false, false)?;
    let path = Path::new(&parsed.file);
    let source = fs::read_to_string(path)
        .map_err(|err| CliError::Message(format!("cannot read `{}`: {err}", parsed.file)))?;
    let formatted = fmt::format_source(&source)?;
    fs::write(path, formatted)
        .map_err(|err| CliError::Message(format!("cannot write `{}`: {err}", parsed.file)))?;
    println!("Formatted {}", parsed.file);
    Ok(0)
}

/// `build` always produces an optimized release binary (v1 behavior); `run`
/// uses a fast debug build by default and `--release` opts into an optimized one.
fn build_profile(run_after: bool, release_requested: bool) -> &'static str {
    if !run_after || release_requested {
        "release"
    } else {
        "debug"
    }
}

struct BuildResult {
    binary: PathBuf,
}

fn build_project(
    file: &str,
    out_dir: Option<&Path>,
    run_after: bool,
    release_requested: bool,
) -> Result<BuildResult, CliError> {
    let loaded = loader::load_file(Path::new(file), file)?;
    let (main_rs, source_map) = codegen::generate_rust_with_source_map(&loaded.program)?;

    let package = package_name(file);
    let out_dir = out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("avngr-build").join(&package));
    let src_dir = out_dir.join("src");

    fs::create_dir_all(&src_dir).map_err(|err| {
        CliError::Message(format!("cannot create `{}`: {err}", src_dir.display()))
    })?;
    let main_rs_path = src_dir.join("main.rs");
    let cargo_toml_path = out_dir.join("Cargo.toml");
    fs::write(&main_rs_path, &main_rs).map_err(|err| {
        CliError::Message(format!("cannot write `{}`: {err}", main_rs_path.display()))
    })?;
    fs::write(&cargo_toml_path, cargo_toml(&package, &main_rs)).map_err(|err| {
        CliError::Message(format!(
            "cannot write `{}`: {err}",
            cargo_toml_path.display()
        ))
    })?;

    let status_line = |message: String| {
        if run_after {
            eprintln!("{message}");
        } else {
            println!("{message}");
        }
    };
    status_line(format!("Generated Rust project in {}", out_dir.display()));

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let profile = build_profile(run_after, release_requested);
    let release = profile == "release";
    status_line(format!(
        "Compiling {} with cargo build{} ...",
        package,
        if release { " --release" } else { "" }
    ));
    let mut build = Command::new(&cargo);
    build.arg("build");
    if release {
        build.arg("--release");
    }
    build.arg("--message-format=json");
    build.current_dir(&out_dir);
    build.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = build.output().map_err(|err| {
        CliError::Message(format!(
            "failed to run `{cargo}`: {err}. Install the Rust toolchain from https://rustup.rs and make sure `cargo` is on PATH."
        ))
    })?;

    let cargo_stdout = String::from_utf8_lossy(&output.stdout);
    let cargo_stderr = String::from_utf8_lossy(&output.stderr);
    let rewritten = sourcemap::rewrite_rustc_output(&cargo_stdout, "src/main.rs", &source_map);
    for diagnostic in rewritten {
        // On Windows rustc may spell the generated path with backslashes.
        let diagnostic =
            sourcemap::rewrite_generated_locations(&diagnostic, "src\\main.rs", &source_map);
        eprintln!("{}", diagnostic.trim_end());
    }
    if !cargo_stderr.is_empty() {
        eprint!("{cargo_stderr}");
    }
    if !output.status.success() {
        return Err(CliError::Message(
            "cargo build failed; see the compiler output above".to_string(),
        ));
    }

    let binary = out_dir
        .join("target")
        .join(profile)
        .join(format!("{package}{}", std::env::consts::EXE_SUFFIX));
    if !binary.is_file() {
        return Err(CliError::Message(format!(
            "expected binary was not produced at {}",
            binary.display()
        )));
    }
    Ok(BuildResult { binary })
}

fn cmd_build(args: &[String], run_after: bool) -> Result<i32, CliError> {
    let parsed = parse_args(args, true, true)?;
    let result = build_project(
        &parsed.file,
        parsed.out_dir.as_deref(),
        run_after,
        parsed.release,
    )?;

    if !run_after {
        println!("Built {}", result.binary.display());
        return Ok(0);
    }

    eprintln!("Running {}", result.binary.display());
    let child_status = Command::new(&result.binary).status().map_err(|err| {
        CliError::Message(format!(
            "failed to run `{}`: {err}",
            result.binary.display()
        ))
    })?;
    Ok(child_status.code().unwrap_or(1))
}

type FileStamp = (PathBuf, Option<SystemTime>, u64);

fn watch_source_paths(file: &str) -> Vec<PathBuf> {
    match loader::load_file(Path::new(file), file) {
        Ok(loaded) => loaded.sources.keys().map(PathBuf::from).collect(),
        Err(_) => vec![PathBuf::from(file)],
    }
}

fn file_snapshot(paths: &[PathBuf]) -> Vec<FileStamp> {
    paths
        .iter()
        .map(|path| match fs::metadata(path) {
            Ok(metadata) => (path.clone(), metadata.modified().ok(), metadata.len()),
            Err(_) => (path.clone(), None, 0),
        })
        .collect()
}

fn spawn_binary(binary: &Path) -> Result<Child, CliError> {
    Command::new(binary)
        .spawn()
        .map_err(|err| CliError::Message(format!("failed to run `{}`: {err}", binary.display())))
}

fn start_watch_build(file: &str, out_dir: Option<&Path>, release: bool) -> Option<Child> {
    match build_project(file, out_dir, true, release) {
        Ok(result) => match spawn_binary(&result.binary) {
            Ok(child) => {
                eprintln!("Running {}", result.binary.display());
                Some(child)
            }
            Err(CliError::Message(message)) => {
                eprintln!("error: {message}");
                None
            }
            Err(CliError::Compile(err)) => {
                print_diagnostic(&err);
                None
            }
        },
        Err(CliError::Compile(err)) => {
            print_diagnostic(&err);
            None
        }
        Err(CliError::Message(message)) => {
            eprintln!("error: {message}");
            None
        }
    }
}

fn cmd_watch(args: &[String]) -> Result<i32, CliError> {
    let parsed = parse_args(args, true, true)?;
    let file = parsed.file;
    let mut child = start_watch_build(&file, parsed.out_dir.as_deref(), parsed.release);
    let mut paths = watch_source_paths(&file);
    let mut last_snapshot = file_snapshot(&paths);
    eprintln!("Watching {} (Ctrl+C to stop) ...", file);

    loop {
        thread::sleep(Duration::from_millis(350));
        let refreshed_paths = watch_source_paths(&file);
        if !refreshed_paths.is_empty() {
            paths = refreshed_paths;
        }
        let snapshot = file_snapshot(&paths);
        if snapshot != last_snapshot {
            if let Some(mut running) = child.take() {
                let _ = running.kill();
                let _ = running.wait();
            }
            eprintln!("Change detected; rebuilding {} ...", file);
            child = start_watch_build(&file, parsed.out_dir.as_deref(), parsed.release);
            paths = watch_source_paths(&file);
            last_snapshot = file_snapshot(&paths);
            continue;
        }
        if let Some(running) = child.as_mut() {
            if matches!(running.try_wait(), Ok(Some(_))) {
                child = None;
            }
        }
    }
}

/// Turn a file path into a valid Cargo package name.
fn package_name(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("app");
    let mut name = String::new();
    let mut last_underscore = false;
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
            last_underscore = false;
        } else if !last_underscore && !name.is_empty() {
            name.push('_');
            last_underscore = true;
        }
    }
    let name = name.trim_matches('_').to_string();
    if name.is_empty() {
        return "avngr_app".to_string();
    }
    if name
        .chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        return format!("avngr_{name}");
    }
    if matches!(
        name.as_str(),
        "test" | "build" | "core" | "std" | "alloc" | "proc-macro"
    ) {
        return format!("avngr_{name}");
    }
    name
}

fn cargo_toml(package: &str, main_rs: &str) -> String {
    // Only declare the crates the generated program actually references, so
    // simple programs stay small and do not trigger unused-dependency warnings.
    let needs_tokio = main_rs.contains("tokio::");
    let needs_axum = main_rs.contains("axum::");
    let needs_tower_http = main_rs.contains("tower_http::");
    let needs_serde = main_rs.contains("serde::")
        || main_rs.contains("Serialize")
        || main_rs.contains("Deserialize");
    let needs_serde_json = main_rs.contains("serde_json");
    let needs_sqlx = main_rs.contains("sqlx::");
    let needs_dotenv = main_rs.contains("dotenvy::");

    let mut dependencies = String::new();
    if needs_tokio {
        dependencies.push_str("tokio = { version = \"1\", features = [\"full\"] }\n");
    }
    if needs_axum {
        dependencies.push_str("axum = \"0.8\"\n");
    }
    if needs_tower_http {
        dependencies.push_str("tower-http = { version = \"0.6\", features = [\"cors\"] }\n");
    }
    if needs_serde {
        dependencies.push_str("serde = { version = \"1\", features = [\"derive\"] }\n");
    }
    if needs_serde_json {
        dependencies.push_str("serde_json = \"1\"\n");
    }
    if needs_sqlx {
        dependencies.push_str(
            "sqlx = { version = \"0.8\", features = [\"runtime-tokio\", \"postgres\", \"json\", \"tls-rustls\"] }\n",
        );
    }
    if needs_dotenv {
        dependencies.push_str("dotenvy = \"0.15\"\n");
    }

    let mut out =
        format!("[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    if !dependencies.is_empty() {
        out.push_str("\n[dependencies]\n");
        out.push_str(&dependencies);
    }
    out
}

fn print_diagnostic(err: &CompileError) {
    eprintln!("error: {}", err.message);
    let Some(span) = &err.span else {
        return;
    };
    eprintln!(" --> {}:{}:{}", span.file, span.line, span.col);
    let Ok(source) = fs::read_to_string(&span.file) else {
        return;
    };
    let Some(line_text) = source.lines().nth(span.line.saturating_sub(1)) else {
        return;
    };
    let line_no = span.line.to_string();
    let pad = " ".repeat(line_no.len());
    eprintln!("{pad} |");
    eprintln!("{line_no} | {line_text}");
    let caret_pad = " ".repeat(span.col.saturating_sub(1));
    eprintln!("{pad} | {caret_pad}^");
}

fn cmd_init(args: &[String]) -> Result<i32, CliError> {
    if args.len() != 1 {
        return Err(CliError::Message(
            "expected a directory name: `avngr init <dir>`".to_string(),
        ));
    }
    let dir = Path::new(&args[0]);
    if dir.exists()
        && dir
            .read_dir()
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
    {
        return Err(CliError::Message(format!(
            "directory `{}` already exists and is not empty",
            dir.display()
        )));
    }
    fs::create_dir_all(dir)
        .map_err(|err| CliError::Message(format!("failed to create `{}`: {err}", dir.display())))?;

    let main_avngr = "\
mission main() {
    jarvis(\"Avengers, assemble!\")
}
";
    let gitignore = "/avngr-build/\n.env\n";
    let env_example = "DATABASE_URL=postgres://user:password@localhost:5432/avngr\n";

    fs::write(dir.join("main.avngr"), main_avngr)
        .map_err(|err| CliError::Message(format!("failed to write main.avngr: {err}")))?;
    fs::write(dir.join(".gitignore"), gitignore)
        .map_err(|err| CliError::Message(format!("failed to write .gitignore: {err}")))?;
    fs::write(dir.join(".env.example"), env_example)
        .map_err(|err| CliError::Message(format!("failed to write .env.example: {err}")))?;

    println!("Created new AVNGR project in {}", dir.display());
    println!("  cd {}", dir.display());
    println!("  avngr run main.avngr");
    Ok(0)
}

fn check_tool(program: &str, version_arg: &str) -> Option<String> {
    let output = Command::new(program).arg(version_arg).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Some(stderr.lines().next().unwrap_or("").trim().to_string())
    } else {
        Some(first.to_string())
    }
}

fn cmd_doctor() -> Result<i32, CliError> {
    let mut ok = true;
    for (name, arg, required, hint) in [
        (
            "rustc",
            "--version",
            true,
            "Install Rust from https://rustup.rs/",
        ),
        (
            "cargo",
            "--version",
            true,
            "Install Rust from https://rustup.rs/",
        ),
    ] {
        match check_tool(name, arg) {
            Some(ver) => println!("[ok]      {name}: {ver}"),
            None => {
                println!("[missing] {name}: not found ({hint})");
                if required {
                    ok = false;
                }
            }
        }
    }

    let cc = check_tool("gcc", "--version")
        .or_else(|| check_tool("clang", "--version"))
        .or_else(|| check_tool("cl", "/?"));
    match cc {
        Some(ver) => println!("[ok]      C compiler (for assemble sql): {ver}"),
        None => println!(
            "[warn]    C compiler: not found (only needed for `assemble sql`; install Visual Studio Build Tools or MinGW GCC)"
        ),
    }

    if ok {
        println!("\nYour environment is ready for AVNGR.");
        Ok(0)
    } else {
        println!("\nInstall the missing required tools above, then restart your terminal.");
        Ok(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn run_builds_debug_by_default_and_release_with_flag() {
        let default = parse_args(&args(&["app.avngr"]), true, true).unwrap();
        assert!(!default.release);
        assert_eq!(build_profile(true, default.release), "debug");

        let release = parse_args(&args(&["app.avngr", "--release"]), true, true).unwrap();
        assert!(release.release);
        assert_eq!(build_profile(true, release.release), "release");
    }

    #[test]
    fn build_is_always_release_and_accepts_release_flag() {
        let default = parse_args(&args(&["app.avngr"]), true, true).unwrap();
        assert_eq!(build_profile(false, default.release), "release");

        let explicit = parse_args(&args(&["app.avngr", "--release"]), true, true).unwrap();
        assert!(explicit.release);
        assert_eq!(build_profile(false, explicit.release), "release");
    }

    #[test]
    fn check_rejects_out_and_release_options() {
        let err = parse_args(&args(&["app.avngr", "--release"]), false, false).unwrap_err();
        match err {
            CliError::Message(message) => {
                assert!(message.contains("`--release` is not supported"));
            }
            other => panic!("expected CLI message, got {other:?}"),
        }

        let err = parse_args(&args(&["app.avngr", "--out", "dir"]), false, false).unwrap_err();
        match err {
            CliError::Message(message) => {
                assert!(message.contains("`--out` is not supported"));
            }
            other => panic!("expected CLI message, got {other:?}"),
        }
    }

    #[test]
    fn cargo_toml_enables_sqlx_tls_only_when_needed() {
        let toml = cargo_toml("app", "fn main() { let _ = sqlx::query(\"SELECT 1\"); }\n");
        assert!(toml.contains(
            "sqlx = { version = \"0.8\", features = [\"runtime-tokio\", \"postgres\", \"json\", \"tls-rustls\"] }"
        ));

        let plain = cargo_toml("app", "fn main() {}\n");
        assert!(!plain.contains("sqlx"));
    }

    #[test]
    fn cargo_toml_adds_cors_dotenv_and_query_dependencies_only_when_used() {
        let sql_and_dotenv = cargo_toml(
            "app",
            "async fn main() { dotenvy::dotenv().ok(); let _ = sqlx::query(\"SELECT 1\"); }\n",
        );
        assert!(sql_and_dotenv.contains("dotenvy = \"0.15\""));
        assert!(!sql_and_dotenv.contains("tower-http"));
        assert!(sql_and_dotenv.contains("tls-rustls"));

        let cors = cargo_toml(
            "app",
            "fn main() { let _ = axum::Router::new().layer(tower_http::cors::CorsLayer::permissive()); }\n",
        );
        assert!(cors.contains("tower-http = { version = \"0.6\", features = [\"cors\"] }"));
        assert!(!cors.contains("dotenvy"));
        assert!(!cors.contains("sqlx"));

        let query = cargo_toml(
            "app",
            "#[derive(Debug, serde::Deserialize)]\nstruct QueryParams { q: String }\nfn f(_: axum::extract::Query<QueryParams>) {}\n",
        );
        assert!(query.contains("serde = { version = \"1\", features = [\"derive\"] }"));
        assert!(query.contains("axum = \"0.8\""));
        assert!(!query.contains("tower-http"));
        assert!(!query.contains("dotenvy"));

        let plain = cargo_toml("app", "fn main() {}\n");
        assert!(!plain.contains("tower-http"));
        assert!(!plain.contains("dotenvy"));
    }

    #[test]
    fn generated_v3_project_wires_dependencies_to_generated_source() {
        let source = r#"
            assemble http
            assemble sql

            portal GET "/search" (q: string) {
                stark filter = q
                shield cerebro db.query_all("SELECT 1") as rows {
                    extract http.json(rows)
                } breach err {
                    extract http.error(500, "db error")
                }
            }

            mission main() {
                http.cors()
                stark db = sql.connect("DATABASE_URL")
                http.listen(8080)
            }
        "#;
        let program = avngr::parse_source(source, "test.avngr").unwrap();
        let main_rs = codegen::generate_rust(&program).unwrap();

        assert!(main_rs.contains("async fn main() {\n    dotenvy::dotenv().ok();"));
        assert!(main_rs.contains(".layer(tower_http::cors::CorsLayer::permissive())"));
        assert!(main_rs.contains("Query(__avngr_query): Query<__AvngrQueryGetSearch>"));
        assert!(main_rs.contains("extract::{Query, State},"));
        assert!(main_rs.contains("#[derive(Debug, serde::Deserialize)]"));

        let toml = cargo_toml("app", &main_rs);
        assert!(toml.contains("tokio = { version = \"1\", features = [\"full\"] }"));
        assert!(toml.contains("axum = \"0.8\""));
        assert!(toml.contains("tower-http = { version = \"0.6\", features = [\"cors\"] }"));
        assert!(toml.contains("serde = { version = \"1\", features = [\"derive\"] }"));
        assert!(toml.contains("serde_json = \"1\""));
        assert!(toml.contains(
            "sqlx = { version = \"0.8\", features = [\"runtime-tokio\", \"postgres\", \"json\", \"tls-rustls\"] }"
        ));
        assert!(toml.contains("dotenvy = \"0.15\""));
    }
}
