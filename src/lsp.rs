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
    "令", "定", "置", "为", "言", "若", "则", "否则", "终", "当", "逐", "于", "异", "候", "法",
    "归", "类", "承", "父", "协", "纳", "域", "公", "私", "只", "静", "此", "引", "试", "救", "抛",
    "真", "假", "空", "是", "且", "或", "非",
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
            "initialize" => respond(&mut writer, id, initialize_result())?,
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
                if let Some(text) = message
                    .pointer("/params/contentChanges/0/text")
                    .and_then(Value::as_str)
                {
                    if validate_lsp_source_size(uri, text).is_ok() {
                        session.set_document(uri, text);
                    } else {
                        session.close_document(uri);
                    }
                    publish(&mut writer, uri, text)?;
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
                        crate::parse_named(&source, uri).ok().map(|statements| {
                            json!([{
                                "range": full_document_range(&source),
                                "newText": crate::formatter::format(&statements)
                            }])
                        })
                    });
                respond(&mut writer, id, edits.unwrap_or_else(|| json!([])))?;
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
            _ if id.is_some() => respond_error(&mut writer, id, -32601, "方法尚未支持")?,
            _ => {}
        }
    }
    Ok(())
}

fn initialize_result() -> Value {
    json!({
        "capabilities": {
            "positionEncoding": "utf-16",
            "textDocumentSync": {"openClose": true, "change": 1},
            "documentFormattingProvider": true,
            "completionProvider": {"triggerCharacters": [".", "："]},
            "definitionProvider": true,
            "referencesProvider": true,
            "renameProvider": {"prepareProvider": true},
            "hoverProvider": true,
            "documentSymbolProvider": true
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
        regex::Regex::new(r#"引\s*「包:([^」]+)」\s*为\s*([\p{L}_][\p{L}\p{N}_]*)"#)
            .expect("static package import regex");
    let Some(package_path) = import_pattern.captures_iter(source).find_map(|captures| {
        (captures.get(2)?.as_str() == alias).then(|| captures.get(1).unwrap().as_str().to_owned())
    }) else {
        return Vec::new();
    };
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
        .filter_map(|statement| match &statement.kind {
            crate::ast::StmtKind::Let { name, .. }
            | crate::ast::StmtKind::Function { name, .. }
            | crate::ast::StmtKind::Class { name, .. }
            | crate::ast::StmtKind::Protocol { name, .. } => Some(name.as_str()),
            _ => None,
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
    exports: BTreeMap<String, LspExport>,
    local_types: BTreeMap<String, TypeId>,
}

#[derive(Clone)]
struct LspExport {
    symbol: Symbol,
    statement: Stmt,
    module_id: ModuleId,
    type_id: Option<TypeId>,
    target_module: Option<ModuleId>,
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
        let index = SemanticIndex::build(source, uri)?;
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
        if request_needs_module_graph(method, uri, source, line, column) {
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
                .unwrap_or_else(|| definition(self.document_index(uri), uri, source, line, column)),
            "textDocument/references" => references(
                self.document_index(uri),
                uri,
                source,
                line,
                column,
                request
                    .pointer("/params/context/includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            ),
            "textDocument/prepareRename" => {
                if self.cached_external_symbol(uri, source, line, column) {
                    Value::Null
                } else {
                    prepare_rename(self.document_index(uri), source, line, column)
                }
            }
            "textDocument/rename" => {
                if self.cached_external_symbol(uri, source, line, column) {
                    Value::Null
                } else {
                    rename(self.document_index(uri), uri, source, line, column, request)
                }
            }
            "textDocument/hover" => self
                .cached_qualified_hover(uri, source, line, column)
                .unwrap_or_else(|| hover(self.document_index(uri), source, line, column)),
            "textDocument/documentSymbol" => document_symbols(self.document_index(uri), source),
            _ => Value::Null,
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
        }
        if let Some(root) = self.fresh_root(uri, source) {
            let qualified =
                qualified_module_completion_items(&self.modules, &root, source, line, column);
            if let Some(items) = completion["items"].as_array_mut() {
                items.extend(qualified);
            }
        }
        let members = package_member_completion_items(self, uri, source, line, column);
        if let Some(items) = completion["items"].as_array_mut() {
            items.extend(members);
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

    fn cached_external_symbol(&self, uri: &str, source: &str, line: usize, column: usize) -> bool {
        let Some(root) = self.fresh_root(uri, source) else {
            return false;
        };
        qualified_external_symbol(&self.modules, &root, uri, source, line, column)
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
            for member in members {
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
                    if public {
                        module.exports.insert(member.alias, exported);
                    }
                }
            }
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

fn request_needs_module_graph(
    method: &str,
    uri: &str,
    source: &str,
    line: usize,
    column: usize,
) -> bool {
    match method {
        "textDocument/completion" => module_path_at_completion(source, line, column).is_some(),
        "textDocument/definition"
        | "textDocument/hover"
        | "textDocument/prepareRename"
        | "textDocument/rename" => qualified_path_at(uri, source, line, column)
            .is_some_and(|selection| selection.selected > 0),
        _ => false,
    }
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
        Ok(tokens) => match crate::parser::parse(tokens) {
            Err(error) => {
                let (code, _) = crate::diagnostic::classify_parse_error(&error);
                diagnostics.push(diagnostic_with_code(
                    &error.span,
                    source,
                    code,
                    &error.message,
                    1,
                ));
                return diagnostics;
            }
            Ok(statements) => statements,
        },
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
}
