use super::{
    Binding, EnumInfo, EnumVariantInfo, ExportedSymbol, FunctionType, MemberType, ModuleSummary,
    NamedType, ObjectShape, StaticType, TypeParamInfo, TypeSet,
};
use crate::ast::Visibility;
use crate::source::{SourceFile, Span};
use crate::type_model::{ModuleId, TypeId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(target_family = "wasm"))]
const SUMMARY_CACHE_SCHEMA_VERSION: u32 = 5;
#[cfg(not(target_family = "wasm"))]
const SUMMARY_CACHE_DIR_NAME: &str = "type-summary-v1";
#[cfg(not(target_family = "wasm"))]
const MAX_CACHE_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CachedDependency {
    pub(super) requested: String,
    pub(super) canonical_path: PathBuf,
    pub(super) summary_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CachedModuleEntry {
    pub(super) schema_version: u32,
    pub(super) compiler_version: String,
    pub(super) canonical_path: PathBuf,
    pub(super) source_sha256: String,
    pub(super) summary_sha256: String,
    pub(super) dependencies: Vec<CachedDependency>,
    pub(super) summary: CachedModuleSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CachedSpan {
    line: usize,
    column: usize,
    end_line: usize,
    end_column: usize,
}

impl CachedSpan {
    fn from_span(span: &Span) -> Self {
        Self {
            line: span.line,
            column: span.column,
            end_line: span.end_line,
            end_column: span.end_column,
        }
    }

    fn to_span(&self, source: &Rc<SourceFile>) -> Span {
        Span {
            source: source.clone(),
            line: self.line,
            column: self.column,
            end_line: self.end_line,
            end_column: self.end_column,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedTypeParamInfo {
    name: String,
    #[serde(default)]
    bounds: Vec<TypeId>,
}

impl CachedTypeParamInfo {
    fn from_info(info: &TypeParamInfo) -> Self {
        Self {
            name: info.name.clone(),
            bounds: info.bounds.clone(),
        }
    }

    fn to_info(&self) -> TypeParamInfo {
        TypeParamInfo {
            name: self.name.clone(),
            bounds: self.bounds.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum CachedNamedType {
    Builtin(String),
    Declared(TypeId, #[serde(default)] Vec<CachedTypeSet>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum CachedStaticType {
    Any,
    Named(CachedNamedType),
    List(Box<CachedTypeSet>),
    ReadOnlyList(Box<CachedTypeSet>),
    Tuple(Vec<CachedTypeSet>),
    Map(Box<CachedTypeSet>, Box<CachedTypeSet>),
    Iterator(Box<CachedTypeSet>),
    Iterable(Box<CachedTypeSet>),
    Function(Box<CachedFunctionType>),
    Task(Box<CachedTypeSet>),
    GenericParam(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedTypeSet {
    variants: Vec<CachedStaticType>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedFunctionType {
    #[serde(default)]
    type_params: Vec<CachedTypeParamInfo>,
    params: Vec<CachedTypeSet>,
    #[serde(default)]
    min_arity: Option<usize>,
    #[serde(default)]
    variadic: Option<CachedTypeSet>,
    result: CachedTypeSet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedMemberType {
    ty: CachedTypeSet,
    function: Option<CachedFunctionType>,
    is_static: bool,
    readonly: bool,
    visibility: Visibility,
    owner: TypeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedObjectShape {
    fields: BTreeMap<String, CachedMemberType>,
    methods: BTreeMap<String, CachedMemberType>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedEnumVariantInfo {
    name: String,
    field_names: Vec<Option<String>>,
    field_types: Vec<CachedTypeSet>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedEnumInfo {
    type_id: TypeId,
    type_params: Vec<CachedTypeParamInfo>,
    variants: Vec<CachedEnumVariantInfo>,
    methods: BTreeMap<String, CachedMemberType>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedBinding {
    ty: CachedTypeSet,
    mutable: bool,
    function: Option<CachedFunctionType>,
    class_id: Option<TypeId>,
    #[serde(default)]
    enum_id: Option<TypeId>,
    module: Option<Box<CachedModuleSummary>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum CachedExportedSymbol {
    Value {
        binding: CachedBinding,
        declaration: CachedSpan,
    },
    Class {
        type_id: TypeId,
        #[serde(default)]
        type_params: Vec<CachedTypeParamInfo>,
        constructor: CachedFunctionType,
        shape: CachedObjectShape,
        superclass: Option<TypeId>,
        protocols: Vec<TypeId>,
        declaration: CachedSpan,
    },
    Enum {
        type_id: TypeId,
        info: CachedEnumInfo,
        declaration: CachedSpan,
    },
    Protocol {
        type_id: TypeId,
        #[serde(default)]
        type_params: Vec<CachedTypeParamInfo>,
        shape: CachedObjectShape,
        declaration: CachedSpan,
    },
    Module {
        summary: Box<CachedModuleSummary>,
        declaration: CachedSpan,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CachedModuleSummary {
    module_id: ModuleId,
    source_path: Option<PathBuf>,
    source_name: String,
    exports: BTreeMap<String, CachedExportedSymbol>,
}

impl CachedStaticType {
    fn from_static(ty: &StaticType) -> Option<Self> {
        Some(match ty {
            StaticType::Any => Self::Any,
            StaticType::Named(NamedType::Builtin(name)) => {
                Self::Named(CachedNamedType::Builtin(name.clone()))
            }
            StaticType::Named(NamedType::Declared(type_id, args)) => {
                let cached_args = args
                    .iter()
                    .map(CachedTypeSet::from_type_set)
                    .collect::<Option<Vec<_>>>()?;
                Self::Named(CachedNamedType::Declared(type_id.clone(), cached_args))
            }
            StaticType::List(inner) => Self::List(Box::new(CachedTypeSet::from_type_set(inner)?)),
            StaticType::ReadOnlyList(inner) => {
                Self::ReadOnlyList(Box::new(CachedTypeSet::from_type_set(inner)?))
            }
            StaticType::Tuple(items) => Self::Tuple(
                items
                    .iter()
                    .map(CachedTypeSet::from_type_set)
                    .collect::<Option<Vec<_>>>()?,
            ),
            StaticType::Map(key, value) => Self::Map(
                Box::new(CachedTypeSet::from_type_set(key)?),
                Box::new(CachedTypeSet::from_type_set(value)?),
            ),
            StaticType::Iterator(inner) => {
                Self::Iterator(Box::new(CachedTypeSet::from_type_set(inner)?))
            }
            StaticType::Iterable(inner) => {
                Self::Iterable(Box::new(CachedTypeSet::from_type_set(inner)?))
            }
            StaticType::Function(function) => {
                Self::Function(Box::new(CachedFunctionType::from_function(function)?))
            }
            StaticType::Task(inner) => Self::Task(Box::new(CachedTypeSet::from_type_set(inner)?)),
            StaticType::GenericParam(name) => Self::GenericParam(name.clone()),
            // Internal unification variables never belong in persisted module interfaces.
            StaticType::TypeVar(_) => return None,
        })
    }

    fn to_static(&self) -> StaticType {
        match self {
            Self::Any => StaticType::Any,
            Self::Named(CachedNamedType::Builtin(name)) => {
                StaticType::Named(NamedType::Builtin(name.clone()))
            }
            Self::Named(CachedNamedType::Declared(type_id, args)) => {
                StaticType::Named(NamedType::Declared(
                    type_id.clone(),
                    args.iter().map(CachedTypeSet::to_type_set).collect(),
                ))
            }
            Self::List(inner) => StaticType::List(Box::new(inner.to_type_set())),
            Self::ReadOnlyList(inner) => StaticType::ReadOnlyList(Box::new(inner.to_type_set())),
            Self::Tuple(items) => {
                StaticType::Tuple(items.iter().map(CachedTypeSet::to_type_set).collect())
            }
            Self::Map(key, value) => {
                StaticType::Map(Box::new(key.to_type_set()), Box::new(value.to_type_set()))
            }
            Self::Iterator(inner) => StaticType::Iterator(Box::new(inner.to_type_set())),
            Self::Iterable(inner) => StaticType::Iterable(Box::new(inner.to_type_set())),
            Self::Function(function) => StaticType::Function(Box::new(function.to_function())),
            Self::Task(inner) => StaticType::Task(Box::new(inner.to_type_set())),
            Self::GenericParam(name) => StaticType::GenericParam(name.clone()),
        }
    }
}

impl CachedTypeSet {
    fn from_type_set(set: &TypeSet) -> Option<Self> {
        Some(Self {
            variants: set
                .variants
                .iter()
                .map(CachedStaticType::from_static)
                .collect::<Option<Vec<_>>>()?,
        })
    }

    fn to_type_set(&self) -> TypeSet {
        TypeSet::union(
            self.variants
                .iter()
                .map(|ty| match ty {
                    CachedStaticType::Named(CachedNamedType::Builtin(name)) if name == "数" => {
                        TypeSet::named("数")
                    }
                    other => TypeSet::single(other.to_static()),
                })
                .collect(),
        )
    }
}

impl CachedFunctionType {
    fn from_function(function: &FunctionType) -> Option<Self> {
        let variadic = match &function.variadic {
            Some(ty) => Some(CachedTypeSet::from_type_set(ty)?),
            None => None,
        };
        Some(Self {
            type_params: function
                .type_params
                .iter()
                .map(CachedTypeParamInfo::from_info)
                .collect(),
            params: function
                .params
                .iter()
                .map(CachedTypeSet::from_type_set)
                .collect::<Option<Vec<_>>>()?,
            min_arity: Some(function.min_arity),
            variadic,
            result: CachedTypeSet::from_type_set(&function.result)?,
        })
    }

    fn to_function(&self) -> FunctionType {
        let params: Vec<TypeSet> = self.params.iter().map(CachedTypeSet::to_type_set).collect();
        let min_arity = self.min_arity.unwrap_or(params.len()).min(params.len());
        FunctionType {
            type_params: self
                .type_params
                .iter()
                .map(CachedTypeParamInfo::to_info)
                .collect(),
            params,
            min_arity,
            variadic: self.variadic.as_ref().map(CachedTypeSet::to_type_set),
            result: self.result.to_type_set(),
        }
    }
}

impl CachedMemberType {
    fn from_member(member: &MemberType) -> Option<Self> {
        let function = match &member.function {
            Some(function) => Some(CachedFunctionType::from_function(function)?),
            None => None,
        };
        Some(Self {
            ty: CachedTypeSet::from_type_set(&member.ty)?,
            function,
            is_static: member.is_static,
            readonly: member.readonly,
            visibility: member.visibility,
            owner: member.owner.clone(),
        })
    }

    fn to_member(&self) -> MemberType {
        MemberType {
            ty: self.ty.to_type_set(),
            function: self.function.as_ref().map(CachedFunctionType::to_function),
            is_static: self.is_static,
            readonly: self.readonly,
            visibility: self.visibility,
            owner: self.owner.clone(),
        }
    }
}

impl CachedObjectShape {
    fn from_shape(shape: &ObjectShape) -> Option<Self> {
        let mut fields = BTreeMap::new();
        for (name, member) in &shape.fields {
            fields.insert(name.clone(), CachedMemberType::from_member(member)?);
        }
        let mut methods = BTreeMap::new();
        for (name, member) in &shape.methods {
            methods.insert(name.clone(), CachedMemberType::from_member(member)?);
        }
        Some(Self { fields, methods })
    }

    fn to_shape(&self) -> ObjectShape {
        ObjectShape {
            fields: self
                .fields
                .iter()
                .map(|(name, member)| (name.clone(), member.to_member()))
                .collect(),
            methods: self
                .methods
                .iter()
                .map(|(name, member)| (name.clone(), member.to_member()))
                .collect(),
        }
    }
}

impl CachedEnumInfo {
    fn from_enum(info: &EnumInfo) -> Option<Self> {
        let mut variants = Vec::with_capacity(info.variants.len());
        for variant in &info.variants {
            variants.push(CachedEnumVariantInfo {
                name: variant.name.clone(),
                field_names: variant.field_names.clone(),
                field_types: variant
                    .field_types
                    .iter()
                    .map(CachedTypeSet::from_type_set)
                    .collect::<Option<Vec<_>>>()?,
            });
        }
        let mut methods = BTreeMap::new();
        for (name, member) in &info.methods {
            methods.insert(name.clone(), CachedMemberType::from_member(member)?);
        }
        Some(Self {
            type_id: info.type_id.clone(),
            type_params: info
                .type_params
                .iter()
                .map(CachedTypeParamInfo::from_info)
                .collect(),
            variants,
            methods,
        })
    }

    fn to_enum(&self) -> EnumInfo {
        EnumInfo {
            type_id: self.type_id.clone(),
            type_params: self
                .type_params
                .iter()
                .map(CachedTypeParamInfo::to_info)
                .collect(),
            variants: self
                .variants
                .iter()
                .map(|variant| EnumVariantInfo {
                    name: variant.name.clone(),
                    field_names: variant.field_names.clone(),
                    field_types: variant
                        .field_types
                        .iter()
                        .map(CachedTypeSet::to_type_set)
                        .collect(),
                })
                .collect(),
            methods: self
                .methods
                .iter()
                .map(|(name, member)| (name.clone(), member.to_member()))
                .collect(),
        }
    }
}

impl CachedBinding {
    fn from_binding(binding: &Binding) -> Option<Self> {
        let function = match &binding.function {
            Some(function) => Some(CachedFunctionType::from_function(function)?),
            None => None,
        };
        let module = match &binding.module {
            Some(summary) => Some(Box::new(CachedModuleSummary::from_summary(summary)?)),
            None => None,
        };
        Some(Self {
            ty: CachedTypeSet::from_type_set(&binding.ty)?,
            mutable: binding.mutable,
            function,
            class_id: binding.class_id.clone(),
            enum_id: binding.enum_id.clone(),
            module,
        })
    }

    fn to_binding(&self) -> Binding {
        Binding {
            ty: self.ty.to_type_set(),
            declared_ty: None,
            mutable: self.mutable,
            function: self.function.as_ref().map(CachedFunctionType::to_function),
            class_id: self.class_id.clone(),
            enum_id: self.enum_id.clone(),
            module: self.module.as_ref().map(|summary| summary.to_summary(None)),
        }
    }
}

impl CachedModuleSummary {
    pub(super) fn from_summary(summary: &ModuleSummary) -> Option<Self> {
        let source_name = summary
            .source_path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| summary.module_id.to_string());
        let mut exports = BTreeMap::new();
        for (name, symbol) in &summary.exports {
            let cached = match symbol {
                ExportedSymbol::Value {
                    binding,
                    declaration,
                } => CachedExportedSymbol::Value {
                    binding: CachedBinding::from_binding(binding)?,
                    declaration: CachedSpan::from_span(declaration),
                },
                ExportedSymbol::Class {
                    type_id,
                    type_params,
                    constructor,
                    shape,
                    superclass,
                    protocols,
                    declaration,
                } => CachedExportedSymbol::Class {
                    type_id: type_id.clone(),
                    type_params: type_params
                        .iter()
                        .map(CachedTypeParamInfo::from_info)
                        .collect(),
                    constructor: CachedFunctionType::from_function(constructor)?,
                    shape: CachedObjectShape::from_shape(shape)?,
                    superclass: superclass.clone(),
                    protocols: protocols.clone(),
                    declaration: CachedSpan::from_span(declaration),
                },
                ExportedSymbol::Enum {
                    type_id,
                    info,
                    declaration,
                } => CachedExportedSymbol::Enum {
                    type_id: type_id.clone(),
                    info: CachedEnumInfo::from_enum(info)?,
                    declaration: CachedSpan::from_span(declaration),
                },
                ExportedSymbol::Protocol {
                    type_id,
                    type_params,
                    shape,
                    declaration,
                } => CachedExportedSymbol::Protocol {
                    type_id: type_id.clone(),
                    type_params: type_params
                        .iter()
                        .map(CachedTypeParamInfo::from_info)
                        .collect(),
                    shape: CachedObjectShape::from_shape(shape)?,
                    declaration: CachedSpan::from_span(declaration),
                },
                ExportedSymbol::Module {
                    summary,
                    declaration,
                } => CachedExportedSymbol::Module {
                    summary: Box::new(Self::from_summary(summary)?),
                    declaration: CachedSpan::from_span(declaration),
                },
            };
            exports.insert(name.clone(), cached);
        }
        Some(Self {
            module_id: summary.module_id.clone(),
            source_path: summary.source_path.clone(),
            source_name,
            exports,
        })
    }

    pub(super) fn to_summary(&self, source_file: Option<Rc<SourceFile>>) -> ModuleSummary {
        let source =
            source_file.unwrap_or_else(|| SourceFile::new(self.source_name.clone(), String::new()));
        let mut exports = BTreeMap::new();
        for (name, symbol) in &self.exports {
            let restored = match symbol {
                CachedExportedSymbol::Value {
                    binding,
                    declaration,
                } => ExportedSymbol::Value {
                    binding: binding.to_binding(),
                    declaration: declaration.to_span(&source),
                },
                CachedExportedSymbol::Class {
                    type_id,
                    type_params,
                    constructor,
                    shape,
                    superclass,
                    protocols,
                    declaration,
                } => ExportedSymbol::Class {
                    type_id: type_id.clone(),
                    type_params: type_params
                        .iter()
                        .map(CachedTypeParamInfo::to_info)
                        .collect(),
                    constructor: constructor.to_function(),
                    shape: shape.to_shape(),
                    superclass: superclass.clone(),
                    protocols: protocols.clone(),
                    declaration: declaration.to_span(&source),
                },
                CachedExportedSymbol::Enum {
                    type_id,
                    info,
                    declaration,
                } => ExportedSymbol::Enum {
                    type_id: type_id.clone(),
                    info: info.to_enum(),
                    declaration: declaration.to_span(&source),
                },
                CachedExportedSymbol::Protocol {
                    type_id,
                    type_params,
                    shape,
                    declaration,
                } => ExportedSymbol::Protocol {
                    type_id: type_id.clone(),
                    type_params: type_params
                        .iter()
                        .map(CachedTypeParamInfo::to_info)
                        .collect(),
                    shape: shape.to_shape(),
                    declaration: declaration.to_span(&source),
                },
                CachedExportedSymbol::Module {
                    summary,
                    declaration,
                } => ExportedSymbol::Module {
                    summary: Box::new(summary.to_summary(None)),
                    declaration: declaration.to_span(&source),
                },
            };
            exports.insert(name.clone(), restored);
        }
        ModuleSummary {
            module_id: self.module_id.clone(),
            source_path: self.source_path.clone(),
            exports,
        }
    }

    pub(super) fn digest(&self) -> Option<String> {
        let bytes = serde_json::to_vec(self).ok()?;
        Some(sha256_bytes(&bytes))
    }
}

pub(super) fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn sha256_str(text: &str) -> String {
    sha256_bytes(text.as_bytes())
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn default_cache_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("YANXU_CACHE") {
        if root.is_empty() {
            return None;
        }
        return Some(PathBuf::from(root).join(SUMMARY_CACHE_DIR_NAME));
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
    {
        return Some(
            PathBuf::from(home)
                .join(".yanxu")
                .join("缓存")
                .join(SUMMARY_CACHE_DIR_NAME),
        );
    }
    std::env::var_os("LOCALAPPDATA")
        .filter(|dir| !dir.is_empty())
        .map(|dir| {
            PathBuf::from(dir)
                .join("yanxu")
                .join("缓存")
                .join(SUMMARY_CACHE_DIR_NAME)
        })
}

#[cfg(target_family = "wasm")]
pub(super) fn default_cache_root() -> Option<PathBuf> {
    None
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn cache_entry_path(cache_root: &Path, canonical: &Path) -> PathBuf {
    let key = sha256_str(&canonical.to_string_lossy());
    cache_root.join(&key[..2]).join(format!("{key}.json"))
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn load_entry(
    cache_root: &Path,
    canonical: &Path,
    expected_source_sha256: &str,
) -> Option<CachedModuleEntry> {
    let path = cache_entry_path(cache_root, canonical);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_CACHE_ENTRY_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let entry: CachedModuleEntry = serde_json::from_slice(&bytes).ok()?;
    if entry.schema_version != SUMMARY_CACHE_SCHEMA_VERSION
        || entry.compiler_version != env!("CARGO_PKG_VERSION")
        || entry.canonical_path != canonical
        || entry.source_sha256 != expected_source_sha256
    {
        return None;
    }
    let recomputed_summary_sha256 = entry.summary.digest()?;
    if recomputed_summary_sha256 != entry.summary_sha256 {
        return None;
    }
    Some(entry)
}

#[cfg(target_family = "wasm")]
pub(super) fn load_entry(
    _cache_root: &Path,
    _canonical: &Path,
    _expected_source_sha256: &str,
) -> Option<CachedModuleEntry> {
    None
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn save_entry(
    cache_root: &Path,
    canonical: &Path,
    source_sha256: String,
    summary_sha256: String,
    dependencies: Vec<CachedDependency>,
    summary: CachedModuleSummary,
) {
    let path = cache_entry_path(cache_root, canonical);
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    // Never write through a pre-existing symlink at the target cache path.
    if let Ok(existing) = std::fs::symlink_metadata(&path)
        && !existing.file_type().is_file()
    {
        return;
    }
    let entry = CachedModuleEntry {
        schema_version: SUMMARY_CACHE_SCHEMA_VERSION,
        compiler_version: env!("CARGO_PKG_VERSION").to_owned(),
        canonical_path: canonical.to_path_buf(),
        source_sha256,
        summary_sha256,
        dependencies,
        summary,
    };
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        return;
    };
    let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "summary".into());
    let temp_path = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    if std::fs::write(&temp_path, &bytes).is_err() {
        let _ = std::fs::remove_file(&temp_path);
        return;
    }
    if std::fs::rename(&temp_path, &path).is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
}

#[cfg(target_family = "wasm")]
pub(super) fn save_entry(
    _cache_root: &Path,
    _canonical: &Path,
    _source_sha256: String,
    _summary_sha256: String,
    _dependencies: Vec<CachedDependency>,
    _summary: CachedModuleSummary,
) {
}
