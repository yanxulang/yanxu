pub mod application;
pub mod ast;
#[cfg(feature = "full-toolchain")]
pub mod benchmark;
pub mod budget;
pub mod build_info;
pub mod bytecode;
#[cfg(feature = "full-toolchain")]
pub mod compatibility;
#[cfg(feature = "full-toolchain")]
pub mod debugger;
#[cfg(feature = "full-toolchain")]
pub mod diagnostic;
#[cfg(feature = "full-toolchain")]
pub mod docgen;
#[cfg(feature = "full-toolchain")]
pub mod embed;
#[cfg(feature = "full-toolchain")]
pub mod engineering;
#[cfg(feature = "full-toolchain")]
pub mod ffi;
#[cfg(feature = "full-toolchain")]
pub mod formatter;
#[cfg(feature = "full-toolchain")]
pub mod fuzzing;
pub mod gui_bundle;
pub mod host_events;
pub mod host_handles;
pub mod lexer;
#[cfg(feature = "full-toolchain")]
pub mod lint;
#[cfg(feature = "full-toolchain")]
pub mod lsp;
#[cfg(feature = "full-toolchain")]
pub mod migration;
pub mod native_abi_v2;
pub mod package;
pub mod parser;
pub mod permissions;
#[cfg(all(feature = "full-toolchain", not(target_family = "wasm")))]
pub mod repl;
pub mod resolver;
#[cfg(feature = "full-toolchain")]
pub mod semantic;
pub mod source;
pub mod stdlib;
pub(crate) mod stdlib_v15;
#[cfg(feature = "full-toolchain")]
pub mod testing;
pub mod token;
#[cfg(feature = "full-toolchain")]
pub mod type_checker;
pub mod type_model;
pub mod vm;
#[cfg(feature = "full-toolchain")]
pub mod wasm;

use bytecode::CompileError;
use lexer::LexError;
use parser::ParseError;
use resolver::SemanticError;
use std::fmt;
use std::path::{Path, PathBuf};
use vm::{Vm, VmError, VmValue};

#[derive(Debug)]
#[non_exhaustive]
pub enum YanxuError {
    Lex(LexError),
    Parse(ParseError),
    Compile(CompileError),
    Runtime(VmError),
    Semantic(SemanticError),
    Io(String),
}

impl fmt::Display for YanxuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lex(error) => write!(f, "{error}"),
            Self::Parse(error) => write!(f, "{error}"),
            Self::Compile(error) => write!(f, "{error}"),
            Self::Runtime(error) => write!(f, "{error}"),
            Self::Semantic(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "文卷有误：{error}"),
        }
    }
}

impl std::error::Error for YanxuError {}

impl YanxuError {
    pub fn process_exit_code(&self) -> Option<i32> {
        match self {
            Self::Runtime(error) => error.process_exit_code(),
            _ => None,
        }
    }
}

pub fn parse(source: &str) -> Result<Vec<ast::Stmt>, YanxuError> {
    parse_named(source, "<文句>")
}

pub fn parse_named(source: &str, name: impl Into<String>) -> Result<Vec<ast::Stmt>, YanxuError> {
    let name = name.into();
    package::validate_module_source_size(Path::new(&name), source.len() as u64)
        .map_err(|error| YanxuError::Io(module_manifest_error(error)))?;
    let tokens = lexer::scan_named(source, name).map_err(YanxuError::Lex)?;
    let statements = parser::parse(tokens).map_err(YanxuError::Parse)?;
    resolver::resolve(&statements).map_err(YanxuError::Semantic)?;
    Ok(statements)
}

pub fn run(source: &str) -> Result<VmValue, YanxuError> {
    let mut vm = Vm::new();
    run_with(&mut vm, source)
}

pub fn run_with(vm: &mut Vm, source: &str) -> Result<VmValue, YanxuError> {
    let statements = parse(source)?;
    let chunk = bytecode::compile(&statements).map_err(YanxuError::Compile)?;
    vm.execute(&chunk).map_err(YanxuError::Runtime)
}

pub fn run_file(path: impl AsRef<Path>) -> Result<VmValue, YanxuError> {
    let mut vm = Vm::new();
    run_file_with(&mut vm, path)
}

pub fn run_file_with(vm: &mut Vm, path: impl AsRef<Path>) -> Result<VmValue, YanxuError> {
    let path = path.as_ref();
    let (canonical, source) = read_module_source_file(path).map_err(YanxuError::Io)?;
    let statements = parse_named(&source, canonical.display().to_string())?;
    let chunk = bytecode::compile(&statements).map_err(YanxuError::Compile)?;
    let directory = canonical.parent().unwrap_or_else(|| Path::new("."));
    vm.execute_in_directory(&chunk, directory)
        .map_err(YanxuError::Runtime)
}

pub(crate) fn resolve_module_file_path(
    requested: &Path,
) -> Result<package::ResolvedImportFile, String> {
    let requested_absolute = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("不能定位当前目录：{error}"))?
            .join(requested)
    };
    let current_base = requested_absolute
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let mut roots = package::TrustedPackageRoots::default();
    roots
        .resolve_import_file(current_base, &requested_absolute, false)
        .map(|(resolved, _)| resolved)
        .map_err(module_manifest_error)
}

pub(crate) fn read_module_source_file(requested: &Path) -> Result<(PathBuf, String), String> {
    let resolved = resolve_module_file_path(requested)?;
    let canonical = resolved.path().to_path_buf();
    let resolved = resolved.open().map_err(module_manifest_error)?;
    let source = package::read_resolved_module_source_snapshot(resolved)
        .map_err(|error| format!("不能读取“{}”：{error}", canonical.display()))?;
    Ok((canonical, source))
}

fn module_manifest_error(error: package::ManifestError) -> String {
    if error.code() == "PACKAGE000" {
        error.to_string()
    } else {
        format!(
            "[{}] {}：{}",
            error.code(),
            error.path.display(),
            error.diagnostic_message()
        )
    }
}
