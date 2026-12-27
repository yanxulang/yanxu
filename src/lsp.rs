//! 言序 Language Server Protocol 实现。
//!
//! 服务以 UTF-16 LSP 坐标对外，语义功能共享 [`crate::semantic::SemanticIndex`]，
//! 包括补全、定义、引用、重命名、悬停和文档符号。同一会话中，未变化的补全、
//! 定义和悬停复用模块图与语义索引；文档全文替换只丢掉该文档和它的反向依赖。

use crate::ast::{Stmt, StmtKind, TypePath, Visibility};
use crate::semantic::{SemanticIndex, Symbol, SymbolKind};
use crate::source::{SourceFile, Span};
use crate::token::TokenKind;
use crate::type_model::{ModuleId, TypeDeclarationKind, TypeId};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const KEYWORDS: &[&str] = &[
    "令",
    "定",
    "置",
    "为",
    "言",
    "若",
    "则",
    "否则若",
    "或若",
    "否则",
    "匹",
    "案",
    "终",
    "当",
    "逐",
    "于",
    "跳出",
    "继续",
    "异",
    "候",
    "法",
    "归",
    "类",
    "枚",
    "承",
    "父",
    "协",
    "纳",
    "域",
    "公",
    "私",
    "只",
    "静",
    "此",
    "引",
    "试",
    "救",
    "终了",
    "抛",
    "真",
    "假",
    "空",
    "是",
    "且",
    "或",
    "非",
    "整除",
];

pub fn serve() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_io(stdin.lock(), stdout.lock())
}

fn serve_io<R: BufRead, W: Write>(mut reader: R, mut writer: W) -> io::Result<()> {
    let mut session = LspSession::default();
    while let Some(message) = read_message(&mut reader)? {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        match method {
            "initialize" => {
                session.configure_workspace_roots(&message);
                respond(&mut writer, id, initialize_result())?;
            }
            "initialized" => {}
            "shutdown" => respond(&mut writer, id, Value::Null)?,
            "exit" => break,
            "textDocument/didOpen" => {
                if let Some(document) = message.pointer("/params/textDocument") {
                    let uri = document.get("uri").and_then(Value::as_str).unwrap_or("");
                    let text = document.get("text").and_then(Value::as_str).unwrap_or("");
                    if validate_lsp_source_size(uri, text).is_ok() {
                        session.set_document(uri, text);
                    } else {
                        session.close_document(uri);
                    }
                    publish(&mut writer, uri, text)?;
                }
            }
            "textDocument/didChange" => {
                let uri = document_uri(&message);
                if let Some(changes) = message
                    .pointer("/params/contentChanges")
                    .and_then(Value::as_array)
                    && !changes.is_empty()
                {
                    let current = session.document_source(uri).unwrap_or("");
                    let updated = apply_content_changes(current, changes);
                    if validate_lsp_source_size(uri, &updated).is_ok() {
                        session.set_document(uri, &updated);
                    } else {
                        session.close_document(uri);
                    }
                    publish(&mut writer, uri, &updated)?;
                }
            }
            "workspace/didChangeWatchedFiles" => {
                let mut invalidate_all = false;
                let mut touched_uris = Vec::new();
                if let Some(changes) = message.pointer("/params/changes").and_then(Value::as_array)
                {
                    for change in changes {
                        if let Some(uri) = change.get("uri").and_then(Value::as_str) {
                            if uri.ends_with("言序.toml") || uri.ends_with("言序.lock") {
                                invalidate_all = true;
                            } else {
                                session.invalidate_uri(uri);
                                touched_uris.push(uri.to_owned());
                            }
                        }
                    }
                }
                if invalidate_all {
                    session.invalidate_all_modules();
                }
                if invalidate_all || !touched_uris.is_empty() {
                    let open_docs: Vec<(String, String)> = session
                        .documents
                        .iter()
                        .map(|(uri, doc)| (uri.clone(), doc.source.clone()))
                        .collect();
                    for (uri, source) in open_docs {
                        publish(&mut writer, &uri, &source)?;
                    }
                }
            }
            "textDocument/didClose" => {
                let uri = document_uri(&message);
                session.close_document(uri);
                publish_diagnostics(&mut writer, uri, &[])?;
            }
            "textDocument/formatting" => {
                let uri = document_uri(&message);
                let source = session.document_source(uri).map(str::to_owned);
                let edits = validate_lsp_document_path(uri)
                    .ok()
                    .and(source)
                    .and_then(|source| {
                        crate::formatter::format_source_named(&source, uri)
                            .ok()
                            .map(|formatted| {
                                json!([{
                                    "range": full_document_range(&source),
                                    "newText": formatted
                                }])
                            })
                    });
                respond(&mut writer, id, edits.unwrap_or_else(|| json!([])))?;
            }
            "textDocument/codeAction" => {
                let uri = document_uri(&message);
                let source = session.document_source(uri).map(str::to_owned);
                let actions = validate_lsp_document_path(uri)
                    .ok()
                    .and(source)
                    .map(|source| code_actions(uri, &source, &message))
                    .unwrap_or_else(|| json!([]));
                respond(&mut writer, id, actions)?;
            }
            "textDocument/semanticTokens/full" => {
                let uri = document_uri(&message);
                let source = session.document_source(uri).map(str::to_owned);
                let result = validate_lsp_document_path(uri)
                    .ok()
                    .and(source)
                    .map(|source| session.semantic_tokens_full(uri, &source))
                    .unwrap_or_else(|| json!({"data": []}));
                respond(&mut writer, id, result)?;
            }
            "textDocument/completion"
            | "textDocument/definition"
            | "textDocument/references"
            | "textDocument/prepareRename"
            | "textDocument/rename"
            | "textDocument/hover"
            | "textDocument/documentSymbol" => {
                let uri = document_uri(&message);
                let source = session.document_source(uri).map(str::to_owned);
                let result = source.map_or(Value::Null, |source| {
                    session.semantic_response(method, uri, &source, &message)
                });
                respond(&mut writer, id, result)?;
            }
            "workspace/symbol" => {
                let query = message
                    .pointer("/params/query")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let result = session.workspace_symbols(query);
                respond(&mut writer, id, result)?;
            }
            _ if id.is_some() => respond_error(&mut writer, id, -32601, "方法尚未支持")?,
            _ => {}
        }
    }
    Ok(())
}

const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "keyword",
    "type",
    "class",
    "interface",
    "function",
    "method",
    "property",
    "variable",
    "parameter",
    "string",
    "number",
    "operator",
    "namespace",
];

const SEMANTIC_TOKEN_MODIFIERS: &[&str] = &["declaration", "readonly"];

fn initialize_result() -> Value {
    json!({
        "capabilities": {
            "positionEncoding": "utf-16",
            "textDocumentSync": {"openClose": true, "change": 2},
            "documentFormattingProvider": true,
            "codeActionProvider": true,
            "semanticTokensProvider": {
                "legend": {
                    "tokenTypes": SEMANTIC_TOKEN_TYPES,
                    "tokenModifiers": SEMANTIC_TOKEN_MODIFIERS
                },
                "full": true
            },
            "completionProvider": {"triggerCharacters": [".", "：", "，", ","]},
            "definitionProvider": true,
            "referencesProvider": true,
            "renameProvider": {"prepareProvider": true},
            "hoverProvider": true,
            "documentSymbolProvider": true,
            "workspaceSymbolProvider": true
        },
        "serverInfo": {"name": "yanxu-lsp", "version": env!("CARGO_PKG_VERSION")}
    })
}

#[cfg(test)]
fn semantic_response(method: &str, uri: &str, source: &str, request: &Value) -> Value {
    let mut session = LspSession::default();
    session.set_document(uri, source);
    session.semantic_response(method, uri, source, request)
}

fn package_member_completion_items(
    session: &mut LspSession,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> Vec<Value> {
    let Some(alias) = module_alias_at_completion(source, line, column) else {
        return Vec::new();
    };
    let import_pattern =
        regex::Regex::new(r#"引\s*「包:([^」]+)」\s*[为作]\s*([\p{L}_][\p{L}\p{N}_]*)"#)
            .expect("static package import regex");
    let Some(package_path) = import_pattern.captures_iter(source).find_map(|captures| {
        (captures.get(2)?.as_str() == alias).then(|| captures.get(1).unwrap().as_str().to_owned())
    }) else {
        return Vec::new();
    };
    if let Ok(target_id) = session.load_import_for_uri(uri, &format!("包:{package_path}"))
        && let Some(target_module) = session.modules.get(&target_id)
        && !target_module.exports.is_empty()
    {
        return target_module
            .exports
            .iter()
            .map(|(export_name, export)| {
                json!({
                    "label": export_name,
                    "kind": export.symbol.kind.completion_kind(),
                    "detail": export.symbol.detail,
                    "documentation": export.symbol.documentation.clone().unwrap_or_else(|| {
                        format!("包:{package_path}.{export_name}")
                    }),
                    "sortText": format!("0-package-member-{export_name}")
                })
            })
            .collect();
    }
    let Some(path) = uri_file_path(uri) else {
        return Vec::new();
    };
    let Some(manifest) = crate::package::discover(&path).ok().flatten() else {
        return Vec::new();
    };
    // Language servers must never introduce network I/O while completing.
    let Ok((graph, capabilities)) =
        crate::package::resolve_graph_with_capabilities(&manifest, true)
    else {
        return Vec::new();
    };
    let (dependency_alias, export_name) = package_path
        .split_once('/')
        .map_or((package_path.as_str(), "默认"), |(alias, export)| {
            (alias, export)
        });
    let Some(id) = graph.root_dependencies.get(dependency_alias) else {
        return Vec::new();
    };
    let Some(dependency) = graph.packages.get(id) else {
        return Vec::new();
    };
    let Some(export) = dependency.locked.exports.get(export_name) else {
        return Vec::new();
    };
    let module_path = dependency.root.join(export);
    let mut trusted_package_roots = crate::package::TrustedPackageRoots::default();
    if capabilities.extend(&mut trusted_package_roots).is_err()
        || trusted_package_roots
            .validate_requested_import(&dependency.root, &module_path, true)
            .is_err()
    {
        return Vec::new();
    }
    let Ok(Some(resolved_module)) =
        trusted_package_roots.resolve_existing_module_file(&module_path)
    else {
        return Vec::new();
    };
    let canonical_module = resolved_module.path().to_path_buf();
    if trusted_package_roots
        .authorize_module(&module_path, &canonical_module)
        .is_err()
    {
        return Vec::new();
    }
    let Ok(module_source) = crate::package::read_resolved_module_source_snapshot(resolved_module)
    else {
        return Vec::new();
    };
    let module_name = canonical_module.display().to_string();
    let Ok(tokens) = crate::lexer::scan_named(&module_source, &module_name) else {
        return Vec::new();
    };
    let Ok(statements) = crate::parser::parse(tokens) else {
        return Vec::new();
    };
    let public = statements
        .iter()
        .filter(|statement| statement.public)
        .flat_map(|statement| match &statement.kind {
            crate::ast::StmtKind::Let { name, .. }
            | crate::ast::StmtKind::Function { name, .. }
            | crate::ast::StmtKind::Class { name, .. }
            | crate::ast::StmtKind::Enum { name, .. }
            | crate::ast::StmtKind::Protocol { name, .. } => vec![name.as_str()],
            crate::ast::StmtKind::Destructure { pattern, .. } => pattern
                .bound_names()
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
            _ => Vec::new(),
        })
        .collect::<std::collections::HashSet<_>>();
    if session
        .ensure_external_index(&module_name, &module_source)
        .is_err()
    {
        return Vec::new();
    }
    let index = &session.external_indexes[&module_name].1;
    index
        .symbols()
        .iter()
        .filter(|symbol| symbol.container.is_none() && public.contains(symbol.name.as_str()))
        .map(|symbol| {
            json!({
                "label": symbol.name,
                "kind": symbol.kind.completion_kind(),
                "detail": symbol.detail,
                "documentation": symbol.documentation.clone().unwrap_or_else(|| {
                    format!("包:{package_path}.{}", symbol.name)
                }),
                "sortText": format!("0-package-member-{}", symbol.name)
            })
        })
        .collect()
}

fn module_alias_at_completion(source: &str, line: usize, column: usize) -> Option<String> {
    let prefix = source
        .lines()
        .nth(line.saturating_sub(1))?
        .chars()
        .take(column.saturating_sub(1))
        .collect::<String>();
    let tokens = crate::lexer::scan(&prefix).ok()?;
    let mut kinds = tokens
        .iter()
        .map(|token| &token.kind)
        .filter(|kind| !matches!(kind, TokenKind::Eof))
        .rev();
    if !matches!(kinds.next(), Some(TokenKind::Dot)) {
        return None;
    }
    match kinds.next() {
        Some(TokenKind::Identifier(alias)) => Some(alias.clone()),
        _ => None,
    }
}

fn package_completion_items(uri: &str, source: &str, line: usize, column: usize) -> Vec<Value> {
    let prefix = source
        .lines()
        .nth(line.saturating_sub(1))
        .unwrap_or("")
        .chars()
        .take(column.saturating_sub(1))
        .collect::<String>();
    let Some(typed) = prefix
        .rsplit('「')
        .next()
        .and_then(|text| text.strip_prefix("包:"))
    else {
        return Vec::new();
    };
    let Some(path) = uri_file_path(uri) else {
        return Vec::new();
    };
    let Some(manifest) = crate::package::discover(&path).ok().flatten() else {
        return Vec::new();
    };
    let lock = crate::package::read_lock(manifest.root.join(crate::package::LOCK_NAME)).ok();
    let (requested_alias, export_prefix) = typed
        .split_once('/')
        .map_or((typed, None), |(alias, export)| (alias, Some(export)));
    if let Some(export_prefix) = export_prefix {
        let Some(lock) = lock else { return Vec::new() };
        let id = lock
            .root_dependencies
            .get(requested_alias)
            .or_else(|| lock.root_dev_dependencies.get(requested_alias));
        let Some(package) =
            id.and_then(|id| lock.packages.iter().find(|package| &package.id == id))
        else {
            return Vec::new();
        };
        return package
            .exports
            .keys()
            .filter(|name| name.starts_with(export_prefix))
            .map(|name| {
                json!({
                    "label": name,
                    "insertText": name,
                    "kind": 9,
                    "detail": format!("{} {} 的公开导出", package.name, package.version),
                    "documentation": format!("包:{requested_alias}/{name}"),
                    "sortText": format!("0-package-export-{name}")
                })
            })
            .collect();
    }
    manifest
        .dependencies
        .iter()
        .chain(manifest.dev_dependencies.iter())
        .filter(|(alias, _)| alias.starts_with(requested_alias))
        .map(|(alias, dependency)| {
            let locked = lock.as_ref().and_then(|lock| {
                lock.root_dependencies
                    .get(alias)
                    .or_else(|| lock.root_dev_dependencies.get(alias))
                    .and_then(|id| lock.packages.iter().find(|package| &package.id == id))
            });
            json!({
                "label": alias,
                "insertText": alias,
                "kind": 9,
                "detail": locked.map_or_else(
                    || dependency.to_string(),
                    |package| format!(
                        "{} {} · {}",
                        package.name,
                        package.version,
                        crate::package::safe_dependency_source_for_display(&package.source)
                    )
                ),
                "documentation": format!("包:{alias}；输入 / 可选择公开子模块"),
                "sortText": format!("0-package-{alias}")
            })
        })
        .collect()
}

fn uri_file_path(uri: &str) -> Option<std::path::PathBuf> {
    url::Url::parse(uri).ok()?.to_file_path().ok()
}

fn validate_lsp_source_size(uri: &str, source: &str) -> Result<(), crate::package::ManifestError> {
    let path = uri_file_path(uri).unwrap_or_else(|| PathBuf::from(uri));
    crate::package::validate_module_source_size(path, source.len() as u64)
}

fn validate_lsp_document_path(uri: &str) -> Result<(), String> {
    if uri.contains('\\') || uri.to_ascii_lowercase().contains("%5c") {
        return crate::package::validate_portable_path_text("\\")
            .map_err(|error| format!("[{}] {}", error.code, error.message));
    }
    let Some(path) = uri_file_path(uri) else {
        return Ok(());
    };
    validate_lsp_file_path(&path)
        .map(|_| ())
        .map_err(|error| format!("[{}] {}", error.code, error.message))
}

struct LspPathError {
    code: &'static str,
    message: String,
}

fn validate_lsp_file_path(path: &Path) -> Result<Option<PathBuf>, LspPathError> {
    let mut roots = crate::package::TrustedPackageRoots::default();
    roots
        .insert_discovered(path)
        .map_err(|error| LspPathError {
            code: error.code(),
            message: format!("{}：{}", error.path.display(), error.diagnostic_message()),
        })?;
    roots
        .authorize_module(path, path)
        .map_err(|error| LspPathError {
            code: error.code,
            message: error.diagnostic_message(),
        })?;
    let canonical = match roots.resolve_existing_module_file(path) {
        Ok(Some(resolved)) => Some(resolved.path().to_path_buf()),
        Ok(None) => fs::canonicalize(path).ok(),
        Err(error)
            if error.code == crate::package::PACKAGE_PATH_INVALID_CODE
                && error.message.contains("不存在") =>
        {
            None
        }
        Err(error) => {
            return Err(LspPathError {
                code: error.code,
                message: error.diagnostic_message(),
            });
        }
    };
    if let Some(canonical) = canonical.as_ref() {
        roots
            .insert_discovered(canonical)
            .map_err(|error| LspPathError {
                code: error.code(),
                message: format!("{}：{}", error.path.display(), error.diagnostic_message()),
            })?;
        roots
            .authorize_module(path, canonical)
            .map_err(|error| LspPathError {
                code: error.code,
                message: error.diagnostic_message(),
            })?;
    }
    Ok(canonical)
}

#[derive(Default)]
struct LspSession {
    documents: HashMap<String, OpenDocument>,
    modules: BTreeMap<ModuleId, LspModule>,
    complete_modules: BTreeSet<ModuleId>,
    dependencies: BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    reverse_dependencies: BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    fresh_roots: HashMap<String, FreshRoot>,
    loading: BTreeSet<ModuleId>,
    external_indexes: HashMap<String, (String, SemanticIndex)>,
    package_root: Option<PathBuf>,
    trusted_package_roots: crate::package::TrustedPackageRoots,
    workspace_roots: Vec<PathBuf>,
    parsed_modules: usize,
}

struct OpenDocument {
    source: String,
    index: Option<SemanticIndex>,
}

struct FreshRoot {
    source: String,
    root: ModuleId,
}

struct LspModule {
    uri: String,
    source: String,
    imports: BTreeMap<String, ModuleId>,
    member_imports: Vec<LspMemberImport>,
    imported_members: BTreeMap<String, LspExport>,
    exports: BTreeMap<String, LspExport>,
    local_types: BTreeMap<String, TypeId>,
}

#[derive(Clone)]
struct LspMemberBinding {
    name: String,
    alias: String,
    name_span: Span,
    alias_span: Option<Span>,
}

#[derive(Clone)]
struct LspMemberImport {
    target: ModuleId,
    bindings: Vec<LspMemberBinding>,
}

#[derive(Clone)]
struct LspExport {
    symbol: Symbol,
    statement: Stmt,
    module_id: ModuleId,
    type_id: Option<TypeId>,
    target_module: Option<ModuleId>,
}

struct CrossFileTarget {
    defining_module: ModuleId,
    canonical_name: String,
    cursor_span: Span,
    local_alias_only: bool,
}

struct QualifiedSelection {
    segments: Vec<String>,
    selected: usize,
    span: Span,
}

fn resolve_module<'a>(
    modules: &'a BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    segments: &[String],
) -> Option<&'a LspModule> {
    let root = modules.get(root)?;
    let (alias, rest) = segments.split_first()?;
    let mut module_id = root.imports.get(alias)?;
    for segment in rest {
        let module = modules.get(module_id)?;
        module_id = module.exports.get(segment)?.target_module.as_ref()?;
    }
    modules.get(module_id)
}

fn resolve_export<'a>(
    modules: &'a BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    segments: &[String],
) -> Option<&'a LspExport> {
    let (last, module_segments) = segments.split_last()?;
    let module = resolve_module(modules, root, module_segments)?;
    module.exports.get(last)
}

fn resolve_type(
    modules: &BTreeMap<ModuleId, LspModule>,
    module_id: &ModuleId,
    path: &TypePath,
) -> Option<TypeId> {
    let names = path.names().map(str::to_owned).collect::<Vec<_>>();
    let module = modules.get(module_id)?;
    match names.as_slice() {
        [name] => module.local_types.get(name).cloned(),
        [alias, rest @ ..] => {
            let mut target = module.imports.get(alias)?;
            for segment in &rest[..rest.len().saturating_sub(1)] {
                let module = modules.get(target)?;
                target = module.exports.get(segment)?.target_module.as_ref()?;
            }
            let module = modules.get(target)?;
            module.exports.get(rest.last()?)?.type_id.clone()
        }
        [] => None,
    }
}

struct ParsedModuleSurface {
    imports: Vec<(String, String, bool, Stmt)>,
    member_imports: Vec<(String, Vec<crate::ast::ImportMember>, bool)>,
    exports: BTreeMap<String, LspExport>,
    local_types: BTreeMap<String, TypeId>,
    public_modules: Vec<(String, Symbol, Stmt)>,
}

fn parse_module_surface(
    statements: &[Stmt],
    semantic: &SemanticIndex,
    module_id: &ModuleId,
) -> ParsedModuleSurface {
    let imports = statements
        .iter()
        .filter_map(|statement| {
            statement.namespace_import().map(|(path, alias)| {
                (
                    path.to_owned(),
                    alias.to_owned(),
                    statement.public,
                    statement.clone(),
                )
            })
        })
        .collect::<Vec<_>>();
    let member_imports = statements
        .iter()
        .filter_map(|statement| {
            statement
                .import_members()
                .map(|(path, members)| (path.to_owned(), members, statement.public))
        })
        .collect::<Vec<_>>();
    let mut exports = BTreeMap::new();
    let mut local_types = BTreeMap::new();
    for statement in statements {
        let (name, kind, declaration_kind) = match &statement.kind {
            StmtKind::Let { name, mutable, .. } => (
                name,
                if *mutable {
                    SymbolKind::Variable
                } else {
                    SymbolKind::Constant
                },
                None,
            ),
            StmtKind::Function { name, .. } => (name, SymbolKind::Function, None),
            StmtKind::Class { name, .. } => {
                (name, SymbolKind::Class, Some(TypeDeclarationKind::Class))
            }
            StmtKind::Enum { name, .. } => {
                (name, SymbolKind::Enum, Some(TypeDeclarationKind::Enum))
            }
            StmtKind::Protocol { name, .. } => (
                name,
                SymbolKind::Protocol,
                Some(TypeDeclarationKind::Protocol),
            ),
            _ => continue,
        };
        let type_id =
            declaration_kind.map(|kind| TypeId::new(module_id.clone(), name.clone(), kind));
        if let Some(type_id) = &type_id {
            local_types.insert(name.clone(), type_id.clone());
        }
        if statement.public
            && let Some(symbol) = top_level_symbol(semantic, name, kind)
        {
            exports.insert(
                name.clone(),
                LspExport {
                    symbol: symbol.clone(),
                    statement: statement.clone(),
                    module_id: module_id.clone(),
                    type_id,
                    target_module: None,
                },
            );
        }
    }
    let public_modules = imports
        .iter()
        .filter_map(|(_, alias, public, statement)| {
            if !public {
                return None;
            }
            top_level_symbol(semantic, alias, SymbolKind::Module)
                .cloned()
                .map(|symbol| (alias.clone(), symbol, statement.clone()))
        })
        .collect();
    ParsedModuleSurface {
        imports,
        member_imports,
        exports,
        local_types,
        public_modules,
    }
}

impl LspSession {
    fn document_source(&self, uri: &str) -> Option<&str> {
        self.documents
            .get(uri)
            .map(|document| document.source.as_str())
    }

    fn document_index(&self, uri: &str) -> &SemanticIndex {
        self.documents
            .get(uri)
            .and_then(|document| document.index.as_ref())
            .expect("语义索引已建立")
    }

    fn set_document(&mut self, uri: &str, text: &str) {
        if self
            .documents
            .get(uri)
            .is_some_and(|document| document.source == text)
        {
            return;
        }
        if !self.documents.contains_key(uri)
            && self
                .cached_source_for_uri(uri)
                .is_some_and(|cached| cached == text)
        {
            self.documents.insert(
                uri.to_owned(),
                OpenDocument {
                    source: text.to_owned(),
                    index: None,
                },
            );
            return;
        }
        if let Some(document) = self.documents.get_mut(uri) {
            document.source = text.to_owned();
            document.index = None;
        } else {
            self.documents.insert(
                uri.to_owned(),
                OpenDocument {
                    source: text.to_owned(),
                    index: None,
                },
            );
        }
        self.invalidate_uri(uri);
    }

    fn close_document(&mut self, uri: &str) {
        self.documents.remove(uri);
        self.invalidate_uri(uri);
    }

    fn ensure_index(&mut self, uri: &str, source: &str) -> Result<(), crate::YanxuError> {
        let source_changed = self
            .documents
            .get(uri)
            .is_some_and(|document| document.source != source);
        if source_changed || !self.documents.contains_key(uri) {
            self.set_document(uri, source);
        }
        if self
            .documents
            .get(uri)
            .is_some_and(|document| document.index.is_some())
        {
            return Ok(());
        }
        let index = match SemanticIndex::build(source, uri) {
            Ok(index) => index,
            Err(error) => match SemanticIndex::build_recovering(source, uri) {
                Some(recovered) => recovered,
                None => return Err(error),
            },
        };
        if let Some(document) = self.documents.get_mut(uri) {
            document.index = Some(index);
        }
        Ok(())
    }

    fn ensure_external_index(&mut self, key: &str, source: &str) -> Result<(), crate::YanxuError> {
        if self
            .external_indexes
            .get(key)
            .is_some_and(|(cached, _)| cached == source)
        {
            return Ok(());
        }
        let index = SemanticIndex::build(source, key)?;
        self.external_indexes
            .insert(key.to_owned(), (source.to_owned(), index));
        Ok(())
    }

    fn ensure_graph(&mut self, uri: &str, source: &str) -> Result<ModuleId, String> {
        if let Some(root) = self.fresh_root(uri, source) {
            return Ok(root);
        }
        validate_lsp_source_size(uri, source)
            .map_err(|error| format!("[{}] {}", error.code(), error.diagnostic_message()))?;
        let path = uri_file_path(uri).ok_or_else(|| "文档 URI 不是文件".to_owned())?;
        let canonical = validate_lsp_file_path(&path)
            .map_err(|error| format!("[{}] {}", error.code, error.message))?
            .unwrap_or_else(|| path.clone());
        let root = ModuleId::for_path(&canonical);
        if self.complete_modules.contains(&root)
            && self
                .modules
                .get(&root)
                .is_some_and(|module| module.source == source)
            && !self.closure_complete(&root)
        {
            self.clear_outgoing(&root);
            self.modules.remove(&root);
            self.complete_modules.remove(&root);
        }
        self.package_root = crate::package::discover(&canonical)
            .map_err(|error| error.to_string())?
            .map(|manifest| fs::canonicalize(&manifest.root).unwrap_or(manifest.root));
        self.trusted_package_roots = crate::package::TrustedPackageRoots::default();
        self.trusted_package_roots
            .insert_discovered(&canonical)
            .map_err(|error| error.to_string())?;
        let directory = canonical
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        self.load_module(root.clone(), canonical, source.to_owned(), &directory)?;
        if !self.closure_complete(&root) {
            return Err("模块图依赖没有完成".to_owned());
        }
        self.fresh_roots.insert(
            uri.to_owned(),
            FreshRoot {
                source: source.to_owned(),
                root: root.clone(),
            },
        );
        Ok(root)
    }

    fn configure_workspace_roots(&mut self, initialize_request: &Value) {
        let mut roots = Vec::new();
        if let Some(folders) = initialize_request
            .pointer("/params/workspaceFolders")
            .and_then(Value::as_array)
        {
            for folder in folders {
                if let Some(uri) = folder.get("uri").and_then(Value::as_str)
                    && let Some(path) = uri_file_path(uri)
                {
                    let canonical = fs::canonicalize(&path).unwrap_or(path);
                    if !roots.contains(&canonical) {
                        roots.push(canonical);
                    }
                }
            }
        }
        if roots.is_empty() {
            let root = initialize_request
                .pointer("/params/rootUri")
                .and_then(Value::as_str)
                .and_then(uri_file_path)
                .or_else(|| {
                    initialize_request
                        .pointer("/params/rootPath")
                        .and_then(Value::as_str)
                        .map(PathBuf::from)
                });
            if let Some(path) = root {
                roots.push(fs::canonicalize(&path).unwrap_or(path));
            }
        }
        self.workspace_roots = roots;
    }

    #[cfg(test)]
    fn set_workspace_roots(&mut self, roots: Vec<PathBuf>) {
        self.workspace_roots = roots
            .into_iter()
            .map(|root| fs::canonicalize(&root).unwrap_or(root))
            .collect();
    }

    fn semantic_response(
        &mut self,
        method: &str,
        uri: &str,
        source: &str,
        request: &Value,
    ) -> Value {
        if validate_lsp_document_path(uri).is_err()
            || validate_lsp_source_size(uri, source).is_err()
        {
            return if matches!(
                method,
                "textDocument/completion"
                    | "textDocument/references"
                    | "textDocument/documentSymbol"
            ) {
                json!([])
            } else {
                Value::Null
            };
        }
        let (line, utf16_column) = request_position(request);
        let column = character_column(source, line, utf16_column);
        let index_ready = self.ensure_index(uri, source).is_ok();
        if self.request_needs_module_graph(method, uri, source, line, column) {
            let _ = self.ensure_graph(uri, source);
        }
        if !index_ready {
            return if method == "textDocument/completion" {
                self.with_package_completions(
                    completion_items(
                        None,
                        line,
                        column,
                        standard_module_at_completion(source, line, column).as_deref(),
                    ),
                    uri,
                    source,
                    line,
                    column,
                )
            } else if method == "textDocument/documentSymbol" {
                json!([])
            } else {
                Value::Null
            };
        }
        match method {
            "textDocument/completion" => {
                let items = {
                    let index = self
                        .documents
                        .get(uri)
                        .and_then(|document| document.index.as_ref());
                    completion_items(
                        index,
                        line,
                        column,
                        standard_module_at_completion(source, line, column).as_deref(),
                    )
                };
                self.with_package_completions(items, uri, source, line, column)
            }
            "textDocument/definition" => self
                .cached_qualified_definition(uri, source, line, column)
                .or_else(|| self.cached_member_import_definition(uri, source, line, column))
                .unwrap_or_else(|| definition(self.document_index(uri), uri, source, line, column)),
            "textDocument/references" => {
                let include_declaration = request
                    .pointer("/params/context/includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.cross_file_references(uri, source, line, column, include_declaration)
                    .unwrap_or_else(|| {
                        references(
                            self.document_index(uri),
                            uri,
                            source,
                            line,
                            column,
                            include_declaration,
                        )
                    })
            }
            "textDocument/prepareRename" => self.prepare_rename_response(uri, source, line, column),
            "textDocument/rename" => self.rename_response(uri, source, line, column, request),
            "textDocument/hover" => self
                .cached_qualified_hover(uri, source, line, column)
                .or_else(|| self.cached_member_import_hover(uri, source, line, column))
                .unwrap_or_else(|| hover(self.document_index(uri), source, line, column)),
            "textDocument/documentSymbol" => document_symbols(self.document_index(uri), source),
            _ => Value::Null,
        }
    }

    fn request_needs_module_graph(
        &self,
        method: &str,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> bool {
        match method {
            "textDocument/completion" => {
                module_path_at_completion(source, line, column).is_some()
                    || member_import_at_completion(source, line, column).is_some()
            }
            "textDocument/definition" | "textDocument/hover" => {
                qualified_path_at(uri, source, line, column)
                    .is_some_and(|selection| selection.selected > 0)
                    || source_has_member_import(source)
            }
            "textDocument/references" | "textDocument/prepareRename" | "textDocument/rename" => {
                qualified_path_at(uri, source, line, column)
                    .is_some_and(|selection| selection.selected > 0)
                    || source_has_member_import(source)
                    || !self.workspace_roots.is_empty()
            }
            _ => false,
        }
    }

    fn with_package_completions(
        &mut self,
        mut completion: Value,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Value {
        if let Some(items) = completion["items"].as_array_mut() {
            items.extend(package_completion_items(uri, source, line, column));
            items.extend(contextual_import_keyword_items(source, line, column));
        }
        let member_import_items = member_import_completion_items(self, uri, source, line, column);
        if let Some(items) = completion["items"].as_array_mut() {
            items.extend(member_import_items);
        }
        let mut qualified_labels = BTreeSet::new();
        if let Some(root) = self.fresh_root(uri, source) {
            let qualified =
                qualified_module_completion_items(&self.modules, &root, source, line, column);
            for item in &qualified {
                if let Some(label) = item.get("label").and_then(Value::as_str) {
                    qualified_labels.insert(label.to_owned());
                }
            }
            if let Some(items) = completion["items"].as_array_mut() {
                items.extend(qualified);
            }
        }
        let members = package_member_completion_items(self, uri, source, line, column);
        if let Some(items) = completion["items"].as_array_mut() {
            items.extend(members.into_iter().filter(|item| {
                item.get("label")
                    .and_then(Value::as_str)
                    .is_none_or(|label| !qualified_labels.contains(label))
            }));
        }
        completion
    }

    fn cached_qualified_definition(
        &self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Option<Value> {
        let root = self.fresh_root(uri, source)?;
        qualified_definition(&self.modules, &root, uri, source, line, column)
    }

    fn cached_qualified_hover(
        &self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Option<Value> {
        let root = self.fresh_root(uri, source)?;
        qualified_hover(&self.modules, &root, uri, source, line, column)
    }

    fn cached_member_import_export(
        &self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Option<(&LspExport, Span)> {
        let root = self.fresh_root(uri, source)?;
        let module = self.modules.get(&root)?;
        for import in &module.member_imports {
            let target_module = self.modules.get(&import.target)?;
            for binding in &import.bindings {
                if span_contains_cursor(&binding.name_span, line, column) {
                    let export = target_module.exports.get(&binding.name)?;
                    return Some((export, binding.name_span.clone()));
                }
                if let Some(alias_span) = &binding.alias_span
                    && span_contains_cursor(alias_span, line, column)
                {
                    let export = target_module.exports.get(&binding.name)?;
                    return Some((export, alias_span.clone()));
                }
            }
        }
        let token_span = identifier_token_at(uri, source, line, column)?;
        if is_after_dot_in_source(uri, source, line, column) {
            return None;
        }
        let symbol = self.document_index(uri).symbol_at(line, column)?;
        if symbol.container.is_some() || symbol.type_name != "导入成员" {
            return None;
        }
        let export = module.imported_members.get(&symbol.name)?;
        Some((export, token_span))
    }

    fn cached_member_import_definition(
        &self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Option<Value> {
        let (export, _) = self.cached_member_import_export(uri, source, line, column)?;
        let target_module = self.modules.get(&export.module_id)?;
        Some(json!({
            "uri": target_module.uri,
            "range": range(&export.symbol.selection, &target_module.source)
        }))
    }

    fn cached_member_import_hover(
        &self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Option<Value> {
        let (export, span) = self.cached_member_import_export(uri, source, line, column)?;
        let markdown = qualified_hover_markdown(&self.modules, export);
        Some(json!({
            "contents": {"kind": "markdown", "value": markdown},
            "range": range(&span, source)
        }))
    }

    fn cached_external_symbol(&self, uri: &str, source: &str, line: usize, column: usize) -> bool {
        let Some(root) = self.fresh_root(uri, source) else {
            return false;
        };
        qualified_external_symbol(&self.modules, &root, uri, source, line, column)
    }

    fn is_editable_workspace_module(&self, module_id: &ModuleId) -> bool {
        if self.workspace_roots.is_empty() {
            return false;
        }
        let Some(module) = self.modules.get(module_id) else {
            return false;
        };
        let Some(path) = uri_file_path(&module.uri) else {
            return false;
        };
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        if canonical.components().any(|component| {
            matches!(
                component.as_os_str().to_str(),
                Some(".yanxu" | "target" | "node_modules" | ".git")
            )
        }) {
            return false;
        }
        self.workspace_roots
            .iter()
            .any(|root| canonical.starts_with(root))
    }

    fn load_workspace_modules(&mut self) {
        let files = collect_workspace_yanxu_files(&self.workspace_roots, &self.documents);
        for (uri, source) in files {
            if validate_lsp_document_path(&uri).is_ok()
                && validate_lsp_source_size(&uri, &source).is_ok()
            {
                let _ = self.ensure_graph(&uri, &source);
            }
        }
    }

    fn resolve_cross_file_target(
        &self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Option<CrossFileTarget> {
        let root = self.fresh_root(uri, source)?;
        let module = self.modules.get(&root)?;
        if let Some(selection) = qualified_path_at(uri, source, line, column)
            && selection.selected > 0
            && let Some(export) = resolve_export(
                &self.modules,
                &root,
                &selection.segments[..=selection.selected],
            )
        {
            return Some(CrossFileTarget {
                defining_module: export.module_id.clone(),
                canonical_name: export.symbol.name.clone(),
                cursor_span: selection.span,
                local_alias_only: false,
            });
        }
        for import in &module.member_imports {
            let target_module = self.modules.get(&import.target)?;
            for binding in &import.bindings {
                if span_contains_cursor(&binding.name_span, line, column)
                    && let Some(export) = target_module.exports.get(&binding.name)
                {
                    return Some(CrossFileTarget {
                        defining_module: export.module_id.clone(),
                        canonical_name: export.symbol.name.clone(),
                        cursor_span: binding.name_span.clone(),
                        local_alias_only: false,
                    });
                }
                if let Some(alias_span) = &binding.alias_span
                    && span_contains_cursor(alias_span, line, column)
                    && let Some(export) = target_module.exports.get(&binding.name)
                {
                    return Some(CrossFileTarget {
                        defining_module: export.module_id.clone(),
                        canonical_name: export.symbol.name.clone(),
                        cursor_span: alias_span.clone(),
                        local_alias_only: true,
                    });
                }
            }
        }
        let symbol = self.document_index(uri).symbol_at(line, column)?;
        if symbol.container.is_some() {
            return None;
        }
        if symbol.type_name == "导入成员" {
            let export = module.imported_members.get(&symbol.name)?;
            let is_aliased = module.member_imports.iter().any(|import| {
                import
                    .bindings
                    .iter()
                    .any(|binding| binding.alias == symbol.name && binding.alias_span.is_some())
            });
            let cursor_span = identifier_token_at(uri, source, line, column)
                .unwrap_or_else(|| symbol.selection.clone());
            return Some(CrossFileTarget {
                defining_module: export.module_id.clone(),
                canonical_name: export.symbol.name.clone(),
                cursor_span,
                local_alias_only: is_aliased,
            });
        }
        if let Some(export) = module.exports.get(&symbol.name)
            && export.module_id == root
            && export.target_module.is_none()
        {
            let cursor_span = identifier_token_at(uri, source, line, column)
                .unwrap_or_else(|| symbol.selection.clone());
            return Some(CrossFileTarget {
                defining_module: root,
                canonical_name: symbol.name.clone(),
                cursor_span,
                local_alias_only: false,
            });
        }
        None
    }

    fn cross_file_references(
        &mut self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
        include_declaration: bool,
    ) -> Option<Value> {
        let target = self.resolve_cross_file_target(uri, source, line, column)?;
        if !self.workspace_roots.is_empty() {
            self.load_workspace_modules();
        }
        let module_ids: Vec<ModuleId> = self.modules.keys().cloned().collect();
        let mut locations = Vec::new();
        let mut seen = BTreeSet::<(String, usize, usize, usize, usize)>::new();
        let mut push_location = |mod_uri: &str, mod_source: &str, span: &Span| {
            let key = (
                mod_uri.to_owned(),
                span.line,
                span.column,
                span.end_line,
                span.end_column,
            );
            if seen.insert(key) {
                locations.push(json!({
                    "uri": mod_uri,
                    "range": range(span, mod_source)
                }));
            }
        };

        for mod_id in module_ids {
            let Some((mod_uri, mod_source, member_imports)) = self
                .modules
                .get(&mod_id)
                .map(|m| (m.uri.clone(), m.source.clone(), m.member_imports.clone()))
            else {
                continue;
            };
            let Ok(index) = SemanticIndex::build(&mod_source, &mod_uri) else {
                continue;
            };
            if mod_id == target.defining_module {
                if let Some(symbol) = index
                    .symbols()
                    .iter()
                    .find(|s| s.container.is_none() && s.name == target.canonical_name)
                {
                    for occ in index.references(symbol.id, include_declaration) {
                        push_location(&mod_uri, &mod_source, &occ.span);
                    }
                }
                continue;
            }
            // 1. Flat member imports (and local usages of unaliased/aliased imported bindings)
            for import in &member_imports {
                let Some(target_exports) = self.modules.get(&import.target).map(|m| &m.exports)
                else {
                    continue;
                };
                for binding in &import.bindings {
                    let Some(export) = target_exports.get(&binding.name) else {
                        continue;
                    };
                    if export.module_id != target.defining_module
                        || export.symbol.name != target.canonical_name
                    {
                        continue;
                    }
                    push_location(&mod_uri, &mod_source, &binding.name_span);
                    if let Some(local_sym) = index.symbols().iter().find(|s| {
                        s.container.is_none()
                            && s.type_name == "导入成员"
                            && s.name == binding.alias
                    }) {
                        for occ in index.references(local_sym.id, false) {
                            push_location(&mod_uri, &mod_source, &occ.span);
                        }
                    }
                }
            }
            // 2. Qualified dotted references resolving to canonical target
            for span in qualified_reference_spans(
                &self.modules,
                &mod_id,
                &mod_uri,
                &mod_source,
                &target.defining_module,
                &target.canonical_name,
                false,
            ) {
                push_location(&mod_uri, &mod_source, &span);
            }
        }
        Some(Value::Array(locations))
    }

    fn prepare_rename_response(
        &mut self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
    ) -> Value {
        if let Some(target) = self.resolve_cross_file_target(uri, source, line, column) {
            if target.local_alias_only {
                return prepare_rename(self.document_index(uri), source, line, column);
            }
            if !self.is_editable_workspace_module(&target.defining_module) {
                return if Some(&target.defining_module) == self.fresh_root(uri, source).as_ref() {
                    prepare_rename(self.document_index(uri), source, line, column)
                } else {
                    Value::Null
                };
            }
            return json!({
                "range": range(&target.cursor_span, source),
                "placeholder": target.canonical_name
            });
        }
        if self.cached_external_symbol(uri, source, line, column) {
            Value::Null
        } else {
            prepare_rename(self.document_index(uri), source, line, column)
        }
    }

    fn rename_response(
        &mut self,
        uri: &str,
        source: &str,
        line: usize,
        column: usize,
        request: &Value,
    ) -> Value {
        let Some(new_name) = request
            .pointer("/params/newName")
            .and_then(Value::as_str)
            .filter(|name| valid_identifier(name))
        else {
            return Value::Null;
        };
        if let Some(target) = self.resolve_cross_file_target(uri, source, line, column) {
            if target.local_alias_only {
                return rename(self.document_index(uri), uri, source, line, column, request);
            }
            if !self.is_editable_workspace_module(&target.defining_module) {
                return if Some(&target.defining_module) == self.fresh_root(uri, source).as_ref() {
                    rename(self.document_index(uri), uri, source, line, column, request)
                } else {
                    Value::Null
                };
            }
            self.load_workspace_modules();
            let module_ids: Vec<ModuleId> = self.modules.keys().cloned().collect();
            let mut changes = serde_json::Map::new();
            for mod_id in module_ids {
                if !self.is_editable_workspace_module(&mod_id) {
                    continue;
                }
                let Some((mod_uri, mod_source, member_imports)) = self
                    .modules
                    .get(&mod_id)
                    .map(|m| (m.uri.clone(), m.source.clone(), m.member_imports.clone()))
                else {
                    continue;
                };
                let Ok(index) = SemanticIndex::build(&mod_source, &mod_uri) else {
                    continue;
                };
                let mut spans = Vec::new();
                let mut seen = BTreeSet::<(usize, usize, usize, usize)>::new();
                let mut push_span = |span: Span| {
                    let key = (span.line, span.column, span.end_line, span.end_column);
                    if seen.insert(key) {
                        spans.push(span);
                    }
                };
                if mod_id == target.defining_module {
                    if let Some(symbol) = index
                        .symbols()
                        .iter()
                        .find(|s| s.container.is_none() && s.name == target.canonical_name)
                    {
                        for occ in index.references(symbol.id, true) {
                            push_span(occ.span.clone());
                        }
                    }
                } else {
                    for import in &member_imports {
                        let Some(target_exports) =
                            self.modules.get(&import.target).map(|m| &m.exports)
                        else {
                            continue;
                        };
                        for binding in &import.bindings {
                            let Some(export) = target_exports.get(&binding.name) else {
                                continue;
                            };
                            if export.module_id != target.defining_module
                                || export.symbol.name != target.canonical_name
                            {
                                continue;
                            }
                            // Only rename binding.name_span if it directly matches the canonical name
                            // (i.e. not re-exported under a different intermediate alias).
                            if binding.name == target.canonical_name {
                                push_span(binding.name_span.clone());
                            }
                            // Only rename local usages if NOT explicitly aliased (`为 别名`).
                            if binding.alias_span.is_none()
                                && binding.alias == target.canonical_name
                                && let Some(local_sym) = index.symbols().iter().find(|s| {
                                    s.container.is_none()
                                        && s.type_name == "导入成员"
                                        && s.name == binding.alias
                                })
                            {
                                for occ in index.references(local_sym.id, false) {
                                    push_span(occ.span.clone());
                                }
                            }
                        }
                    }
                    for span in qualified_reference_spans(
                        &self.modules,
                        &mod_id,
                        &mod_uri,
                        &mod_source,
                        &target.defining_module,
                        &target.canonical_name,
                        true,
                    ) {
                        push_span(span);
                    }
                }
                if !spans.is_empty() {
                    let edits = spans
                        .into_iter()
                        .map(
                            |span| json!({"range": range(&span, &mod_source), "newText": new_name}),
                        )
                        .collect::<Vec<_>>();
                    changes.insert(mod_uri, Value::Array(edits));
                }
            }
            return json!({"changes": changes});
        }
        if self.cached_external_symbol(uri, source, line, column) {
            Value::Null
        } else {
            rename(self.document_index(uri), uri, source, line, column, request)
        }
    }

    fn workspace_symbols(&mut self, query: &str) -> Value {
        let needle = query.trim().to_lowercase();
        let files = collect_workspace_yanxu_files(&self.workspace_roots, &self.documents);
        let mut results = Vec::new();
        for (uri, source) in files {
            if validate_lsp_document_path(&uri).is_err()
                || validate_lsp_source_size(&uri, &source).is_err()
            {
                continue;
            }
            if self.ensure_external_index(&uri, &source).is_err() {
                continue;
            }
            let Some((indexed_source, index)) = self.external_indexes.get(&uri) else {
                continue;
            };
            for symbol in index.symbols() {
                if symbol.kind == SymbolKind::Parameter || symbol.type_name == "导入成员" {
                    continue;
                }
                if !needle.is_empty() && !symbol.name.to_lowercase().contains(&needle) {
                    continue;
                }
                let mut item = json!({
                    "name": symbol.name,
                    "kind": symbol.kind.lsp_kind(),
                    "location": {
                        "uri": uri,
                        "range": range(&symbol.selection, indexed_source)
                    }
                });
                if let Some(container) = &symbol.container {
                    item["containerName"] = Value::String(container.clone());
                }
                results.push((
                    symbol.name.clone(),
                    uri.clone(),
                    symbol.selection.line,
                    item,
                ));
            }
        }
        results.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        results.truncate(200);
        Value::Array(results.into_iter().map(|(_, _, _, item)| item).collect())
    }

    fn load_import_for_uri(&mut self, uri: &str, requested: &str) -> Result<ModuleId, String> {
        let path = uri_file_path(uri).ok_or_else(|| "文档 URI 不是文件".to_owned())?;
        let canonical = validate_lsp_file_path(&path)
            .map_err(|error| format!("[{}] {}", error.code, error.message))?
            .unwrap_or(path);
        self.package_root = crate::package::discover(&canonical)
            .map_err(|error| error.to_string())?
            .map(|manifest| fs::canonicalize(&manifest.root).unwrap_or(manifest.root));
        self.trusted_package_roots = crate::package::TrustedPackageRoots::default();
        self.trusted_package_roots
            .insert_discovered(&canonical)
            .map_err(|error| error.to_string())?;
        let directory = canonical
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        self.load_import(requested, &directory)
    }

    fn fresh_root(&self, uri: &str, source: &str) -> Option<ModuleId> {
        let fresh = self.fresh_roots.get(uri)?;
        if fresh.source != source || !self.closure_complete(&fresh.root) {
            return None;
        }
        Some(fresh.root.clone())
    }

    fn closure_complete(&self, root: &ModuleId) -> bool {
        let mut stack = vec![root.clone()];
        let mut seen = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if matches!(id, ModuleId::Standard { .. }) {
                continue;
            }
            if !self.complete_modules.contains(&id) || !self.modules.contains_key(&id) {
                return false;
            }
            if let Some(dependencies) = self.dependencies.get(&id) {
                stack.extend(dependencies.iter().cloned());
            }
        }
        true
    }

    fn cached_source_for_uri(&self, uri: &str) -> Option<&str> {
        if let Some(module) = self.modules.values().find(|module| module.uri == uri) {
            return Some(module.source.as_str());
        }
        let id = module_id_for_uri(uri)?;
        self.modules.get(&id).map(|module| module.source.as_str())
    }

    fn invalidate_uri(&mut self, uri: &str) {
        self.fresh_roots.remove(uri);
        let mut ids = BTreeSet::new();
        if let Some(id) = module_id_for_uri(uri) {
            ids.insert(id);
        }
        let canonical_uri = uri_file_path(uri).and_then(|path| {
            let canonical = fs::canonicalize(&path).unwrap_or(path);
            url::Url::from_file_path(canonical)
                .ok()
                .map(|url| url.to_string())
        });
        for (id, module) in &self.modules {
            if module.uri == uri || canonical_uri.as_ref() == Some(&module.uri) {
                ids.insert(id.clone());
            }
        }
        for id in ids {
            self.invalidate_module_tree(&id);
        }
    }

    fn invalidate_all_modules(&mut self) {
        self.modules.clear();
        self.complete_modules.clear();
        self.dependencies.clear();
        self.reverse_dependencies.clear();
        self.loading.clear();
        self.fresh_roots.clear();
        self.external_indexes.clear();
        for document in self.documents.values_mut() {
            document.index = None;
        }
    }

    fn semantic_tokens_full(&mut self, uri: &str, source: &str) -> Value {
        if validate_lsp_source_size(uri, source).is_err() {
            return json!({"data": []});
        }
        let _ = self.ensure_index(uri, source);
        let index = self
            .documents
            .get(uri)
            .and_then(|document| document.index.as_ref());
        json!({"data": encode_semantic_tokens(source, uri, index)})
    }

    fn invalidate_module_tree(&mut self, origin: &ModuleId) {
        let mut drop_ids = BTreeSet::new();
        let mut stack = vec![origin.clone()];
        while let Some(current) = stack.pop() {
            if !drop_ids.insert(current.clone()) {
                continue;
            }
            if let Some(importers) = self.reverse_dependencies.get(&current) {
                stack.extend(importers.iter().cloned());
            }
        }
        let mut uris = Vec::new();
        for id in &drop_ids {
            if let Some(module) = self.modules.get(id) {
                uris.push(module.uri.clone());
            }
        }
        uris.extend(
            self.documents
                .keys()
                .filter(|uri| module_id_for_uri(uri).is_some_and(|id| drop_ids.contains(&id)))
                .cloned(),
        );
        for id in &drop_ids {
            self.clear_outgoing(id);
            self.modules.remove(id);
            self.complete_modules.remove(id);
            self.reverse_dependencies.remove(id);
            self.loading.remove(id);
        }
        for uri in uris {
            if let Some(document) = self.documents.get_mut(&uri) {
                document.index = None;
            }
        }
        self.external_indexes.clear();
        let roots = self
            .fresh_roots
            .iter()
            .map(|(uri, fresh)| (uri.clone(), fresh.root.clone()))
            .collect::<Vec<_>>();
        for (uri, root) in roots {
            if drop_ids.contains(&root) || !self.closure_complete(&root) {
                self.fresh_roots.remove(&uri);
            }
        }
    }

    fn clear_outgoing(&mut self, module_id: &ModuleId) {
        if let Some(dependencies) = self.dependencies.remove(module_id) {
            for dependency in dependencies {
                if let Some(importers) = self.reverse_dependencies.get_mut(&dependency) {
                    importers.remove(module_id);
                }
            }
        }
    }

    fn rollback_incomplete(&mut self, module_id: &ModuleId, imported: &BTreeSet<ModuleId>) {
        for target in imported {
            if let Some(importers) = self.reverse_dependencies.get_mut(target) {
                importers.remove(module_id);
            }
        }
        self.modules.remove(module_id);
        self.complete_modules.remove(module_id);
        self.dependencies.remove(module_id);
    }

    fn load_module(
        &mut self,
        module_id: ModuleId,
        path: PathBuf,
        source: String,
        directory: &Path,
    ) -> Result<(), String> {
        if self.loading.contains(&module_id) {
            return Ok(());
        }
        if self.complete_modules.contains(&module_id)
            && self
                .modules
                .get(&module_id)
                .is_some_and(|module| module.source == source)
        {
            return Ok(());
        }
        self.loading.insert(module_id.clone());
        let result = self.load_module_uncached(module_id.clone(), path, source, directory);
        self.loading.remove(&module_id);
        result
    }

    fn load_module_uncached(
        &mut self,
        module_id: ModuleId,
        path: PathBuf,
        source: String,
        directory: &Path,
    ) -> Result<(), String> {
        self.clear_outgoing(&module_id);
        self.modules.remove(&module_id);
        self.complete_modules.remove(&module_id);
        let parsed_source = lsp_parseable_source(&source);
        let source_name = path.display().to_string();
        let statements = crate::parse_named(&parsed_source, source_name.clone())
            .map_err(|error| error.to_string())?;
        let semantic = SemanticIndex::build(&parsed_source, &source_name)
            .map_err(|errors| format!("语义索引失败：{errors:?}"))?;
        let surface = parse_module_surface(&statements, &semantic, &module_id);
        let uri = url::Url::from_file_path(&path)
            .map_err(|_| format!("不能把模块路径转换为 URI：{}", path.display()))?
            .to_string();
        self.modules.insert(
            module_id.clone(),
            LspModule {
                uri,
                source,
                imports: BTreeMap::new(),
                member_imports: Vec::new(),
                imported_members: BTreeMap::new(),
                exports: surface.exports,
                local_types: surface.local_types,
            },
        );
        let mut imported = BTreeSet::new();
        for (requested, alias, public, _) in surface.imports {
            let target = match self.load_import(&requested, directory) {
                Ok(target) => target,
                Err(error) => {
                    self.rollback_incomplete(&module_id, &imported);
                    return Err(error);
                }
            };
            imported.insert(target.clone());
            self.reverse_dependencies
                .entry(target.clone())
                .or_default()
                .insert(module_id.clone());
            let module = self
                .modules
                .get_mut(&module_id)
                .expect("模块在链接导入前已放入缓存");
            module.imports.insert(alias.clone(), target.clone());
            if public
                && let Some((_, symbol, statement)) = surface
                    .public_modules
                    .iter()
                    .find(|(name, _, _)| name == &alias)
            {
                module.exports.insert(
                    alias,
                    LspExport {
                        symbol: symbol.clone(),
                        statement: statement.clone(),
                        module_id: module_id.clone(),
                        type_id: None,
                        target_module: Some(target),
                    },
                );
            }
        }
        for (requested, members, public) in surface.member_imports {
            let target = match self.load_import(&requested, directory) {
                Ok(target) => target,
                Err(error) => {
                    self.rollback_incomplete(&module_id, &imported);
                    return Err(error);
                }
            };
            imported.insert(target.clone());
            self.reverse_dependencies
                .entry(target.clone())
                .or_default()
                .insert(module_id.clone());
            let target_exports = self
                .modules
                .get(&target)
                .map(|m| m.exports.clone())
                .unwrap_or_default();
            let module = self
                .modules
                .get_mut(&module_id)
                .expect("模块在链接导入前已放入缓存");
            let mut bindings = Vec::with_capacity(members.len());
            for member in members {
                let (name_span, alias_span) = member_binding_spans(&member);
                bindings.push(LspMemberBinding {
                    name: member.name.clone(),
                    alias: member.alias.clone(),
                    name_span,
                    alias_span,
                });
                if let Some(exported) = target_exports.get(&member.name).cloned() {
                    if let Some(type_id) = &exported.type_id {
                        module
                            .local_types
                            .insert(member.alias.clone(), type_id.clone());
                    }
                    if let Some(target_mod) = &exported.target_module {
                        module
                            .imports
                            .insert(member.alias.clone(), target_mod.clone());
                    }
                    module
                        .imported_members
                        .insert(member.alias.clone(), exported.clone());
                    if public {
                        module.exports.insert(member.alias, exported);
                    }
                }
            }
            module
                .member_imports
                .push(LspMemberImport { target, bindings });
        }
        self.dependencies.insert(module_id.clone(), imported);
        self.complete_modules.insert(module_id);
        self.parsed_modules += 1;
        Ok(())
    }

    fn load_import(&mut self, requested: &str, directory: &Path) -> Result<ModuleId, String> {
        crate::package::validate_portable_path_text(requested)
            .map_err(|error| error.to_string())?;
        if let Some(name) = requested.strip_prefix("标准:") {
            return Ok(ModuleId::standard(name));
        }
        let (path, package_import) = if let Some(name) = requested.strip_prefix("包:") {
            let (dependency, capabilities) =
                crate::package::resolve_dependency_scoped_with_capabilities(
                    self.package_root.as_deref(),
                    directory,
                    name,
                )
                .map_err(|error| error.to_string())?;
            capabilities
                .extend(&mut self.trusted_package_roots)
                .map_err(|error| error.to_string())?;
            (dependency.entry, true)
        } else {
            let requested = Path::new(requested);
            if requested.is_absolute() {
                (requested.to_path_buf(), false)
            } else {
                (directory.join(requested), false)
            }
        };
        let (resolved, _) = self
            .trusted_package_roots
            .resolve_import_file(directory, &path, package_import)
            .map_err(|error| error.to_string())?;
        let canonical = resolved.path().to_path_buf();
        let module_id = ModuleId::for_path(&canonical);
        if self.loading.contains(&module_id) {
            return Ok(module_id);
        }
        let open_source = self.open_source_for_path(&canonical);
        let reusable = self.complete_modules.contains(&module_id)
            && self.modules.get(&module_id).is_some_and(|module| {
                open_source
                    .as_ref()
                    .is_none_or(|source| source == &module.source)
            });
        if reusable {
            return Ok(module_id);
        }
        let source = if let Some(source) = open_source {
            source
        } else {
            let resolved = resolved.open().map_err(|error| error.to_string())?;
            crate::package::read_resolved_module_source_snapshot(resolved)
                .map_err(|error| format!("不能读取 LSP 模块“{}”：{error}", canonical.display()))?
        };
        let child_directory = canonical.parent().unwrap_or(directory).to_path_buf();
        self.load_module(module_id.clone(), canonical, source, &child_directory)?;
        Ok(module_id)
    }

    fn open_source_for_path(&self, path: &Path) -> Option<String> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.documents.iter().find_map(|(uri, document)| {
            let document_path = uri_file_path(uri)?;
            let document_canonical = fs::canonicalize(&document_path).unwrap_or(document_path);
            (document_canonical == canonical).then(|| document.source.clone())
        })
    }
}

fn module_id_for_uri(uri: &str) -> Option<ModuleId> {
    let path = uri_file_path(uri)?;
    let canonical = validate_lsp_file_path(&path).ok().flatten().unwrap_or(path);
    Some(ModuleId::for_path(&canonical))
}

fn member_binding_spans(member: &crate::ast::ImportMember) -> (Span, Option<Span>) {
    let name_len = member.name.chars().count();
    let name_span = Span::new(
        member.span.source.clone(),
        member.span.line,
        member.span.column,
        member.span.line,
        member.span.column + name_len,
    );
    let has_explicit_alias = member.span.line != member.span.end_line
        || member.span.end_column.saturating_sub(member.span.column) > name_len;
    let alias_span = if has_explicit_alias {
        let alias_len = member.alias.chars().count();
        Some(Span::new(
            member.span.source.clone(),
            member.span.end_line,
            member.span.end_column.saturating_sub(alias_len),
            member.span.end_line,
            member.span.end_column,
        ))
    } else {
        None
    };
    (name_span, alias_span)
}

fn span_contains_cursor(span: &Span, line: usize, column: usize) -> bool {
    span.line == line && column >= span.column && column <= span.end_column
}

fn source_has_member_import(source: &str) -> bool {
    source.contains('引') && source.contains('取')
}

fn identifier_token_at(uri: &str, source: &str, line: usize, column: usize) -> Option<Span> {
    let tokens = crate::lexer::scan_named(source, uri).ok()?;
    tokens.into_iter().find_map(|token| {
        (matches!(token.kind, TokenKind::Identifier(_))
            && span_contains_cursor(&token.span, line, column))
        .then_some(token.span)
    })
}

fn is_after_dot_in_source(uri: &str, source: &str, line: usize, column: usize) -> bool {
    let Ok(tokens) = crate::lexer::scan_named(source, uri) else {
        return false;
    };
    let Some(idx) = tokens.iter().position(|token| {
        matches!(token.kind, TokenKind::Identifier(_))
            && span_contains_cursor(&token.span, line, column)
    }) else {
        return false;
    };
    idx > 0 && matches!(tokens[idx - 1].kind, TokenKind::Dot)
}

fn contextual_import_keyword_items(source: &str, line: usize, column: usize) -> Vec<Value> {
    let Some(line_text) = source.lines().nth(line.saturating_sub(1)) else {
        return Vec::new();
    };
    let prefix: String = line_text.chars().take(column.saturating_sub(1)).collect();
    let Ok(tokens) = crate::lexer::scan(&prefix) else {
        return Vec::new();
    };
    let tokens: Vec<&crate::token::Token> = tokens
        .iter()
        .filter(|token| !matches!(token.kind, TokenKind::Eof))
        .collect();
    if tokens.len() >= 2
        && matches!(tokens[tokens.len() - 2].kind, TokenKind::Import)
        && matches!(tokens[tokens.len() - 1].kind, TokenKind::String(_))
    {
        return vec![
            json!({
                "label": "取",
                "kind": 14,
                "detail": "具名成员导入关键字",
                "documentation": "从目标模块扁平导入指定公开成员（支持“公 引「路径」取 成员；”重导出）。",
                "sortText": "0-import-take"
            }),
            json!({
                "label": "为",
                "kind": 14,
                "detail": "命名空间导入关键字",
                "documentation": "将目标模块绑定为命名空间别名。",
                "sortText": "0-import-as"
            }),
        ];
    }
    Vec::new()
}

fn member_import_at_completion(
    source: &str,
    line: usize,
    column: usize,
) -> Option<(String, BTreeSet<String>)> {
    let line_text = source.lines().nth(line.saturating_sub(1))?;
    let prefix: String = line_text.chars().take(column.saturating_sub(1)).collect();
    let tokens = crate::lexer::scan(&prefix).ok()?;
    let tokens: Vec<&crate::token::Token> = tokens
        .iter()
        .filter(|token| !matches!(token.kind, TokenKind::Eof))
        .collect();
    // Walk backwards to the most recent `引` after any `;`
    let stmt_start = tokens
        .iter()
        .rposition(|token| matches!(token.kind, TokenKind::Semicolon))
        .map_or(0, |pos| pos + 1);
    let slice = &tokens[stmt_start..];
    let import_pos = slice
        .iter()
        .position(|token| matches!(token.kind, TokenKind::Import))?;
    let path = match &slice.get(import_pos + 1)?.kind {
        TokenKind::String(path) => path.clone(),
        _ => return None,
    };
    match &slice.get(import_pos + 2)?.kind {
        TokenKind::Identifier(word) if word == "取" => {}
        _ => return None,
    }
    let tail = &slice[import_pos + 3..];
    // Do not suggest source member names right after `为`/`作` (alias position).
    if matches!(
        tail.last().map(|t| &t.kind),
        Some(TokenKind::Be | TokenKind::As)
    ) {
        return None;
    }
    let mut already = BTreeSet::new();
    let mut expect_member = true;
    for token in tail {
        match &token.kind {
            TokenKind::Comma => expect_member = true,
            TokenKind::Be | TokenKind::As => expect_member = false,
            TokenKind::Identifier(name) if expect_member => {
                already.insert(name.clone());
                expect_member = false;
            }
            _ => {}
        }
    }
    // If the cursor is mid-identifier (no trailing comma/space), don't exclude what's being typed.
    if let Some(TokenKind::Identifier(typing)) = tail.last().map(|t| &t.kind)
        && !prefix.ends_with(char::is_whitespace)
    {
        already.remove(typing);
    }
    Some((path, already))
}

fn member_import_completion_items(
    session: &mut LspSession,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> Vec<Value> {
    let Some((requested, already)) = member_import_at_completion(source, line, column) else {
        return Vec::new();
    };
    if let Some(module_name) = requested.strip_prefix("标准:") {
        let Ok(manifest) = crate::stdlib::api_manifest() else {
            return Vec::new();
        };
        let Some(members) = manifest["modules"]
            .as_array()
            .and_then(|modules| modules.iter().find(|m| m["name"] == module_name))
            .and_then(|m| m["members"].as_array())
        else {
            return Vec::new();
        };
        return members
            .iter()
            .filter_map(|member| {
                let name = member["name"].as_str()?;
                if already.contains(name) {
                    return None;
                }
                Some(json!({
                    "label": name,
                    "kind": if member["kind"] == "constant" { 21 } else { 3 },
                    "detail": member["signature"].as_str().unwrap_or("标准库成员"),
                    "documentation": format!("标准:{module_name}.{name}"),
                    "sortText": format!("0-member-import-{name}")
                }))
            })
            .collect();
    }
    let Ok(target_id) = session.load_import_for_uri(uri, &requested) else {
        return Vec::new();
    };
    let Some(target_module) = session.modules.get(&target_id) else {
        return Vec::new();
    };
    target_module
        .exports
        .iter()
        .filter(|(export_name, _)| !already.contains(*export_name))
        .map(|(export_name, export)| {
            let canonical = export.type_id.as_ref().map(TypeId::qualified_name);
            json!({
                "label": export_name,
                "kind": export.symbol.kind.completion_kind(),
                "detail": export.symbol.detail,
                "documentation": canonical.unwrap_or_else(|| {
                    export
                        .symbol
                        .documentation
                        .clone()
                        .unwrap_or_else(|| target_module.uri.clone())
                }),
                "sortText": format!("0-member-import-{export_name}")
            })
        })
        .collect()
}

fn collect_workspace_yanxu_files(
    roots: &[PathBuf],
    open_documents: &HashMap<String, OpenDocument>,
) -> Vec<(String, String)> {
    const MAX_WORKSPACE_FILES: usize = 500;
    let mut by_uri = BTreeMap::<String, String>::new();
    let mut open_by_path = HashMap::<PathBuf, String>::new();
    for (uri, doc) in open_documents {
        by_uri.insert(uri.clone(), doc.source.clone());
        if let Some(path) = uri_file_path(uri) {
            let canonical = fs::canonicalize(&path).unwrap_or(path);
            open_by_path.insert(canonical, uri.clone());
        }
    }
    for root in roots {
        walk_workspace_yanxu_files(root, &open_by_path, &mut by_uri, MAX_WORKSPACE_FILES);
        if by_uri.len() >= MAX_WORKSPACE_FILES {
            break;
        }
    }
    by_uri.into_iter().collect()
}

fn walk_workspace_yanxu_files(
    dir: &Path,
    open_by_path: &HashMap<PathBuf, String>,
    by_uri: &mut BTreeMap<String, String>,
    limit: usize,
) {
    if by_uri.len() >= limit {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths = entries
        .filter_map(|entry| entry.ok().map(|item| item.path()))
        .collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        if by_uri.len() >= limit {
            break;
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            let skip = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                matches!(
                    n,
                    ".git" | ".yanxu" | "target" | "node_modules" | "dist" | "build" | "out"
                )
            });
            if !skip {
                walk_workspace_yanxu_files(&path, open_by_path, by_uri, limit);
            }
            continue;
        }
        if !metadata.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("yx") {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        if open_by_path.contains_key(&canonical) {
            continue;
        }
        let Ok(url) = url::Url::from_file_path(&canonical) else {
            continue;
        };
        let uri = url.to_string();
        if by_uri.contains_key(&uri) {
            continue;
        }
        if let Ok(source) = fs::read_to_string(&canonical) {
            by_uri.insert(uri, source);
        }
    }
}

fn qualified_reference_spans(
    modules: &BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    uri: &str,
    source: &str,
    defining_module: &ModuleId,
    canonical_name: &str,
    exact_segment_name_only: bool,
) -> Vec<Span> {
    let Ok(tokens) = crate::lexer::scan_named(source, uri) else {
        return Vec::new();
    };
    let mut spans = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if !matches!(tokens[i].kind, TokenKind::Identifier(_)) {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;
        while end + 2 < tokens.len()
            && matches!(tokens[end + 1].kind, TokenKind::Dot)
            && matches!(tokens[end + 2].kind, TokenKind::Identifier(_))
        {
            end += 2;
        }
        if end > start {
            let mut segments = Vec::new();
            for pos in (start..=end).step_by(2) {
                if let TokenKind::Identifier(name) = &tokens[pos].kind {
                    segments.push((name.clone(), tokens[pos].span.clone()));
                }
            }
            for seg_idx in 1..segments.len() {
                let path_slice: Vec<String> = segments[..=seg_idx]
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect();
                if let Some(export) = resolve_export(modules, root, &path_slice)
                    && &export.module_id == defining_module
                    && export.symbol.name == canonical_name
                    && (!exact_segment_name_only || segments[seg_idx].0 == canonical_name)
                {
                    spans.push(segments[seg_idx].1.clone());
                }
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }
    spans
}

fn lsp_parseable_source(source: &str) -> String {
    if crate::parse(source).is_ok() {
        return source.to_owned();
    }
    if source.trim_end().ends_with('.') {
        let mut completed = source.to_owned();
        completed.push_str("占位；");
        if crate::parse(&completed).is_ok() {
            return completed;
        }
        if let Some((prefix, _)) = source.rsplit_once('\n') {
            return format!("{prefix}\n");
        }
    }
    source.to_owned()
}

fn top_level_symbol<'a>(
    index: &'a SemanticIndex,
    name: &str,
    kind: SymbolKind,
) -> Option<&'a Symbol> {
    index
        .symbols()
        .iter()
        .find(|symbol| symbol.container.is_none() && symbol.name == name && symbol.kind == kind)
}

fn module_path_at_completion(
    source: &str,
    line: usize,
    column: usize,
) -> Option<(Vec<String>, bool)> {
    let prefix = source
        .lines()
        .nth(line.saturating_sub(1))?
        .chars()
        .take(column.saturating_sub(1))
        .collect::<String>();
    let tokens = crate::lexer::scan(&prefix).ok()?;
    let tokens = tokens
        .iter()
        .filter(|token| !matches!(token.kind, TokenKind::Eof))
        .collect::<Vec<_>>();
    if !matches!(tokens.last().map(|token| &token.kind), Some(TokenKind::Dot)) {
        return None;
    }
    let mut cursor = tokens.len().checked_sub(2)?;
    let mut segments = Vec::new();
    loop {
        let TokenKind::Identifier(name) = &tokens.get(cursor)?.kind else {
            return None;
        };
        segments.push(name.clone());
        if cursor < 2 || !matches!(tokens[cursor - 1].kind, TokenKind::Dot) {
            break;
        }
        cursor -= 2;
    }
    segments.reverse();
    let type_context = tokens.get(cursor.wrapping_sub(1)).is_some_and(|token| {
        matches!(
            token.kind,
            TokenKind::Colon
                | TokenKind::Inherit
                | TokenKind::Implements
                | TokenKind::Is
                | TokenKind::Less
                | TokenKind::Pipe
                | TokenKind::Comma
        )
    });
    Some((segments, type_context))
}

fn qualified_module_completion_items(
    modules: &BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    source: &str,
    line: usize,
    column: usize,
) -> Vec<Value> {
    let Some((segments, type_context)) = module_path_at_completion(source, line, column) else {
        return Vec::new();
    };
    let Some(module) = resolve_module(modules, root, &segments) else {
        return Vec::new();
    };
    module
        .exports
        .values()
        .map(|export| {
            let type_priority = matches!(export.symbol.kind, SymbolKind::Class | SymbolKind::Protocol);
            let canonical = export.type_id.as_ref().map(TypeId::qualified_name);
            json!({
                "label": export.symbol.name,
                "kind": export.symbol.kind.completion_kind(),
                "detail": export.symbol.detail,
                "documentation": canonical.unwrap_or_else(|| {
                    export.symbol.documentation.clone().unwrap_or_else(|| module.uri.clone())
                }),
                "sortText": if type_context {
                    format!("{}-qualified-{}", if type_priority { 0 } else { 1 }, export.symbol.name)
                } else {
                    format!("0-qualified-{}", export.symbol.name)
                }
            })
        })
        .collect()
}

fn qualified_path_at(
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> Option<QualifiedSelection> {
    let tokens = crate::lexer::scan_named(source, uri).ok()?;
    let selected = tokens.iter().position(|token| {
        matches!(token.kind, TokenKind::Identifier(_))
            && token.span.line == line
            && column >= token.span.column
            && column <= token.span.end_column
    })?;
    let mut start = selected;
    while start >= 2
        && matches!(tokens[start - 1].kind, TokenKind::Dot)
        && matches!(tokens[start - 2].kind, TokenKind::Identifier(_))
    {
        start -= 2;
    }
    let mut end = selected;
    while end + 2 < tokens.len()
        && matches!(tokens[end + 1].kind, TokenKind::Dot)
        && matches!(tokens[end + 2].kind, TokenKind::Identifier(_))
    {
        end += 2;
    }
    if start == end {
        return None;
    }
    let segments = (start..=end)
        .step_by(2)
        .map(|index| match &tokens[index].kind {
            TokenKind::Identifier(name) => name.clone(),
            _ => unreachable!("qualified path contains identifier positions"),
        })
        .collect::<Vec<_>>();
    Some(QualifiedSelection {
        segments,
        selected: (selected - start) / 2,
        span: tokens[selected].span.clone(),
    })
}

fn qualified_definition(
    modules: &BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> Option<Value> {
    let selection = qualified_path_at(uri, source, line, column)?;
    if selection.selected == 0 {
        return None;
    }
    let export = resolve_export(modules, root, &selection.segments[..=selection.selected])?;
    let module = modules.get(&export.module_id)?;
    Some(json!({
        "uri": module.uri,
        "range": range(&export.symbol.selection, &module.source)
    }))
}

fn qualified_external_symbol(
    modules: &BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> bool {
    let Some(selection) = qualified_path_at(uri, source, line, column) else {
        return false;
    };
    selection.selected > 0
        && resolve_export(modules, root, &selection.segments[..=selection.selected]).is_some()
}

fn qualified_hover(
    modules: &BTreeMap<ModuleId, LspModule>,
    root: &ModuleId,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> Option<Value> {
    let selection = qualified_path_at(uri, source, line, column)?;
    if selection.selected == 0 {
        return None;
    }
    let export = resolve_export(modules, root, &selection.segments[..=selection.selected])?;
    let markdown = qualified_hover_markdown(modules, export);
    Some(json!({
        "contents": {"kind": "markdown", "value": markdown},
        "range": range(&selection.span, source)
    }))
}

fn qualified_hover_markdown(modules: &BTreeMap<ModuleId, LspModule>, export: &LspExport) -> String {
    let mut markdown = format!("```yanxu\n{}\n```", export.symbol.detail);
    if let Some(type_id) = &export.type_id {
        markdown.push_str(&format!(
            "\n\n- 声明种类：{}\n- 完整限定名称：`{}`\n- 所属模块：`{}`",
            type_id.kind,
            type_id.qualified_name(),
            type_id.module
        ));
    } else if let Some(target) = &export.target_module {
        markdown.push_str(&format!("\n\n- 声明种类：模块\n- 原始模块：`{target}`"));
    }
    match &export.statement.kind {
        StmtKind::Class {
            superclass,
            protocols,
            fields,
            methods,
            ..
        } => {
            if let Some(superclass) = superclass {
                let resolved = resolve_type(modules, &export.module_id, superclass).map_or_else(
                    || superclass.to_string(),
                    |type_id| type_id.qualified_name(),
                );
                markdown.push_str(&format!("\n- 父类：`{resolved}`"));
            }
            if !protocols.is_empty() {
                let protocols = protocols
                    .iter()
                    .map(|protocol| {
                        resolve_type(modules, &export.module_id, protocol).map_or_else(
                            || protocol.to_string(),
                            |type_id| type_id.qualified_name(),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("，");
                markdown.push_str(&format!("\n- 协议：`{protocols}`"));
            }
            let members = fields
                .iter()
                .filter(|field| field.visibility == Visibility::Public)
                .map(|field| format!("{}：{}", field.name, field.type_ref.name))
                .chain(methods.iter().filter_map(|method| match &method.kind {
                    StmtKind::Function { name, .. }
                        if method.member_visibility == Visibility::Public =>
                    {
                        Some(format!("{name}（法）"))
                    }
                    _ => None,
                }))
                .collect::<Vec<_>>();
            if !members.is_empty() {
                markdown.push_str(&format!("\n- 公开成员：{}", members.join("，")));
            }
        }
        StmtKind::Enum {
            variants, methods, ..
        } => {
            let variant_list = variants
                .iter()
                .map(|variant| {
                    if variant.fields.is_empty() {
                        variant.name.clone()
                    } else {
                        let fields = variant
                            .fields
                            .iter()
                            .map(|f| match &f.name {
                                Some(fname) => format!("{fname}：{}", f.type_ref.name),
                                None => f.type_ref.name.clone(),
                            })
                            .collect::<Vec<_>>()
                            .join("，");
                        format!("{}（{fields}）", variant.name)
                    }
                })
                .collect::<Vec<_>>();
            if !variant_list.is_empty() {
                markdown.push_str(&format!("\n- 变体：{}", variant_list.join("，")));
            }
            let public_methods = methods
                .iter()
                .filter_map(|method| match &method.kind {
                    StmtKind::Function { name, .. }
                        if method.member_visibility == Visibility::Public =>
                    {
                        Some(format!("{name}（法）"))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !public_methods.is_empty() {
                markdown.push_str(&format!("\n- 公开方法：{}", public_methods.join("，")));
            }
        }
        StmtKind::Protocol {
            fields, methods, ..
        } => {
            let members = fields
                .iter()
                .map(|field| format!("{}：{}", field.name, field.type_ref.name))
                .chain(methods.iter().filter_map(|method| match &method.kind {
                    StmtKind::Function { name, .. } => Some(format!("{name}（法）")),
                    _ => None,
                }))
                .collect::<Vec<_>>();
            if !members.is_empty() {
                markdown.push_str(&format!("\n- 必需成员：{}", members.join("，")));
            }
        }
        _ => {}
    }
    if let Some(documentation) = &export.symbol.documentation {
        markdown.push_str("\n\n");
        markdown.push_str(documentation);
    }
    markdown
}

fn completion_items(
    index: Option<&SemanticIndex>,
    line: usize,
    column: usize,
    standard_module: Option<&str>,
) -> Value {
    let mut items = Vec::new();
    if let Some(index) = index {
        for symbol in index.visible_symbols(line, column) {
            items.push(json!({
                "label": symbol.name,
                "kind": symbol.kind.completion_kind(),
                "detail": symbol.detail,
                "documentation": symbol.documentation,
                "sortText": format!("0-{}", symbol.name)
            }));
        }
    }
    for (name, signature) in crate::type_checker::builtin_signatures() {
        items.push(json!({
            "label": name,
            "kind": 3,
            "detail": signature,
            "sortText": format!("1-{name}")
        }));
    }
    if let Some(module_name) = standard_module
        && let Ok(manifest) = crate::stdlib::api_manifest()
        && let Some(module) = manifest["modules"]
            .as_array()
            .and_then(|modules| modules.iter().find(|module| module["name"] == module_name))
        && let Some(members) = module["members"].as_array()
    {
        for member in members {
            let Some(name) = member["name"].as_str() else {
                continue;
            };
            items.push(json!({
                "label": name,
                "kind": if member["kind"] == "constant" { 21 } else { 3 },
                "detail": member["signature"].as_str().unwrap_or("标准库成员"),
                "documentation": format!("标准:{module_name}.{name}"),
                "sortText": format!("0-stdlib-{name}")
            }));
        }
    }
    for keyword in KEYWORDS {
        items.push(json!({
            "label": keyword,
            "kind": 14,
            "detail": "言序关键字",
            "sortText": format!("2-{keyword}")
        }));
    }
    json!({"isIncomplete": false, "items": items})
}

fn standard_module_at_completion(source: &str, line: usize, column: usize) -> Option<String> {
    let prefix = source
        .lines()
        .nth(line.saturating_sub(1))?
        .chars()
        .take(column.saturating_sub(1))
        .collect::<String>();
    let tokens = crate::lexer::scan(&prefix).ok()?;
    let mut kinds = tokens
        .iter()
        .map(|token| &token.kind)
        .filter(|kind| !matches!(kind, TokenKind::Eof))
        .rev();
    if !matches!(kinds.next(), Some(TokenKind::Dot)) {
        return None;
    }
    let Some(TokenKind::Identifier(alias)) = kinds.next() else {
        return None;
    };
    let tokens = crate::lexer::scan(source).ok()?;
    tokens.windows(4).find_map(|tokens| match tokens {
        [
            crate::token::Token {
                kind: TokenKind::Import,
                ..
            },
            crate::token::Token {
                kind: TokenKind::String(path),
                ..
            },
            crate::token::Token {
                kind: TokenKind::Be,
                ..
            },
            crate::token::Token {
                kind: TokenKind::Identifier(candidate),
                ..
            },
        ] if candidate == alias => path.strip_prefix("标准:").map(str::to_owned),
        _ => None,
    })
}

fn definition(index: &SemanticIndex, uri: &str, source: &str, line: usize, column: usize) -> Value {
    index.symbol_at(line, column).map_or(
        Value::Null,
        |symbol| json!({"uri": uri, "range": range(&symbol.selection, source)}),
    )
}

fn references(
    index: &SemanticIndex,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
    include_declaration: bool,
) -> Value {
    index.symbol_at(line, column).map_or_else(
        || json!([]),
        |symbol| {
            Value::Array(
                index
                    .references(symbol.id, include_declaration)
                    .into_iter()
                    .map(|occurrence| json!({"uri": uri, "range": range(&occurrence.span, source)}))
                    .collect(),
            )
        },
    )
}

fn prepare_rename(index: &SemanticIndex, source: &str, line: usize, column: usize) -> Value {
    index.symbol_at(line, column).map_or(
        Value::Null,
        |symbol| json!({"range": range(&symbol.selection, source), "placeholder": symbol.name}),
    )
}

fn rename(
    index: &SemanticIndex,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
    request: &Value,
) -> Value {
    let Some(new_name) = request
        .pointer("/params/newName")
        .and_then(Value::as_str)
        .filter(|name| valid_identifier(name))
    else {
        return Value::Null;
    };
    index.symbol_at(line, column).map_or(Value::Null, |symbol| {
        let edits = index
            .references(symbol.id, true)
            .into_iter()
            .map(
                |occurrence| json!({"range": range(&occurrence.span, source), "newText": new_name}),
            )
            .collect::<Vec<_>>();
        json!({"changes": {uri: edits}})
    })
}

fn hover(index: &SemanticIndex, source: &str, line: usize, column: usize) -> Value {
    if let Some(symbol) = index.symbol_at(line, column) {
        let mut markdown = format!("```yanxu\n{}\n```", symbol.detail);
        if let Some(documentation) = &symbol.documentation {
            markdown.push_str("\n\n");
            markdown.push_str(documentation);
        }
        return json!({
            "contents": {"kind": "markdown", "value": markdown},
            "range": range(&symbol.selection, source)
        });
    }
    builtin_hover(source, line, column)
}

fn builtin_hover(source: &str, line: usize, column: usize) -> Value {
    let Ok(tokens) = crate::lexer::scan(source) else {
        return Value::Null;
    };
    let Some(selected) = tokens.iter().position(|token| {
        matches!(token.kind, TokenKind::Identifier(_))
            && token.span.line == line
            && column >= token.span.column
            && column <= token.span.end_column
    }) else {
        return Value::Null;
    };
    if selected > 0 && matches!(tokens[selected - 1].kind, TokenKind::Dot) {
        return Value::Null;
    }
    let TokenKind::Identifier(name) = &tokens[selected].kind else {
        return Value::Null;
    };
    let Some(signature) = crate::type_checker::builtin_signature(name) else {
        return Value::Null;
    };
    let markdown = format!("```yanxu\n{signature}\n```\n\n言序内置函数");
    json!({
        "contents": {"kind": "markdown", "value": markdown},
        "range": range(&tokens[selected].span, source)
    })
}

fn document_symbols(index: &SemanticIndex, source: &str) -> Value {
    let top_level = index
        .symbols()
        .iter()
        .filter(|symbol| symbol.container.is_none() && symbol.kind != SymbolKind::Parameter)
        .map(|symbol| {
            let children = index
                .symbols()
                .iter()
                .filter(|child| {
                    child.container.as_deref() == Some(&symbol.name)
                        && matches!(child.kind, SymbolKind::Method | SymbolKind::Field)
                })
                .map(|child| document_symbol(child, source, None))
                .collect::<Vec<_>>();
            document_symbol(symbol, source, (!children.is_empty()).then_some(children))
        })
        .collect::<Vec<_>>();
    Value::Array(top_level)
}

fn document_symbol(symbol: &Symbol, source: &str, children: Option<Vec<Value>>) -> Value {
    let mut value = json!({
        "name": symbol.name,
        "detail": symbol.detail,
        "kind": symbol.kind.lsp_kind(),
        "range": range(&symbol.declaration, source),
        "selectionRange": range(&symbol.selection, source)
    });
    if let Some(children) = children {
        value["children"] = Value::Array(children);
    }
    value
}

pub fn diagnostics(source: &str, name: &str) -> Vec<Value> {
    if let Err(error) = validate_lsp_source_size(name, source) {
        let span = Span::new(SourceFile::new(name, ""), 1, 1, 1, 1);
        return vec![diagnostic_with_code(
            &span,
            source,
            error.code(),
            error.diagnostic_message(),
            1,
        )];
    }
    if let Some(path) = uri_file_path(name)
        && let Err(error) = validate_lsp_file_path(&path)
    {
        let span = Span::new(SourceFile::new(name, source), 1, 1, 1, 1);
        return vec![diagnostic_with_code(
            &span,
            source,
            error.code,
            &error.message,
            1,
        )];
    }
    let mut diagnostics = Vec::new();
    for finding in crate::migration::analyze(source) {
        let span = Span::new(
            SourceFile::new(name, source),
            finding.line,
            finding.column,
            finding.line,
            finding.column + finding.deprecation.old.chars().count(),
        );
        let severity = match finding.deprecation.level {
            crate::migration::DiagnosticLevel::Note => 3,
            crate::migration::DiagnosticLevel::Warning => 2,
            crate::migration::DiagnosticLevel::Error => 1,
        };
        diagnostics.push(diagnostic_with_code(
            &span,
            source,
            finding.deprecation.id,
            &format!(
                "{}；请改为“{}”（预计 {} 移除）",
                finding.deprecation.message,
                finding.deprecation.replacement,
                finding.deprecation.removal
            ),
            severity,
        ));
    }
    let statements = match crate::lexer::scan_named(source, name) {
        Err(error) => {
            let (code, _) = crate::diagnostic::classify_lex_error(&error);
            diagnostics.push(diagnostic_with_code(
                &error.span,
                source,
                code,
                &error.message,
                1,
            ));
            return diagnostics;
        }
        Ok(tokens) => {
            let (statements, parse_errors) = crate::parser::parse_recovering(tokens);
            if !parse_errors.is_empty() {
                for error in &parse_errors {
                    let (code, _) = crate::diagnostic::classify_parse_error(error);
                    diagnostics.push(diagnostic_with_code(
                        &error.span,
                        source,
                        code,
                        &error.message,
                        1,
                    ));
                }
                return diagnostics;
            }
            statements
        }
    };
    if let Err(error) = crate::resolver::resolve(&statements) {
        let (code, _) = crate::diagnostic::classify_semantic_error(&error);
        diagnostics.push(diagnostic_with_code(
            &error.span,
            source,
            code,
            &error.message,
            1,
        ));
        return diagnostics;
    }
    let type_check = uri_file_path(name).map_or_else(
        || crate::type_checker::check(&statements),
        |path| {
            crate::type_checker::check_in_directory(
                &statements,
                path.parent().unwrap_or_else(|| Path::new(".")),
            )
        },
    );
    diagnostics.extend(
        type_check
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|error| {
                let (code, _) = crate::diagnostic::classify_type_error(&error);
                diagnostic_with_code(&error.span, source, code, error.diagnostic_message(), 1)
            }),
    );
    for warning in crate::lint::analyze(&statements) {
        diagnostics.push(diagnostic_with_code(
            &warning.span,
            source,
            warning.code,
            &format!("{}；{}", warning.message, warning.hint),
            2,
        ));
    }
    if let Some(path) = uri_file_path(name)
        && let Ok(Some(manifest)) = crate::package::discover(&path)
    {
        if let Err(error) = crate::package::validate_lock(&manifest) {
            let span = Span::new(SourceFile::new(name, source), 1, 1, 1, 1);
            let (code, _) = crate::diagnostic::classify_manifest_error(&error);
            diagnostics.push(diagnostic_with_code(
                &span,
                source,
                code,
                &format!("{}：{}", error.path.display(), error.diagnostic_message()),
                2,
            ));
        }
        if let Ok(tokens) = crate::lexer::scan_named(source, name) {
            for pair in tokens.windows(2) {
                if matches!(pair[0].kind, TokenKind::Import)
                    && let TokenKind::String(import) = &pair[1].kind
                    && let Some(package) = import.strip_prefix("包:")
                {
                    let alias = package.split('/').next().unwrap_or(package);
                    if !manifest.dependencies.contains_key(alias)
                        && !manifest.dev_dependencies.contains_key(alias)
                    {
                        diagnostics.push(diagnostic_with_code(
                            &pair[1].span,
                            source,
                            "YXE701",
                            &format!("未声明包依赖别名“{alias}”；请先执行 yanbao add {alias}"),
                            1,
                        ));
                    }
                }
            }
        }
    }
    diagnostics
}

fn diagnostic_with_code(
    span: &Span,
    source: &str,
    code: &'static str,
    message: &str,
    severity: u8,
) -> Value {
    json!({
        "range": range(span, source),
        "severity": severity,
        "source": "言序",
        "code": code,
        "message": message
    })
}

fn range(span: &Span, source: &str) -> Value {
    json!({
        "start": {
            "line": span.line.saturating_sub(1),
            "character": utf16_column(source, span.line, span.column)
        },
        "end": {
            "line": span.end_line.saturating_sub(1),
            "character": utf16_column(source, span.end_line, span.end_column)
        }
    })
}

fn full_document_range(source: &str) -> Value {
    let line_count = source.lines().count().max(1);
    let last_line = source.lines().last().unwrap_or("");
    json!({
        "start": {"line": 0, "character": 0},
        "end": {"line": line_count - 1, "character": last_line.encode_utf16().count()}
    })
}

fn utf16_column(source: &str, line: usize, character_column: usize) -> usize {
    source
        .lines()
        .nth(line.saturating_sub(1))
        .unwrap_or("")
        .chars()
        .take(character_column.saturating_sub(1))
        .map(char::len_utf16)
        .sum()
}

fn character_column(source: &str, line: usize, utf16_column: usize) -> usize {
    let mut units = 0;
    let mut characters = 0;
    for character in source
        .lines()
        .nth(line.saturating_sub(1))
        .unwrap_or("")
        .chars()
    {
        if units >= utf16_column {
            break;
        }
        units += character.len_utf16();
        characters += 1;
    }
    characters + 1
}

fn request_position(request: &Value) -> (usize, usize) {
    (
        request
            .pointer("/params/position/line")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize
            + 1,
        request
            .pointer("/params/position/character")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
    )
}

fn valid_identifier(name: &str) -> bool {
    let Ok(tokens) = crate::lexer::scan(name) else {
        return false;
    };
    matches!(
        tokens.as_slice(),
        [
            crate::token::Token {
                kind: TokenKind::Identifier(value),
                ..
            },
            crate::token::Token {
                kind: TokenKind::Eof,
                ..
            }
        ] if value == name
    )
}

fn document_uri(message: &Value) -> &str {
    message
        .pointer("/params/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn apply_content_changes(initial: &str, changes: &[Value]) -> String {
    let mut text = initial.to_owned();
    for change in changes {
        let Some(new_text) = change.get("text").and_then(Value::as_str) else {
            continue;
        };
        let Some(range) = change.get("range") else {
            text = new_text.to_owned();
            continue;
        };
        let start_line = range
            .pointer("/start/line")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let start_col = range
            .pointer("/start/character")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let end_line = range
            .pointer("/end/line")
            .and_then(Value::as_u64)
            .unwrap_or(start_line as u64) as usize;
        let end_col = range
            .pointer("/end/character")
            .and_then(Value::as_u64)
            .unwrap_or(start_col as u64) as usize;
        let start_offset = utf16_position_to_byte_offset(&text, start_line, start_col);
        let end_offset = utf16_position_to_byte_offset(&text, end_line, end_col).max(start_offset);
        text.replace_range(start_offset..end_offset, new_text);
    }
    text
}

fn utf16_position_to_byte_offset(
    source: &str,
    target_line: usize,
    target_utf16_col: usize,
) -> usize {
    let mut offset = 0usize;
    for (line, segment) in source.split_inclusive('\n').enumerate() {
        if line == target_line {
            let content = segment
                .strip_suffix('\n')
                .unwrap_or(segment)
                .strip_suffix('\r')
                .unwrap_or_else(|| segment.strip_suffix('\n').unwrap_or(segment));
            let mut units = 0usize;
            for (rel_byte, ch) in content.char_indices() {
                if units >= target_utf16_col {
                    return offset + rel_byte;
                }
                units += ch.len_utf16();
            }
            return offset + content.len();
        }
        offset += segment.len();
    }
    source.len()
}

fn ranges_overlap(a_start: usize, a_end: usize, b_start: usize, b_end: usize) -> bool {
    a_start <= b_end && b_start <= a_end
}

fn code_actions(uri: &str, source: &str, request: &Value) -> Value {
    let req_start_line = request
        .pointer("/params/range/start/line")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let req_end_line = request
        .pointer("/params/range/end/line")
        .and_then(Value::as_u64)
        .unwrap_or(usize::MAX as u64) as usize;

    let mut actions = Vec::new();
    for finding in crate::migration::analyze(source) {
        let line0 = finding.line.saturating_sub(1);
        if !ranges_overlap(line0, line0, req_start_line, req_end_line) {
            continue;
        }
        let span = Span::new(
            SourceFile::new(uri, source),
            finding.line,
            finding.column,
            finding.line,
            finding.column + finding.deprecation.old.chars().count(),
        );
        actions.push(json!({
            "title": format!("替换为「{}」（{}）", finding.deprecation.replacement, finding.deprecation.id),
            "kind": "quickfix",
            "isPreferred": true,
            "edit": {
                "changes": {
                    uri: [{
                        "range": range(&span, source),
                        "newText": finding.deprecation.replacement
                    }]
                }
            }
        }));
    }

    if let Ok(tokens) = crate::lexer::scan_named(source, uri) {
        let (_, parse_errors) = crate::parser::parse_recovering(tokens);
        for error in parse_errors {
            if error.message.contains("语句末尾须有") {
                let err_line0 = error.span.line.saturating_sub(1);
                let target_line0 = if error.span.column <= 1 && err_line0 > 0 {
                    err_line0 - 1
                } else {
                    err_line0
                };
                if !ranges_overlap(target_line0, err_line0, req_start_line, req_end_line) {
                    continue;
                }
                let line_text = source.lines().nth(target_line0).unwrap_or("");
                let end_utf16 = line_text.encode_utf16().count();
                actions.push(json!({
                    "title": "在语句末尾补全分号“；”",
                    "kind": "quickfix",
                    "isPreferred": true,
                    "edit": {
                        "changes": {
                            uri: [{
                                "range": {
                                    "start": {"line": target_line0, "character": end_utf16},
                                    "end": {"line": target_line0, "character": end_utf16}
                                },
                                "newText": "；"
                            }]
                        }
                    }
                }));
            }
        }
    }

    Value::Array(actions)
}

fn encode_semantic_tokens(source: &str, uri: &str, index: Option<&SemanticIndex>) -> Vec<u32> {
    let Ok(tokens) = crate::lexer::scan_named(source, uri) else {
        return Vec::new();
    };
    let mut symbol_at: HashMap<(usize, usize), (u32, u32)> = HashMap::new();
    if let Some(index) = index {
        for occurrence in index.occurrences() {
            if let Some(symbol) = index.symbols().get(occurrence.symbol_id) {
                let token_type = match symbol.kind {
                    SymbolKind::Module => 12,
                    SymbolKind::Class | SymbolKind::Enum => 2,
                    SymbolKind::Protocol => 3,
                    SymbolKind::Function => 4,
                    SymbolKind::Method => 5,
                    SymbolKind::Field | SymbolKind::EnumVariant => 6,
                    SymbolKind::Parameter => 8,
                    SymbolKind::Variable | SymbolKind::Constant => 7,
                };
                let mut modifiers = 0u32;
                if occurrence.declaration {
                    modifiers |= 1; // declaration
                }
                if matches!(symbol.kind, SymbolKind::Constant | SymbolKind::EnumVariant) {
                    modifiers |= 2; // readonly
                }
                symbol_at.insert(
                    (occurrence.span.line, occurrence.span.column),
                    (token_type, modifiers),
                );
            }
        }
    }

    let mut data = Vec::new();
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    for token in &tokens {
        if matches!(token.kind, TokenKind::Eof) || token.span.line == 0 {
            continue;
        }
        // 仅对单行 token 编码（LSP 语义令牌不允许跨行）
        if token.span.end_line != token.span.line {
            continue;
        }
        let Some((token_type, modifiers)) =
            classify_semantic_token(&token.kind, &token.span, &symbol_at)
        else {
            continue;
        };
        let line0 = token.span.line.saturating_sub(1) as u32;
        let start_utf16 = utf16_column(source, token.span.line, token.span.column) as u32;
        let end_utf16 = utf16_column(source, token.span.line, token.span.end_column) as u32;
        let length_utf16 = end_utf16.saturating_sub(start_utf16);
        if length_utf16 == 0 {
            continue;
        }
        let delta_line = line0.saturating_sub(prev_line);
        let delta_start = if delta_line == 0 {
            start_utf16.saturating_sub(prev_start)
        } else {
            start_utf16
        };
        data.push(delta_line);
        data.push(delta_start);
        data.push(length_utf16);
        data.push(token_type);
        data.push(modifiers);
        prev_line = line0;
        prev_start = start_utf16;
    }
    data
}

fn classify_semantic_token(
    kind: &TokenKind,
    span: &Span,
    symbol_at: &HashMap<(usize, usize), (u32, u32)>,
) -> Option<(u32, u32)> {
    match kind {
        TokenKind::Identifier(name) => {
            if let Some(&classified) = symbol_at.get(&(span.line, span.column)) {
                return Some(classified);
            }
            if matches!(
                name.as_str(),
                "整" | "浮"
                    | "数"
                    | "文"
                    | "理"
                    | "空"
                    | "列"
                    | "典"
                    | "元"
                    | "字节串"
                    | "任务"
                    | "任意"
            ) {
                return Some((1, 0)); // type
            }
            Some((7, 0)) // variable
        }
        TokenKind::String(_) | TokenKind::InterpString(_) => Some((9, 0)),
        TokenKind::Int(_) | TokenKind::Number(_) => Some((10, 0)),
        TokenKind::Plus
        | TokenKind::Minus
        | TokenKind::Star
        | TokenKind::Slash
        | TokenKind::FloorDiv
        | TokenKind::Percent
        | TokenKind::Ampersand
        | TokenKind::Pipe
        | TokenKind::Caret
        | TokenKind::Tilde
        | TokenKind::LessLess
        | TokenKind::GreaterGreater
        | TokenKind::GreaterGreaterGreater
        | TokenKind::PlusEqual
        | TokenKind::MinusEqual
        | TokenKind::StarEqual
        | TokenKind::SlashEqual
        | TokenKind::PercentEqual
        | TokenKind::AmpersandEqual
        | TokenKind::PipeEqual
        | TokenKind::CaretEqual
        | TokenKind::LessLessEqual
        | TokenKind::GreaterGreaterEqual
        | TokenKind::GreaterGreaterGreaterEqual
        | TokenKind::Bang
        | TokenKind::EqualEqual
        | TokenKind::FatArrow
        | TokenKind::DotDotDot
        | TokenKind::BangEqual
        | TokenKind::Less
        | TokenKind::LessEqual
        | TokenKind::Greater
        | TokenKind::GreaterEqual
        | TokenKind::And
        | TokenKind::Or
        | TokenKind::Not => Some((11, 0)),
        TokenKind::Let
        | TokenKind::Const
        | TokenKind::Set
        | TokenKind::Be
        | TokenKind::Print
        | TokenKind::If
        | TokenKind::Then
        | TokenKind::ElseIf
        | TokenKind::Else
        | TokenKind::Match
        | TokenKind::Case
        | TokenKind::End
        | TokenKind::While
        | TokenKind::For
        | TokenKind::In
        | TokenKind::Break
        | TokenKind::Continue
        | TokenKind::Async
        | TokenKind::Await
        | TokenKind::Function
        | TokenKind::Return
        | TokenKind::Class
        | TokenKind::Enum
        | TokenKind::Inherit
        | TokenKind::Super
        | TokenKind::Protocol
        | TokenKind::Implements
        | TokenKind::Field
        | TokenKind::Public
        | TokenKind::Private
        | TokenKind::Readonly
        | TokenKind::Static
        | TokenKind::This
        | TokenKind::Import
        | TokenKind::As
        | TokenKind::Try
        | TokenKind::Catch
        | TokenKind::Finally
        | TokenKind::Throw
        | TokenKind::True
        | TokenKind::False
        | TokenKind::Nil
        | TokenKind::Is => Some((0, 0)),
        _ => None,
    }
}

fn publish(writer: &mut impl Write, uri: &str, source: &str) -> io::Result<()> {
    publish_diagnostics(writer, uri, &diagnostics(source, uri))
}

fn publish_diagnostics(
    writer: &mut impl Write,
    uri: &str,
    diagnostics: &[Value],
) -> io::Result<()> {
    send(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": uri, "diagnostics": diagnostics}
        }),
    )
}

fn respond(writer: &mut impl Write, id: Option<Value>, result: Value) -> io::Result<()> {
    send(
        writer,
        &json!({"jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": result}),
    )
}

fn respond_error(
    writer: &mut impl Write,
    id: Option<Value>,
    code: i32,
    message: &str,
) -> io::Result<()> {
    send(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": id.unwrap_or(Value::Null),
            "error": {"code": code, "message": message}
        }),
    )
}

fn send(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
        if let Some(value) = header
            .strip_prefix("Content-Length:")
            .and_then(|value| value.trim().parse::<usize>().ok())
        {
            length = Some(value);
        }
    }
    let length =
        length.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "缺少 Content-Length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, line: usize, character: usize) -> Value {
        json!({
            "method": method,
            "params": {
                "textDocument": {"uri": "file:///语义.yx"},
                "position": {"line": line, "character": character},
                "context": {"includeDeclaration": true},
                "newName": "相加"
            }
        })
    }

    fn request_for(
        uri: &str,
        method: &str,
        line: usize,
        character: usize,
        new_name: &str,
    ) -> Value {
        json!({
            "method": method,
            "params": {
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
                "context": {"includeDeclaration": true},
                "newName": new_name
            }
        })
    }

    fn last_position(source: &str, text: &str, inner_offset: usize) -> (usize, usize) {
        let byte = source.rfind(text).expect("test text exists");
        let prefix = &source[..byte];
        let line = prefix.bytes().filter(|byte| *byte == b'\n').count();
        let line_prefix = prefix.rsplit_once('\n').map_or(prefix, |(_, line)| line);
        let character = line_prefix.encode_utf16().count()
            + text
                .chars()
                .take(inner_offset)
                .collect::<String>()
                .encode_utf16()
                .count();
        (line, character)
    }

    #[test]
    fn exposes_static_diagnostics_in_utf16_coordinates() {
        let items = diagnostics("定 😀 = 1；", "file:///bad.yx");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["range"]["start"]["character"], 5);
        assert!(items[0]["message"].as_str().unwrap().contains("赋值请用"));
    }

    #[test]
    fn supports_all_semantic_language_features() {
        let source =
            "/// 两数相加。\n法 求和（甲：数，乙：数）：数 则 归 甲 加 乙；终\n言 求和（1，2）；";
        let uri = "file:///语义.yx";

        let completion = semantic_response(
            "textDocument/completion",
            uri,
            source,
            &request("textDocument/completion", 2, 2),
        );
        assert!(
            completion["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["label"] == "求和"
                    && item["detail"].as_str().unwrap().contains("数"))
        );
        for keyword in ["父", "是"] {
            assert!(
                completion["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["label"] == keyword && item["kind"] == 14)
            );
        }

        let definition = semantic_response(
            "textDocument/definition",
            uri,
            source,
            &request("textDocument/definition", 2, 3),
        );
        assert_eq!(definition["range"]["start"]["line"], 1);

        let references = semantic_response(
            "textDocument/references",
            uri,
            source,
            &request("textDocument/references", 2, 3),
        );
        assert_eq!(references.as_array().unwrap().len(), 2);

        let renamed = semantic_response(
            "textDocument/rename",
            uri,
            source,
            &request("textDocument/rename", 2, 3),
        );
        assert_eq!(renamed["changes"][uri].as_array().unwrap().len(), 2);

        let hover = semantic_response(
            "textDocument/hover",
            uri,
            source,
            &request("textDocument/hover", 2, 3),
        );
        assert!(
            hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("两数相加")
        );

        let symbols = semantic_response(
            "textDocument/documentSymbol",
            uri,
            source,
            &request("textDocument/documentSymbol", 0, 0),
        );
        assert_eq!(symbols[0]["name"], "求和");
    }

    #[test]
    fn completes_versioned_binary_standard_library_members() {
        let source = "引「标准:字节」为 字节；\n字节.";
        assert_eq!(
            standard_module_at_completion(source, 2, 4).as_deref(),
            Some("字节")
        );
        let completion = semantic_response(
            "textDocument/completion",
            "file:///字节.yx",
            source,
            &request("textDocument/completion", 1, 3),
        );
        let items = completion["items"].as_array().unwrap();
        for member in ["从文字", "转文字", "切片", "从数列"] {
            assert!(
                items.iter().any(|item| {
                    item["label"] == member
                        && item["documentation"]
                            .as_str()
                            .is_some_and(|detail| detail.starts_with("标准:字节."))
                }),
                "缺少字节标准库补全：{member}"
            );
        }
    }

    #[test]
    fn announces_semantic_capabilities() {
        let capabilities = initialize_result()["capabilities"].clone();
        assert_eq!(capabilities["definitionProvider"], true);
        assert_eq!(capabilities["renameProvider"]["prepareProvider"], true);
        assert_eq!(capabilities["positionEncoding"], "utf-16");
    }

    #[test]
    fn completes_locked_package_aliases_exports_and_reports_package_drift() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-package-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let app = root.join("app");
        let dependency = root.join("dependency");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(dependency.join("src")).unwrap();
        std::fs::write(
            dependency.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='工具包'\n版本='1.2.0'\n入口='src/主.yx'\n[导出]\n默认='src/主.yx'\n配置='src/配置.yx'\n重音='src/e\u{301}.yx'\n",
        )
        .unwrap();
        std::fs::write(dependency.join("src/主.yx"), "公 定 值 为 1；").unwrap();
        std::fs::write(dependency.join("src/配置.yx"), "公 定 名 为「配置」；").unwrap();
        std::fs::write(dependency.join("src/é.yx"), "公 定 重音值 为 2；").unwrap();
        std::fs::write(
            app.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='src/主.yx'\n[依赖]\n工具别名={包='工具包',路径='../dependency'}\n",
        )
        .unwrap();
        let entry = app.join("src/主.yx");
        std::fs::write(&entry, "").unwrap();
        let manifest = crate::package::load(app.join(crate::package::MANIFEST_NAME)).unwrap();
        crate::package::ensure_lock(&manifest, false).unwrap();
        let lock_before = std::fs::read(app.join(crate::package::LOCK_NAME)).unwrap();
        let uri = url::Url::from_file_path(&entry).unwrap().to_string();

        let alias_source = "引「包:工";
        let aliases =
            package_completion_items(&uri, alias_source, 1, alias_source.chars().count() + 1);
        assert!(aliases.iter().any(|item| {
            item["label"] == "工具别名" && item["detail"].as_str().unwrap().contains("1.2.0")
        }));
        let export_source = "引「包:工具别名/配";
        let exports =
            package_completion_items(&uri, export_source, 1, export_source.chars().count() + 1);
        assert!(exports.iter().any(|item| item["label"] == "配置"));

        let member_source = "引「包:工具别名」为 工具；\n工具.";
        let mut session = LspSession::default();
        let members = package_member_completion_items(
            &mut session,
            &uri,
            member_source,
            2,
            "工具.".chars().count() + 1,
        );
        assert!(members.iter().any(|item| {
            item["label"] == "值"
                && item["documentation"]
                    .as_str()
                    .is_some_and(|documentation| documentation.contains("包:工具别名"))
        }));

        let unicode_member_source = "引「包:工具别名/重音」为 重音；\n重音.";
        let unicode_members = package_member_completion_items(
            &mut session,
            &uri,
            unicode_member_source,
            2,
            "重音.".chars().count() + 1,
        );
        assert!(
            unicode_members.iter().any(|item| item["label"] == "重音值"),
            "{unicode_members:#?}"
        );

        let source = "引「包:未声明」为 未知；";
        std::fs::write(
            app.join(crate::package::MANIFEST_NAME),
            std::fs::read_to_string(app.join(crate::package::MANIFEST_NAME)).unwrap() + "\n",
        )
        .unwrap();
        let findings = diagnostics(source, &uri);
        assert!(
            findings
                .iter()
                .any(|item| item["message"].as_str().unwrap().contains("未声明包依赖"))
        );
        assert!(findings.iter().any(|item| {
            item["message"]
                .as_str()
                .unwrap()
                .contains("锁文件与清单不一致")
        }));
        assert_eq!(
            std::fs::read(app.join(crate::package::LOCK_NAME)).unwrap(),
            lock_before
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn package_completion_and_diagnostics_redact_unsafe_lock_sources() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-lock-source-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let app = root.join("app");
        let dependency = root.join("dependency");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(&dependency).unwrap();
        std::fs::write(
            dependency.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='依赖包'\n版本='1.0.0'\n入口='main.yx'\n",
        )
        .unwrap();
        std::fs::write(dependency.join("main.yx"), "公 定 值 为 1；").unwrap();
        std::fs::write(
            app.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='src/主.yx'\n[依赖]\n依赖={包='依赖包',路径='../dependency'}\n",
        )
        .unwrap();
        let entry = app.join("src/主.yx");
        std::fs::write(&entry, "言 1；").unwrap();
        let manifest = crate::package::load(app.join(crate::package::MANIFEST_NAME)).unwrap();
        crate::package::ensure_lock(&manifest, false).unwrap();

        let lock_path = app.join(crate::package::LOCK_NAME);
        let mut lock = crate::package::read_lock(&lock_path).unwrap();
        let marker = "lsp-lock-value-must-not-appear";
        lock.packages[0].source = format!("path:https://user:{marker}@example.invalid/package.git");
        lock.packages[0].revision = Some(format!("user:{marker}@example.invalid"));
        std::fs::write(&lock_path, toml::to_string_pretty(&lock).unwrap()).unwrap();

        let uri = url::Url::from_file_path(&entry).unwrap().to_string();
        let source = "引「包:依";
        let items = package_completion_items(&uri, source, 1, source.chars().count() + 1);
        let completion_text = serde_json::to_string(&items).unwrap();
        assert!(!completion_text.contains(marker), "{completion_text}");

        let diagnostic_text = serde_json::to_string(&diagnostics("言 1；", &uri)).unwrap();
        assert!(!diagnostic_text.contains(marker), "{diagnostic_text}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn module_graph_reuses_unicode_equivalent_document_directory() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-unicode-path-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let actual_directory = root.join("src/é");
        std::fs::create_dir_all(&actual_directory).unwrap();
        std::fs::write(
            root.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='路径应用'\n版本='1.0.0'\n入口='src/e\u{301}/主.yx'\n",
        )
        .unwrap();
        let source = "引「子.yx」为 子；\n言 子.值；";
        std::fs::write(actual_directory.join("主.yx"), source).unwrap();
        std::fs::write(actual_directory.join("子.yx"), "公 定 值 为 1；").unwrap();

        let requested = root.join("src/e\u{301}/主.yx");
        let uri = url::Url::from_file_path(&requested).unwrap().to_string();
        let mut session = LspSession::default();
        session.set_document(&uri, source);
        let root_module = session.ensure_graph(&uri, source).unwrap();
        assert_eq!(session.modules.len(), 2);
        assert_eq!(
            root_module,
            ModuleId::for_path(&std::fs::canonicalize(actual_directory.join("主.yx")).unwrap())
        );

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn qualified_modules_complete_hover_define_and_rename_without_name_collisions() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-qualified-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("child.yx"), "公 定 子值：数 为 1；\n").unwrap();
        std::fs::write(
            root.join("base.yx"),
            "公 引「child.yx」为 子模块；\n公 协 可描述 则 法 描述（）：文；终\n公 类 视图 纳 可描述 则 公 域 名称：文；公 法 描述（）：文 则 归 此.名称；终 终\n公 法 建立（）：视图 则 归 视图（）；终\n公 定 版本：文 为「1」；\n",
        )
        .unwrap();
        std::fs::write(
            root.join("controls.yx"),
            "引「base.yx」为 基础；\n公 类 按钮 承 基础.视图 纳 基础.可描述 则 公 法 描述（）：文 则 归「按钮」；终 终\n",
        )
        .unwrap();
        std::fs::write(root.join("facade.yx"), "公 引「controls.yx」为 控件；\n").unwrap();
        std::fs::write(root.join("a.yx"), "公 类 节点 则 终\n").unwrap();
        std::fs::write(root.join("b.yx"), "公 类 节点 则 终\n").unwrap();

        let main_path = root.join("main.yx");
        let main_uri = url::Url::from_file_path(&main_path).unwrap().to_string();
        let canonical_uri = |path: PathBuf| {
            url::Url::from_file_path(std::fs::canonicalize(path).unwrap())
                .unwrap()
                .to_string()
        };
        let completion_source = "引「base.yx」为 基础；\n基础.";
        std::fs::write(&main_path, completion_source).unwrap();
        let completion = semantic_response(
            "textDocument/completion",
            &main_uri,
            completion_source,
            &request_for(
                &main_uri,
                "textDocument/completion",
                1,
                "基础.".encode_utf16().count(),
                "未用",
            ),
        );
        let items = completion["items"].as_array().unwrap();
        for (name, kind) in [
            ("视图", 7),
            ("可描述", 8),
            ("子模块", 9),
            ("建立", 3),
            ("版本", 21),
        ] {
            assert!(
                items
                    .iter()
                    .any(|item| item["label"] == name && item["kind"] == kind),
                "缺少 {name}：{completion}"
            );
        }

        let type_completion_source = "引「base.yx」为 基础；\n定 值：基础.";
        std::fs::write(&main_path, type_completion_source).unwrap();
        let type_completion = semantic_response(
            "textDocument/completion",
            &main_uri,
            type_completion_source,
            &request_for(
                &main_uri,
                "textDocument/completion",
                1,
                "定 值：基础.".encode_utf16().count(),
                "未用",
            ),
        );
        let type_items = type_completion["items"].as_array().unwrap();
        let view = type_items
            .iter()
            .find(|item| item["label"] == "视图")
            .unwrap();
        let function = type_items
            .iter()
            .find(|item| item["label"] == "建立")
            .unwrap();
        assert!(
            view["sortText"]
                .as_str()
                .unwrap()
                .starts_with("0-qualified")
        );
        assert!(
            function["sortText"]
                .as_str()
                .unwrap()
                .starts_with("1-qualified")
        );

        let semantic_source = "引「base.yx」为 基础；\n定 根：基础.视图 为 基础.视图（）；\n";
        std::fs::write(&main_path, semantic_source).unwrap();
        let (line, character) = last_position(semantic_source, "基础.视图", 3);
        let definition = semantic_response(
            "textDocument/definition",
            &main_uri,
            semantic_source,
            &request_for(
                &main_uri,
                "textDocument/definition",
                line,
                character,
                "未用",
            ),
        );
        assert_eq!(definition["uri"], canonical_uri(root.join("base.yx")));
        assert_eq!(definition["range"]["start"]["line"], 2);
        let hover = semantic_response(
            "textDocument/hover",
            &main_uri,
            semantic_source,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        let hover_text = hover["contents"]["value"].as_str().unwrap();
        assert!(hover_text.contains("完整限定名称"), "{hover_text}");
        assert!(hover_text.contains("可描述"), "{hover_text}");
        assert!(hover_text.contains("公开成员"), "{hover_text}");
        let rejected = semantic_response(
            "textDocument/rename",
            &main_uri,
            semantic_source,
            &request_for(&main_uri, "textDocument/rename", line, character, "新视图"),
        );
        assert!(rejected.is_null());

        let alias_character = last_position(semantic_source, "基础.视图", 0);
        let renamed = semantic_response(
            "textDocument/rename",
            &main_uri,
            semantic_source,
            &request_for(
                &main_uri,
                "textDocument/rename",
                alias_character.0,
                alias_character.1,
                "核心",
            ),
        );
        let edits = renamed["changes"][&main_uri].as_array().unwrap();
        assert_eq!(edits.len(), 3);
        assert!(edits.iter().all(|edit| edit["newText"] == "核心"));

        let reexport_source =
            "引「facade.yx」为 门面；\n定 值：门面.控件.按钮 为 门面.控件.按钮（）；\n";
        std::fs::write(&main_path, reexport_source).unwrap();
        let (line, character) = last_position(reexport_source, "门面.控件.按钮", 6);
        let reexport_definition = semantic_response(
            "textDocument/definition",
            &main_uri,
            reexport_source,
            &request_for(
                &main_uri,
                "textDocument/definition",
                line,
                character,
                "未用",
            ),
        );
        assert_eq!(
            reexport_definition["uri"],
            canonical_uri(root.join("controls.yx"))
        );
        let reexport_hover = semantic_response(
            "textDocument/hover",
            &main_uri,
            reexport_source,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        let reexport_hover_text = reexport_hover["contents"]["value"].as_str().unwrap();
        assert!(
            reexport_hover_text.contains("父类"),
            "{reexport_hover_text}"
        );
        assert!(
            reexport_hover_text.contains("base.yx.视图"),
            "{reexport_hover_text}"
        );

        let same_name_source = "引「a.yx」为 甲；引「b.yx」为 乙；\n定 左：甲.节点 为 甲.节点（）；\n定 右：乙.节点 为 乙.节点（）；\n";
        std::fs::write(&main_path, same_name_source).unwrap();
        for (path_text, target) in [("甲.节点", "a.yx"), ("乙.节点", "b.yx")] {
            let (line, character) = last_position(same_name_source, path_text, 2);
            let definition = semantic_response(
                "textDocument/definition",
                &main_uri,
                same_name_source,
                &request_for(
                    &main_uri,
                    "textDocument/definition",
                    line,
                    character,
                    "未用",
                ),
            );
            assert_eq!(definition["uri"], canonical_uri(root.join(target)));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    fn cached_file(session: &LspSession, name: &str) -> bool {
        session
            .modules
            .values()
            .any(|module| module.uri.ends_with(name))
    }

    #[test]
    fn reuses_module_graph_until_the_document_or_reverse_dependency_changes() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-reuse-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let main_path = root.join("main.yx");
        let left_path = root.join("left.yx");
        let right_path = root.join("right.yx");
        let shared_path = root.join("shared.yx");
        let main_uri = url::Url::from_file_path(&main_path).unwrap().to_string();
        let right_uri = url::Url::from_file_path(&right_path).unwrap().to_string();
        let shared_uri = url::Url::from_file_path(&shared_path).unwrap().to_string();
        let shared_source = "公 定 共享值：数 为 1；\n";
        let left_source = "引「shared.yx」为 共享；\n公 定 左值：数 为 共享.共享值；\n";
        let right_source = "公 定 右值：数 为 2；\n";
        let main_source =
            "引「left.yx」为 左；\n引「right.yx」为 右；\n定 合计：数 为 左.左值 加 右.右值；\n";
        std::fs::write(&shared_path, shared_source).unwrap();
        std::fs::write(&left_path, left_source).unwrap();
        std::fs::write(&right_path, right_source).unwrap();
        std::fs::write(&main_path, main_source).unwrap();

        let mut session = LspSession::default();
        session.set_document(&main_uri, main_source);
        let symbols = session.semantic_response(
            "textDocument/documentSymbol",
            &main_uri,
            main_source,
            &request_for(&main_uri, "textDocument/documentSymbol", 0, 0, "未用"),
        );
        assert!(
            symbols
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "合计")
        );
        assert_eq!(session.parsed_modules, 0, "文档符号不应构建模块图");

        let (line, character) = last_position(main_source, "左.左值", 2);
        let hover = session.semantic_response(
            "textDocument/hover",
            &main_uri,
            main_source,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        assert!(
            hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("左值"),
            "{hover}"
        );
        assert_eq!(session.parsed_modules, 4);
        let parsed = session.parsed_modules;
        let hover_again = session.semantic_response(
            "textDocument/hover",
            &main_uri,
            main_source,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        assert_eq!(hover_again, hover);
        assert_eq!(session.parsed_modules, parsed);
        let _ = session.semantic_response(
            "textDocument/documentSymbol",
            &main_uri,
            main_source,
            &request_for(&main_uri, "textDocument/documentSymbol", 0, 0, "未用"),
        );
        assert_eq!(session.parsed_modules, parsed);

        let changed_right = "公 定 右值：数 为 3；\n公 定 新值：数 为 4；\n";
        std::fs::write(&right_path, changed_right).unwrap();
        session.set_document(&right_uri, changed_right);
        assert!(cached_file(&session, "left.yx"));
        assert!(cached_file(&session, "shared.yx"));
        assert!(!cached_file(&session, "right.yx"));
        assert!(!cached_file(&session, "main.yx"));
        let parsed = session.parsed_modules;
        let _ = session.semantic_response(
            "textDocument/hover",
            &main_uri,
            main_source,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        assert_eq!(
            session.parsed_modules,
            parsed + 2,
            "只应重读变更文档和它的反向依赖"
        );
        assert!(cached_file(&session, "right.yx"));
        let parsed = session.parsed_modules;
        let _ = session.semantic_response(
            "textDocument/definition",
            &main_uri,
            main_source,
            &request_for(
                &main_uri,
                "textDocument/definition",
                line,
                character,
                "未用",
            ),
        );
        assert_eq!(session.parsed_modules, parsed);

        let changed_main = format!("{main_source}定 本地变化：数 为 1；\n");
        std::fs::write(&main_path, &changed_main).unwrap();
        session.set_document(&main_uri, &changed_main);
        assert!(cached_file(&session, "left.yx"));
        assert!(cached_file(&session, "right.yx"));
        assert!(cached_file(&session, "shared.yx"));
        assert!(!cached_file(&session, "main.yx"));
        let parsed = session.parsed_modules;
        let (line, character) = last_position(&changed_main, "左.", 2);
        let completion = session.semantic_response(
            "textDocument/completion",
            &main_uri,
            &changed_main,
            &request_for(
                &main_uri,
                "textDocument/completion",
                line,
                character,
                "未用",
            ),
        );
        assert!(
            completion["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["label"] == "左值")
        );
        assert_eq!(session.parsed_modules, parsed + 1);
        let parsed = session.parsed_modules;
        let _ = session.semantic_response(
            "textDocument/completion",
            &main_uri,
            &changed_main,
            &request_for(
                &main_uri,
                "textDocument/completion",
                line,
                character,
                "未用",
            ),
        );
        assert_eq!(session.parsed_modules, parsed);

        let changed_shared = "公 定 共享值：数 为 5；\n公 定 额外：数 为 6；\n";
        std::fs::write(&shared_path, changed_shared).unwrap();
        session.set_document(&shared_uri, changed_shared);
        assert!(cached_file(&session, "right.yx"));
        assert!(!cached_file(&session, "shared.yx"));
        assert!(!cached_file(&session, "left.yx"));
        assert!(!cached_file(&session, "main.yx"));
        let parsed = session.parsed_modules;
        let (line, character) = last_position(&changed_main, "右.右值", 2);
        let _ = session.semantic_response(
            "textDocument/hover",
            &main_uri,
            &changed_main,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        assert_eq!(session.parsed_modules, parsed + 3);
        assert!(cached_file(&session, "right.yx"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn builtin_completion_and_hover_share_type_checker_schemes() {
        let source = concat!(
            "法 转文（项：数）：文 则 归「甲」；终\n",
            "法 累加（累计：数，项：数）：数 则 归 累计 加 项；终\n",
            "定 流 为 映射（【1，2】，转文）；\n",
            "定 合 为 折叠（【1，2】，0，累加）；\n",
            "定 假对象 为 {「映射」：1}；\n",
            "定 成员 为 假对象.映射；\n",
        );
        let uri = "file:///builtin-hover.yx";
        let mut session = LspSession::default();
        session.set_document(uri, source);

        let completion = session.semantic_response(
            "textDocument/completion",
            uri,
            source,
            &request_for(uri, "textDocument/completion", 0, 0, "未用"),
        );
        let items = completion["items"].as_array().unwrap();
        for (name, expected_sig) in crate::type_checker::builtin_signatures() {
            let item = items
                .iter()
                .find(|item| item["label"] == name && item["kind"] == 3)
                .unwrap_or_else(|| panic!("补全缺少内置函数 {name}"));
            assert_eq!(item["detail"].as_str(), Some(expected_sig.as_str()));
        }

        let (line, character) = last_position(source, "映射（", 0);
        let map_hover = session.semantic_response(
            "textDocument/hover",
            uri,
            source,
            &request_for(uri, "textDocument/hover", line, character, "未用"),
        );
        let expected_map = crate::type_checker::builtin_signature("映射").unwrap();
        assert!(
            map_hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains(&expected_map),
            "{map_hover}"
        );
        assert!(expected_map.contains("法<甲，乙>"));
        assert!(expected_map.contains("遍器<乙>"));

        let (line, character) = last_position(source, "折叠（", 0);
        let fold_hover = session.semantic_response(
            "textDocument/hover",
            uri,
            source,
            &request_for(uri, "textDocument/hover", line, character, "未用"),
        );
        let expected_fold = crate::type_checker::builtin_signature("折叠").unwrap();
        assert!(
            fold_hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains(&expected_fold),
            "{fold_hover}"
        );

        let (line, character) = last_position(source, "假对象.映射", 4);
        let member_hover = session.semantic_response(
            "textDocument/hover",
            uri,
            source,
            &request_for(uri, "textDocument/hover", line, character, "未用"),
        );
        assert!(
            member_hover.is_null(),
            "成员访问不应触发内置函数悬停：{member_hover}"
        );

        let shadowed = "法 映射（值：数）：数 则 归 值；终\n定 值 为 映射（1）；\n";
        let shadow_uri = "file:///builtin-shadow.yx";
        session.set_document(shadow_uri, shadowed);
        let (line, character) = last_position(shadowed, "映射（1）", 0);
        let shadow_hover = session.semantic_response(
            "textDocument/hover",
            shadow_uri,
            shadowed,
            &request_for(shadow_uri, "textDocument/hover", line, character, "未用"),
        );
        let shadow_text = shadow_hover["contents"]["value"].as_str().unwrap();
        assert!(
            !shadow_text.contains("言序内置函数"),
            "局部同名函数应覆盖内置悬停：{shadow_hover}"
        );
    }

    #[test]
    fn emits_stable_diagnostic_codes_and_non_breaking_lint_warnings() {
        let lex = diagnostics("定 文 为「未闭合", "file:///lex.yx");
        assert_eq!(lex[0]["code"], "YXE101");
        assert_eq!(lex[0]["severity"], 1);

        let parse = diagnostics("定 缺值；", "file:///parse.yx");
        assert_eq!(parse[0]["code"], "YXE202");
        assert_eq!(parse[0]["severity"], 1);

        let name = diagnostics("定 甲 为 1；定 甲 为 2；", "file:///name.yx");
        assert_eq!(name[0]["code"], "YXE301");
        assert_eq!(name[0]["severity"], 1);

        let ty = diagnostics("定 错：数 为「文」；", "file:///type.yx");
        assert_eq!(ty[0]["code"], "YXE402");
        assert_eq!(ty[0]["severity"], 1);

        let warnings = diagnostics(
            "引「标准:csv」为 表；\n法 示（入：数）：数 则\n    令 不变 为 入 加 1；\n    定 未用 为 0；\n    归 不变；\n终\n",
            "file:///warn.yx",
        );
        let codes = warnings
            .iter()
            .filter_map(|item| item["code"].as_str())
            .collect::<Vec<_>>();
        assert!(codes.contains(&"YXD001"), "{warnings:?}");
        assert!(codes.contains(&"YXW001"), "{warnings:?}");
        assert!(codes.contains(&"YXW002"), "{warnings:?}");
        assert!(
            warnings.iter().all(|item| item["severity"] == 2),
            "弃用与默认 Lint 必须为非破坏性警告：{warnings:?}"
        );
    }

    #[test]
    fn resolves_flat_member_reexport_definition_and_hover() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-flat-reexport-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("controls")).unwrap();
        let button_path = root.join("controls/button.yx");
        std::fs::write(
            &button_path,
            "公 类 按钮 则\n    公 域 标题：文 为 「」；\n    法 初始化（标题：文）则 置 此.标题 为 标题；终\n终\n",
        )
        .unwrap();
        let facade_path = root.join("index.yx");
        std::fs::write(
            &facade_path,
            "公 引「controls/button.yx」取 按钮 为 主按钮；\n",
        )
        .unwrap();
        let main_path = root.join("main.yx");
        let main_source =
            "引「index.yx」为 界面；\n定 实：界面.主按钮 为 界面.主按钮（「确定」）；\n";
        std::fs::write(&main_path, main_source).unwrap();
        let canonical_uri = |path: &Path| {
            url::Url::from_file_path(std::fs::canonicalize(path).unwrap())
                .unwrap()
                .to_string()
        };
        let main_uri = canonical_uri(&main_path);

        let diags = diagnostics(main_source, &main_uri);
        assert!(diags.is_empty(), "flat re-export diagnostics: {diags:?}");

        let (line, character) = last_position(main_source, "界面.主按钮", 3);
        let definition = semantic_response(
            "textDocument/definition",
            &main_uri,
            main_source,
            &request_for(
                &main_uri,
                "textDocument/definition",
                line,
                character,
                "未用",
            ),
        );
        assert_eq!(definition["uri"], canonical_uri(&button_path));
        assert_eq!(definition["range"]["start"]["line"], 0);

        let hover = semantic_response(
            "textDocument/hover",
            &main_uri,
            main_source,
            &request_for(&main_uri, "textDocument/hover", line, character, "未用"),
        );
        let hover_text = hover["contents"]["value"].as_str().unwrap();
        assert!(hover_text.contains("完整限定名称"), "{hover_text}");
        assert!(hover_text.contains("标题"), "{hover_text}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn member_import_supports_direct_definition_hover_and_contextual_completion() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-member-import-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("controls")).unwrap();
        let button_path = root.join("controls/button.yx");
        std::fs::write(
            &button_path,
            "公 类 按钮 则\n    公 域 标题：文 为 「」；\n    法 初始化（标题：文）则 置 此.标题 为 标题；终\n终\n公 类 标签 则\n    公 域 文字：文 为 「」；\n终\n",
        )
        .unwrap();
        let facade_path = root.join("index.yx");
        std::fs::write(
            &facade_path,
            "公 引「controls/button.yx」取 按钮 为 主按钮，标签；\n",
        )
        .unwrap();
        let app_path = root.join("app.yx");
        let app_source = "引「index.yx」取 主按钮 为 提交按钮，标签；\n定 实：提交按钮 为 提交按钮（「确认」）；\n定 注：标签 为 标签（）；\n";
        std::fs::write(&app_path, app_source).unwrap();
        let canonical_uri = |path: &Path| {
            url::Url::from_file_path(std::fs::canonicalize(path).unwrap())
                .unwrap()
                .to_string()
        };
        let app_uri = canonical_uri(&app_path);

        // 1. Direct usage of aliased flat member import jumps to canonical class in controls/button.yx
        let (line, character) = last_position(app_source, "提交按钮（「确认」）", 1);
        let def = semantic_response(
            "textDocument/definition",
            &app_uri,
            app_source,
            &request_for(&app_uri, "textDocument/definition", line, character, "未用"),
        );
        assert_eq!(def["uri"], canonical_uri(&button_path), "{def}");
        assert_eq!(def["range"]["start"]["line"], 0, "{def}");

        let hover = semantic_response(
            "textDocument/hover",
            &app_uri,
            app_source,
            &request_for(&app_uri, "textDocument/hover", line, character, "未用"),
        );
        let hover_text = hover["contents"]["value"].as_str().unwrap();
        assert!(hover_text.contains("完整限定名称"), "{hover_text}");
        assert!(hover_text.contains("标题"), "{hover_text}");

        // 2. Import site (`主按钮`) also jumps to canonical class in controls/button.yx
        let (imp_line, imp_col) = last_position(app_source, "取 主按钮", 2);
        let imp_def = semantic_response(
            "textDocument/definition",
            &app_uri,
            app_source,
            &request_for(
                &app_uri,
                "textDocument/definition",
                imp_line,
                imp_col,
                "未用",
            ),
        );
        assert_eq!(imp_def["uri"], canonical_uri(&button_path), "{imp_def}");

        // 3. Contextual completion after `引「index.yx」` suggests `取` and `为`
        let kw_source = "引「index.yx」";
        let kw_comp = semantic_response(
            "textDocument/completion",
            &app_uri,
            kw_source,
            &request_for(
                &app_uri,
                "textDocument/completion",
                0,
                kw_source.encode_utf16().count(),
                "未用",
            ),
        );
        let kw_items = kw_comp["items"].as_array().unwrap();
        assert!(
            kw_items.iter().any(|item| item["label"] == "取"),
            "{kw_comp}"
        );

        // 4. Member completion after `引「index.yx」取 ` suggests re-exported `主按钮` and `标签`
        let take_source = "引「index.yx」取 ";
        let take_comp = semantic_response(
            "textDocument/completion",
            &app_uri,
            take_source,
            &request_for(
                &app_uri,
                "textDocument/completion",
                0,
                take_source.encode_utf16().count(),
                "未用",
            ),
        );
        let take_items = take_comp["items"].as_array().unwrap();
        assert!(
            take_items.iter().any(|item| item["label"] == "主按钮"),
            "{take_comp}"
        );
        assert!(
            take_items.iter().any(|item| item["label"] == "标签"),
            "{take_comp}"
        );

        // 5. After importing `主按钮，`, exclude `主按钮` and still suggest `标签`
        let take_next = "引「index.yx」取 主按钮，";
        let next_comp = semantic_response(
            "textDocument/completion",
            &app_uri,
            take_next,
            &request_for(
                &app_uri,
                "textDocument/completion",
                0,
                take_next.encode_utf16().count(),
                "未用",
            ),
        );
        let next_items = next_comp["items"].as_array().unwrap();
        assert!(
            next_items.iter().any(|item| item["label"] == "标签"),
            "{next_comp}"
        );
        assert!(
            !next_items
                .iter()
                .any(|item| item["label"] == "主按钮"
                    && item["sortText"] == "0-member-import-主按钮"),
            "{next_comp}"
        );

        // 6. Standard library member import completion (`引「标准:数学」取 `)
        let std_take = "引「标准:数学」取 ";
        let std_comp = semantic_response(
            "textDocument/completion",
            &app_uri,
            std_take,
            &request_for(
                &app_uri,
                "textDocument/completion",
                0,
                std_take.encode_utf16().count(),
                "未用",
            ),
        );
        assert!(
            std_comp["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["sortText"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("0-member-import-"))),
            "{std_comp}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_symbols_cross_file_references_and_safe_cross_file_rename() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-workspace-rename-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ws = root.join("workspace");
        let ext = root.join("external");
        std::fs::create_dir_all(ws.join("controls")).unwrap();
        std::fs::create_dir_all(&ext).unwrap();

        let button_path = ws.join("controls/button.yx");
        let button_source = "公 类 按钮 则\n    公 域 标题：文 为 「」；\n终\n公 法 默认按钮（）：按钮 则\n    归 按钮（）；\n终\n";
        std::fs::write(&button_path, button_source).unwrap();

        let facade_path = ws.join("index.yx");
        let facade_source = "公 引「controls/button.yx」取 按钮 为 主按钮；\n";
        std::fs::write(&facade_path, facade_source).unwrap();

        let app_path = ws.join("app.yx");
        let app_source = "引「controls/button.yx」取 按钮；\n定 甲：按钮 为 按钮（）；\n";
        std::fs::write(&app_path, app_source).unwrap();

        let qualified_path = ws.join("qualified.yx");
        let qualified_source = "引「controls/button.yx」为 控；\n定 乙：控.按钮 为 控.按钮（）；\n";
        std::fs::write(&qualified_path, qualified_source).unwrap();

        let external_path = ext.join("lib.yx");
        std::fs::write(&external_path, "公 类 外类 则 终\n").unwrap();

        let canonical_uri = |path: &Path| {
            url::Url::from_file_path(std::fs::canonicalize(path).unwrap())
                .unwrap()
                .to_string()
        };
        let button_uri = canonical_uri(&button_path);
        let facade_uri = canonical_uri(&facade_path);
        let app_uri = canonical_uri(&app_path);
        let qualified_uri = canonical_uri(&qualified_path);

        let mut session = LspSession::default();
        session.set_workspace_roots(vec![ws.clone()]);
        session.set_document(&app_uri, app_source);

        // 1. workspace/symbol discovers symbols across unopened files inside workspace root
        let ws_syms = session.workspace_symbols("按钮");
        let ws_list = ws_syms.as_array().unwrap();
        assert!(
            ws_list
                .iter()
                .any(|s| s["name"] == "按钮" && s["location"]["uri"] == button_uri),
            "{ws_syms}"
        );
        assert!(
            ws_list
                .iter()
                .any(|s| s["name"] == "默认按钮" && s["location"]["uri"] == button_uri),
            "{ws_syms}"
        );
        assert!(
            !ws_list.iter().any(|s| s["name"] == "外类"),
            "外部目录不应出现在工作区符号中：{ws_syms}"
        );

        // 2. Cross-file references from usage site in app.yx finds button.yx, facade.yx, app.yx, qualified.yx
        let (use_line, use_col) = last_position(app_source, "按钮（）", 0);
        let refs = session.semantic_response(
            "textDocument/references",
            &app_uri,
            app_source,
            &request_for(
                &app_uri,
                "textDocument/references",
                use_line,
                use_col,
                "未用",
            ),
        );
        let ref_uris: BTreeSet<String> = refs
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|loc| loc["uri"].as_str().map(str::to_owned))
            .collect();
        for expected in [&button_uri, &facade_uri, &app_uri, &qualified_uri] {
            assert!(
                ref_uris.contains(expected),
                "缺少跨文件引用 {expected}：{refs}"
            );
        }

        // 3. Cross-file prepareRename & rename updates all 4 workspace files safely
        let prep = session.semantic_response(
            "textDocument/prepareRename",
            &app_uri,
            app_source,
            &request_for(
                &app_uri,
                "textDocument/prepareRename",
                use_line,
                use_col,
                "新按钮",
            ),
        );
        assert_eq!(prep["placeholder"], "按钮", "{prep}");

        let renamed = session.semantic_response(
            "textDocument/rename",
            &app_uri,
            app_source,
            &request_for(&app_uri, "textDocument/rename", use_line, use_col, "新按钮"),
        );
        let changes = renamed["changes"].as_object().unwrap();
        assert_eq!(
            changes[&button_uri].as_array().unwrap().len(),
            3,
            "{renamed}"
        );
        assert_eq!(changes[&app_uri].as_array().unwrap().len(), 3, "{renamed}");
        assert_eq!(
            changes[&facade_uri].as_array().unwrap().len(),
            1,
            "带别名的重导出应仅重命名原名，保留别名“主按钮”：{renamed}"
        );
        assert_eq!(
            changes[&qualified_uri].as_array().unwrap().len(),
            2,
            "{renamed}"
        );

        // 4. Renaming explicit local alias `主按钮` in facade.yx only edits facade.yx
        session.set_document(&facade_uri, facade_source);
        let (alias_line, alias_col) = last_position(facade_source, "为 主按钮", 2);
        let alias_rename = session.semantic_response(
            "textDocument/rename",
            &facade_uri,
            facade_source,
            &request_for(
                &facade_uri,
                "textDocument/rename",
                alias_line,
                alias_col,
                "主操作按钮",
            ),
        );
        let alias_changes = alias_rename["changes"].as_object().unwrap();
        assert_eq!(alias_changes.len(), 1, "{alias_rename}");
        assert!(alias_changes.contains_key(&facade_uri), "{alias_rename}");

        // 5. Stdio JSON-RPC workspace/symbol smoke check
        let init_msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"rootUri": canonical_uri(&ws), "capabilities": {}}
        });
        let ws_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "workspace/symbol",
            "params": {"query": "默认按钮"}
        });
        let shutdown = json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown", "params": null});
        let exit = json!({"jsonrpc": "2.0", "method": "exit"});
        let mut input = Vec::new();
        for msg in [&init_msg, &ws_req, &shutdown, &exit] {
            let body = serde_json::to_vec(msg).unwrap();
            write!(input, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
            input.extend(body);
        }
        let mut output = Vec::new();
        serve_io(std::io::Cursor::new(input), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("\"workspaceSymbolProvider\":true"), "{text}");
        assert!(text.contains("默认按钮"), "{text}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn package_facade_completion_and_external_package_rename_guard() {
        let root = std::env::temp_dir().join(format!(
            "yanxu-lsp-pkg-facade-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let app = root.join("app");
        let dependency = root.join("dependency");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(dependency.join("src")).unwrap();
        std::fs::write(
            dependency.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='门面包'\n版本='1.1.0'\n入口='src/主.yx'\n[导出]\n默认='src/主.yx'\n",
        )
        .unwrap();
        std::fs::write(
            dependency.join("src/核心.yx"),
            "公 类 客户 则\n    公 域 名：文 为 「」；\n终\n公 法 创建（）：客户 则\n    归 客户（）；\n终\n",
        )
        .unwrap();
        std::fs::write(
            dependency.join("src/主.yx"),
            "公 引「核心.yx」取 客户，创建；\n",
        )
        .unwrap();
        std::fs::write(
            app.join(crate::package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='src/主.yx'\n[依赖]\n门面={包='门面包',路径='../dependency'}\n",
        )
        .unwrap();
        let entry = app.join("src/主.yx");
        let use_source = "引「包:门面」取 客户，创建；\n定 实：客户 为 创建（）；\n";
        std::fs::write(&entry, use_source).unwrap();
        let manifest = crate::package::load(app.join(crate::package::MANIFEST_NAME)).unwrap();
        crate::package::ensure_lock(&manifest, false).unwrap();

        let uri = url::Url::from_file_path(std::fs::canonicalize(&entry).unwrap())
            .unwrap()
            .to_string();
        let dep_core_uri = url::Url::from_file_path(
            std::fs::canonicalize(dependency.join("src/核心.yx")).unwrap(),
        )
        .unwrap()
        .to_string();

        let mut session = LspSession::default();
        session.set_workspace_roots(vec![app.clone()]);

        // 1. Package member completion through facade re-exports (`引「包:门面」为 工具；\n工具.`)
        let ns_source = "引「包:门面」为 工具；\n工具.";
        session.set_document(&uri, ns_source);
        let ns_comp = session.semantic_response(
            "textDocument/completion",
            &uri,
            ns_source,
            &request_for(
                &uri,
                "textDocument/completion",
                1,
                "工具.".encode_utf16().count(),
                "未用",
            ),
        );
        let ns_items = ns_comp["items"].as_array().unwrap();
        assert!(
            ns_items.iter().any(|item| item["label"] == "客户"),
            "{ns_comp}"
        );
        assert!(
            ns_items.iter().any(|item| item["label"] == "创建"),
            "{ns_comp}"
        );

        // 2. Member-import completion on package facade (`引「包:门面」取 `)
        let take_source = "引「包:门面」取 ";
        session.set_document(&uri, take_source);
        let take_comp = session.semantic_response(
            "textDocument/completion",
            &uri,
            take_source,
            &request_for(
                &uri,
                "textDocument/completion",
                0,
                take_source.encode_utf16().count(),
                "未用",
            ),
        );
        let take_items = take_comp["items"].as_array().unwrap();
        assert!(
            take_items.iter().any(|item| item["label"] == "客户"),
            "{take_comp}"
        );

        // 3. Cross-package go-to-definition penetrates facade into dependency's verified src/核心.yx
        session.set_document(&uri, use_source);
        let (line, col) = last_position(use_source, "创建（）", 0);
        let def = session.semantic_response(
            "textDocument/definition",
            &uri,
            use_source,
            &request_for(&uri, "textDocument/definition", line, col, "未用"),
        );
        let def_uri = def["uri"].as_str().unwrap_or("");
        assert!(
            def_uri == dep_core_uri || def_uri.ends_with("/src/%E6%A0%B8%E5%BF%83.yx"),
            "unexpected definition uri: {def}"
        );
        assert_eq!(def["range"]["start"]["line"], 3, "{def}");

        // 4. Cross-package rename is safely rejected because dependency lives outside workspace_roots
        let prep = session.semantic_response(
            "textDocument/prepareRename",
            &uri,
            use_source,
            &request_for(&uri, "textDocument/prepareRename", line, col, "新建"),
        );
        assert!(prep.is_null(), "外部依赖包符号不可重命名：{prep}");
        let ren = session.semantic_response(
            "textDocument/rename",
            &uri,
            use_source,
            &request_for(&uri, "textDocument/rename", line, col, "新建"),
        );
        assert!(ren.is_null(), "外部依赖包符号不可重命名：{ren}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
