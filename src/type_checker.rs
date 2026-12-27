//! 0.4 静态类型检查器。
//!
//! 运行时仍保留类型防线，本模块在执行前发现显式注解、
//! 运算符和法调用中能够确定的冲突。无法确定的动态成员会降级为 `任意`。

mod summary_cache;

use crate::ast::{
    Expr, ExprKind, InterpolationPart, LambdaBody, Literal, MatchArm, MatchArmBody, Parameter,
    Pattern, PatternKind, Stmt, StmtKind, TypeKind, TypeParam, TypePath, TypeRef, Visibility,
};
use crate::source::{SourceFile, Span};
use crate::token::TokenKind;
use crate::type_model::{ModuleId, TypeDeclarationKind, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use summary_cache::{CachedDependency, CachedModuleSummary};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.span.render("类型有误", &self.message))
    }
}

impl TypeError {
    #[doc(hidden)]
    pub fn code(&self) -> &'static str {
        match self.message.split_once(']').map(|(code, _)| code) {
            Some("[PACKAGE_MODULE_RESERVED_PATH") => {
                crate::package::PACKAGE_MODULE_RESERVED_PATH_CODE
            }
            Some("[PACKAGE_PATH_NON_PORTABLE") => crate::package::PACKAGE_PATH_NON_PORTABLE_CODE,
            Some("[PACKAGE_PATH_INVALID") => crate::package::PACKAGE_PATH_INVALID_CODE,
            Some("[PACKAGE_ROOT_INVALID") => crate::package::PACKAGE_ROOT_INVALID_CODE,
            Some("[PACKAGE_MODULE_OUTSIDE_ROOT") => {
                crate::package::PACKAGE_MODULE_OUTSIDE_ROOT_CODE
            }
            Some("[PACKAGE_MODULE_SOURCE_LIMIT") => {
                crate::package::PACKAGE_MODULE_SOURCE_LIMIT_CODE
            }
            Some("[PACKAGE_PATH_RESERVED") => crate::package::PACKAGE_PATH_RESERVED_CODE,
            Some("[PACKAGE_PATH_COLLISION") => crate::package::PACKAGE_PATH_COLLISION_CODE,
            _ => "TYPE000",
        }
    }

    #[doc(hidden)]
    pub fn diagnostic_message(&self) -> &str {
        self.message
            .strip_prefix('[')
            .and_then(|message| message.split_once("] ").map(|(_, message)| message))
            .unwrap_or(&self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum StaticType {
    Any,
    Named(NamedType),
    List(Box<TypeSet>),
    ReadOnlyList(Box<TypeSet>),
    Tuple(Vec<TypeSet>),
    Map(Box<TypeSet>, Box<TypeSet>),
    Iterator(Box<TypeSet>),
    Iterable(Box<TypeSet>),
    Function(Box<FunctionType>),
    Task(Box<TypeSet>),
    TypeVar(String),
    GenericParam(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum NamedType {
    Builtin(String),
    Declared(TypeId, Vec<TypeSet>),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TypeSet {
    variants: Vec<StaticType>,
}

impl TypeSet {
    fn named(name: impl Into<String>) -> Self {
        let name = name.into();
        if name == "任意" {
            return Self::any();
        }
        if name == "数" {
            return Self::union(vec![Self::named("整"), Self::named("浮")]);
        }
        Self {
            variants: vec![StaticType::Named(NamedType::Builtin(name))],
        }
    }

    fn declared(type_id: TypeId) -> Self {
        Self::declared_generic(type_id, Vec::new())
    }

    fn declared_generic(type_id: TypeId, args: Vec<Self>) -> Self {
        Self {
            variants: vec![StaticType::Named(NamedType::Declared(type_id, args))],
        }
    }

    fn any() -> Self {
        Self {
            variants: vec![StaticType::Any],
        }
    }

    fn is_any(&self) -> bool {
        self.variants.iter().any(|ty| matches!(ty, StaticType::Any))
    }

    fn type_var(name: impl Into<String>) -> Self {
        Self::single(StaticType::TypeVar(name.into()))
    }

    fn generic_param(name: impl Into<String>) -> Self {
        Self::single(StaticType::GenericParam(name.into()))
    }

    fn single(ty: StaticType) -> Self {
        Self { variants: vec![ty] }
    }

    fn union(types: Vec<Self>) -> Self {
        let mut variants = types
            .into_iter()
            .flat_map(|ty| ty.variants)
            .collect::<Vec<_>>();
        if variants.iter().any(|ty| matches!(ty, StaticType::Any)) {
            return Self::any();
        }
        variants.sort();
        variants.dedup();
        if variants.is_empty() {
            Self::any()
        } else {
            Self { variants }
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.variants.iter().any(|ty| match ty {
            StaticType::Any | StaticType::TypeVar(_) => true,
            StaticType::GenericParam(_) => false,
            StaticType::Named(NamedType::Builtin(actual)) => {
                actual == name || (name == "数" && matches!(actual.as_str(), "整" | "浮"))
            }
            StaticType::Named(NamedType::Declared(_, _)) => false,
            StaticType::List(_) => name == "列",
            StaticType::ReadOnlyList(_) => name == "只读列" || name == "列",
            StaticType::Tuple(_) => name == "元",
            StaticType::Map(_, _) => name == "典",
            StaticType::Iterator(_) => name == "遍器",
            StaticType::Iterable(_) => {
                matches!(name, "列" | "只读列" | "元" | "典" | "文" | "遍器" | "可遍")
            }
            StaticType::Function(_) => name == "法",
            StaticType::Task(_) => name == "任务",
        })
    }

    fn function(&self) -> Option<FunctionType> {
        self.variants.iter().find_map(|ty| match ty {
            StaticType::Function(function) => Some(function.as_ref().clone()),
            _ => None,
        })
    }

    fn iterable_element(&self) -> Option<Self> {
        let mut elements = Vec::new();
        for ty in &self.variants {
            if let Some(element) = iterable_element_one(ty) {
                elements.push(element);
            }
        }
        (!elements.is_empty()).then(|| Self::union(elements))
    }

    fn without(&self, excluded: &Self) -> Self {
        let variants = self
            .variants
            .iter()
            .filter(|ty| !excluded.variants.contains(ty))
            .cloned()
            .collect::<Vec<_>>();
        if variants.is_empty() {
            Self::any()
        } else {
            Self { variants }
        }
    }
}

fn numeric_result_type(left: &TypeSet, right: &TypeSet) -> TypeSet {
    if left.is_any() || right.is_any() {
        return TypeSet::named("数");
    }
    let left_int = left.contains("整");
    let left_float = left.contains("浮");
    let right_int = right.contains("整");
    let right_float = right.contains("浮");
    match (left_int, left_float, right_int, right_float) {
        (true, false, true, false) => TypeSet::named("整"),
        (false, true, _, _) | (_, _, false, true) => TypeSet::named("浮"),
        _ => TypeSet::named("数"),
    }
}

fn iterable_element_one(ty: &StaticType) -> Option<TypeSet> {
    match ty {
        StaticType::Any | StaticType::TypeVar(_) => Some(TypeSet::any()),
        StaticType::GenericParam(_) => None,
        StaticType::List(element)
        | StaticType::ReadOnlyList(element)
        | StaticType::Iterator(element)
        | StaticType::Iterable(element) => Some(element.as_ref().clone()),
        StaticType::Tuple(items) => Some(TypeSet::union(items.clone())),
        StaticType::Map(key, _) => Some(key.as_ref().clone()),
        StaticType::Named(NamedType::Builtin(name)) if name == "文" => Some(TypeSet::named("文")),
        StaticType::Named(NamedType::Builtin(name))
            if matches!(
                name.as_str(),
                "列" | "只读列" | "元" | "典" | "遍器" | "可遍"
            ) =>
        {
            Some(TypeSet::any())
        }
        StaticType::Named(NamedType::Builtin(name))
            if !matches!(
                name.as_str(),
                "整" | "浮" | "数" | "理" | "空" | "法" | "类" | "枚" | "模块" | "误" | "任务"
            ) =>
        {
            Some(TypeSet::any())
        }
        StaticType::Named(NamedType::Declared(_, _)) => Some(TypeSet::any()),
        _ => None,
    }
}

impl fmt::Display for TypeSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_int = self
            .variants
            .iter()
            .any(|ty| matches!(ty, StaticType::Named(NamedType::Builtin(name)) if name == "整"));
        let has_float = self
            .variants
            .iter()
            .any(|ty| matches!(ty, StaticType::Named(NamedType::Builtin(name)) if name == "浮"));
        let collapse_number = has_int && has_float;
        let mut emitted_number = false;
        let mut names = Vec::with_capacity(self.variants.len());
        for ty in &self.variants {
            if collapse_number
                && matches!(
                    ty,
                    StaticType::Named(NamedType::Builtin(name)) if name == "整" || name == "浮"
                )
            {
                if !emitted_number {
                    names.push("数".to_string());
                    emitted_number = true;
                }
                continue;
            }
            names.push(static_type_name(ty));
        }
        write!(f, "{}", names.join("|"))
    }
}

fn static_type_name(ty: &StaticType) -> String {
    match ty {
        StaticType::Any => "任意".into(),
        StaticType::Named(NamedType::Builtin(name)) => name.clone(),
        StaticType::Named(NamedType::Declared(type_id, args)) => {
            if args.is_empty() {
                type_id.qualified_name()
            } else {
                format!(
                    "{}<{}>",
                    type_id.qualified_name(),
                    args.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("，")
                )
            }
        }
        StaticType::List(element) => format!("列<{element}>"),
        StaticType::ReadOnlyList(element) => format!("只读列<{element}>"),
        StaticType::Tuple(items) => format!(
            "元<{}>",
            items
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("，")
        ),
        StaticType::Map(key, value) => format!("典<{key}，{value}>"),
        StaticType::Iterator(element) => format!("遍器<{element}>"),
        StaticType::Iterable(element) => format!("可遍<{element}>"),
        StaticType::Function(function) => {
            let mut rendered = function
                .params
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            if let Some(variadic) = &function.variadic {
                rendered.push(format!("...{variadic}"));
            }
            format!("法（{}）：{}", rendered.join("，"), function.result)
        }
        StaticType::Task(result) => format!("任务<{result}>"),
        StaticType::TypeVar(name) | StaticType::GenericParam(name) => name.clone(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TypeParamInfo {
    name: String,
    bounds: Vec<TypeId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FunctionType {
    type_params: Vec<TypeParamInfo>,
    params: Vec<TypeSet>,
    min_arity: usize,
    variadic: Option<TypeSet>,
    result: TypeSet,
}

impl FunctionType {
    fn fixed(params: Vec<TypeSet>, result: TypeSet) -> Self {
        let min_arity = params.len();
        Self {
            type_params: Vec::new(),
            params,
            min_arity,
            variadic: None,
            result,
        }
    }

    fn accepts_arity(&self, count: usize) -> bool {
        if count < self.min_arity {
            return false;
        }
        self.variadic.is_some() || count <= self.params.len()
    }

    fn param_type_at(&self, index: usize) -> Option<&TypeSet> {
        self.params.get(index).or(self.variadic.as_ref())
    }

    fn arity_description(&self) -> String {
        if self.variadic.is_some() {
            format!("至少 {}", self.min_arity)
        } else if self.min_arity == self.params.len() {
            format!("{}", self.params.len())
        } else {
            format!("{} 至 {}", self.min_arity, self.params.len())
        }
    }

    fn to_type_set(&self) -> TypeSet {
        TypeSet::single(StaticType::Function(Box::new(self.clone())))
    }
}

#[derive(Clone)]
struct EnumVariantInfo {
    name: String,
    field_names: Vec<Option<String>>,
    field_types: Vec<TypeSet>,
}

#[derive(Clone)]
struct EnumInfo {
    type_id: TypeId,
    type_params: Vec<TypeParamInfo>,
    variants: Vec<EnumVariantInfo>,
    methods: BTreeMap<String, MemberType>,
}

#[derive(Clone)]
struct Binding {
    ty: TypeSet,
    declared_ty: Option<TypeSet>,
    mutable: bool,
    function: Option<FunctionType>,
    class_id: Option<TypeId>,
    enum_id: Option<TypeId>,
    module: Option<ModuleSummary>,
}

#[derive(Clone)]
struct MemberType {
    ty: TypeSet,
    function: Option<FunctionType>,
    is_static: bool,
    readonly: bool,
    visibility: Visibility,
    owner: TypeId,
}

#[derive(Clone, Default)]
struct ObjectShape {
    fields: BTreeMap<String, MemberType>,
    methods: BTreeMap<String, MemberType>,
}

#[allow(dead_code)]
#[derive(Clone)]
enum ExportedSymbol {
    Value {
        binding: Binding,
        declaration: Span,
    },
    Class {
        type_id: TypeId,
        type_params: Vec<TypeParamInfo>,
        constructor: FunctionType,
        shape: ObjectShape,
        superclass: Option<TypeId>,
        protocols: Vec<TypeId>,
        declaration: Span,
    },
    Enum {
        type_id: TypeId,
        info: EnumInfo,
        declaration: Span,
    },
    Protocol {
        type_id: TypeId,
        type_params: Vec<TypeParamInfo>,
        shape: ObjectShape,
        declaration: Span,
    },
    Module {
        summary: Box<ModuleSummary>,
        declaration: Span,
    },
}

#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct ModuleSummary {
    pub(crate) module_id: ModuleId,
    source_path: Option<PathBuf>,
    exports: BTreeMap<String, ExportedSymbol>,
}

#[derive(Clone)]
struct LocalType {
    type_id: TypeId,
    public: bool,
}

struct ModuleContext {
    module_id: ModuleId,
    local_types: BTreeMap<String, LocalType>,
    imports: BTreeMap<String, ModuleSummary>,
    imported_symbols: BTreeMap<String, ExportedSymbol>,
}

type Scope = HashMap<String, Binding>;

pub fn check(statements: &[Stmt]) -> Result<(), Vec<TypeError>> {
    let mut checker = Checker::new();
    checker.check_root_module(statements);
    checker.finish()
}

pub fn check_in_directory(
    statements: &[Stmt],
    directory: impl AsRef<Path>,
) -> Result<(), Vec<TypeError>> {
    let mut checker = Checker::new();
    let directory = directory.as_ref();
    checker.configure_directory(statements, directory);
    let _resolution_cache_scope = checker
        .package_root
        .as_deref()
        .map(crate::package::resolution_cache_scope);
    checker.check_root_module(statements);
    checker.finish()
}

pub fn check_in_directory_with_permissions(
    statements: &[Stmt],
    directory: impl AsRef<Path>,
    permissions: crate::permissions::PermissionSet,
) -> Result<(), Vec<TypeError>> {
    let mut checker = Checker::new();
    let directory = directory.as_ref();
    checker.configure_directory(statements, directory);
    let _resolution_cache_scope = checker
        .package_root
        .as_deref()
        .map(crate::package::resolution_cache_scope);
    checker.permissions = Some(permissions);
    checker.check_root_module(statements);
    checker.finish()
}

struct Checker {
    errors: Vec<TypeError>,
    protocols: HashMap<TypeId, ObjectShape>,
    protocol_type_params: HashMap<TypeId, Vec<TypeParamInfo>>,
    classes: HashMap<TypeId, ObjectShape>,
    class_type_params: HashMap<TypeId, Vec<TypeParamInfo>>,
    enums: HashMap<TypeId, EnumInfo>,
    class_parents: HashMap<TypeId, TypeId>,
    class_protocols: HashMap<TypeId, BTreeSet<TypeId>>,
    active_type_params: Vec<BTreeMap<String, Vec<TypeId>>>,
    current_class: Option<TypeId>,
    current_method_static: bool,
    current_dir: Option<PathBuf>,
    package_root: Option<PathBuf>,
    package_module_roots: crate::package::TrustedPackageRoots,
    module_cache: HashMap<PathBuf, ModuleSummary>,
    module_digests: HashMap<PathBuf, String>,
    dep_stack: Vec<Vec<CachedDependency>>,
    loading_modules: Vec<PathBuf>,
    module_contexts: Vec<ModuleContext>,
    permissions: Option<crate::permissions::PermissionSet>,
    cache_root: Option<PathBuf>,
    collected_returns: Option<Vec<TypeSet>>,
    #[cfg(test)]
    disk_cache_hits: usize,
    #[cfg(test)]
    disk_cache_misses: usize,
}

impl Checker {
    fn new() -> Self {
        Self {
            errors: Vec::new(),
            protocols: HashMap::new(),
            protocol_type_params: HashMap::new(),
            classes: HashMap::new(),
            class_type_params: HashMap::new(),
            enums: HashMap::new(),
            class_parents: HashMap::new(),
            class_protocols: HashMap::new(),
            active_type_params: Vec::new(),
            current_class: None,
            current_method_static: false,
            current_dir: None,
            package_root: None,
            package_module_roots: crate::package::TrustedPackageRoots::default(),
            module_cache: HashMap::new(),
            module_digests: HashMap::new(),
            dep_stack: Vec::new(),
            loading_modules: Vec::new(),
            module_contexts: Vec::new(),
            permissions: None,
            cache_root: summary_cache::default_cache_root(),
            collected_returns: None,
            #[cfg(test)]
            disk_cache_hits: 0,
            #[cfg(test)]
            disk_cache_misses: 0,
        }
    }

    fn configure_directory(&mut self, statements: &[Stmt], directory: &Path) {
        self.current_dir =
            Some(fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf()));
        let span = statements
            .first()
            .map_or_else(Span::synthetic, |statement| statement.span.clone());
        let manifest = match crate::package::discover(directory) {
            Ok(manifest) => manifest,
            Err(error) => {
                self.coded_error(
                    error.code(),
                    format!("{}：{}", error.path.display(), error.diagnostic_message()),
                    span,
                );
                return;
            }
        };
        let Some(manifest) = manifest else {
            return;
        };
        let root = match fs::canonicalize(&manifest.root) {
            Ok(root) => root,
            Err(error) => {
                self.error(
                    format!("不能定位包根目录“{}”：{error}", manifest.root.display()),
                    span,
                );
                return;
            }
        };
        if let Err(error) = self.package_module_roots.insert(&root) {
            self.package_path_error(error, span);
            return;
        }
        if let Some(source) = statements
            .first()
            .and_then(|statement| existing_source_path(&statement.span.source.name))
            && let Err(error) = self.package_module_roots.authorize_module(&source, &source)
        {
            self.package_path_error(error, span);
            return;
        }
        self.package_root = Some(root);
    }

    fn finish(self) -> Result<(), Vec<TypeError>> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(self.errors)
        }
    }

    fn check_root_module(&mut self, statements: &[Stmt]) {
        let source_name = statements
            .first()
            .map(|statement| statement.span.source.name.as_str())
            .unwrap_or("<空模块>");
        let source_path = existing_source_path(source_name);
        let module_id = source_path
            .as_deref()
            .map_or_else(|| ModuleId::for_source(source_name), ModuleId::for_path);
        if let Some(path) = &source_path {
            self.loading_modules.push(path.clone());
        }
        self.check_module(statements, module_id, source_path);
        if !self.loading_modules.is_empty() {
            self.loading_modules.pop();
        }
    }

    fn check_module(
        &mut self,
        statements: &[Stmt],
        module_id: ModuleId,
        source_path: Option<PathBuf>,
    ) -> ModuleSummary {
        let mut imports = BTreeMap::new();
        let mut imported_symbols = BTreeMap::new();
        let mut local_types: BTreeMap<String, LocalType> = BTreeMap::new();
        for statement in statements {
            if let Some((path, members)) = statement.import_members() {
                if let Some(summary) = self.load_module_summary(path, &statement.span) {
                    for member in members {
                        let Some(symbol) = summary.exports.get(&member.name).cloned() else {
                            self.error(
                                format!("模块“{}”未公开成员“{}”", summary.module_id, member.name),
                                member.span.clone(),
                            );
                            continue;
                        };
                        match &symbol {
                            ExportedSymbol::Class { type_id, .. }
                            | ExportedSymbol::Enum { type_id, .. }
                            | ExportedSymbol::Protocol { type_id, .. } => {
                                local_types.insert(
                                    member.alias.clone(),
                                    LocalType {
                                        type_id: type_id.clone(),
                                        public: statement.public,
                                    },
                                );
                            }
                            ExportedSymbol::Module {
                                summary: nested, ..
                            } => {
                                imports.insert(member.alias.clone(), (**nested).clone());
                            }
                            ExportedSymbol::Value { .. } => {}
                        }
                        imported_symbols.insert(member.alias.clone(), symbol);
                    }
                }
            } else if let Some((path, alias)) = statement.namespace_import()
                && let Some(summary) = self.load_module_summary(path, &statement.span)
            {
                imports.insert(alias.to_owned(), summary);
            }
        }
        for statement in statements {
            match &statement.kind {
                StmtKind::Class { name, .. } => {
                    local_types.insert(
                        name.clone(),
                        LocalType {
                            type_id: TypeId::new(
                                module_id.clone(),
                                name,
                                TypeDeclarationKind::Class,
                            ),
                            public: statement.public,
                        },
                    );
                }
                StmtKind::Enum { name, .. } => {
                    local_types.insert(
                        name.clone(),
                        LocalType {
                            type_id: TypeId::new(
                                module_id.clone(),
                                name,
                                TypeDeclarationKind::Enum,
                            ),
                            public: statement.public,
                        },
                    );
                }
                StmtKind::Protocol { name, .. } => {
                    local_types.insert(
                        name.clone(),
                        LocalType {
                            type_id: TypeId::new(
                                module_id.clone(),
                                name,
                                TypeDeclarationKind::Protocol,
                            ),
                            public: statement.public,
                        },
                    );
                }
                _ => {}
            }
        }
        self.module_contexts.push(ModuleContext {
            module_id: module_id.clone(),
            local_types,
            imports,
            imported_symbols,
        });
        self.register_object_declarations(statements);
        let module_scope = self.check_scope(statements, Scope::new(), None);
        let summary = self.module_summary(statements, &module_scope, module_id, source_path);
        self.module_contexts.pop();
        summary
    }

    fn resolve_type_params(&mut self, type_params: &[TypeParam]) -> Vec<TypeParamInfo> {
        type_params
            .iter()
            .map(|param| {
                let bounds = param
                    .bounds
                    .iter()
                    .filter_map(|bound| {
                        self.resolve_declared_type(bound, Some(TypeDeclarationKind::Protocol))
                    })
                    .collect();
                TypeParamInfo {
                    name: param.name.clone(),
                    bounds,
                }
            })
            .collect()
    }

    fn push_type_param_infos(&mut self, infos: &[TypeParamInfo]) {
        let mut frame = BTreeMap::new();
        for info in infos {
            frame.insert(info.name.clone(), info.bounds.clone());
        }
        self.active_type_params.push(frame);
    }

    fn pop_type_param_infos(&mut self) {
        self.active_type_params.pop();
    }

    fn active_type_param_bounds(&self, name: &str) -> Option<&[TypeId]> {
        for frame in self.active_type_params.iter().rev() {
            if let Some(bounds) = frame.get(name) {
                return Some(bounds.as_slice());
            }
        }
        None
    }

    fn register_object_declarations(&mut self, statements: &[Stmt]) {
        // First pass: register type parameter arities so mutually-referencing generic types validate cleanly.
        for statement in statements {
            match &statement.kind {
                StmtKind::Protocol {
                    name, type_params, ..
                } => {
                    if let Some(type_id) = self.local_type_id(name) {
                        let infos = self.resolve_type_params(type_params);
                        self.protocol_type_params.insert(type_id, infos);
                    }
                }
                StmtKind::Class {
                    name, type_params, ..
                } => {
                    if let Some(type_id) = self.local_type_id(name) {
                        let infos = self.resolve_type_params(type_params);
                        self.class_type_params.insert(type_id, infos);
                    }
                }
                StmtKind::Enum {
                    name, type_params, ..
                } => {
                    if let Some(type_id) = self.local_type_id(name) {
                        let infos = self.resolve_type_params(type_params);
                        self.enums.insert(
                            type_id.clone(),
                            EnumInfo {
                                type_id,
                                type_params: infos,
                                variants: Vec::new(),
                                methods: BTreeMap::new(),
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        for statement in statements {
            if let StmtKind::Protocol {
                name,
                fields,
                methods,
                ..
            } = &statement.kind
                && let Some(type_id) = self.local_type_id(name)
            {
                let tp = self
                    .protocol_type_params
                    .get(&type_id)
                    .cloned()
                    .unwrap_or_default();
                self.push_type_param_infos(&tp);
                let shape = self.object_shape(&type_id, fields, methods);
                self.pop_type_param_infos();
                self.protocols.insert(type_id, shape);
            }
        }
        for statement in statements {
            if let StmtKind::Enum {
                name,
                variants,
                methods,
                ..
            } = &statement.kind
                && let Some(type_id) = self.local_type_id(name)
            {
                let tp = self
                    .enums
                    .get(&type_id)
                    .map(|info| info.type_params.clone())
                    .unwrap_or_default();
                self.push_type_param_infos(&tp);
                let variant_infos = variants
                    .iter()
                    .map(|variant| EnumVariantInfo {
                        name: variant.name.clone(),
                        field_names: variant.fields.iter().map(|f| f.name.clone()).collect(),
                        field_types: variant
                            .fields
                            .iter()
                            .map(|f| self.type_set_from_ref(&f.type_ref))
                            .collect(),
                    })
                    .collect();
                let shape = self.object_shape(&type_id, &[], methods);
                self.pop_type_param_infos();
                self.enums.insert(
                    type_id.clone(),
                    EnumInfo {
                        type_id,
                        type_params: tp,
                        variants: variant_infos,
                        methods: shape.methods,
                    },
                );
            }
        }
        for statement in statements {
            if let StmtKind::Class {
                name,
                superclass,
                protocols,
                fields,
                methods,
                ..
            } = &statement.kind
                && let Some(type_id) = self.local_type_id(name)
            {
                let tp = self
                    .class_type_params
                    .get(&type_id)
                    .cloned()
                    .unwrap_or_default();
                self.push_type_param_infos(&tp);
                let shape = self.object_shape(&type_id, fields, methods);
                self.pop_type_param_infos();
                self.classes.insert(type_id.clone(), shape);
                let protocol_ids = protocols
                    .iter()
                    .filter_map(|path| {
                        self.resolve_declared_type(path, Some(TypeDeclarationKind::Protocol))
                    })
                    .collect();
                self.class_protocols.insert(type_id.clone(), protocol_ids);
                if let Some(superclass) = superclass
                    && let Some(parent) =
                        self.resolve_declared_type(superclass, Some(TypeDeclarationKind::Class))
                {
                    self.class_parents.insert(type_id, parent);
                }
            }
        }
        for statement in statements {
            if let StmtKind::Class {
                name,
                fields,
                methods,
                ..
            } = &statement.kind
                && fields.is_empty()
                && let Some(type_id) = self.local_type_id(name)
            {
                let mut implicit_fields = Vec::new();
                for method in methods {
                    if method.is_static {
                        continue;
                    }
                    if let StmtKind::Function { body, .. } = &method.kind {
                        collect_implicit_this_fields(body, &mut implicit_fields);
                    }
                }
                for field_name in implicit_fields {
                    if self.member(&type_id, &field_name).is_none()
                        && let Some(shape) = self.classes.get_mut(&type_id)
                    {
                        shape.fields.insert(
                            field_name,
                            MemberType {
                                ty: TypeSet::any(),
                                function: None,
                                is_static: false,
                                readonly: false,
                                visibility: Visibility::Public,
                                owner: type_id.clone(),
                            },
                        );
                    }
                }
            }
        }
    }

    fn local_type_id(&self, name: &str) -> Option<TypeId> {
        self.module_contexts
            .last()?
            .local_types
            .get(name)
            .map(|local| local.type_id.clone())
    }

    fn declared_type_params(&self, type_id: &TypeId) -> Option<&[TypeParamInfo]> {
        match type_id.kind {
            TypeDeclarationKind::Class => self.class_type_params.get(type_id).map(Vec::as_slice),
            TypeDeclarationKind::Enum => self
                .enums
                .get(type_id)
                .map(|info| info.type_params.as_slice()),
            TypeDeclarationKind::Protocol => {
                self.protocol_type_params.get(type_id).map(Vec::as_slice)
            }
        }
    }

    fn type_set_from_ref(&mut self, type_ref: &TypeRef) -> TypeSet {
        self.type_set_from_kind_mode(&type_ref.kind, false)
    }

    fn type_set_from_ref_allowing_bare(&mut self, type_ref: &TypeRef) -> TypeSet {
        self.type_set_from_kind_mode(&type_ref.kind, true)
    }

    fn type_set_from_kind(&mut self, kind: &TypeKind) -> TypeSet {
        self.type_set_from_kind_mode(kind, false)
    }

    fn type_set_from_kind_mode(&mut self, kind: &TypeKind, allow_bare_container: bool) -> TypeSet {
        match kind {
            TypeKind::Named(path) => {
                if let Some(name) = path.single_name() {
                    if self.active_type_param_bounds(name).is_some() {
                        return TypeSet::generic_param(name);
                    }
                    if !allow_bare_container {
                        match name {
                            "列" => {
                                self.error(
                                    "裸容器类型“列”不可为无参类型，须显式标注元素类型（如“列<整>”或“列<任意>”）；可运行“yanxu 迁移”自动补全",
                                    path.span.clone(),
                                );
                                return list_of(TypeSet::any());
                            }
                            "典" => {
                                self.error(
                                    "裸容器类型“典”不可为无参类型，须显式标注键值类型（如“典<文，任意>”）；可运行“yanxu 迁移”自动补全",
                                    path.span.clone(),
                                );
                                return map_of(TypeSet::any(), TypeSet::any());
                            }
                            "只读列" => {
                                self.error(
                                    "“只读列”不可为无参类型，须显式标注元素类型（如“只读列<整>”）",
                                    path.span.clone(),
                                );
                                return readonly_list_of(TypeSet::any());
                            }
                            "可遍" => {
                                self.error(
                                    "“可遍”不可为无参类型，须显式标注元素类型（如“可遍<整>”）",
                                    path.span.clone(),
                                );
                                return iterable_of(TypeSet::any());
                            }
                            _ => {}
                        }
                    }
                    if is_builtin_type(name) {
                        return TypeSet::named(name);
                    }
                }
                self.resolve_declared_type(path, None)
                    .map_or_else(TypeSet::any, TypeSet::declared)
            }
            TypeKind::Union(types) => TypeSet::union(
                types
                    .iter()
                    .map(|ty| self.type_set_from_kind_mode(ty, allow_bare_container))
                    .collect(),
            ),
            TypeKind::Nullable(ty) => TypeSet::union(vec![
                self.type_set_from_kind_mode(ty, allow_bare_container),
                TypeSet::named("空"),
            ]),
            TypeKind::Generic { base, arguments }
                if base.is_single("列") && arguments.len() == 1 =>
            {
                let element = self.type_set_from_kind(&arguments[0]);
                TypeSet::single(StaticType::List(Box::new(element)))
            }
            TypeKind::Generic { base, arguments }
                if base.is_single("只读列") && arguments.len() == 1 =>
            {
                let element = self.type_set_from_kind(&arguments[0]);
                TypeSet::single(StaticType::ReadOnlyList(Box::new(element)))
            }
            TypeKind::Generic { base, arguments }
                if base.is_single("可遍") && arguments.len() == 1 =>
            {
                let element = self.type_set_from_kind(&arguments[0]);
                TypeSet::single(StaticType::Iterable(Box::new(element)))
            }
            TypeKind::Generic { base, arguments }
                if base.is_single("典") && arguments.len() == 2 =>
            {
                let key = self.type_set_from_kind(&arguments[0]);
                let value = self.type_set_from_kind(&arguments[1]);
                TypeSet::single(StaticType::Map(Box::new(key), Box::new(value)))
            }
            TypeKind::Generic { base, arguments }
                if base.is_single("遍器") && arguments.len() == 1 =>
            {
                let element = self.type_set_from_kind(&arguments[0]);
                TypeSet::single(StaticType::Iterator(Box::new(element)))
            }
            TypeKind::Generic { base, arguments }
                if base.is_single("任务") && arguments.len() == 1 =>
            {
                let result = self.type_set_from_kind(&arguments[0]);
                TypeSet::single(StaticType::Task(Box::new(result)))
            }
            TypeKind::Generic { base, arguments } if base.is_single("元") => {
                let items = arguments
                    .iter()
                    .map(|argument| self.type_set_from_kind(argument))
                    .collect();
                TypeSet::single(StaticType::Tuple(items))
            }
            TypeKind::Generic { base, arguments } => {
                let resolved_args: Vec<TypeSet> = arguments
                    .iter()
                    .map(|argument| self.type_set_from_kind(argument))
                    .collect();
                if let Some(builtin_name) = base.single_name()
                    && matches!(
                        builtin_name,
                        "列" | "只读列" | "可遍" | "典" | "遍器" | "任务"
                    )
                {
                    let expected = if builtin_name == "典" { 2 } else { 1 };
                    self.error(
                        format!(
                            "内建泛型类型“{builtin_name}”需要 {expected} 个类型实参，实给 {} 个",
                            resolved_args.len()
                        ),
                        base.span.clone(),
                    );
                    return TypeSet::any();
                }
                let Some(type_id) = self.resolve_declared_type(base, None) else {
                    return TypeSet::any();
                };
                if let Some(expected_params) =
                    self.declared_type_params(&type_id).map(|s| s.to_vec())
                {
                    if expected_params.len() != resolved_args.len() {
                        self.error(
                            format!(
                                "泛型类型“{}”需要 {} 个类型实参，实给 {} 个",
                                type_id.name,
                                expected_params.len(),
                                resolved_args.len()
                            ),
                            base.span.clone(),
                        );
                    } else {
                        for (tp, arg_ty) in expected_params.iter().zip(&resolved_args) {
                            self.verify_type_param_bounds(tp, arg_ty, &base.span);
                        }
                    }
                }
                TypeSet::declared_generic(type_id, resolved_args)
            }
            TypeKind::Function { parameters, result } => {
                let parameters = parameters
                    .iter()
                    .map(|parameter| self.type_set_from_kind(parameter))
                    .collect();
                let result = self.type_set_from_kind(result);
                FunctionType::fixed(parameters, result).to_type_set()
            }
        }
    }

    fn verify_type_param_bounds(&mut self, tp: &TypeParamInfo, arg_ty: &TypeSet, span: &Span) {
        if arg_ty.is_any() || tp.bounds.is_empty() {
            return;
        }
        for bound in &tp.bounds {
            let satisfies = arg_ty.variants.iter().all(|variant| match variant {
                StaticType::Any | StaticType::TypeVar(_) => true,
                StaticType::Named(NamedType::Declared(actual_id, _)) => {
                    self.class_is_a(actual_id, bound)
                }
                StaticType::GenericParam(param_name) => self
                    .active_type_param_bounds(param_name)
                    .is_some_and(|bounds| bounds.contains(bound)),
                _ => false,
            });
            if !satisfies {
                self.error(
                    format!(
                        "类型实参 {arg_ty} 不满足泛型参数“{}”的协约束“{}”",
                        tp.name, bound.name
                    ),
                    span.clone(),
                );
            }
        }
    }

    fn parameter_type(&mut self, parameter: &Parameter) -> TypeSet {
        parameter
            .type_ref
            .as_ref()
            .map_or_else(TypeSet::any, |ty| self.type_set_from_ref(ty))
    }

    fn function_type_from_params(&mut self, params: &[Parameter], result: TypeSet) -> FunctionType {
        let mut fixed = Vec::new();
        let mut min_arity = 0usize;
        let mut variadic = None;
        for parameter in params {
            let ty = self.parameter_type(parameter);
            if parameter.variadic {
                variadic = Some(ty);
            } else {
                if parameter.default.is_none() {
                    min_arity += 1;
                }
                fixed.push(ty);
            }
        }
        FunctionType {
            type_params: Vec::new(),
            params: fixed,
            min_arity,
            variadic,
            result,
        }
    }

    fn resolve_declared_type(
        &mut self,
        path: &TypePath,
        expected: Option<TypeDeclarationKind>,
    ) -> Option<TypeId> {
        if let Some(name) = path.single_name() {
            let local = self
                .module_contexts
                .last()
                .and_then(|context| context.local_types.get(name))
                .cloned();
            if let Some(local) = local {
                return self.require_declaration_kind(local.type_id, expected, &path.span);
            }
            let imported_owner = self.module_contexts.last().and_then(|context| {
                context.imports.iter().find_map(|(alias, summary)| {
                    matches!(
                        summary.exports.get(name),
                        Some(
                            ExportedSymbol::Class { .. }
                                | ExportedSymbol::Enum { .. }
                                | ExportedSymbol::Protocol { .. }
                        )
                    )
                    .then_some(alias.clone())
                })
            });
            if let Some(alias) = imported_owner {
                self.error(
                    format!("导入类型“{name}”不可裸写；请使用“{alias}.{name}”"),
                    path.span.clone(),
                );
            } else {
                self.error(format!("本模块未声明类型“{name}”"), path.span.clone());
            }
            return None;
        }

        let first = &path.segments[0];
        let mut summary = self
            .module_contexts
            .last()
            .and_then(|context| context.imports.get(&first.name))
            .cloned();
        let Some(mut summary) = summary.take() else {
            self.error(
                format!("类型路径“{path}”的模块别名“{}”不存在", first.name),
                first.span.clone(),
            );
            return None;
        };
        for (index, segment) in path.segments.iter().enumerate().skip(1) {
            let Some(symbol) = summary.exports.get(&segment.name).cloned() else {
                self.error(
                    format!(
                        "模块“{}”未公开成员“{}”（类型路径“{path}”）",
                        summary.module_id, segment.name
                    ),
                    segment.span.clone(),
                );
                return None;
            };
            let last = index + 1 == path.segments.len();
            if !last {
                match symbol {
                    ExportedSymbol::Module {
                        summary: nested, ..
                    } => summary = *nested,
                    _ => {
                        self.error(
                            format!("类型路径“{path}”的中间段“{}”不是模块", segment.name),
                            segment.span.clone(),
                        );
                        return None;
                    }
                }
                continue;
            }
            let type_id = match symbol {
                ExportedSymbol::Class { type_id, .. }
                | ExportedSymbol::Enum { type_id, .. }
                | ExportedSymbol::Protocol { type_id, .. } => type_id,
                ExportedSymbol::Module { .. } => {
                    self.error(
                        format!("类型路径“{path}”最终指向模块而非类、枚或协"),
                        segment.span.clone(),
                    );
                    return None;
                }
                ExportedSymbol::Value { .. } => {
                    self.error(
                        format!("模块成员“{}”不是类、枚或协", segment.name),
                        segment.span.clone(),
                    );
                    return None;
                }
            };
            return self.require_declaration_kind(type_id, expected, &segment.span);
        }
        None
    }

    fn require_declaration_kind(
        &mut self,
        type_id: TypeId,
        expected: Option<TypeDeclarationKind>,
        span: &Span,
    ) -> Option<TypeId> {
        if let Some(expected) = expected
            && type_id.kind != expected
        {
            self.error(
                format!(
                    "“{}”声明为{}，不可用作{}",
                    type_id.qualified_name(),
                    type_id.kind,
                    expected
                ),
                span.clone(),
            );
            None
        } else {
            Some(type_id)
        }
    }

    fn object_shape(
        &mut self,
        owner: &TypeId,
        fields: &[crate::ast::FieldDecl],
        methods: &[Stmt],
    ) -> ObjectShape {
        let mut shape = ObjectShape::default();
        for field in fields {
            let ty = self.type_set_from_ref(&field.type_ref);
            shape.fields.insert(
                field.name.clone(),
                MemberType {
                    ty,
                    function: None,
                    is_static: field.is_static,
                    readonly: field.readonly,
                    visibility: field.visibility,
                    owner: owner.clone(),
                },
            );
        }
        for method in methods {
            let StmtKind::Function {
                name,
                type_params,
                params,
                return_type,
                is_async,
                ..
            } = &method.kind
            else {
                continue;
            };
            let method_tp = self.resolve_type_params(type_params);
            if !method_tp.is_empty() {
                self.push_type_param_infos(&method_tp);
            }
            let mut result = return_type
                .as_ref()
                .map_or_else(TypeSet::any, |ty| self.type_set_from_ref(ty));
            if *is_async {
                result = TypeSet::single(StaticType::Task(Box::new(result)));
            }
            let mut function = self.function_type_from_params(params, result);
            function.type_params = method_tp;
            if !function.type_params.is_empty() {
                self.pop_type_param_infos();
            }
            shape.methods.insert(
                name.clone(),
                MemberType {
                    ty: function.to_type_set(),
                    function: Some(function),
                    is_static: method.is_static,
                    readonly: true,
                    visibility: method.member_visibility,
                    owner: owner.clone(),
                },
            );
        }
        shape
    }

    fn module_summary(
        &mut self,
        statements: &[Stmt],
        scope: &Scope,
        module_id: ModuleId,
        source_path: Option<PathBuf>,
    ) -> ModuleSummary {
        let mut exports = BTreeMap::new();
        for statement in statements.iter().filter(|statement| statement.public) {
            match &statement.kind {
                StmtKind::Let { name, .. } | StmtKind::Function { name, .. } => {
                    if let Some(binding) = scope.get(name).cloned() {
                        self.validate_public_binding(name, &binding, &statement.span);
                        exports.insert(
                            name.clone(),
                            ExportedSymbol::Value {
                                binding,
                                declaration: statement.span.clone(),
                            },
                        );
                    }
                }
                StmtKind::Destructure { pattern, .. } => {
                    for (name, span) in pattern.bound_names() {
                        if let Some(binding) = scope.get(name).cloned() {
                            self.validate_public_binding(name, &binding, span);
                            exports.insert(
                                name.to_owned(),
                                ExportedSymbol::Value {
                                    binding,
                                    declaration: span.clone(),
                                },
                            );
                        }
                    }
                }
                StmtKind::Class { name, .. } => {
                    let Some(type_id) = self.local_type_id(name) else {
                        continue;
                    };
                    let Some(class_binding) = scope.get(name) else {
                        continue;
                    };
                    let type_params = self
                        .class_type_params
                        .get(&type_id)
                        .cloned()
                        .unwrap_or_default();
                    let constructor = class_binding.function.clone().unwrap_or_else(|| {
                        let args: Vec<TypeSet> = type_params
                            .iter()
                            .map(|tp| TypeSet::generic_param(&tp.name))
                            .collect();
                        let mut ctor = FunctionType::fixed(
                            Vec::new(),
                            TypeSet::declared_generic(type_id.clone(), args),
                        );
                        ctor.type_params = type_params.clone();
                        ctor
                    });
                    let shape = self.classes.get(&type_id).cloned().unwrap_or_default();
                    let superclass = self.class_parents.get(&type_id).cloned();
                    let mut protocols = self
                        .class_protocols
                        .get(&type_id)
                        .map(|items| items.iter().cloned().collect::<Vec<_>>())
                        .unwrap_or_default();
                    protocols.sort();
                    for (member_name, member) in shape
                        .fields
                        .iter()
                        .chain(&shape.methods)
                        .filter(|(_, member)| member.visibility == Visibility::Public)
                    {
                        self.validate_public_binding(
                            &format!("{name}.{member_name}"),
                            &Binding {
                                ty: member.ty.clone(),
                                mutable: false,
                                function: member.function.clone(),
                                class_id: None,
                                enum_id: None,
                                declared_ty: None,
                                module: None,
                            },
                            &statement.span,
                        );
                    }
                    for exposed_type in superclass.iter().chain(&protocols) {
                        self.validate_public_binding(
                            name,
                            &binding(TypeSet::declared(exposed_type.clone()), false),
                            &statement.span,
                        );
                    }
                    exports.insert(
                        name.clone(),
                        ExportedSymbol::Class {
                            type_id,
                            type_params,
                            constructor,
                            shape,
                            superclass,
                            protocols,
                            declaration: statement.span.clone(),
                        },
                    );
                }
                StmtKind::Enum { name, .. } => {
                    let Some(type_id) = self.local_type_id(name) else {
                        continue;
                    };
                    let Some(info) = self.enums.get(&type_id).cloned() else {
                        continue;
                    };
                    for variant in &info.variants {
                        for field_ty in &variant.field_types {
                            self.validate_public_binding(
                                &format!("{name}.{}", variant.name),
                                &binding(field_ty.clone(), false),
                                &statement.span,
                            );
                        }
                    }
                    for (member_name, member) in info
                        .methods
                        .iter()
                        .filter(|(_, member)| member.visibility == Visibility::Public)
                    {
                        self.validate_public_binding(
                            &format!("{name}.{member_name}"),
                            &Binding {
                                ty: member.ty.clone(),
                                mutable: false,
                                function: member.function.clone(),
                                class_id: None,
                                enum_id: None,
                                declared_ty: None,
                                module: None,
                            },
                            &statement.span,
                        );
                    }
                    exports.insert(
                        name.clone(),
                        ExportedSymbol::Enum {
                            type_id,
                            info,
                            declaration: statement.span.clone(),
                        },
                    );
                }
                StmtKind::Protocol { name, .. } => {
                    let Some(type_id) = self.local_type_id(name) else {
                        continue;
                    };
                    let type_params = self
                        .protocol_type_params
                        .get(&type_id)
                        .cloned()
                        .unwrap_or_default();
                    let shape = self.protocols.get(&type_id).cloned().unwrap_or_default();
                    for (member_name, member) in shape.fields.iter().chain(&shape.methods) {
                        self.validate_public_binding(
                            &format!("{name}.{member_name}"),
                            &Binding {
                                ty: member.ty.clone(),
                                mutable: false,
                                function: member.function.clone(),
                                class_id: None,
                                enum_id: None,
                                declared_ty: None,
                                module: None,
                            },
                            &statement.span,
                        );
                    }
                    exports.insert(
                        name.clone(),
                        ExportedSymbol::Protocol {
                            type_id,
                            type_params,
                            shape,
                            declaration: statement.span.clone(),
                        },
                    );
                }
                StmtKind::Import { alias, .. } => {
                    if let Some(summary) = self
                        .module_contexts
                        .last()
                        .and_then(|context| context.imports.get(alias))
                        .cloned()
                    {
                        exports.insert(
                            alias.clone(),
                            ExportedSymbol::Module {
                                summary: Box::new(summary),
                                declaration: statement.span.clone(),
                            },
                        );
                    }
                }
                StmtKind::ImportMembers { members, .. } => {
                    for member in members {
                        if let Some(symbol) = self
                            .module_contexts
                            .last()
                            .and_then(|context| context.imported_symbols.get(&member.alias))
                            .cloned()
                        {
                            exports.insert(member.alias.clone(), symbol);
                        }
                    }
                }
                _ => {}
            }
        }
        ModuleSummary {
            module_id,
            source_path,
            exports,
        }
    }

    fn validate_public_binding(&mut self, name: &str, binding: &Binding, span: &Span) {
        let mut referenced = Vec::new();
        if let Some(function) = &binding.function {
            for parameter in &function.params {
                collect_declared_types(parameter, &mut referenced);
            }
            if let Some(variadic) = &function.variadic {
                collect_declared_types(variadic, &mut referenced);
            }
            collect_declared_types(&function.result, &mut referenced);
        } else {
            collect_declared_types(&binding.ty, &mut referenced);
        }
        for type_id in referenced {
            let private_local = self
                .module_contexts
                .last()
                .filter(|context| context.module_id == type_id.module)
                .and_then(|context| context.local_types.get(&type_id.name))
                .is_some_and(|local| !local.public);
            if private_local {
                self.error(
                    format!(
                        "公开声明“{name}”泄漏不可访问的私有类型“{}”",
                        type_id.qualified_name()
                    ),
                    span.clone(),
                );
            }
        }
    }

    fn check_scope(
        &mut self,
        statements: &[Stmt],
        mut scope: Scope,
        expected_return: Option<&TypeSet>,
    ) -> Scope {
        self.predeclare(statements, &mut scope);
        for statement in statements {
            self.statement(statement, &mut scope, expected_return);
        }
        scope
    }

    fn effective_initializer(&self, class_id: &TypeId) -> Option<FunctionType> {
        let mut visited = BTreeSet::new();
        let mut current = Some(class_id.clone());
        while let Some(id) = current {
            if !visited.insert(id.clone()) {
                break;
            }
            if let Some(method) = self
                .classes
                .get(&id)
                .and_then(|shape| shape.methods.get("初始化"))
                && !method.is_static
                && let Some(function) = &method.function
            {
                return Some(function.clone());
            }
            current = self.class_parents.get(&id).cloned();
        }
        None
    }

    fn predeclare(&mut self, statements: &[Stmt], scope: &mut Scope) {
        for statement in statements {
            if let StmtKind::Protocol { name, .. } = &statement.kind {
                scope.insert(
                    name.clone(),
                    Binding {
                        ty: TypeSet::named("协"),
                        mutable: false,
                        function: None,
                        class_id: None,
                        enum_id: None,
                        declared_ty: None,
                        module: None,
                    },
                );
            }
        }
        for statement in statements {
            match &statement.kind {
                StmtKind::Function {
                    name,
                    type_params,
                    params,
                    return_type,
                    is_async,
                    ..
                } => {
                    let tp = self.resolve_type_params(type_params);
                    if !tp.is_empty() {
                        self.push_type_param_infos(&tp);
                    }
                    let result = return_type
                        .as_ref()
                        .map_or_else(TypeSet::any, |ty| self.type_set_from_ref(ty));
                    let result = if *is_async {
                        TypeSet::single(StaticType::Task(Box::new(result)))
                    } else {
                        result
                    };
                    let mut function = self.function_type_from_params(params, result);
                    function.type_params = tp;
                    if !function.type_params.is_empty() {
                        self.pop_type_param_infos();
                    }
                    scope.insert(
                        name.clone(),
                        Binding {
                            ty: function.to_type_set(),
                            mutable: false,
                            function: Some(function),
                            class_id: None,
                            enum_id: None,
                            declared_ty: None,
                            module: None,
                        },
                    );
                }
                StmtKind::Class { name, .. } => {
                    let Some(type_id) = self.local_type_id(name) else {
                        continue;
                    };
                    let tp = self
                        .class_type_params
                        .get(&type_id)
                        .cloned()
                        .unwrap_or_default();
                    let instance_ty = TypeSet::declared_generic(
                        type_id.clone(),
                        tp.iter().map(|p| TypeSet::generic_param(&p.name)).collect(),
                    );
                    let mut constructor = match self.effective_initializer(&type_id) {
                        Some(mut init) => {
                            init.result = instance_ty;
                            init
                        }
                        None => FunctionType::fixed(Vec::new(), instance_ty),
                    };
                    constructor.type_params = tp;
                    scope.insert(
                        name.clone(),
                        Binding {
                            ty: TypeSet::named("类"),
                            mutable: false,
                            function: Some(constructor),
                            class_id: Some(type_id),
                            enum_id: None,
                            declared_ty: None,
                            module: None,
                        },
                    );
                }
                StmtKind::Enum { name, .. } => {
                    let Some(type_id) = self.local_type_id(name) else {
                        continue;
                    };
                    scope.insert(
                        name.clone(),
                        Binding {
                            ty: TypeSet::named("枚"),
                            mutable: false,
                            function: None,
                            class_id: None,
                            enum_id: Some(type_id),
                            declared_ty: None,
                            module: None,
                        },
                    );
                }
                StmtKind::Import { alias, .. } => {
                    let module = self
                        .module_contexts
                        .last()
                        .and_then(|context| context.imports.get(alias))
                        .cloned();
                    let mut imported = binding(TypeSet::named("模块"), false);
                    imported.module = module;
                    scope.insert(alias.clone(), imported);
                }
                StmtKind::ImportMembers { members, .. } => {
                    for member in members {
                        let Some(symbol) = self
                            .module_contexts
                            .last()
                            .and_then(|context| context.imported_symbols.get(&member.alias))
                            .cloned()
                        else {
                            continue;
                        };
                        let imported = match symbol {
                            ExportedSymbol::Value { binding, .. } => binding,
                            ExportedSymbol::Class {
                                type_id,
                                constructor,
                                ..
                            } => Binding {
                                ty: TypeSet::named("类"),
                                mutable: false,
                                function: Some(constructor),
                                class_id: Some(type_id),
                                enum_id: None,
                                declared_ty: None,
                                module: None,
                            },
                            ExportedSymbol::Enum { type_id, .. } => Binding {
                                ty: TypeSet::named("枚"),
                                mutable: false,
                                function: None,
                                class_id: None,
                                enum_id: Some(type_id),
                                declared_ty: None,
                                module: None,
                            },
                            ExportedSymbol::Protocol { .. } => Binding {
                                ty: TypeSet::named("协"),
                                mutable: false,
                                function: None,
                                class_id: None,
                                enum_id: None,
                                declared_ty: None,
                                module: None,
                            },
                            ExportedSymbol::Module { summary, .. } => {
                                let mut b = binding(TypeSet::named("模块"), false);
                                b.module = Some(*summary);
                                b
                            }
                        };
                        scope.insert(member.alias.clone(), imported);
                    }
                }
                StmtKind::Protocol { .. } => {}
                _ => {}
            }
        }
    }

    fn statement(
        &mut self,
        statement: &Stmt,
        scope: &mut Scope,
        expected_return: Option<&TypeSet>,
    ) {
        match &statement.kind {
            StmtKind::Let {
                name,
                type_ref,
                value,
                mutable,
            } => {
                let declared = type_ref.as_ref().map(|ty| self.type_set_from_ref(ty));
                let actual = self.expression_with_expected(value, declared.as_ref(), scope);
                if let Some(expected) = &declared {
                    self.require(expected, &actual, &value.span, format!("变量“{name}”"));
                }
                scope.insert(name.clone(), binding(declared.unwrap_or(actual), *mutable));
            }
            StmtKind::Destructure {
                pattern,
                value,
                mutable,
            } => {
                let actual = self.expression(value, scope);
                self.bind_pattern(pattern, &actual, *mutable, scope);
            }
            StmtKind::Set { target, value } => {
                if let ExprKind::Variable(name) = &target.kind {
                    let expected = scope
                        .get(name)
                        .map(|item| item.declared_ty.clone().unwrap_or_else(|| item.ty.clone()));
                    let actual = self.expression_with_expected(value, expected.as_ref(), scope);
                    match scope.get(name) {
                        Some(item) if !item.mutable => {
                            self.error(format!("“{name}”乃定值，不可改写"), target.span.clone())
                        }
                        Some(item) => {
                            let expected =
                                item.declared_ty.clone().unwrap_or_else(|| item.ty.clone());
                            self.require(&expected, &actual, &value.span, format!("变量“{name}”"));
                            if let Some(entry) = scope.get_mut(name) {
                                entry.ty = expected;
                                entry.function = entry.ty.function();
                            }
                            let prefix = format!("\0prop:{name}.");
                            scope.retain(|key, _| !key.starts_with(&prefix));
                        }
                        None => {
                            self.error(format!("不可改写未定义之名“{name}”"), target.span.clone())
                        }
                    }
                } else {
                    if let ExprKind::Index { object, .. } = &target.kind {
                        let saved = self.errors.len();
                        let obj_ty = self.expression(object, scope);
                        self.errors.truncate(saved);
                        if !obj_ty.is_any()
                            && obj_ty
                                .variants
                                .iter()
                                .any(|v| matches!(v, StaticType::ReadOnlyList(_)))
                        {
                            self.error("只读列元素不可改写", target.span.clone());
                        }
                    }
                    if let ExprKind::Get { object, name } = &target.kind
                        && let Some(member) = self.direct_member(object, name, scope)
                        && member.readonly
                        && self.current_class.as_ref() != Some(&member.owner)
                    {
                        self.error(format!("只读成员“{name}”不可改写"), target.span.clone());
                    }
                    let mut target_scope = scope.clone();
                    if let Some(prop_key) = property_narrow_key(target) {
                        let sub_prefix = format!("{prop_key}.");
                        target_scope
                            .retain(|key, _| key != &prop_key && !key.starts_with(&sub_prefix));
                    }
                    let expected = self.expression(target, &target_scope);
                    let actual = self.expression_with_expected(value, Some(&expected), scope);
                    if let Some(prop_key) = property_narrow_key(target) {
                        let sub_prefix = format!("{prop_key}.");
                        scope.retain(|key, _| key != &prop_key && !key.starts_with(&sub_prefix));
                    }
                    self.require(&expected, &actual, &value.span, "成员".into());
                }
            }
            StmtKind::CompoundSet {
                target,
                operator,
                value,
            } => {
                let right_type = self.expression(value, scope);
                let left_type = if let ExprKind::Variable(name) = &target.kind {
                    match scope.get(name) {
                        Some(item) if !item.mutable => {
                            self.error(format!("“{name}”乃定值，不可改写"), target.span.clone());
                            item.ty.clone()
                        }
                        Some(item) => item.ty.clone(),
                        None => {
                            self.error(format!("不可改写未定义之名“{name}”"), target.span.clone());
                            TypeSet::any()
                        }
                    }
                } else {
                    if let ExprKind::Index { object, .. } = &target.kind {
                        let saved = self.errors.len();
                        let obj_ty = self.expression(object, scope);
                        self.errors.truncate(saved);
                        if !obj_ty.is_any()
                            && obj_ty
                                .variants
                                .iter()
                                .any(|v| matches!(v, StaticType::ReadOnlyList(_)))
                        {
                            self.error("只读列元素不可改写", target.span.clone());
                        }
                    }
                    if let ExprKind::Get { object, name } = &target.kind
                        && let Some(member) = self.direct_member(object, name, scope)
                        && member.readonly
                        && self.current_class.as_ref() != Some(&member.owner)
                    {
                        self.error(format!("只读成员“{name}”不可改写"), target.span.clone());
                    }
                    self.expression(target, scope)
                };
                let result_type = match operator {
                    TokenKind::Plus => {
                        let both_num = left_type.contains("数") && right_type.contains("数");
                        let both_str = left_type.contains("文") && right_type.contains("文");
                        if !both_num && !both_str {
                            self.error(
                                format!("不可以{} 与 {} 相加", left_type, right_type),
                                statement.span.clone(),
                            );
                            TypeSet::any()
                        } else if both_num && !both_str {
                            numeric_result_type(&left_type, &right_type)
                        } else if both_str && !both_num {
                            TypeSet::named("文")
                        } else {
                            TypeSet::union(vec![
                                numeric_result_type(&left_type, &right_type),
                                TypeSet::named("文"),
                            ])
                        }
                    }
                    TokenKind::Minus | TokenKind::Star | TokenKind::Percent => {
                        let number = TypeSet::named("数");
                        self.require(&number, &left_type, &target.span, "算术左值".into());
                        self.require(&number, &right_type, &value.span, "算术右值".into());
                        numeric_result_type(&left_type, &right_type)
                    }
                    TokenKind::Slash => {
                        let number = TypeSet::named("数");
                        self.require(&number, &left_type, &target.span, "算术左值".into());
                        self.require(&number, &right_type, &value.span, "算术右值".into());
                        TypeSet::named("浮")
                    }
                    TokenKind::Ampersand
                    | TokenKind::Pipe
                    | TokenKind::Caret
                    | TokenKind::LessLess
                    | TokenKind::GreaterGreater
                    | TokenKind::GreaterGreaterGreater => {
                        self.require_int_compatible(&left_type, &target.span, "位运算左值");
                        self.require_int_compatible(&right_type, &value.span, "位运算右值");
                        TypeSet::named("整")
                    }
                    _ => TypeSet::any(),
                };
                if let ExprKind::Variable(name) = &target.kind {
                    if let Some(item) = scope.get(name)
                        && item.mutable
                    {
                        let expected = item.declared_ty.clone().unwrap_or_else(|| item.ty.clone());
                        self.require(
                            &expected,
                            &result_type,
                            &value.span,
                            format!("变量“{name}”"),
                        );
                        if let Some(entry) = scope.get_mut(name) {
                            entry.ty = expected;
                            entry.function = entry.ty.function();
                        }
                        let prefix = format!("\0prop:{name}.");
                        scope.retain(|key, _| !key.starts_with(&prefix));
                    }
                } else {
                    if let Some(prop_key) = property_narrow_key(target) {
                        let sub_prefix = format!("{prop_key}.");
                        scope.retain(|key, _| key != &prop_key && !key.starts_with(&sub_prefix));
                    }
                    self.require(&left_type, &result_type, &value.span, "成员".into());
                }
            }
            StmtKind::Print(expr) | StmtKind::Expression(expr) | StmtKind::Throw(expr) => {
                self.expression(expr, scope);
            }
            StmtKind::If {
                condition,
                then_branch,
                else_if_branches,
                else_branch,
            } => {
                self.expression(condition, scope);
                let mut then_scope = scope.clone();
                let mut running_else_scope = scope.clone();
                self.narrow_condition(condition, &mut then_scope, true);
                self.narrow_condition(condition, &mut running_else_scope, false);
                self.check_scope(then_branch, then_scope, expected_return);
                let mut all_preceding_exit = branch_always_exits(then_branch);
                for (elif_condition, elif_body) in else_if_branches {
                    self.expression(elif_condition, &running_else_scope);
                    let mut branch_scope = running_else_scope.clone();
                    self.narrow_condition(elif_condition, &mut branch_scope, true);
                    self.narrow_condition(elif_condition, &mut running_else_scope, false);
                    self.check_scope(elif_body, branch_scope, expected_return);
                    all_preceding_exit &= branch_always_exits(elif_body);
                }
                self.check_scope(else_branch, running_else_scope, expected_return);
                let else_exits = !else_branch.is_empty() && branch_always_exits(else_branch);
                if all_preceding_exit && else_branch.is_empty() {
                    self.narrow_condition(condition, scope, false);
                    for (elif_condition, _) in else_if_branches {
                        self.narrow_condition(elif_condition, scope, false);
                    }
                } else if else_exits && then_branch.is_empty() && else_if_branches.is_empty() {
                    self.narrow_condition(condition, scope, true);
                }
            }
            StmtKind::Match { subject, arms } => {
                self.check_match(
                    subject,
                    arms,
                    false,
                    None,
                    expected_return,
                    &statement.span,
                    scope,
                );
            }
            StmtKind::While { condition, body } => {
                self.expression(condition, scope);
                self.check_scope(body, scope.clone(), expected_return);
            }
            StmtKind::For {
                name,
                type_ref,
                iterable,
                body,
            } => {
                let iterable_type = self.expression(iterable, scope);
                let inferred = iterable_type.iterable_element();
                if inferred.is_none() {
                    self.error(format!("{}不可遍历", iterable_type), iterable.span.clone());
                }
                let inferred = inferred.unwrap_or_else(TypeSet::any);
                let declared = type_ref.as_ref().map(|ty| self.type_set_from_ref(ty));
                if let Some(expected) = &declared {
                    self.require(expected, &inferred, &iterable.span, format!("逐值“{name}”"));
                }
                let mut child = scope.clone();
                child.insert(name.clone(), binding(declared.unwrap_or(inferred), false));
                self.check_scope(body, child, expected_return);
            }
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Function {
                name,
                type_params,
                params,
                return_type,
                body,
                is_async,
            } => {
                if name == "初始化" && *is_async {
                    self.error("初始化不可为异法", statement.span.clone());
                }
                let tp = self.resolve_type_params(type_params);
                if !tp.is_empty() {
                    self.push_type_param_infos(&tp);
                }
                let mut child = scope.clone();
                child.retain(|key, _| !key.starts_with("\0prop:"));
                for parameter in params {
                    let param_ty = self.parameter_type(parameter);
                    if let Some(default) = &parameter.default {
                        let actual_default =
                            self.expression_with_expected(default, Some(&param_ty), &child);
                        self.require(
                            &param_ty,
                            &actual_default,
                            &default.span,
                            format!("默认参数“{}”", parameter.name),
                        );
                    }
                    let bind_ty = if parameter.variadic {
                        list_of(param_ty)
                    } else {
                        param_ty
                    };
                    child.insert(parameter.name.clone(), binding(bind_ty, true));
                }
                let result = return_type.as_ref().map(|ty| self.type_set_from_ref(ty));
                let saved_returns = self.collected_returns.take();
                self.check_scope(body, child, result.as_ref());
                self.collected_returns = saved_returns;
                if !tp.is_empty() {
                    self.pop_type_param_infos();
                }
            }
            StmtKind::Class {
                name,
                fields,
                methods,
                ..
            } => {
                let Some(class_id) = self.local_type_id(name) else {
                    return;
                };
                let tp = self
                    .class_type_params
                    .get(&class_id)
                    .cloned()
                    .unwrap_or_default();
                if !tp.is_empty() {
                    self.push_type_param_infos(&tp);
                }
                for field in fields {
                    if let Some(initial) = &field.initial {
                        let expected = self.type_set_from_ref(&field.type_ref);
                        let actual = self.expression_with_expected(initial, Some(&expected), scope);
                        self.require(
                            &expected,
                            &actual,
                            &initial.span,
                            format!("域“{}”", field.name),
                        );
                    }
                }
                let this_ty = TypeSet::declared_generic(
                    class_id.clone(),
                    tp.iter().map(|p| TypeSet::generic_param(&p.name)).collect(),
                );
                let previous_class = self.current_class.replace(class_id.clone());
                for method in methods {
                    let mut child = scope.clone();
                    if !method.is_static {
                        child.insert("此".into(), binding(this_ty.clone(), false));
                    }
                    let previous_static =
                        std::mem::replace(&mut self.current_method_static, method.is_static);
                    self.statement(method, &mut child, None);
                    self.current_method_static = previous_static;
                }
                self.current_class = previous_class;
                if !tp.is_empty() {
                    self.pop_type_param_infos();
                }
                if let Some(superclass) = self.class_parents.get(&class_id).cloned() {
                    self.verify_overrides(&class_id, &superclass, &statement.span);
                }
                let protocol_ids = self
                    .class_protocols
                    .get(&class_id)
                    .map(|items| items.iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                self.verify_protocols(&class_id, &protocol_ids, &statement.span);
            }
            StmtKind::Enum { name, methods, .. } => {
                let Some(enum_id) = self.local_type_id(name) else {
                    return;
                };
                let tp = self
                    .enums
                    .get(&enum_id)
                    .map(|info| info.type_params.clone())
                    .unwrap_or_default();
                if !tp.is_empty() {
                    self.push_type_param_infos(&tp);
                }
                let this_ty = TypeSet::declared_generic(
                    enum_id.clone(),
                    tp.iter().map(|p| TypeSet::generic_param(&p.name)).collect(),
                );
                let previous_class = self.current_class.replace(enum_id.clone());
                for method in methods {
                    let mut child = scope.clone();
                    if !method.is_static {
                        child.insert("此".into(), binding(this_ty.clone(), false));
                    }
                    let previous_static =
                        std::mem::replace(&mut self.current_method_static, method.is_static);
                    self.statement(method, &mut child, None);
                    self.current_method_static = previous_static;
                }
                self.current_class = previous_class;
                if !tp.is_empty() {
                    self.pop_type_param_infos();
                }
            }
            StmtKind::Protocol { .. } => {}
            StmtKind::Import { .. } | StmtKind::ImportMembers { .. } => {}
            StmtKind::Try {
                try_branch,
                error_name,
                catch_branch,
                finally_branch,
            } => {
                self.check_scope(try_branch, scope.clone(), expected_return);
                if let Some(error_name) = error_name {
                    let mut child = scope.clone();
                    child.insert(error_name.clone(), binding(TypeSet::named("误"), false));
                    self.check_scope(catch_branch, child, expected_return);
                }
                if let Some(finally_branch) = finally_branch {
                    self.check_scope(finally_branch, scope.clone(), expected_return);
                }
            }
            StmtKind::Return(value) => {
                let actual = value.as_ref().map_or_else(
                    || TypeSet::named("空"),
                    |expr| self.expression_with_expected(expr, expected_return, scope),
                );
                if let Some(collected) = &mut self.collected_returns {
                    collected.push(actual.clone());
                }
                if let Some(expected) = expected_return {
                    self.require(expected, &actual, &statement.span, "归值".into());
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_match(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        is_expr: bool,
        expected_expr: Option<&TypeSet>,
        expected_return: Option<&TypeSet>,
        span: &Span,
        scope: &Scope,
    ) -> TypeSet {
        let subject_ty = self.expression(subject, scope);
        let mut covered_catchall = false;
        let mut covered_bools = (false, false);
        let mut covered_enum_variants: HashMap<TypeId, HashSet<String>> = HashMap::new();
        let mut covered_types: Vec<StaticType> = Vec::new();
        let mut arm_results: Vec<TypeSet> = Vec::new();

        for arm in arms {
            let mut arm_scope = scope.clone();
            self.check_match_pattern(&arm.pattern, &subject_ty, &mut arm_scope);
            if let Some(guard) = &arm.guard {
                self.expression(guard, &arm_scope);
            }
            match &arm.body {
                MatchArmBody::Expr(expr) => {
                    let ty = self.expression_with_expected(expr, expected_expr, &arm_scope);
                    arm_results.push(ty);
                }
                MatchArmBody::Stmt(stmt) => {
                    self.statement(stmt, &mut arm_scope, expected_return);
                }
                MatchArmBody::Block(stmts) => {
                    if is_expr {
                        self.predeclare(stmts, &mut arm_scope);
                        if let Some((last, init)) = stmts.split_last() {
                            for s in init {
                                self.statement(s, &mut arm_scope, expected_return);
                            }
                            if let StmtKind::Expression(expr) = &last.kind {
                                let ty =
                                    self.expression_with_expected(expr, expected_expr, &arm_scope);
                                arm_results.push(ty);
                            } else {
                                self.statement(last, &mut arm_scope, expected_return);
                                if !branch_always_exits(stmts) {
                                    arm_results.push(TypeSet::named("空"));
                                }
                            }
                        } else {
                            arm_results.push(TypeSet::named("空"));
                        }
                    } else {
                        self.check_scope(stmts, arm_scope, expected_return);
                    }
                }
            }
            if arm.guard.is_none() {
                self.record_pattern_coverage(
                    &arm.pattern,
                    &subject_ty,
                    &mut covered_catchall,
                    &mut covered_bools,
                    &mut covered_enum_variants,
                    &mut covered_types,
                );
            }
        }

        if !covered_catchall {
            self.check_match_exhaustiveness(
                &subject_ty,
                is_expr,
                covered_bools,
                &covered_enum_variants,
                &covered_types,
                span,
            );
        }

        if is_expr {
            if arm_results.is_empty() {
                TypeSet::any()
            } else {
                TypeSet::union(arm_results)
            }
        } else {
            TypeSet::named("空")
        }
    }

    fn resolve_pattern_enum(
        &mut self,
        enum_path: Option<&TypePath>,
        variant_name: &str,
        subject_ty: &TypeSet,
        span: &Span,
    ) -> Option<(TypeId, Vec<TypeSet>)> {
        if let Some(path) = enum_path {
            let enum_id = self.resolve_declared_type(path, Some(TypeDeclarationKind::Enum))?;
            let args = subject_ty
                .variants
                .iter()
                .find_map(|ty| match ty {
                    StaticType::Named(NamedType::Declared(id, args)) if id == &enum_id => {
                        Some(args.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default();
            return Some((enum_id, args));
        }
        let matching: Vec<(TypeId, Vec<TypeSet>)> = subject_ty
            .variants
            .iter()
            .filter_map(|ty| match ty {
                StaticType::Named(NamedType::Declared(id, args))
                    if id.kind == TypeDeclarationKind::Enum =>
                {
                    let has_variant = self
                        .enums
                        .get(id)
                        .is_some_and(|info| info.variants.iter().any(|v| v.name == variant_name));
                    has_variant.then(|| (id.clone(), args.clone()))
                }
                _ => None,
            })
            .collect();
        if matching.len() == 1 {
            return matching.into_iter().next();
        }
        if matching.is_empty() {
            self.error(
                format!("无法从匹配目标类型 {subject_ty} 推断枚举变体“{variant_name}”"),
                span.clone(),
            );
        } else {
            self.error(
                format!("枚举变体“{variant_name}”在类型 {subject_ty} 中存在歧义，请写明枚举名"),
                span.clone(),
            );
        }
        None
    }

    fn check_match_pattern(&mut self, pattern: &Pattern, subject_ty: &TypeSet, scope: &mut Scope) {
        match &pattern.kind {
            PatternKind::Wildcard => {}
            PatternKind::WildcardTyped(type_ref) => {
                let _ = self.type_set_from_ref_allowing_bare(type_ref);
            }
            PatternKind::Literal(lit) => {
                let lit_ty = match lit {
                    Literal::Int(_) => TypeSet::named("整"),
                    Literal::Number(_) => TypeSet::named("浮"),
                    Literal::String(_) => TypeSet::named("文"),
                    Literal::Bool(_) => TypeSet::named("理"),
                    Literal::Nil => TypeSet::named("空"),
                };
                if !subject_ty.is_any()
                    && !self.type_set_accepts(subject_ty, &lit_ty)
                    && !self.type_set_accepts(&lit_ty, subject_ty)
                {
                    self.error(
                        format!("模式字面量类型为 {lit_ty}，与匹配目标 {subject_ty} 不兼容"),
                        pattern.span.clone(),
                    );
                }
            }
            PatternKind::Identifier { name, type_ref } => {
                let bind_ty = match type_ref {
                    Some(ty_ref) => self.type_set_from_ref_allowing_bare(ty_ref),
                    None => subject_ty.clone(),
                };
                scope.insert(name.clone(), binding(bind_ty, false));
            }
            PatternKind::Tuple(items) => {
                let mut tuple_variants = Vec::new();
                let mut has_dynamic = false;
                for variant in &subject_ty.variants {
                    match variant {
                        StaticType::Tuple(elems) => tuple_variants.push(elems.clone()),
                        StaticType::Any | StaticType::TypeVar(_) => has_dynamic = true,
                        StaticType::Named(NamedType::Builtin(n)) if n == "元" => {
                            has_dynamic = true;
                        }
                        _ => {}
                    }
                }
                let matching: Vec<Vec<TypeSet>> = tuple_variants
                    .iter()
                    .filter(|elems| elems.len() == items.len())
                    .cloned()
                    .collect();
                for (idx, item) in items.iter().enumerate() {
                    let elem_ty = if has_dynamic || matching.is_empty() {
                        TypeSet::any()
                    } else {
                        TypeSet::union(matching.iter().map(|elems| elems[idx].clone()).collect())
                    };
                    self.check_match_pattern(item, &elem_ty, scope);
                }
            }
            PatternKind::List {
                prefix,
                rest,
                suffix,
            } => {
                let mut elem_variants = Vec::new();
                let mut has_dynamic = false;
                for variant in &subject_ty.variants {
                    match variant {
                        StaticType::List(inner) | StaticType::ReadOnlyList(inner) => {
                            elem_variants.push(inner.as_ref().clone())
                        }
                        StaticType::Any | StaticType::TypeVar(_) => has_dynamic = true,
                        StaticType::Named(NamedType::Builtin(n)) if n == "列" || n == "只读列" =>
                        {
                            has_dynamic = true;
                        }
                        _ => {}
                    }
                }
                let elem_ty = if has_dynamic || elem_variants.is_empty() {
                    TypeSet::any()
                } else {
                    TypeSet::union(elem_variants)
                };
                for item in prefix {
                    self.check_match_pattern(item, &elem_ty, scope);
                }
                if let Some(rest_pat) = rest {
                    self.check_match_pattern(rest_pat, &list_of(elem_ty.clone()), scope);
                }
                for item in suffix {
                    self.check_match_pattern(item, &elem_ty, scope);
                }
            }
            PatternKind::Variant {
                enum_path,
                variant,
                args,
            } => {
                let Some((enum_id, type_args)) = self.resolve_pattern_enum(
                    enum_path.as_ref(),
                    variant,
                    subject_ty,
                    &pattern.span,
                ) else {
                    for arg in args {
                        self.check_match_pattern(arg, &TypeSet::any(), scope);
                    }
                    return;
                };
                let Some(enum_info) = self.enums.get(&enum_id).cloned() else {
                    return;
                };
                let Some(variant_info) = enum_info.variants.iter().find(|v| &v.name == variant)
                else {
                    self.error(
                        format!("枚举“{}”无变体“{variant}”", enum_id.name),
                        pattern.span.clone(),
                    );
                    return;
                };
                if args.len() != variant_info.field_types.len() {
                    self.error(
                        format!(
                            "枚举变体“{}.{variant}”包含 {} 个字段，模式提供了 {} 个",
                            enum_id.name,
                            variant_info.field_types.len(),
                            args.len()
                        ),
                        pattern.span.clone(),
                    );
                }
                let subst = build_generic_subst(&enum_info.type_params, &type_args);
                for (idx, arg_pat) in args.iter().enumerate() {
                    let field_ty = variant_info
                        .field_types
                        .get(idx)
                        .map(|ty| substitute_generic_params(ty, &subst))
                        .unwrap_or_else(TypeSet::any);
                    self.check_match_pattern(arg_pat, &field_ty, scope);
                }
            }
            PatternKind::Or(alts) => {
                let mut combined: BTreeMap<String, Vec<TypeSet>> = BTreeMap::new();
                for alt in alts {
                    let mut alt_scope = Scope::new();
                    self.check_match_pattern(alt, subject_ty, &mut alt_scope);
                    for (name, b) in alt_scope {
                        combined.entry(name).or_default().push(b.ty);
                    }
                }
                for (name, tys) in combined {
                    scope.insert(name, binding(TypeSet::union(tys), false));
                }
            }
        }
    }

    fn pattern_is_irrefutable(&self, pattern: &Pattern) -> bool {
        match &pattern.kind {
            PatternKind::Wildcard => true,
            PatternKind::Identifier { type_ref: None, .. } => true,
            PatternKind::Tuple(items) => items.iter().all(|p| self.pattern_is_irrefutable(p)),
            PatternKind::Or(alts) => alts.iter().any(|p| self.pattern_is_irrefutable(p)),
            _ => false,
        }
    }

    fn record_pattern_coverage(
        &mut self,
        pattern: &Pattern,
        subject_ty: &TypeSet,
        covered_catchall: &mut bool,
        covered_bools: &mut (bool, bool),
        covered_enum_variants: &mut HashMap<TypeId, HashSet<String>>,
        covered_types: &mut Vec<StaticType>,
    ) {
        match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Identifier { type_ref: None, .. } => {
                *covered_catchall = true;
            }
            PatternKind::WildcardTyped(ty_ref)
            | PatternKind::Identifier {
                type_ref: Some(ty_ref),
                ..
            } => {
                let ty = self.type_set_from_ref_allowing_bare(ty_ref);
                if ty.is_any() {
                    *covered_catchall = true;
                } else {
                    covered_types.extend(ty.variants);
                }
            }
            PatternKind::Literal(Literal::Bool(true)) => covered_bools.0 = true,
            PatternKind::Literal(Literal::Bool(false)) => covered_bools.1 = true,
            PatternKind::Literal(Literal::Nil) => {
                covered_types.push(StaticType::Named(NamedType::Builtin("空".into())));
            }
            PatternKind::Variant {
                enum_path,
                variant,
                args,
            } => {
                if args.iter().all(|arg| self.pattern_is_irrefutable(arg))
                    && let Some((enum_id, _)) =
                        self.resolve_pattern_enum_silent(enum_path.as_ref(), variant, subject_ty)
                {
                    covered_enum_variants
                        .entry(enum_id)
                        .or_default()
                        .insert(variant.clone());
                }
            }
            PatternKind::Or(alts) => {
                for alt in alts {
                    self.record_pattern_coverage(
                        alt,
                        subject_ty,
                        covered_catchall,
                        covered_bools,
                        covered_enum_variants,
                        covered_types,
                    );
                }
            }
            _ => {}
        }
    }

    fn resolve_pattern_enum_silent(
        &self,
        enum_path: Option<&TypePath>,
        variant_name: &str,
        subject_ty: &TypeSet,
    ) -> Option<(TypeId, Vec<TypeSet>)> {
        if let Some(path) = enum_path {
            let enum_id = self.lookup_declared_type_silent(path)?;
            if enum_id.kind == TypeDeclarationKind::Enum {
                return Some((enum_id, Vec::new()));
            }
            return None;
        }
        let matching: Vec<TypeId> = subject_ty
            .variants
            .iter()
            .filter_map(|ty| match ty {
                StaticType::Named(NamedType::Declared(id, _))
                    if id.kind == TypeDeclarationKind::Enum =>
                {
                    let has_variant = self
                        .enums
                        .get(id)
                        .is_some_and(|info| info.variants.iter().any(|v| v.name == variant_name));
                    has_variant.then(|| id.clone())
                }
                _ => None,
            })
            .collect();
        (matching.len() == 1).then(|| (matching[0].clone(), Vec::new()))
    }

    fn lookup_declared_type_silent(&self, path: &TypePath) -> Option<TypeId> {
        let context = self.module_contexts.last()?;
        if let Some(name) = path.single_name() {
            return context.local_types.get(name).map(|l| l.type_id.clone());
        }
        let mut summary = context.imports.get(&path.segments[0].name)?;
        for (idx, seg) in path.segments.iter().enumerate().skip(1) {
            let symbol = summary.exports.get(&seg.name)?;
            if idx + 1 == path.segments.len() {
                return match symbol {
                    ExportedSymbol::Class { type_id, .. }
                    | ExportedSymbol::Enum { type_id, .. }
                    | ExportedSymbol::Protocol { type_id, .. } => Some(type_id.clone()),
                    _ => None,
                };
            }
            match symbol {
                ExportedSymbol::Module {
                    summary: nested, ..
                } => summary = nested,
                _ => return None,
            }
        }
        None
    }

    fn check_match_exhaustiveness(
        &mut self,
        subject_ty: &TypeSet,
        is_expr: bool,
        covered_bools: (bool, bool),
        covered_enum_variants: &HashMap<TypeId, HashSet<String>>,
        covered_types: &[StaticType],
        span: &Span,
    ) {
        let is_union = subject_ty.variants.len() > 1;
        let mut missing_parts: Vec<String> = Vec::new();
        for variant in &subject_ty.variants {
            if covered_types
                .iter()
                .any(|cov| self.static_type_accepts(cov, variant))
            {
                continue;
            }
            match variant {
                StaticType::Named(NamedType::Declared(id, _))
                    if id.kind == TypeDeclarationKind::Enum =>
                {
                    let missing = self.enums.get(id).map(|info| {
                        let covered = covered_enum_variants.get(id);
                        info.variants
                            .iter()
                            .filter(|v| !covered.is_some_and(|set| set.contains(&v.name)))
                            .map(|v| format!("{}.{}", id.name, v.name))
                            .collect::<Vec<String>>()
                    });
                    if let Some(missing) = missing
                        && !missing.is_empty()
                    {
                        self.error(
                            format!(
                                "模式匹配未穷尽枚举“{}”的变体：{}",
                                id.name,
                                missing.join("、")
                            ),
                            span.clone(),
                        );
                    }
                }
                StaticType::Named(NamedType::Builtin(b)) if b == "理" => {
                    let mut missing_b = Vec::new();
                    if !covered_bools.0 {
                        missing_b.push("真");
                    }
                    if !covered_bools.1 {
                        missing_b.push("假");
                    }
                    if !missing_b.is_empty() {
                        missing_parts.push(missing_b.join("、"));
                    }
                }
                _ => {
                    if is_expr || is_union {
                        missing_parts.push(static_type_name(variant));
                    }
                }
            }
        }
        if !missing_parts.is_empty() {
            self.error(
                format!(
                    "模式匹配未穷尽 {}，请补充相应分支或“案 _”兜底分支",
                    missing_parts.join("、")
                ),
                span.clone(),
            );
        }
    }

    fn bind_pattern(
        &mut self,
        pattern: &Pattern,
        actual: &TypeSet,
        mutable: bool,
        scope: &mut Scope,
    ) {
        match &pattern.kind {
            PatternKind::Wildcard => {}
            PatternKind::Identifier { name, type_ref } => {
                let declared = type_ref.as_ref().map(|ty| self.type_set_from_ref(ty));
                if let Some(expected) = &declared {
                    self.require(expected, actual, &pattern.span, format!("变量“{name}”"));
                }
                scope.insert(
                    name.clone(),
                    binding(declared.unwrap_or_else(|| actual.clone()), mutable),
                );
            }
            PatternKind::Tuple(items) => {
                let mut tuple_variants = Vec::new();
                let mut has_dynamic_tuple = false;
                for variant in &actual.variants {
                    match variant {
                        StaticType::Tuple(elems) => tuple_variants.push(elems.clone()),
                        StaticType::Any | StaticType::TypeVar(_) => has_dynamic_tuple = true,
                        StaticType::Named(NamedType::Builtin(name)) if name == "元" => {
                            has_dynamic_tuple = true;
                        }
                        _ => {}
                    }
                }
                if tuple_variants.is_empty() && !has_dynamic_tuple {
                    self.error(
                        format!("解构元组须为 元，实为 {actual}"),
                        pattern.span.clone(),
                    );
                    for item in items {
                        self.bind_pattern(item, &TypeSet::any(), mutable, scope);
                    }
                    return;
                }
                let matching: Vec<Vec<TypeSet>> = tuple_variants
                    .iter()
                    .filter(|elems| elems.len() == items.len())
                    .cloned()
                    .collect();
                if !tuple_variants.is_empty() && matching.is_empty() && !has_dynamic_tuple {
                    self.error(
                        format!(
                            "解构元组长度不匹配：模式含 {} 项，实为 {actual}",
                            items.len()
                        ),
                        pattern.span.clone(),
                    );
                }
                for (idx, item) in items.iter().enumerate() {
                    let elem_ty = if has_dynamic_tuple || matching.is_empty() {
                        TypeSet::any()
                    } else {
                        TypeSet::union(matching.iter().map(|elems| elems[idx].clone()).collect())
                    };
                    self.bind_pattern(item, &elem_ty, mutable, scope);
                }
            }
            PatternKind::List {
                prefix,
                rest,
                suffix,
            } => {
                let mut elem_variants = Vec::new();
                let mut has_dynamic_list = false;
                for variant in &actual.variants {
                    match variant {
                        StaticType::List(inner) | StaticType::ReadOnlyList(inner) => {
                            elem_variants.push(inner.as_ref().clone())
                        }
                        StaticType::Any | StaticType::TypeVar(_) => has_dynamic_list = true,
                        StaticType::Named(NamedType::Builtin(name))
                            if name == "列" || name == "只读列" =>
                        {
                            has_dynamic_list = true;
                        }
                        _ => {}
                    }
                }
                if elem_variants.is_empty() && !has_dynamic_list {
                    self.error(
                        format!("解构列表须为 列，实为 {actual}"),
                        pattern.span.clone(),
                    );
                    for item in prefix {
                        self.bind_pattern(item, &TypeSet::any(), mutable, scope);
                    }
                    if let Some(rest_pat) = rest {
                        self.bind_pattern(rest_pat, &list_of(TypeSet::any()), mutable, scope);
                    }
                    for item in suffix {
                        self.bind_pattern(item, &TypeSet::any(), mutable, scope);
                    }
                    return;
                }
                let elem_ty = if has_dynamic_list {
                    TypeSet::any()
                } else {
                    TypeSet::union(elem_variants)
                };
                for item in prefix {
                    self.bind_pattern(item, &elem_ty, mutable, scope);
                }
                if let Some(rest_pat) = rest {
                    self.bind_pattern(rest_pat, &list_of(elem_ty.clone()), mutable, scope);
                }
                for item in suffix {
                    self.bind_pattern(item, &elem_ty, mutable, scope);
                }
            }
            _ => {}
        }
    }

    fn expression(&mut self, expression: &Expr, scope: &Scope) -> TypeSet {
        self.expression_with_expected(expression, None, scope)
    }

    fn check_lambda(
        &mut self,
        params: &[Parameter],
        return_type: Option<&TypeRef>,
        body: &LambdaBody,
        is_async: bool,
        expected: Option<&TypeSet>,
        scope: &Scope,
    ) -> TypeSet {
        let expected_fn = expected.and_then(TypeSet::function);
        let mut child = scope.clone();
        child.retain(|key, _| !key.starts_with("\0prop:"));
        let mut fixed_params = Vec::new();
        let mut min_arity = 0usize;
        let mut variadic = None;
        for (idx, parameter) in params.iter().enumerate() {
            let param_ty = if parameter.type_ref.is_some() {
                self.parameter_type(parameter)
            } else if let Some(exp_fn) = &expected_fn {
                if parameter.variadic {
                    exp_fn
                        .variadic
                        .clone()
                        .or_else(|| exp_fn.param_type_at(idx).cloned())
                        .unwrap_or_else(TypeSet::any)
                } else {
                    exp_fn
                        .param_type_at(idx)
                        .cloned()
                        .unwrap_or_else(TypeSet::any)
                }
            } else {
                TypeSet::any()
            };
            if let Some(default) = &parameter.default {
                let actual_default =
                    self.expression_with_expected(default, Some(&param_ty), &child);
                self.require(
                    &param_ty,
                    &actual_default,
                    &default.span,
                    format!("默认参数“{}”", parameter.name),
                );
            }
            if parameter.variadic {
                variadic = Some(param_ty.clone());
                child.insert(parameter.name.clone(), binding(list_of(param_ty), true));
            } else {
                if parameter.default.is_none() {
                    min_arity += 1;
                }
                fixed_params.push(param_ty.clone());
                child.insert(parameter.name.clone(), binding(param_ty, true));
            }
        }
        let declared_ret = return_type.map(|ty| self.type_set_from_ref(ty));
        let context_ret = expected_fn.as_ref().and_then(|exp_fn| {
            if is_async {
                let tasks: Vec<TypeSet> = exp_fn
                    .result
                    .variants
                    .iter()
                    .filter_map(|v| match v {
                        StaticType::Task(inner) => Some(inner.as_ref().clone()),
                        _ => None,
                    })
                    .collect();
                if tasks.is_empty() {
                    None
                } else {
                    let ty = TypeSet::union(tasks);
                    (!ty.is_any()).then_some(ty)
                }
            } else {
                (!exp_fn.result.is_any()).then(|| exp_fn.result.clone())
            }
        });
        let inner_result = match body {
            LambdaBody::Expr(expr) => {
                let hint = declared_ret.as_ref().or(context_ret.as_ref());
                let actual = self.expression_with_expected(expr, hint, &child);
                if let Some(expected) = &declared_ret {
                    self.require(expected, &actual, &expr.span, "归值".into());
                }
                declared_ret.unwrap_or(actual)
            }
            LambdaBody::Block(statements) => {
                let saved_returns = self.collected_returns.replace(Vec::new());
                self.check_scope(statements, child, declared_ret.as_ref());
                let collected = self.collected_returns.take().unwrap_or_default();
                self.collected_returns = saved_returns;
                if let Some(declared) = declared_ret {
                    declared
                } else if collected.is_empty() {
                    TypeSet::named("空")
                } else if branch_always_exits(statements) {
                    TypeSet::union(collected)
                } else {
                    let mut all = collected;
                    all.push(TypeSet::named("空"));
                    TypeSet::union(all)
                }
            }
        };
        let result = if is_async {
            task_of(inner_result)
        } else {
            inner_result
        };
        FunctionType {
            type_params: Vec::new(),
            params: fixed_params,
            min_arity,
            variadic,
            result,
        }
        .to_type_set()
    }

    fn expression_with_expected(
        &mut self,
        expression: &Expr,
        expected: Option<&TypeSet>,
        scope: &Scope,
    ) -> TypeSet {
        match &expression.kind {
            ExprKind::Literal(literal) => TypeSet::named(match literal {
                Literal::Int(_) => "整",
                Literal::Number(_) => "浮",
                Literal::String(_) => "文",
                Literal::Bool(_) => "理",
                Literal::Nil => "空",
            }),
            ExprKind::StringInterpolation(parts) => {
                for part in parts {
                    if let InterpolationPart::Expr(expr) = part {
                        self.expression(expr, scope);
                    }
                }
                TypeSet::named("文")
            }
            ExprKind::Lambda {
                params,
                return_type,
                body,
                is_async,
            } => self.check_lambda(
                params,
                return_type.as_ref(),
                body,
                *is_async,
                expected,
                scope,
            ),
            ExprKind::Match { subject, arms } => {
                self.check_match(subject, arms, true, expected, None, &expression.span, scope)
            }
            ExprKind::Variable(name) => {
                let ty = scope
                    .get(name)
                    .cloned()
                    .or_else(|| builtin(name))
                    .map_or_else(
                        || {
                            self.error(format!("未曾定义“{name}”"), expression.span.clone());
                            TypeSet::any()
                        },
                        |item| item.ty.clone(),
                    );
                self.instantiate_fn_from_expected(ty, expected, &expression.span)
            }
            ExprKind::This => scope
                .get("此")
                .map_or_else(TypeSet::any, |item| item.ty.clone()),
            ExprKind::Super { method } => {
                if self.current_method_static {
                    self.error("静法不可使用“父”", expression.span.clone());
                    return TypeSet::any();
                }
                let Some(class_name) = self.current_class.clone() else {
                    self.error("“父”只可用于类之法内", expression.span.clone());
                    return TypeSet::any();
                };
                let Some(parent) = self.class_parents.get(&class_name) else {
                    self.error("无父类之类不可使用“父”", expression.span.clone());
                    return TypeSet::any();
                };
                let Some(member) = self.member(parent, method).cloned() else {
                    self.error(
                        format!("父类“{parent}”无方法“{method}”"),
                        expression.span.clone(),
                    );
                    return TypeSet::any();
                };
                if member.function.is_none() || member.is_static {
                    self.error(
                        format!("父类成员“{method}”不是实例法"),
                        expression.span.clone(),
                    );
                }
                if member.visibility == Visibility::Private && member.owner != class_name {
                    self.error(
                        format!("父类私法“{method}”不可由子类调用"),
                        expression.span.clone(),
                    );
                }
                member_type(&member)
            }
            ExprKind::List(items) => {
                let exp_elem = expected.and_then(expected_list_element);
                if items.is_empty() {
                    list_of(exp_elem.unwrap_or_else(TypeSet::any))
                } else {
                    let item_types: Vec<TypeSet> = items
                        .iter()
                        .map(|item| self.expression_with_expected(item, exp_elem.as_ref(), scope))
                        .collect();
                    if let Some(target) = exp_elem
                        && !target.is_any()
                        && item_types
                            .iter()
                            .all(|ty| self.type_set_accepts(&target, ty))
                    {
                        list_of(target)
                    } else {
                        list_of(TypeSet::union(item_types))
                    }
                }
            }
            ExprKind::Tuple(items) => {
                let exp_items = expected.and_then(|exp| expected_tuple_items(exp, items.len()));
                TypeSet::single(StaticType::Tuple(
                    items
                        .iter()
                        .enumerate()
                        .map(|(idx, item)| {
                            let hint = exp_items.as_ref().and_then(|v| v.get(idx));
                            self.expression_with_expected(item, hint, scope)
                        })
                        .collect(),
                ))
            }
            ExprKind::Map(entries) => {
                let exp_kv = expected.and_then(expected_map_kv);
                if entries.is_empty() {
                    match exp_kv {
                        Some((ek, ev)) => map_of(ek, ev),
                        None => map_of(TypeSet::any(), TypeSet::any()),
                    }
                } else {
                    let (exp_k, exp_v) = match &exp_kv {
                        Some((k, v)) => (Some(k), Some(v)),
                        None => (None, None),
                    };
                    let (keys, values): (Vec<_>, Vec<_>) = entries
                        .iter()
                        .map(|(key, value)| {
                            (
                                self.expression_with_expected(key, exp_k, scope),
                                self.expression_with_expected(value, exp_v, scope),
                            )
                        })
                        .unzip();
                    let final_k = match &exp_kv {
                        Some((ek, _))
                            if !ek.is_any()
                                && keys.iter().all(|k| self.type_set_accepts(ek, k)) =>
                        {
                            ek.clone()
                        }
                        _ => TypeSet::union(keys),
                    };
                    let final_v = match &exp_kv {
                        Some((_, ev))
                            if !ev.is_any()
                                && values.iter().all(|v| self.type_set_accepts(ev, v)) =>
                        {
                            ev.clone()
                        }
                        _ => TypeSet::union(values),
                    };
                    map_of(final_k, final_v)
                }
            }
            ExprKind::Unary { operator, right } => {
                let right_type = self.expression(right, scope);
                if matches!(operator, TokenKind::Minus) {
                    self.require(
                        &TypeSet::named("数"),
                        &right_type,
                        &right.span,
                        "求负".into(),
                    );
                    if right_type.is_any() {
                        TypeSet::named("数")
                    } else if right_type.contains("整") && !right_type.contains("浮") {
                        TypeSet::named("整")
                    } else if right_type.contains("浮") && !right_type.contains("整") {
                        TypeSet::named("浮")
                    } else {
                        TypeSet::named("数")
                    }
                } else if matches!(operator, TokenKind::Tilde) {
                    self.require_int_compatible(&right_type, &right.span, "按位取反");
                    TypeSet::named("整")
                } else {
                    TypeSet::named("理")
                }
            }
            ExprKind::Binary {
                left,
                operator,
                right,
            } => {
                let left_type = self.expression(left, scope);
                if matches!(operator, TokenKind::And | TokenKind::Or) {
                    let mut right_scope = scope.clone();
                    self.narrow_condition(
                        left,
                        &mut right_scope,
                        matches!(operator, TokenKind::And),
                    );
                    let right_type = self.expression(right, &right_scope);
                    return TypeSet::union(vec![left_type, right_type]);
                }
                let right_type = self.expression(right, scope);
                match operator {
                    TokenKind::Plus => {
                        let both_num = left_type.contains("数") && right_type.contains("数");
                        let both_str = left_type.contains("文") && right_type.contains("文");
                        if !both_num && !both_str {
                            self.error(
                                format!("不可以{} 与 {} 相加", left_type, right_type),
                                expression.span.clone(),
                            );
                            TypeSet::any()
                        } else if both_num && !both_str {
                            numeric_result_type(&left_type, &right_type)
                        } else if both_str && !both_num {
                            TypeSet::named("文")
                        } else {
                            TypeSet::union(vec![
                                numeric_result_type(&left_type, &right_type),
                                TypeSet::named("文"),
                            ])
                        }
                    }
                    TokenKind::Minus | TokenKind::Star | TokenKind::Percent => {
                        let number = TypeSet::named("数");
                        self.require(&number, &left_type, &left.span, "算术左值".into());
                        self.require(&number, &right_type, &right.span, "算术右值".into());
                        numeric_result_type(&left_type, &right_type)
                    }
                    TokenKind::Slash => {
                        let number = TypeSet::named("数");
                        self.require(&number, &left_type, &left.span, "算术左值".into());
                        self.require(&number, &right_type, &right.span, "算术右值".into());
                        TypeSet::named("浮")
                    }
                    TokenKind::FloorDiv => {
                        self.require_int_compatible(&left_type, &left.span, "整除左值");
                        self.require_int_compatible(&right_type, &right.span, "整除右值");
                        TypeSet::named("整")
                    }
                    TokenKind::Ampersand
                    | TokenKind::Pipe
                    | TokenKind::Caret
                    | TokenKind::LessLess
                    | TokenKind::GreaterGreater
                    | TokenKind::GreaterGreaterGreater => {
                        self.require_int_compatible(&left_type, &left.span, "位运算左值");
                        self.require_int_compatible(&right_type, &right.span, "位运算右值");
                        TypeSet::named("整")
                    }
                    TokenKind::Greater
                    | TokenKind::GreaterEqual
                    | TokenKind::Less
                    | TokenKind::LessEqual => {
                        let number = TypeSet::named("数");
                        self.require(&number, &left_type, &left.span, "比较左值".into());
                        self.require(&number, &right_type, &right.span, "比较右值".into());
                        TypeSet::named("理")
                    }
                    _ => TypeSet::named("理"),
                }
            }
            ExprKind::TypeTest { value, type_ref } => {
                self.expression(value, scope);
                self.type_set_from_ref_allowing_bare(type_ref);
                TypeSet::named("理")
            }
            ExprKind::TypeApply { target, type_args } => {
                let resolved_args: Vec<TypeSet> = type_args
                    .iter()
                    .map(|arg| self.type_set_from_ref(arg))
                    .collect();
                let target_type = self.expression(target, scope);
                let target_fn = if let ExprKind::Variable(name) = &target.kind {
                    scope
                        .get(name)
                        .and_then(|b| b.function.clone())
                        .or_else(|| target_type.function())
                } else {
                    target_type.function()
                };
                if let Some(function) = target_fn {
                    return self
                        .instantiate_function_explicit(&function, &resolved_args, &expression.span)
                        .to_type_set();
                }
                if let Some((enum_id, _)) = self.enum_id_for_expr(target, scope) {
                    if let Some(info) = self.enums.get(&enum_id).cloned() {
                        if info.type_params.len() != resolved_args.len() {
                            self.error(
                                format!(
                                    "泛型枚举“{}”需要 {} 个类型实参，实给 {} 个",
                                    enum_id.name,
                                    info.type_params.len(),
                                    resolved_args.len()
                                ),
                                expression.span.clone(),
                            );
                        } else {
                            for (tp, arg_ty) in info.type_params.iter().zip(&resolved_args) {
                                self.verify_type_param_bounds(tp, arg_ty, &expression.span);
                            }
                        }
                    }
                    return TypeSet::named("枚");
                }
                target_type
            }
            ExprKind::Call { callee, arguments } => {
                let callee_type = self.expression(callee, scope);
                let builtin_name = if let ExprKind::Variable(name) = &callee.kind {
                    Some(name.as_str())
                } else {
                    None
                };
                let scoped = builtin_name.and_then(|name| scope.get(name).cloned());
                if scoped.is_none()
                    && let Some(scheme) = builtin_name.and_then(builtin_scheme)
                {
                    return self.check_builtin_call(
                        &scheme,
                        arguments,
                        expected,
                        &expression.span,
                        scope,
                    );
                }
                let function = if let Some(binding) = scoped {
                    binding.function
                } else {
                    callee_type.function()
                };
                if let Some(function) = function {
                    self.check_function_call(
                        &function,
                        arguments,
                        expected,
                        &expression.span,
                        scope,
                    )
                } else {
                    for argument in arguments {
                        self.expression(argument, scope);
                    }
                    TypeSet::any()
                }
            }
            ExprKind::Await { task } => {
                let task_type = self.expression(task, scope);
                let results = task_type
                    .variants
                    .iter()
                    .filter_map(|variant| match variant {
                        StaticType::Task(result) => Some(result.as_ref().clone()),
                        StaticType::Any => Some(TypeSet::any()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                if results.is_empty() {
                    self.error(format!("“候”须收任务，实为 {task_type}"), task.span.clone());
                    TypeSet::any()
                } else {
                    TypeSet::union(results)
                }
            }
            ExprKind::Get { object, name } => {
                if let Some(module) = Self::module_summary_for_expr(object, scope) {
                    self.expression(object, scope);
                    if let Some(symbol) = module.exports.get(name) {
                        return exported_symbol_type(symbol);
                    }
                    self.error(
                        format!("模块“{}”未公开“{name}”", module.module_id),
                        expression.span.clone(),
                    );
                    return TypeSet::any();
                }
                if let Some((enum_id, explicit_args)) = self.enum_id_for_expr(object, scope) {
                    let _ = self.expression(object, scope);
                    return self.check_enum_static_get(
                        &enum_id,
                        explicit_args.as_deref(),
                        name,
                        expected,
                        &expression.span,
                    );
                }
                let object_type = self.expression(object, scope);
                let static_class = self.class_id_for_expr(object, scope);
                let mut results = Vec::new();
                if let Some(class_id) = &static_class {
                    if let Some(member) = self.member(class_id, name).cloned() {
                        if !member.is_static {
                            self.error(format!("成员“{name}”不是静成员"), expression.span.clone());
                        }
                        if member.visibility == Visibility::Private
                            && self.current_class.as_ref() != Some(&member.owner)
                        {
                            self.error(
                                format!("私成员“{name}”不可从类外访问"),
                                expression.span.clone(),
                            );
                        }
                        results.push(member_type(&member));
                    } else if self.classes.contains_key(class_id) {
                        self.error(
                            format!("类“{}”无成员“{name}”", class_id.name),
                            expression.span.clone(),
                        );
                    }
                } else {
                    let has_any = object_type
                        .variants
                        .iter()
                        .any(|ty| matches!(ty, StaticType::Any));
                    for ty in &object_type.variants {
                        if let StaticType::GenericParam(param_name) = ty {
                            if let Some(bounds) = self
                                .active_type_param_bounds(param_name)
                                .map(|b| b.to_vec())
                            {
                                let mut found = false;
                                for bound_id in &bounds {
                                    if let Some(protocol) = self.protocols.get(bound_id).cloned()
                                        && let Some(member) = protocol
                                            .fields
                                            .get(name)
                                            .or_else(|| protocol.methods.get(name))
                                    {
                                        results.push(member_type(member));
                                        found = true;
                                        break;
                                    }
                                }
                                if !found && !has_any {
                                    self.error(
                                        format!("泛型参数“{param_name}”的协约束未提供成员“{name}”"),
                                        expression.span.clone(),
                                    );
                                }
                            }
                            continue;
                        }
                        let StaticType::Named(NamedType::Declared(type_id, type_args)) = ty else {
                            continue;
                        };
                        if type_id.kind == TypeDeclarationKind::Enum {
                            if let Some(info) = self.enums.get(type_id).cloned() {
                                if let Some(member) = info.methods.get(name) {
                                    if member.is_static {
                                        self.error(
                                            format!("成员“{name}”乃静成员"),
                                            expression.span.clone(),
                                        );
                                    }
                                    if member.visibility == Visibility::Private
                                        && self.current_class.as_ref() != Some(&member.owner)
                                    {
                                        self.error(
                                            format!("私成员“{name}”不可从枚外访问"),
                                            expression.span.clone(),
                                        );
                                    }
                                    let subst = build_generic_subst(&info.type_params, type_args);
                                    results.push(substitute_generic_params(
                                        &member_type(member),
                                        &subst,
                                    ));
                                } else if !has_any {
                                    self.error(
                                        format!("枚“{}”无成员“{name}”", type_id.name),
                                        expression.span.clone(),
                                    );
                                }
                            }
                            continue;
                        }
                        if let Some(member) = self.member(type_id, name).cloned() {
                            if member.is_static {
                                self.error(
                                    format!("成员“{name}”乃静成员"),
                                    expression.span.clone(),
                                );
                            }
                            if member.visibility == Visibility::Private
                                && self.current_class.as_ref() != Some(&member.owner)
                            {
                                self.error(
                                    format!("私成员“{name}”不可从类外访问"),
                                    expression.span.clone(),
                                );
                            }
                            let mut ty = member_type(&member);
                            if !type_args.is_empty()
                                && let Some(tp) = self.class_type_params.get(type_id)
                            {
                                let subst = build_generic_subst(tp, type_args);
                                ty = substitute_generic_params(&ty, &subst);
                            }
                            results.push(ty);
                        } else if let Some(protocol) = self.protocols.get(type_id).cloned() {
                            if let Some(member) = protocol
                                .fields
                                .get(name)
                                .or_else(|| protocol.methods.get(name))
                            {
                                let mut ty = member_type(member);
                                if !type_args.is_empty()
                                    && let Some(tp) = self.protocol_type_params.get(type_id)
                                {
                                    let subst = build_generic_subst(tp, type_args);
                                    ty = substitute_generic_params(&ty, &subst);
                                }
                                results.push(ty);
                            } else if !has_any {
                                self.error(
                                    format!("协“{}”无成员“{name}”", type_id.name),
                                    expression.span.clone(),
                                );
                            }
                        } else if !has_any && self.classes.contains_key(type_id) {
                            self.error(
                                format!("类“{}”无成员“{name}”", type_id.name),
                                expression.span.clone(),
                            );
                        }
                    }
                }
                if let Some(prop_key) = property_narrow_key(expression)
                    && let Some(narrowed) = scope.get(&prop_key)
                {
                    return narrowed.ty.clone();
                }
                if results.is_empty() {
                    TypeSet::any()
                } else {
                    TypeSet::union(results)
                }
            }
            ExprKind::Index { object, index } => {
                let object_type = self.expression(object, scope);
                let index_type = self.expression(index, scope);
                let mut results = Vec::new();
                let mut expected_indices = Vec::new();
                let mut has_any_object = false;
                let mut has_non_indexable = false;
                for ty in &object_type.variants {
                    match ty {
                        StaticType::Any => {
                            has_any_object = true;
                            results.push(TypeSet::any());
                            expected_indices.push(TypeSet::any());
                        }
                        StaticType::List(element) | StaticType::ReadOnlyList(element) => {
                            results.push(element.as_ref().clone());
                            expected_indices.push(TypeSet::named("数"));
                        }
                        StaticType::Tuple(items) => {
                            expected_indices.push(TypeSet::named("数"));
                            if let ExprKind::Literal(Literal::Int(number)) = &index.kind
                                && *number >= 0
                            {
                                if let Some(item) = items.get(*number as usize) {
                                    results.push(item.clone());
                                }
                            } else if let ExprKind::Literal(Literal::Number(number)) = &index.kind
                                && *number >= 0.0
                                && number.fract() == 0.0
                            {
                                if let Some(item) = items.get(*number as usize) {
                                    results.push(item.clone());
                                }
                            } else {
                                results.extend(items.iter().cloned());
                            }
                        }
                        StaticType::Map(key_ty, value) => {
                            expected_indices.push(key_ty.as_ref().clone());
                            results.push(value.as_ref().clone());
                        }
                        StaticType::Named(NamedType::Builtin(name)) if name == "文" => {
                            expected_indices.push(TypeSet::named("数"));
                            results.push(TypeSet::named("文"));
                        }
                        StaticType::Named(NamedType::Builtin(name))
                            if name == "列" || name == "只读列" || name == "元" =>
                        {
                            expected_indices.push(TypeSet::named("数"));
                            results.push(TypeSet::any());
                        }
                        StaticType::Named(NamedType::Builtin(name)) if name == "典" => {
                            expected_indices.push(TypeSet::any());
                            results.push(TypeSet::any());
                        }
                        _ => {
                            has_non_indexable = true;
                            results.push(TypeSet::any());
                        }
                    }
                }
                if !has_any_object {
                    if expected_indices.is_empty() && has_non_indexable {
                        self.error(
                            format!("不可对 {object_type} 使用下标"),
                            expression.span.clone(),
                        );
                    } else if !expected_indices.is_empty() {
                        let expected_index = TypeSet::union(expected_indices);
                        self.require(&expected_index, &index_type, &index.span, "下标".into());
                    }
                }
                if results.is_empty() {
                    TypeSet::any()
                } else {
                    TypeSet::union(results)
                }
            }
            ExprKind::Slice { object, start, end } => {
                let ty = self.expression(object, scope);
                let number = TypeSet::named("数");
                if let Some(start) = start {
                    let start_ty = self.expression(start, scope);
                    self.require(&number, &start_ty, &start.span, "切片起点".into());
                }
                if let Some(end) = end {
                    let end_ty = self.expression(end, scope);
                    self.require(&number, &end_ty, &end.span, "切片终点".into());
                }
                let has_any = ty.variants.iter().any(|v| matches!(v, StaticType::Any));
                let has_sliceable = ty.variants.iter().any(|v| {
                    matches!(
                        v,
                        StaticType::List(_) | StaticType::ReadOnlyList(_) | StaticType::Tuple(_)
                    ) || matches!(
                        v,
                        StaticType::Named(NamedType::Builtin(name))
                            if matches!(name.as_str(), "文" | "列" | "只读列" | "元")
                    )
                });
                if !has_any && !has_sliceable && !ty.variants.is_empty() {
                    self.error(format!("不可对 {ty} 切片"), expression.span.clone());
                }
                ty
            }
        }
    }

    fn module_summary_for_expr(expression: &Expr, scope: &Scope) -> Option<ModuleSummary> {
        match &expression.kind {
            ExprKind::Variable(name) => scope.get(name)?.module.clone(),
            ExprKind::Get { object, name } => {
                let module = Self::module_summary_for_expr(object, scope)?;
                match module.exports.get(name)? {
                    ExportedSymbol::Module { summary, .. } => Some(summary.as_ref().clone()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn class_id_for_expr(&self, expression: &Expr, scope: &Scope) -> Option<TypeId> {
        match &expression.kind {
            ExprKind::Variable(name) => scope.get(name)?.class_id.clone(),
            ExprKind::Get { object, name } => {
                let module = Self::module_summary_for_expr(object, scope)?;
                match module.exports.get(name)? {
                    ExportedSymbol::Class { type_id, .. } => Some(type_id.clone()),
                    _ => None,
                }
            }
            ExprKind::TypeApply { target, .. } => self.class_id_for_expr(target, scope),
            _ => None,
        }
    }

    fn enum_id_for_expr(
        &mut self,
        expression: &Expr,
        scope: &Scope,
    ) -> Option<(TypeId, Option<Vec<TypeSet>>)> {
        match &expression.kind {
            ExprKind::Variable(name) => Some((scope.get(name)?.enum_id.clone()?, None)),
            ExprKind::Get { object, name } => {
                let module = Self::module_summary_for_expr(object, scope)?;
                match module.exports.get(name)? {
                    ExportedSymbol::Enum { type_id, .. } => Some((type_id.clone(), None)),
                    _ => None,
                }
            }
            ExprKind::TypeApply { target, type_args } => {
                let (enum_id, _) = self.enum_id_for_expr(target, scope)?;
                let resolved: Vec<TypeSet> = type_args
                    .iter()
                    .map(|arg| self.type_set_from_ref(arg))
                    .collect();
                Some((enum_id, Some(resolved)))
            }
            _ => None,
        }
    }

    fn check_enum_static_get(
        &mut self,
        enum_id: &TypeId,
        explicit_args: Option<&[TypeSet]>,
        name: &str,
        expected: Option<&TypeSet>,
        span: &Span,
    ) -> TypeSet {
        let Some(info) = self.enums.get(enum_id).cloned() else {
            return TypeSet::any();
        };
        if let Some(variant) = info.variants.iter().find(|v| v.name == name) {
            let result_args: Vec<TypeSet> = if let Some(args) = explicit_args {
                args.to_vec()
            } else if variant.field_types.is_empty() {
                // Unit variant: infer generic args from expected type if available.
                expected
                    .and_then(|exp| {
                        exp.variants.iter().find_map(|ty| match ty {
                            StaticType::Named(NamedType::Declared(id, args))
                                if id == enum_id && args.len() == info.type_params.len() =>
                            {
                                Some(args.clone())
                            }
                            _ => None,
                        })
                    })
                    .unwrap_or_else(|| vec![TypeSet::any(); info.type_params.len()])
            } else {
                info.type_params
                    .iter()
                    .map(|tp| TypeSet::generic_param(&tp.name))
                    .collect()
            };
            if variant.field_types.is_empty() {
                return TypeSet::declared_generic(enum_id.clone(), result_args);
            }
            if let Some(args) = explicit_args {
                let subst = build_generic_subst(&info.type_params, args);
                let params: Vec<TypeSet> = variant
                    .field_types
                    .iter()
                    .map(|ty| substitute_generic_params(ty, &subst))
                    .collect();
                return FunctionType::fixed(
                    params,
                    TypeSet::declared_generic(enum_id.clone(), args.to_vec()),
                )
                .to_type_set();
            }
            let mut ctor = FunctionType::fixed(
                variant.field_types.clone(),
                TypeSet::declared_generic(enum_id.clone(), result_args),
            );
            ctor.type_params = info.type_params.clone();
            return self.instantiate_fn_from_expected(ctor.to_type_set(), expected, span);
        }
        if let Some(member) = info.methods.get(name) {
            if !member.is_static {
                self.error(format!("成员“{name}”不是静成员"), span.clone());
            }
            if member.visibility == Visibility::Private
                && self.current_class.as_ref() != Some(&member.owner)
            {
                self.error(format!("私成员“{name}”不可从枚外访问"), span.clone());
            }
            let mut ty = member_type(member);
            if let Some(args) = explicit_args {
                let subst = build_generic_subst(&info.type_params, args);
                ty = substitute_generic_params(&ty, &subst);
            }
            return ty;
        }
        self.error(
            format!("枚“{}”无变体或静成员“{name}”", enum_id.name),
            span.clone(),
        );
        TypeSet::any()
    }

    fn instantiate_fn_from_expected(
        &mut self,
        ty: TypeSet,
        expected: Option<&TypeSet>,
        span: &Span,
    ) -> TypeSet {
        let Some(exp) = expected else {
            return ty;
        };
        let Some(exp_fn) = exp.variants.iter().find_map(|v| match v {
            StaticType::Function(f) => Some(f),
            _ => None,
        }) else {
            return ty;
        };
        let mut out = Vec::with_capacity(ty.variants.len());
        for variant in ty.variants {
            if let StaticType::Function(ref func) = variant
                && !func.type_params.is_empty()
                && func.accepts_arity(exp_fn.params.len())
            {
                let mut rename_map = BTreeMap::new();
                for (i, tp) in func.type_params.iter().enumerate() {
                    rename_map.insert(tp.name.clone(), TypeSet::type_var(format!("__inst_{i}")));
                }
                let mut bindings: BTreeMap<String, TypeVarBinding> = BTreeMap::new();
                for (idx, exp_param) in exp_fn.params.iter().enumerate() {
                    if let Some(pat_param) = func.param_type_at(idx) {
                        let pat_tv = substitute_generic_params(pat_param, &rename_map);
                        if !exp_param.is_any() {
                            bind_type_vars(&pat_tv, exp_param, &mut bindings, true, false);
                        }
                    }
                }
                if !exp_fn.result.is_any() {
                    let res_tv = substitute_generic_params(&func.result, &rename_map);
                    bind_type_vars(&res_tv, &exp_fn.result, &mut bindings, true, false);
                }
                if !bindings.is_empty() {
                    let mut subst = BTreeMap::new();
                    let mut remaining_params = Vec::new();
                    for (i, tp) in func.type_params.iter().enumerate() {
                        let fresh = format!("__inst_{i}");
                        if let Some(bound) = bindings.get(&fresh) {
                            self.verify_type_param_bounds(tp, &bound.ty, span);
                            subst.insert(tp.name.clone(), bound.ty.clone());
                        } else {
                            remaining_params.push(tp.clone());
                        }
                    }
                    let instantiated = FunctionType {
                        type_params: remaining_params,
                        params: func
                            .params
                            .iter()
                            .map(|p| substitute_generic_params(p, &subst))
                            .collect(),
                        min_arity: func.min_arity,
                        variadic: func
                            .variadic
                            .as_ref()
                            .map(|v| substitute_generic_params(v, &subst)),
                        result: substitute_generic_params(&func.result, &subst),
                    };
                    out.push(instantiated.to_type_set());
                    continue;
                }
            }
            out.push(TypeSet::single(variant));
        }
        TypeSet::union(out)
    }

    fn instantiate_function_explicit(
        &mut self,
        function: &FunctionType,
        type_args: &[TypeSet],
        span: &Span,
    ) -> FunctionType {
        if function.type_params.len() != type_args.len() {
            self.error(
                format!(
                    "泛型调用需要 {} 个类型实参，实给 {} 个",
                    function.type_params.len(),
                    type_args.len()
                ),
                span.clone(),
            );
        } else {
            for (tp, arg_ty) in function.type_params.iter().zip(type_args) {
                self.verify_type_param_bounds(tp, arg_ty, span);
            }
        }
        let subst = build_generic_subst(&function.type_params, type_args);
        FunctionType {
            type_params: Vec::new(),
            params: function
                .params
                .iter()
                .map(|p| substitute_generic_params(p, &subst))
                .collect(),
            min_arity: function.min_arity,
            variadic: function
                .variadic
                .as_ref()
                .map(|v| substitute_generic_params(v, &subst)),
            result: substitute_generic_params(&function.result, &subst),
        }
    }

    fn check_function_call(
        &mut self,
        function: &FunctionType,
        arguments: &[Expr],
        expected_return: Option<&TypeSet>,
        span: &Span,
        scope: &Scope,
    ) -> TypeSet {
        if !function.accepts_arity(arguments.len()) {
            self.error(
                format!(
                    "调用须给 {} 个参数，实给 {} 个",
                    function.arity_description(),
                    arguments.len()
                ),
                span.clone(),
            );
        }
        if function.type_params.is_empty() {
            for (idx, argument) in arguments.iter().enumerate() {
                if let Some(expected) = function.param_type_at(idx) {
                    let actual = self.expression_with_expected(argument, Some(expected), scope);
                    self.require(expected, &actual, &argument.span, "参数".into());
                } else {
                    self.expression(argument, scope);
                }
            }
            return function.result.clone();
        }
        // Generic call inference: convert GenericParams owned by this call into unification TypeVars.
        let owned_names: HashSet<String> = function
            .type_params
            .iter()
            .map(|tp| tp.name.clone())
            .collect();
        let param_patterns: Vec<TypeSet> = function
            .params
            .iter()
            .map(|p| generic_params_to_type_vars(p, &owned_names))
            .collect();
        let variadic_pattern = function
            .variadic
            .as_ref()
            .map(|v| generic_params_to_type_vars(v, &owned_names));
        let result_pattern = generic_params_to_type_vars(&function.result, &owned_names);

        let mut bindings: BTreeMap<String, TypeVarBinding> = BTreeMap::new();
        if let Some(exp_ret) = expected_return {
            bind_type_vars(&result_pattern, exp_ret, &mut bindings, true, false);
        }

        let mut actuals = vec![TypeSet::any(); arguments.len()];
        // Pass 1: non-lambda arguments.
        for (idx, argument) in arguments.iter().enumerate() {
            if !matches!(argument.kind, ExprKind::Lambda { .. }) {
                let resolved_so_far: BTreeMap<String, TypeSet> = bindings
                    .iter()
                    .map(|(k, b)| (k.clone(), b.ty.clone()))
                    .collect();
                let exp_arg = param_patterns
                    .get(idx)
                    .or(variadic_pattern.as_ref())
                    .map(|pat| substitute_type_vars(pat, &resolved_so_far));
                let actual = self.expression_with_expected(argument, exp_arg.as_ref(), scope);
                if let Some(pattern) = param_patterns.get(idx).or(variadic_pattern.as_ref()) {
                    bind_type_vars(pattern, &actual, &mut bindings, true, false);
                }
                actuals[idx] = actual;
            }
        }
        // Pass 2: lambda arguments with inferred expected types.
        for (idx, argument) in arguments.iter().enumerate() {
            if matches!(argument.kind, ExprKind::Lambda { .. }) {
                let resolved_so_far: BTreeMap<String, TypeSet> = bindings
                    .iter()
                    .map(|(k, b)| (k.clone(), b.ty.clone()))
                    .collect();
                let exp_arg = param_patterns
                    .get(idx)
                    .or(variadic_pattern.as_ref())
                    .map(|pat| substitute_type_vars(pat, &resolved_so_far));
                let actual = self.expression_with_expected(argument, exp_arg.as_ref(), scope);
                if let Some(pattern) = param_patterns.get(idx).or(variadic_pattern.as_ref()) {
                    bind_type_vars(pattern, &actual, &mut bindings, true, false);
                }
                actuals[idx] = actual;
            }
        }
        let resolved: BTreeMap<String, TypeSet> =
            bindings.into_iter().map(|(name, b)| (name, b.ty)).collect();
        for tp in &function.type_params {
            if let Some(bound_ty) = resolved.get(&tp.name) {
                self.verify_type_param_bounds(tp, bound_ty, span);
            }
        }
        for (idx, (argument, actual)) in arguments.iter().zip(&actuals).enumerate() {
            if let Some(pattern) = param_patterns.get(idx).or(variadic_pattern.as_ref()) {
                let expected_ty = substitute_type_vars(pattern, &resolved);
                self.require(&expected_ty, actual, &argument.span, "参数".into());
            }
        }
        substitute_type_vars(&result_pattern, &resolved)
    }

    fn load_module_summary(
        &mut self,
        requested: &str,
        import_span: &Span,
    ) -> Option<ModuleSummary> {
        if let Err(error) = crate::package::validate_portable_path_text(requested) {
            self.package_path_error(error, import_span.clone());
            return None;
        }
        if let Some(name) = requested.strip_prefix("标准:") {
            return standard_module_shape(name)
                .map(|shape| standard_summary(name, shape, import_span))
                .or_else(|| {
                    self.error(format!("未有标准模块“{name}”"), import_span.clone());
                    None
                });
        }
        let current_dir = self.current_dir.clone()?;
        let (joined, package_import) = if let Some(name) = requested.strip_prefix("包:") {
            match crate::package::resolve_dependency_scoped_with_opened_capabilities(
                &self.package_module_roots,
                self.package_root.as_deref(),
                &current_dir,
                name,
            ) {
                Ok((dependency, capabilities)) => {
                    if let Err(error) = capabilities.extend(&mut self.package_module_roots) {
                        self.package_path_error(error, import_span.clone());
                        return None;
                    }
                    (dependency.entry, true)
                }
                Err(error) => {
                    self.coded_error(
                        error.code(),
                        format!("{}：{}", error.path.display(), error.diagnostic_message()),
                        import_span.clone(),
                    );
                    return None;
                }
            }
        } else {
            let requested = Path::new(requested);
            if requested.is_absolute() {
                (requested.to_path_buf(), false)
            } else {
                (current_dir.join(requested), false)
            }
        };
        if !package_import
            && self.package_module_roots.matching_root(&joined).is_none()
            && let Some(permissions) = &self.permissions
            && let Err(error) = permissions.check_file(&joined)
        {
            self.error(error.to_string(), import_span.clone());
            return None;
        }
        let (resolved, authority) = match self.package_module_roots.resolve_import_file(
            &current_dir,
            &joined,
            package_import,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                self.coded_error(
                    error.code(),
                    format!("{}：{}", error.path.display(), error.diagnostic_message()),
                    import_span.clone(),
                );
                return None;
            }
        };
        let canonical = resolved.path().to_path_buf();
        if let Some(permissions) = &self.permissions
            && let Err(error) = permissions.check_file(&canonical)
            && !authority.is_verified()
        {
            self.error(error.to_string(), import_span.clone());
            return None;
        }
        if let Some(summary) = self.module_cache.get(&canonical).cloned() {
            if let Some(digest) = self.module_digests.get(&canonical).cloned() {
                self.record_dependency(requested, &canonical, digest);
            }
            return Some(summary);
        }
        if let Some(cycle_start) = self
            .loading_modules
            .iter()
            .position(|loading| loading == &canonical)
        {
            let mut chain = self.loading_modules[cycle_start..]
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            chain.push(canonical.display().to_string());
            self.error(
                format!("模块类型检查循环相引：{}", chain.join(" → ")),
                import_span.clone(),
            );
            return None;
        }
        let resolved = match resolved.open() {
            Ok(resolved) => resolved,
            Err(error) => {
                self.coded_error(
                    error.code(),
                    format!("{}：{}", error.path.display(), error.diagnostic_message()),
                    import_span.clone(),
                );
                return None;
            }
        };
        let source = match crate::package::read_resolved_module_source_snapshot(resolved) {
            Ok(source) => source,
            Err(error) => {
                self.coded_error(
                    error.code(),
                    format!("{}：{}", error.path.display(), error.diagnostic_message()),
                    import_span.clone(),
                );
                return None;
            }
        };
        let source_sha256 = summary_cache::sha256_str(&source);

        if let Some(cache_root) = self.cache_root.as_deref()
            && let Some(entry) = summary_cache::load_entry(cache_root, &canonical, &source_sha256)
        {
            let errors_before = self.errors.len();
            self.loading_modules.push(canonical.clone());
            self.dep_stack.push(Vec::new());
            let previous_dir = self.current_dir.replace(
                canonical
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf(),
            );
            let mut all_deps_valid = true;
            for dep in &entry.dependencies {
                if dep.requested.starts_with("标准:") {
                    continue;
                }
                let loaded = self.load_module_summary(&dep.requested, import_span);
                let valid = self.errors.len() == errors_before
                    && loaded
                        .as_ref()
                        .and_then(|summary| summary.source_path.as_deref())
                        == Some(dep.canonical_path.as_path())
                    && self
                        .module_digests
                        .get(&dep.canonical_path)
                        .map(String::as_str)
                        == Some(dep.summary_sha256.as_str());
                if !valid {
                    all_deps_valid = false;
                    break;
                }
            }
            self.current_dir = previous_dir;
            self.dep_stack.pop();
            self.loading_modules.pop();

            if all_deps_valid {
                let source_file = SourceFile::new(canonical.display().to_string(), source);
                let summary = entry.summary.to_summary(Some(source_file));
                self.hydrate_summary_types(&summary);
                self.module_cache.insert(canonical.clone(), summary.clone());
                self.module_digests
                    .insert(canonical.clone(), entry.summary_sha256.clone());
                self.record_dependency(requested, &canonical, entry.summary_sha256);
                #[cfg(test)]
                {
                    self.disk_cache_hits += 1;
                }
                return Some(summary);
            }
            // Any failed or changed dependency falls back to fresh checking with exact spans.
            self.errors.truncate(errors_before);
        }

        #[cfg(test)]
        {
            self.disk_cache_misses += 1;
        }
        let tokens = match crate::lexer::scan_named(&source, canonical.display().to_string()) {
            Ok(tokens) => tokens,
            Err(error) => {
                self.error(error.message, error.span);
                return None;
            }
        };
        let statements = match crate::parser::parse(tokens) {
            Ok(statements) => statements,
            Err(error) => {
                self.error(error.message, error.span);
                return None;
            }
        };
        if let Err(error) = crate::resolver::resolve(&statements) {
            self.error(error.message, error.span);
            return None;
        }

        let errors_before = self.errors.len();
        self.loading_modules.push(canonical.clone());
        self.dep_stack.push(Vec::new());
        let previous_dir = self.current_dir.replace(
            canonical
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
        );
        let summary = self.check_module(
            &statements,
            ModuleId::for_path(&canonical),
            Some(canonical.clone()),
        );
        self.current_dir = previous_dir;
        let dependencies = self.dep_stack.pop().unwrap_or_default();
        self.loading_modules.pop();

        if let Some(cached_summary) = CachedModuleSummary::from_summary(&summary)
            && let Some(summary_sha256) = cached_summary.digest()
        {
            if self.errors.len() == errors_before
                && let Some(cache_root) = self.cache_root.as_deref()
            {
                summary_cache::save_entry(
                    cache_root,
                    &canonical,
                    source_sha256,
                    summary_sha256.clone(),
                    dependencies,
                    cached_summary,
                );
            }
            self.module_digests
                .insert(canonical.clone(), summary_sha256.clone());
            self.record_dependency(requested, &canonical, summary_sha256);
        }
        self.module_cache.insert(canonical, summary.clone());
        Some(summary)
    }

    fn record_dependency(&mut self, requested: &str, canonical: &Path, summary_sha256: String) {
        if let Some(deps) = self.dep_stack.last_mut() {
            if deps.iter().any(|existing| {
                existing.requested == requested && existing.canonical_path == canonical
            }) {
                return;
            }
            deps.push(CachedDependency {
                requested: requested.to_owned(),
                canonical_path: canonical.to_path_buf(),
                summary_sha256,
            });
        }
    }

    fn hydrate_summary_types(&mut self, summary: &ModuleSummary) {
        for symbol in summary.exports.values() {
            match symbol {
                ExportedSymbol::Class {
                    type_id,
                    type_params,
                    shape,
                    superclass,
                    protocols,
                    ..
                } => {
                    self.classes.insert(type_id.clone(), shape.clone());
                    self.class_type_params
                        .insert(type_id.clone(), type_params.clone());
                    if let Some(parent) = superclass {
                        self.class_parents.insert(type_id.clone(), parent.clone());
                    }
                    self.class_protocols
                        .insert(type_id.clone(), protocols.iter().cloned().collect());
                }
                ExportedSymbol::Enum { type_id, info, .. } => {
                    self.enums.insert(type_id.clone(), info.clone());
                }
                ExportedSymbol::Protocol {
                    type_id,
                    type_params,
                    shape,
                    ..
                } => {
                    self.protocols.insert(type_id.clone(), shape.clone());
                    self.protocol_type_params
                        .insert(type_id.clone(), type_params.clone());
                }
                ExportedSymbol::Module { summary, .. } => {
                    self.hydrate_summary_types(summary);
                }
                ExportedSymbol::Value { binding, .. } => {
                    if let Some(nested) = &binding.module {
                        self.hydrate_summary_types(nested);
                    }
                }
            }
        }
    }

    fn member(&self, type_id: &TypeId, member_name: &str) -> Option<&MemberType> {
        if let Some(shape) = self.classes.get(type_id)
            && let Some(member) = shape
                .fields
                .get(member_name)
                .or_else(|| shape.methods.get(member_name))
        {
            return Some(member);
        }
        if let Some(parent) = self.class_parents.get(type_id)
            && let Some(member) = self.member(parent, member_name)
        {
            return Some(member);
        }
        self.protocols.get(type_id).and_then(|shape| {
            shape
                .fields
                .get(member_name)
                .or_else(|| shape.methods.get(member_name))
        })
    }

    fn direct_member(&self, object: &Expr, name: &str, scope: &Scope) -> Option<MemberType> {
        if let ExprKind::Variable(object_name) = &object.kind
            && let Some(class_id) = scope
                .get(object_name)
                .and_then(|binding| binding.class_id.as_ref())
        {
            return self.member(class_id, name).cloned();
        }
        let type_id = match &object.kind {
            ExprKind::Variable(object_name) => scope.get(object_name).and_then(|binding| {
                binding.ty.variants.iter().find_map(|ty| match ty {
                    StaticType::Named(NamedType::Declared(type_id, _)) => Some(type_id.clone()),
                    _ => None,
                })
            }),
            ExprKind::This => self.current_class.clone(),
            _ => None,
        }?;
        self.member(&type_id, name).cloned()
    }

    fn inherited_member(&self, type_id: &TypeId, name: &str) -> Option<(bool, MemberType)> {
        if let Some(shape) = self.classes.get(type_id) {
            if let Some(field) = shape.fields.get(name) {
                return Some((false, field.clone()));
            }
            if let Some(method) = shape.methods.get(name) {
                return Some((true, method.clone()));
            }
        }
        self.class_parents
            .get(type_id)
            .and_then(|parent| self.inherited_member(parent, name))
    }

    fn verify_overrides(&mut self, class_id: &TypeId, superclass: &TypeId, span: &Span) {
        let Some(class) = self.classes.get(class_id).cloned() else {
            return;
        };
        for name in class.fields.keys() {
            if self.inherited_member(superclass, name).is_some() {
                self.error(
                    format!("类“{}”不可重声明继承成员“{name}”为域", class_id.name),
                    span.clone(),
                );
            }
        }
        for (name, method) in &class.methods {
            let Some((parent_is_method, inherited)) = self.inherited_member(superclass, name)
            else {
                continue;
            };
            if !parent_is_method {
                self.error(
                    format!("类“{}”不可将继承域“{name}”覆写为法", class_id.name),
                    span.clone(),
                );
                continue;
            }
            if method.is_static != inherited.is_static {
                self.error(
                    format!("覆写法“{name}”不可改变静法/实例法属性"),
                    span.clone(),
                );
            }
            if name == "初始化" {
                continue;
            }
            if inherited.visibility == Visibility::Public
                && method.visibility == Visibility::Private
            {
                self.error(format!("覆写法“{name}”不可收窄为私有"), span.clone());
            }
            if method.function != inherited.function {
                self.error(
                    format!("覆写法“{name}”之参数或归值须与父类签名一致"),
                    span.clone(),
                );
            }
        }
    }

    fn verify_protocols(&mut self, class_id: &TypeId, protocols: &[TypeId], span: &Span) {
        let Some(class) = self.classes.get(class_id).cloned() else {
            return;
        };
        for protocol_id in protocols {
            let Some(protocol) = self.protocols.get(protocol_id).cloned() else {
                self.error(format!("未声明协“{protocol_id}”"), span.clone());
                continue;
            };
            for (name, required) in protocol.fields.iter().chain(&protocol.methods) {
                let actual = class
                    .fields
                    .get(name)
                    .or_else(|| class.methods.get(name))
                    .cloned()
                    .or_else(|| {
                        self.class_parents
                            .get(class_id)
                            .and_then(|parent| self.member(parent, name).cloned())
                    });
                let Some(actual) = actual else {
                    self.error(
                        format!("类“{}”纳协“{protocol_id}”却缺少成员“{name}”", class_id.name),
                        span.clone(),
                    );
                    continue;
                };
                let type_matches = match (&required.function, &actual.function) {
                    (Some(req_fn), Some(act_fn)) => self.function_type_accepts(req_fn, act_fn),
                    (None, None) => {
                        self.type_set_accepts(&required.ty, &actual.ty)
                            && self.type_set_accepts(&actual.ty, &required.ty)
                    }
                    _ => false,
                };
                if !type_matches || actual.is_static || actual.visibility == Visibility::Private {
                    self.error(
                        format!(
                            "类“{}”之成员“{name}”不符合协“{protocol_id}”的公开实例签名",
                            class_id.name
                        ),
                        span.clone(),
                    );
                }
            }
        }
    }

    fn function_type_accepts(&self, expected: &FunctionType, actual: &FunctionType) -> bool {
        if actual.min_arity > expected.min_arity {
            return false;
        }
        let max_ok = if expected.variadic.is_some() {
            actual.variadic.is_some() && actual.params.len() <= expected.params.len()
        } else {
            actual.variadic.is_some() || actual.params.len() >= expected.params.len()
        };
        if !max_ok {
            return false;
        }
        for (idx, exp_param) in expected.params.iter().enumerate() {
            let Some(act_param) = actual.param_type_at(idx) else {
                return false;
            };
            if !self.type_set_accepts(act_param, exp_param) {
                return false;
            }
        }
        if let Some(exp_var) = &expected.variadic {
            let Some(act_var) = &actual.variadic else {
                return false;
            };
            if !self.type_set_accepts(act_var, exp_var) {
                return false;
            }
        }
        self.type_set_accepts(&expected.result, &actual.result)
    }

    fn require(&mut self, expected: &TypeSet, actual: &TypeSet, span: &Span, subject: String) {
        if !self.type_set_accepts(expected, actual) {
            self.error(
                format!("{subject}应为 {expected}，实为 {actual}"),
                span.clone(),
            );
        }
    }

    fn require_int_compatible(&mut self, actual: &TypeSet, span: &Span, subject: &str) {
        if actual.is_any() {
            return;
        }
        let number = TypeSet::named("数");
        if !self.type_set_accepts(&number, actual) || !actual.contains("整") {
            self.error(format!("{subject}应为 整，实为 {actual}"), span.clone());
        }
    }

    fn type_set_accepts(&self, expected: &TypeSet, actual: &TypeSet) -> bool {
        expected
            .variants
            .iter()
            .any(|ty| matches!(ty, StaticType::Any))
            || actual.variants.iter().all(|actual| {
                expected
                    .variants
                    .iter()
                    .any(|expected| self.static_type_accepts(expected, actual))
            })
    }

    fn type_set_invariant(&self, expected: &TypeSet, actual: &TypeSet) -> bool {
        if expected.is_any()
            || actual.is_any()
            || type_set_has_type_var(expected)
            || type_set_has_type_var(actual)
        {
            return self.type_set_accepts(expected, actual);
        }
        self.type_set_accepts(expected, actual) && self.type_set_accepts(actual, expected)
    }

    fn static_type_accepts(&self, expected: &StaticType, actual: &StaticType) -> bool {
        match (expected, actual) {
            (StaticType::Any, _) | (_, StaticType::Any) => true,
            (StaticType::TypeVar(expected), StaticType::TypeVar(actual)) => expected == actual,
            (StaticType::TypeVar(_), _) | (_, StaticType::TypeVar(_)) => true,
            (StaticType::GenericParam(expected), StaticType::GenericParam(actual)) => {
                expected == actual
            }
            (
                StaticType::Named(NamedType::Declared(expected_id, _)),
                StaticType::GenericParam(param_name),
            ) if expected_id.kind == TypeDeclarationKind::Protocol => self
                .active_type_param_bounds(param_name)
                .is_some_and(|bounds| bounds.contains(expected_id)),
            (
                StaticType::Named(NamedType::Declared(expected_id, expected_args)),
                StaticType::Named(NamedType::Declared(actual_id, actual_args)),
            ) => {
                self.class_is_a(actual_id, expected_id)
                    && (expected_args.is_empty()
                        || actual_args.is_empty()
                        || (expected_args.len() == actual_args.len()
                            && expected_args
                                .iter()
                                .zip(actual_args)
                                .all(|(e, a)| self.type_set_accepts(e, a))))
            }
            (
                StaticType::Named(NamedType::Builtin(expected)),
                StaticType::Named(NamedType::Builtin(actual)),
            ) if expected == "数" && matches!(actual.as_str(), "整" | "浮") => true,
            (StaticType::Named(expected), StaticType::Named(actual)) => expected == actual,
            (StaticType::Named(NamedType::Builtin(name)), StaticType::List(_))
            | (StaticType::List(_), StaticType::Named(NamedType::Builtin(name))) => name == "列",
            (StaticType::Named(NamedType::Builtin(name)), StaticType::ReadOnlyList(_))
            | (StaticType::ReadOnlyList(_), StaticType::Named(NamedType::Builtin(name))) => {
                name == "列" || name == "只读列"
            }
            (StaticType::Named(NamedType::Builtin(name)), StaticType::Tuple(_))
            | (StaticType::Tuple(_), StaticType::Named(NamedType::Builtin(name))) => name == "元",
            (StaticType::Named(NamedType::Builtin(name)), StaticType::Map(_, _))
            | (StaticType::Map(_, _), StaticType::Named(NamedType::Builtin(name))) => name == "典",
            (StaticType::Named(NamedType::Builtin(name)), StaticType::Iterator(_))
            | (StaticType::Iterator(_), StaticType::Named(NamedType::Builtin(name))) => {
                name == "遍器"
            }
            (StaticType::Named(NamedType::Builtin(name)), StaticType::Function(_))
            | (StaticType::Function(_), StaticType::Named(NamedType::Builtin(name))) => {
                name == "法"
            }
            (StaticType::Named(NamedType::Builtin(name)), StaticType::Task(_))
            | (StaticType::Task(_), StaticType::Named(NamedType::Builtin(name))) => name == "任务",
            (StaticType::List(expected), StaticType::List(actual)) => {
                self.type_set_invariant(expected, actual)
            }
            (
                StaticType::ReadOnlyList(expected),
                StaticType::List(actual) | StaticType::ReadOnlyList(actual),
            ) => self.type_set_accepts(expected, actual),
            (StaticType::Iterator(expected), StaticType::Iterator(actual)) => {
                self.type_set_accepts(expected, actual)
            }
            (StaticType::Iterable(expected), actual) => iterable_element_one(actual)
                .is_some_and(|element| self.type_set_accepts(expected, &element)),
            (
                StaticType::Map(expected_key, expected_value),
                StaticType::Map(actual_key, actual_value),
            ) => {
                self.type_set_invariant(expected_key, actual_key)
                    && self.type_set_invariant(expected_value, actual_value)
            }
            (StaticType::Tuple(expected), StaticType::Tuple(actual)) => {
                expected.len() == actual.len()
                    && expected
                        .iter()
                        .zip(actual)
                        .all(|(expected, actual)| self.type_set_accepts(expected, actual))
            }
            (StaticType::Function(expected), StaticType::Function(actual)) => {
                self.function_type_accepts(expected, actual)
            }
            (StaticType::Task(expected), StaticType::Task(actual)) => {
                self.type_set_accepts(expected, actual)
            }
            _ => false,
        }
    }

    fn class_is_a(&self, class_id: &TypeId, expected_id: &TypeId) -> bool {
        class_id == expected_id
            || self.class_conforms(class_id, expected_id)
            || self
                .class_parents
                .get(class_id)
                .is_some_and(|parent| self.class_is_a(parent, expected_id))
    }

    fn class_conforms(&self, class_id: &TypeId, protocol_id: &TypeId) -> bool {
        self.class_protocols
            .get(class_id)
            .is_some_and(|protocols| protocols.contains(protocol_id))
            || self
                .class_parents
                .get(class_id)
                .is_some_and(|parent| self.class_conforms(parent, protocol_id))
    }

    fn narrow_condition(&mut self, condition: &Expr, scope: &mut Scope, truthy: bool) {
        match &condition.kind {
            ExprKind::Unary {
                operator: TokenKind::Not | TokenKind::Bang,
                right,
            } => {
                self.narrow_condition(right, scope, !truthy);
            }
            ExprKind::Binary {
                left,
                operator: TokenKind::And,
                right,
            } if truthy => {
                self.narrow_condition(left, scope, true);
                self.narrow_condition(right, scope, true);
            }
            ExprKind::Binary {
                left,
                operator: TokenKind::Or,
                right,
            } if !truthy => {
                self.narrow_condition(left, scope, false);
                self.narrow_condition(right, scope, false);
            }
            ExprKind::TypeTest { value, type_ref } => {
                let expected = self.type_set_from_ref_allowing_bare(type_ref);
                self.narrow_target(value, scope, &expected, truthy);
            }
            _ => self.narrow_value_condition(condition, scope, truthy),
        }
    }

    fn narrow_target(
        &mut self,
        target: &Expr,
        scope: &mut Scope,
        expected: &TypeSet,
        truthy: bool,
    ) {
        if let ExprKind::Variable(name) = &target.kind {
            if let Some(binding) = scope.get_mut(name) {
                binding
                    .declared_ty
                    .get_or_insert_with(|| binding.ty.clone());
                binding.ty = if truthy {
                    expected.clone()
                } else {
                    binding.ty.without(expected)
                };
                binding.function = binding.ty.function();
            }
        } else if let Some(prop_key) = property_narrow_key(target) {
            let base = if let Some(existing) = scope.get(&prop_key) {
                existing.ty.clone()
            } else {
                let saved_errors = self.errors.len();
                let ty = self.expression(target, scope);
                self.errors.truncate(saved_errors);
                ty
            };
            let narrowed = if truthy {
                expected.clone()
            } else {
                base.without(expected)
            };
            let mut entry = binding(narrowed, true);
            entry.declared_ty = Some(base);
            scope.insert(prop_key, entry);
        }
    }

    fn narrow_value_condition(&mut self, condition: &Expr, scope: &mut Scope, truthy: bool) {
        let ExprKind::Binary {
            left,
            operator,
            right,
        } = &condition.kind
        else {
            return;
        };
        let equality = matches!(operator, TokenKind::EqualEqual);
        let inequality = matches!(operator, TokenKind::BangEqual);
        if !equality && !inequality {
            return;
        }
        let matches_branch = if equality { truthy } else { !truthy };

        let nil_target = match (&left.kind, &right.kind) {
            (_, ExprKind::Literal(Literal::Nil)) => Some(left.as_ref()),
            (ExprKind::Literal(Literal::Nil), _) => Some(right.as_ref()),
            _ => None,
        };
        if let Some(target) = nil_target {
            self.narrow_target(target, scope, &TypeSet::named("空"), matches_branch);
            return;
        }

        if let (Some(target), Some(type_name)) = (type_query_target(left), string_literal(right)) {
            if is_builtin_type(type_name) {
                self.narrow_target(target, scope, &TypeSet::named(type_name), matches_branch);
            }
        } else if let (Some(type_name), Some(target)) =
            (string_literal(left), type_query_target(right))
            && is_builtin_type(type_name)
        {
            self.narrow_target(target, scope, &TypeSet::named(type_name), matches_branch);
        }
    }

    fn check_builtin_call(
        &mut self,
        scheme: &BuiltinScheme,
        arguments: &[Expr],
        expected_return: Option<&TypeSet>,
        span: &Span,
        scope: &Scope,
    ) -> TypeSet {
        if scheme.params.len() != arguments.len() {
            self.error(
                format!(
                    "调用须给 {} 个参数，实给 {} 个",
                    scheme.params.len(),
                    arguments.len()
                ),
                span.clone(),
            );
        }
        let mut actuals = vec![TypeSet::any(); arguments.len()];
        let mut hint_map: BTreeMap<String, TypeSet> = BTreeMap::new();
        if let Some(exp_ret) = expected_return {
            let mut raw_hints: BTreeMap<String, TypeVarBinding> = BTreeMap::new();
            bind_type_vars(&scheme.result, exp_ret, &mut raw_hints, true, false);
            for (name, binding) in raw_hints {
                hint_map.insert(name, binding.ty);
            }
        }
        let mut bindings: BTreeMap<String, TypeVarBinding> = BTreeMap::new();
        // Pass 1: infer type variables from non-lambda arguments first.
        for (idx, argument) in arguments.iter().enumerate() {
            if !matches!(argument.kind, ExprKind::Lambda { .. }) {
                let mut resolved_so_far = hint_map.clone();
                for (name, binding) in &bindings {
                    resolved_so_far.insert(name.clone(), binding.ty.clone());
                }
                let expected = scheme
                    .params
                    .get(idx)
                    .map(|pattern| substitute_type_vars(pattern, &resolved_so_far));
                let actual = self.expression_with_expected(argument, expected.as_ref(), scope);
                if let Some(pattern) = scheme.params.get(idx) {
                    bind_type_vars(pattern, &actual, &mut bindings, true, false);
                }
                actuals[idx] = actual;
            }
        }
        // Pass 2: check lambda arguments with bidirectional expected function types.
        for (idx, argument) in arguments.iter().enumerate() {
            if matches!(argument.kind, ExprKind::Lambda { .. }) {
                let mut resolved_so_far = hint_map.clone();
                for (name, binding) in &bindings {
                    resolved_so_far.insert(name.clone(), binding.ty.clone());
                }
                let expected = scheme
                    .params
                    .get(idx)
                    .map(|pattern| substitute_type_vars(pattern, &resolved_so_far));
                let actual = self.expression_with_expected(argument, expected.as_ref(), scope);
                if let Some(pattern) = scheme.params.get(idx) {
                    bind_type_vars(pattern, &actual, &mut bindings, true, false);
                }
                actuals[idx] = actual;
            }
        }
        let resolved = bindings
            .into_iter()
            .map(|(name, binding)| (name, binding.ty))
            .collect::<BTreeMap<_, _>>();
        for ((pattern, argument), actual) in scheme.params.iter().zip(arguments).zip(&actuals) {
            let expected = substitute_type_vars(pattern, &resolved);
            self.require(&expected, actual, &argument.span, "参数".into());
        }
        substitute_type_vars(&scheme.result, &resolved)
    }

    fn error(&mut self, message: impl Into<String>, span: Span) {
        self.coded_error("TYPE000", message, span);
    }

    fn coded_error(&mut self, code: &'static str, message: impl Into<String>, span: Span) {
        let message = message.into();
        self.errors.push(TypeError {
            message: if matches!(code, "TYPE000" | "PACKAGE000") {
                message
            } else {
                format!("[{code}] {message}")
            },
            span,
        });
    }

    fn package_path_error(&mut self, error: crate::package::PackagePathError, span: Span) {
        self.coded_error(error.code, error.diagnostic_message(), span);
    }
}

fn member_type(member: &MemberType) -> TypeSet {
    member
        .function
        .as_ref()
        .map_or_else(|| member.ty.clone(), FunctionType::to_type_set)
}

fn binding_type(binding: &Binding) -> TypeSet {
    binding
        .function
        .as_ref()
        .map_or_else(|| binding.ty.clone(), FunctionType::to_type_set)
}

fn exported_symbol_type(symbol: &ExportedSymbol) -> TypeSet {
    match symbol {
        ExportedSymbol::Value { binding, .. } => binding_type(binding),
        ExportedSymbol::Class { constructor, .. } => constructor.to_type_set(),
        ExportedSymbol::Enum { .. } => TypeSet::named("枚"),
        ExportedSymbol::Protocol { .. } => TypeSet::named("协"),
        ExportedSymbol::Module { .. } => TypeSet::named("模块"),
    }
}

fn standard_summary(name: &str, shape: ObjectShape, declaration: &Span) -> ModuleSummary {
    let exports = shape
        .fields
        .into_iter()
        .map(|(name, member)| {
            (
                name,
                ExportedSymbol::Value {
                    binding: Binding {
                        ty: member.ty,
                        mutable: false,
                        function: member.function,
                        class_id: None,
                        enum_id: None,
                        declared_ty: None,
                        module: None,
                    },
                    declaration: declaration.clone(),
                },
            )
        })
        .collect();
    ModuleSummary {
        module_id: ModuleId::standard(name),
        source_path: None,
        exports,
    }
}

fn collect_declared_types(types: &TypeSet, output: &mut Vec<TypeId>) {
    for ty in &types.variants {
        match ty {
            StaticType::Named(NamedType::Declared(type_id, args)) => {
                output.push(type_id.clone());
                for arg in args {
                    collect_declared_types(arg, output);
                }
            }
            StaticType::List(element)
            | StaticType::ReadOnlyList(element)
            | StaticType::Iterator(element)
            | StaticType::Iterable(element)
            | StaticType::Task(element) => {
                collect_declared_types(element, output);
            }
            StaticType::Tuple(items) => {
                for item in items {
                    collect_declared_types(item, output);
                }
            }
            StaticType::Map(key, value) => {
                collect_declared_types(key, output);
                collect_declared_types(value, output);
            }
            StaticType::Function(function) => {
                for parameter in &function.params {
                    collect_declared_types(parameter, output);
                }
                if let Some(variadic) = &function.variadic {
                    collect_declared_types(variadic, output);
                }
                collect_declared_types(&function.result, output);
            }
            StaticType::Any
            | StaticType::Named(NamedType::Builtin(_))
            | StaticType::TypeVar(_)
            | StaticType::GenericParam(_) => {}
        }
    }
}

fn existing_source_path(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    path.exists().then(|| fs::canonicalize(path).ok()).flatten()
}

fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "任意"
            | "整"
            | "浮"
            | "数"
            | "文"
            | "字节串"
            | "理"
            | "空"
            | "列"
            | "只读列"
            | "可遍"
            | "元"
            | "典"
            | "遍器"
            | "任务"
            | "法"
            | "类"
            | "协"
            | "枚"
            | "模块"
            | "误"
            | "对象"
            | "套接字"
            | "原生模块"
            | "原生资源"
    )
}

fn standard_module_shape(name: &str) -> Option<ObjectShape> {
    let mut shape = ObjectShape::default();
    match name {
        "数学" => {
            insert_module_member(&mut shape, "圆周率", TypeSet::named("数"), None);
            insert_module_member(
                &mut shape,
                "绝对值",
                TypeSet::named("法"),
                Some(FunctionType::fixed(
                    vec![TypeSet::named("数")],
                    TypeSet::named("数"),
                )),
            );
            insert_module_member(
                &mut shape,
                "平方根",
                TypeSet::named("法"),
                Some(FunctionType::fixed(
                    vec![TypeSet::named("数")],
                    TypeSet::named("数"),
                )),
            );
            insert_module_member(
                &mut shape,
                "幂",
                TypeSet::named("法"),
                Some(FunctionType::fixed(
                    vec![TypeSet::named("数"), TypeSet::named("数")],
                    TypeSet::named("数"),
                )),
            );
            for function in ["下取整", "上取整", "四舍五入", "正弦", "余弦"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("数")],
                    TypeSet::named("数"),
                );
            }
            for function in ["最小", "最大", "取模"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("数"), TypeSet::named("数")],
                    TypeSet::named("数"),
                );
            }
        }
        "文字" => {
            for function in ["修剪", "大写", "小写"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("文"),
                );
            }
            for function in ["分割", "字符列"] {
                let params = if function == "分割" {
                    vec![TypeSet::named("文"), TypeSet::named("文")]
                } else {
                    vec![TypeSet::named("文")]
                };
                insert_std_function(&mut shape, function, params, TypeSet::named("列"));
            }
            insert_std_function(
                &mut shape,
                "替换",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                ],
                TypeSet::named("文"),
            );
            for function in ["始于", "终于", "包含"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文"), TypeSet::named("文")],
                    TypeSet::named("理"),
                );
            }
            insert_std_function(
                &mut shape,
                "查找",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::union(vec![TypeSet::named("数"), TypeSet::named("空")]),
            );
            insert_std_function(
                &mut shape,
                "比较",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "联结",
                vec![TypeSet::named("列"), TypeSet::named("文")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "转数",
                vec![TypeSet::named("文")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "从数",
                vec![TypeSet::named("数")],
                TypeSet::named("文"),
            );
        }
        "字节" => {
            for function in ["从文字", "转文字"] {
                let (parameter, result) = if function == "从文字" {
                    ("文", "字节串")
                } else {
                    ("字节串", "文")
                };
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named(parameter)],
                    TypeSet::named(result),
                );
            }
            insert_std_function(
                &mut shape,
                "长度",
                vec![TypeSet::named("字节串")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "切片",
                vec![
                    TypeSet::named("字节串"),
                    TypeSet::named("数"),
                    TypeSet::named("数"),
                ],
                TypeSet::named("字节串"),
            );
            for function in ["拼接", "查找"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("字节串"), TypeSet::named("字节串")],
                    if function == "拼接" {
                        TypeSet::named("字节串")
                    } else {
                        TypeSet::union(vec![TypeSet::named("数"), TypeSet::named("空")])
                    },
                );
            }
            let number_list = TypeSet::single(StaticType::List(Box::new(TypeSet::named("数"))));
            insert_std_function(
                &mut shape,
                "从数列",
                vec![readonly_list_of(TypeSet::named("数"))],
                TypeSet::named("字节串"),
            );
            insert_std_function(
                &mut shape,
                "转数列",
                vec![TypeSet::named("字节串")],
                number_list,
            );
            for function in ["Gzip压缩", "Gzip解压"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("字节串")],
                    TypeSet::named("字节串"),
                );
            }
            let bytes_map = TypeSet::single(StaticType::Map(
                Box::new(TypeSet::named("文")),
                Box::new(TypeSet::named("字节串")),
            ));
            insert_std_function(
                &mut shape,
                "Tar打包",
                vec![bytes_map.clone()],
                TypeSet::named("字节串"),
            );
            insert_std_function(
                &mut shape,
                "Tar解包",
                vec![TypeSet::named("字节串")],
                bytes_map,
            );
        }
        "时间" => {
            for function in ["今", "毫秒"] {
                insert_std_function(&mut shape, function, vec![], TypeSet::named("数"));
            }
            insert_std_function(
                &mut shape,
                "等待",
                vec![TypeSet::named("数")],
                TypeSet::named("空"),
            );
        }
        "文件" => {
            insert_std_function(
                &mut shape,
                "读取",
                vec![TypeSet::named("文")],
                TypeSet::named("文"),
            );
            for function in ["写入", "追加"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文"), TypeSet::named("文")],
                    TypeSet::named("数"),
                );
            }
            insert_std_function(
                &mut shape,
                "存在",
                vec![TypeSet::named("文")],
                TypeSet::named("理"),
            );
            insert_std_function(
                &mut shape,
                "目录",
                vec![TypeSet::named("文")],
                TypeSet::named("列"),
            );
            insert_std_function(
                &mut shape,
                "读取字节",
                vec![TypeSet::named("文")],
                TypeSet::named("字节串"),
            );
            for function in ["写入字节", "追加字节"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文"), TypeSet::named("字节串")],
                    TypeSet::named("数"),
                );
            }
            insert_std_function(
                &mut shape,
                "状态",
                vec![TypeSet::named("文")],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
            insert_std_function(
                &mut shape,
                "创建目录",
                vec![TypeSet::named("文")],
                TypeSet::named("空"),
            );
            insert_std_function(
                &mut shape,
                "创建单目录",
                vec![TypeSet::named("文")],
                TypeSet::named("空"),
            );
            insert_std_function(
                &mut shape,
                "打开",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "流读",
                vec![TypeSet::named("数"), TypeSet::named("数")],
                TypeSet::named("字节串"),
            );
            insert_std_function(
                &mut shape,
                "流写",
                vec![
                    TypeSet::named("数"),
                    TypeSet::union(vec![TypeSet::named("字节串"), TypeSet::named("文")]),
                ],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "流定位",
                vec![
                    TypeSet::named("数"),
                    TypeSet::named("数"),
                    TypeSet::named("文"),
                ],
                TypeSet::named("数"),
            );
            for function in ["流刷新", "流关闭"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("数")],
                    TypeSet::named("空"),
                );
            }
            insert_std_function(
                &mut shape,
                "删除",
                vec![TypeSet::named("文"), TypeSet::named("理")],
                TypeSet::named("空"),
            );
            let text_list = TypeSet::single(StaticType::List(Box::new(TypeSet::named("文"))));
            let snapshot_map = TypeSet::single(StaticType::Map(
                Box::new(TypeSet::named("文")),
                Box::new(TypeSet::named("文")),
            ));
            insert_std_function(
                &mut shape,
                "快照",
                vec![text_list.clone()],
                snapshot_map.clone(),
            );
            insert_std_function(
                &mut shape,
                "检测变更",
                vec![text_list, snapshot_map],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
            insert_std_function(
                &mut shape,
                "重命名",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("空"),
            );
            insert_std_function(
                &mut shape,
                "复制",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("数"),
            );
            insert_std_function(&mut shape, "临时目录", vec![], TypeSet::named("文"));
            insert_std_function(
                &mut shape,
                "设权限",
                vec![TypeSet::named("文"), TypeSet::named("数")],
                TypeSet::named("空"),
            );
        }
        "JSON" | "json" => {
            insert_std_function(
                &mut shape,
                "解析",
                vec![TypeSet::named("文")],
                TypeSet::any(),
            );
            insert_std_function(
                &mut shape,
                "序列化",
                vec![TypeSet::any()],
                TypeSet::named("文"),
            );
        }
        "网络" => {
            insert_std_function(
                &mut shape,
                "获取",
                vec![TypeSet::named("文")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "发文",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "请求",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("数"),
                    TypeSet::named("数"),
                ],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
            insert_std_function(
                &mut shape,
                "请求字节",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::single(StaticType::Map(
                        Box::new(TypeSet::named("文")),
                        Box::new(TypeSet::named("文")),
                    )),
                    TypeSet::union(vec![TypeSet::named("字节串"), TypeSet::named("空")]),
                    TypeSet::named("数"),
                    TypeSet::named("数"),
                ],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
            insert_std_function(
                &mut shape,
                "下载到文件",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::single(StaticType::Map(
                        Box::new(TypeSet::named("文")),
                        Box::new(TypeSet::named("文")),
                    )),
                    TypeSet::union(vec![TypeSet::named("字节串"), TypeSet::named("空")]),
                    TypeSet::named("文"),
                    TypeSet::named("数"),
                ],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
        }
        "套接字" => {
            let socket = TypeSet::named("套接字");
            insert_std_function(
                &mut shape,
                "TCP连接",
                vec![TypeSet::named("文"), TypeSet::named("数")],
                socket.clone(),
            );
            insert_std_function(
                &mut shape,
                "TCP监听",
                vec![TypeSet::named("文")],
                socket.clone(),
            );
            insert_std_function(
                &mut shape,
                "TLS监听",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                ],
                socket.clone(),
            );
            insert_std_function(
                &mut shape,
                "接受",
                vec![socket.clone(), TypeSet::named("数")],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
            insert_std_function(
                &mut shape,
                "发送",
                vec![socket.clone(), TypeSet::named("文"), TypeSet::named("数")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "接收",
                vec![socket.clone(), TypeSet::named("数"), TypeSet::named("数")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "发送字节",
                vec![
                    socket.clone(),
                    TypeSet::named("字节串"),
                    TypeSet::named("数"),
                ],
                TypeSet::named("数"),
            );
            for function in ["接收字节", "精确读取"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![socket.clone(), TypeSet::named("数"), TypeSet::named("数")],
                    if function == "精确读取" {
                        TypeSet::named("字节串")
                    } else {
                        TypeSet::single(StaticType::Map(
                            Box::new(TypeSet::named("文")),
                            Box::new(TypeSet::any()),
                        ))
                    },
                );
            }
            insert_std_function(
                &mut shape,
                "UDP绑定",
                vec![TypeSet::named("文")],
                socket.clone(),
            );
            insert_std_function(
                &mut shape,
                "UDP发送至",
                vec![
                    socket.clone(),
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("数"),
                ],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "UDP接收自",
                vec![socket.clone(), TypeSet::named("数"), TypeSet::named("数")],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::named("文")),
                )),
            );
            insert_std_function(
                &mut shape,
                "UDP发送字节至",
                vec![
                    socket.clone(),
                    TypeSet::named("字节串"),
                    TypeSet::named("文"),
                    TypeSet::named("数"),
                ],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "UDP接收字节自",
                vec![socket.clone(), TypeSet::named("数"), TypeSet::named("数")],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::any()),
                )),
            );
            insert_std_function(
                &mut shape,
                "本地地址",
                vec![socket.clone()],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "对端地址",
                vec![socket.clone()],
                TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
            );
            insert_std_function(
                &mut shape,
                "关闭",
                vec![socket.clone()],
                TypeSet::named("空"),
            );
            insert_std_function(
                &mut shape,
                "关闭写端",
                vec![socket.clone()],
                TypeSet::named("空"),
            );
            insert_std_function(
                &mut shape,
                "TCP无延迟",
                vec![socket, TypeSet::named("理")],
                TypeSet::named("空"),
            );
        }
        "测试" => {
            insert_std_function(
                &mut shape,
                "断言",
                vec![TypeSet::named("理"), TypeSet::named("文")],
                TypeSet::named("空"),
            );
            for function in ["相等", "非空"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::any(), TypeSet::any()],
                    TypeSet::named("空"),
                );
            }
            insert_std_function(
                &mut shape,
                "断言抛错",
                vec![TypeSet::named("法"), TypeSet::named("文")],
                TypeSet::named("文"),
            );
        }
        "路径" => {
            insert_std_function(
                &mut shape,
                "合并",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("文"),
            );
            let optional_text = TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]);
            for function in ["父级", "文件名", "扩展名"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    optional_text.clone(),
                );
            }
            insert_std_function(
                &mut shape,
                "是否绝对",
                vec![TypeSet::named("文")],
                TypeSet::named("理"),
            );
            insert_std_function(
                &mut shape,
                "规范化",
                vec![TypeSet::named("文")],
                TypeSet::named("文"),
            );
        }
        "环境" => {
            insert_std_function(
                &mut shape,
                "读取",
                vec![TypeSet::named("文")],
                TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
            );
            insert_std_function(
                &mut shape,
                "存在",
                vec![TypeSet::named("文")],
                TypeSet::named("理"),
            );
            for function in ["当前目录", "系统", "架构"] {
                insert_std_function(&mut shape, function, vec![], TypeSet::named("文"));
            }
            insert_std_function(&mut shape, "参数", vec![], TypeSet::named("列"));
        }
        "进程" => {
            let map_any = TypeSet::single(StaticType::Map(
                Box::new(TypeSet::named("文")),
                Box::new(TypeSet::any()),
            ));
            insert_std_function(
                &mut shape,
                "执行",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("列"),
                    TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
                    TypeSet::named("数"),
                ],
                map_any.clone(),
            );
            insert_std_function(
                &mut shape,
                "执行带输入",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("列"),
                    TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
                    TypeSet::named("文"),
                    TypeSet::named("数"),
                ],
                map_any,
            );
            insert_std_function(
                &mut shape,
                "退出",
                vec![TypeSet::named("数")],
                TypeSet::named("空"),
            );
            for function in ["标准输出写", "标准错误写"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("空"),
                );
            }
            insert_std_function(&mut shape, "读取标准输入", vec![], TypeSet::named("文"));
            insert_std_function(
                &mut shape,
                "读取一行",
                vec![],
                TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
            );
            insert_std_function(&mut shape, "是否终端", vec![], TypeSet::named("理"));
            insert_std_function(&mut shape, "监听中断", vec![], TypeSet::named("空"));
            insert_std_function(&mut shape, "已收中断", vec![], TypeSet::named("理"));
        }
        "资源" => {
            insert_std_function(
                &mut shape,
                "读取字节",
                vec![TypeSet::named("文")],
                TypeSet::named("字节串"),
            );
            insert_std_function(
                &mut shape,
                "读取文字",
                vec![TypeSet::named("文")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "目录",
                vec![TypeSet::named("文")],
                TypeSet::named("列"),
            );
        }
        "原生" => {
            insert_std_function(
                &mut shape,
                "加载",
                vec![TypeSet::named("文")],
                TypeSet::named("原生模块"),
            );
            insert_std_function(
                &mut shape,
                "调用",
                vec![
                    TypeSet::named("原生模块"),
                    TypeSet::named("文"),
                    TypeSet::named("列"),
                ],
                TypeSet::any(),
            );
            insert_std_function(
                &mut shape,
                "关闭资源",
                vec![TypeSet::named("原生资源")],
                TypeSet::named("空"),
            );
            insert_std_function(
                &mut shape,
                "资源类型",
                vec![TypeSet::named("原生资源")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "泄漏统计",
                vec![],
                TypeSet::single(StaticType::Map(
                    Box::new(TypeSet::named("文")),
                    Box::new(TypeSet::named("数")),
                )),
            );
        }
        "哈希" => {
            insert_std_function(
                &mut shape,
                "SHA256",
                vec![TypeSet::named("文")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "SHA256字节",
                vec![TypeSet::named("字节串")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "HMACSHA256",
                vec![TypeSet::named("字节串"), TypeSet::named("字节串")],
                TypeSet::named("字节串"),
            );
            insert_std_function(
                &mut shape,
                "恒时相等",
                vec![TypeSet::named("字节串"), TypeSet::named("字节串")],
                TypeSet::named("理"),
            );
        }
        "编码" => {
            for function in ["十六进制", "解十六进制", "百分号", "解百分号"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("文"),
                );
            }
            insert_std_function(
                &mut shape,
                "十六进制字节",
                vec![TypeSet::named("字节串")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "解十六进制字节",
                vec![TypeSet::named("文")],
                TypeSet::named("字节串"),
            );
        }
        "统计" => {
            let number_list = readonly_list_of(TypeSet::named("数"));
            for function in ["总和", "平均", "中位数", "方差", "标准差"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![number_list.clone()],
                    TypeSet::named("数"),
                );
            }
        }
        "CSV" | "csv" => {
            let text_list = TypeSet::single(StaticType::List(Box::new(TypeSet::named("文"))));
            let table = TypeSet::single(StaticType::List(Box::new(text_list)));
            let readonly_table = readonly_list_of(readonly_list_of(TypeSet::named("文")));
            insert_std_function(&mut shape, "解析", vec![TypeSet::named("文")], table);
            insert_std_function(
                &mut shape,
                "序列化",
                vec![readonly_table],
                TypeSet::named("文"),
            );
        }
        "随机" => {
            insert_std_function(
                &mut shape,
                "小数",
                vec![TypeSet::named("数")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "整数",
                vec![
                    TypeSet::named("数"),
                    TypeSet::named("数"),
                    TypeSet::named("数"),
                ],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "布尔",
                vec![TypeSet::named("数")],
                TypeSet::named("理"),
            );
            insert_std_function(
                &mut shape,
                "安全字节",
                vec![TypeSet::named("数")],
                TypeSet::named("字节串"),
            );
        }
        "标识" => {
            for function in ["稳定UUID", "是否UUID"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    if function == "是否UUID" {
                        TypeSet::named("理")
                    } else {
                        TypeSet::named("文")
                    },
                );
            }
            insert_std_function(
                &mut shape,
                "稳定短码",
                vec![TypeSet::named("文"), TypeSet::named("数")],
                TypeSet::named("文"),
            );
        }
        "模板" => {
            insert_std_function(
                &mut shape,
                "插值",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                ],
                TypeSet::named("文"),
            );
            for function in ["转义HTML", "反转义HTML"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("文"),
                );
            }
        }
        "校验" => {
            for function in ["电子邮件", "IPv4", "十六进制色", "标识符"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("理"),
                );
            }
        }
        "Base64" => {
            for function in ["编码", "解码", "网址编码", "解网址编码"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("文"),
                );
            }
            for function in ["编码字节", "网址编码字节"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("字节串")],
                    TypeSet::named("文"),
                );
            }
            for function in ["解码字节", "解网址编码字节"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("字节串"),
                );
            }
        }
        "正则" => {
            let nullable_text = TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]);
            insert_std_function(
                &mut shape,
                "匹配",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("理"),
            );
            insert_std_function(
                &mut shape,
                "首项",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                nullable_text.clone(),
            );
            insert_std_function(
                &mut shape,
                "查找全部",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::single(StaticType::List(Box::new(TypeSet::named("文")))),
            );
            insert_std_function(
                &mut shape,
                "捕获",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::union(vec![
                    TypeSet::single(StaticType::List(Box::new(nullable_text))),
                    TypeSet::named("空"),
                ]),
            );
            insert_std_function(
                &mut shape,
                "替换全部",
                vec![
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                    TypeSet::named("文"),
                ],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "分割",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::single(StaticType::List(Box::new(TypeSet::named("文")))),
            );
        }
        "URL" => {
            insert_std_function(
                &mut shape,
                "是否合法",
                vec![TypeSet::named("文")],
                TypeSet::named("理"),
            );
            for function in ["协议", "路径"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文")],
                    TypeSet::named("文"),
                );
            }
            insert_std_function(
                &mut shape,
                "主机",
                vec![TypeSet::named("文")],
                TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
            );
            insert_std_function(
                &mut shape,
                "端口",
                vec![TypeSet::named("文")],
                TypeSet::union(vec![TypeSet::named("数"), TypeSet::named("空")]),
            );
            insert_std_function(
                &mut shape,
                "查询值",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::union(vec![TypeSet::named("文"), TypeSet::named("空")]),
            );
            insert_std_function(
                &mut shape,
                "合并",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("文"),
            );
        }
        "日期" => {
            insert_std_function(
                &mut shape,
                "是否合法",
                vec![TypeSet::named("文")],
                TypeSet::named("理"),
            );
            insert_std_function(
                &mut shape,
                "是否闰年",
                vec![TypeSet::named("数")],
                TypeSet::named("理"),
            );
            insert_std_function(
                &mut shape,
                "加天",
                vec![TypeSet::named("文"), TypeSet::named("数")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "相差天数",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("数"),
            );
            insert_std_function(
                &mut shape,
                "HTTP日期",
                vec![TypeSet::named("数")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "解析HTTP日期",
                vec![TypeSet::named("文")],
                TypeSet::union(vec![TypeSet::named("数"), TypeSet::named("空")]),
            );
        }
        "位运算" => {
            insert_std_function(
                &mut shape,
                "按位非",
                vec![TypeSet::named("数")],
                TypeSet::named("数"),
            );
            for function in [
                "按位与",
                "按位或",
                "按位异或",
                "左移",
                "右移",
                "无符号右移",
                "循环左移",
                "循环右移",
            ] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("数"), TypeSet::named("数")],
                    TypeSet::named("数"),
                );
            }
        }
        "整64" => {
            insert_std_function(
                &mut shape,
                "解析",
                vec![TypeSet::named("文")],
                TypeSet::named("文"),
            );
            insert_std_function(
                &mut shape,
                "从数",
                vec![TypeSet::named("数")],
                TypeSet::named("文"),
            );
            for function in [
                "相加",
                "相减",
                "相乘",
                "相除",
                "取模",
                "按位与",
                "按位或",
                "按位异或",
            ] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文"), TypeSet::named("文")],
                    TypeSet::named("文"),
                );
            }
            insert_std_function(
                &mut shape,
                "比较",
                vec![TypeSet::named("文"), TypeSet::named("文")],
                TypeSet::named("数"),
            );
            for function in ["左移", "右移"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("文"), TypeSet::named("数")],
                    TypeSet::named("文"),
                );
            }
        }
        "任务" => {
            insert_std_function(
                &mut shape,
                "休眠",
                vec![TypeSet::named("数")],
                TypeSet::named("空"),
            );
            insert_std_function(&mut shape, "让出", vec![], TypeSet::named("空"));
            insert_std_function(
                &mut shape,
                "状态",
                vec![TypeSet::named("任务")],
                TypeSet::named("文"),
            );
            for function in ["取消", "是否完成", "是否取消"] {
                insert_std_function(
                    &mut shape,
                    function,
                    vec![TypeSet::named("任务")],
                    TypeSet::named("理"),
                );
            }
            insert_std_function(
                &mut shape,
                "竞候",
                vec![readonly_list_of(TypeSet::named("任务"))],
                TypeSet::any(),
            );
        }
        _ => return None,
    }
    Some(shape)
}

fn insert_std_function(shape: &mut ObjectShape, name: &str, params: Vec<TypeSet>, result: TypeSet) {
    insert_module_member(
        shape,
        name,
        TypeSet::named("法"),
        Some(FunctionType::fixed(params, result)),
    );
}

fn insert_module_member(
    shape: &mut ObjectShape,
    name: &str,
    ty: TypeSet,
    function: Option<FunctionType>,
) {
    let ty = function.as_ref().map_or(ty, FunctionType::to_type_set);
    shape.fields.insert(
        name.into(),
        MemberType {
            ty,
            function,
            is_static: false,
            readonly: true,
            visibility: Visibility::Public,
            owner: TypeId::new(
                ModuleId::standard("内建摘要"),
                name,
                TypeDeclarationKind::Protocol,
            ),
        },
    );
}

fn binding(ty: TypeSet, mutable: bool) -> Binding {
    let function = ty.function();
    Binding {
        ty,
        mutable,
        function,
        class_id: None,
        enum_id: None,
        declared_ty: None,
        module: None,
    }
}

fn collect_implicit_this_fields(statements: &[Stmt], out: &mut Vec<String>) {
    for statement in statements {
        match &statement.kind {
            StmtKind::Set { target, .. } | StmtKind::CompoundSet { target, .. } => {
                if let ExprKind::Get { object, name } = &target.kind
                    && matches!(object.kind, ExprKind::This)
                    && !out.contains(name)
                {
                    out.push(name.clone());
                }
            }
            StmtKind::If {
                then_branch,
                else_if_branches,
                else_branch,
                ..
            } => {
                collect_implicit_this_fields(then_branch, out);
                for (_, elif_body) in else_if_branches {
                    collect_implicit_this_fields(elif_body, out);
                }
                collect_implicit_this_fields(else_branch, out);
            }
            StmtKind::While { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::Function { body, .. } => {
                collect_implicit_this_fields(body, out);
            }
            StmtKind::Try {
                try_branch,
                catch_branch,
                finally_branch,
                ..
            } => {
                collect_implicit_this_fields(try_branch, out);
                collect_implicit_this_fields(catch_branch, out);
                if let Some(finally_branch) = finally_branch {
                    collect_implicit_this_fields(finally_branch, out);
                }
            }
            _ => {}
        }
    }
}

fn branch_always_exits(statements: &[Stmt]) -> bool {
    statements.iter().any(|statement| match &statement.kind {
        StmtKind::Return(_) | StmtKind::Throw(_) | StmtKind::Break | StmtKind::Continue => true,
        StmtKind::If {
            then_branch,
            else_if_branches,
            else_branch,
            ..
        } => {
            !else_branch.is_empty()
                && branch_always_exits(then_branch)
                && else_if_branches
                    .iter()
                    .all(|(_, elif_body)| branch_always_exits(elif_body))
                && branch_always_exits(else_branch)
        }
        StmtKind::Try {
            try_branch,
            error_name,
            catch_branch,
            finally_branch,
        } => {
            finally_branch.as_deref().is_some_and(branch_always_exits)
                || (branch_always_exits(try_branch)
                    && (error_name.is_none() || branch_always_exits(catch_branch)))
        }
        _ => false,
    })
}

fn property_narrow_key(expression: &Expr) -> Option<String> {
    let ExprKind::Get { object, name } = &expression.kind else {
        return None;
    };
    let base = match &object.kind {
        ExprKind::This => "\0prop:此".to_string(),
        ExprKind::Variable(root) => format!("\0prop:{root}"),
        ExprKind::Get { .. } => property_narrow_key(object)?,
        _ => return None,
    };
    Some(format!("{base}.{name}"))
}

fn type_query_target(expression: &Expr) -> Option<&Expr> {
    let ExprKind::Call { callee, arguments } = &expression.kind else {
        return None;
    };
    if arguments.len() != 1 || !matches!(&callee.kind, ExprKind::Variable(name) if name == "类型")
    {
        return None;
    }
    Some(&arguments[0])
}

fn string_literal(expression: &Expr) -> Option<&str> {
    match &expression.kind {
        ExprKind::Literal(Literal::String(text)) => Some(text),
        _ => None,
    }
}

struct BuiltinScheme {
    name: &'static str,
    type_params: &'static [&'static str],
    params: Vec<TypeSet>,
    result: TypeSet,
}

impl BuiltinScheme {
    fn display_signature(&self) -> String {
        let params = self
            .params
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("，");
        if self.type_params.is_empty() {
            format!("法（{params}）：{}", self.result)
        } else {
            format!(
                "法<{}>（{params}）：{}",
                self.type_params.join("，"),
                self.result
            )
        }
    }
}

const BUILTIN_NAMES: &[&str] = &[
    "时刻",
    "长度",
    "类型",
    "转整",
    "转浮",
    "追加",
    "弹出",
    "有键",
    "插入",
    "删除",
    "键列",
    "值列",
    "遍",
    "续",
    "范围",
    "步进范围",
    "映射",
    "筛选",
    "折叠",
    "排序",
    "按排序",
    "反转",
    "包含",
    "寻找",
    "取消",
    "任务状态",
    "并候",
];

fn list_of(element: TypeSet) -> TypeSet {
    TypeSet::single(StaticType::List(Box::new(element)))
}

fn readonly_list_of(element: TypeSet) -> TypeSet {
    TypeSet::single(StaticType::ReadOnlyList(Box::new(element)))
}

fn type_set_has_type_var(ty: &TypeSet) -> bool {
    ty.variants.iter().any(static_type_has_type_var)
}

fn static_type_has_type_var(ty: &StaticType) -> bool {
    match ty {
        StaticType::TypeVar(_) => true,
        StaticType::Any
        | StaticType::Named(NamedType::Builtin(_))
        | StaticType::GenericParam(_) => false,
        StaticType::Named(NamedType::Declared(_, args)) => args.iter().any(type_set_has_type_var),
        StaticType::List(el)
        | StaticType::ReadOnlyList(el)
        | StaticType::Iterator(el)
        | StaticType::Iterable(el)
        | StaticType::Task(el) => type_set_has_type_var(el),
        StaticType::Map(k, v) => type_set_has_type_var(k) || type_set_has_type_var(v),
        StaticType::Tuple(items) => items.iter().any(type_set_has_type_var),
        StaticType::Function(f) => {
            f.params.iter().any(type_set_has_type_var)
                || f.variadic.as_ref().is_some_and(type_set_has_type_var)
                || type_set_has_type_var(&f.result)
        }
    }
}

fn expected_list_element(expected: &TypeSet) -> Option<TypeSet> {
    let mut elements = Vec::new();
    for variant in &expected.variants {
        match variant {
            StaticType::List(el) | StaticType::ReadOnlyList(el) | StaticType::Iterable(el)
                if !type_set_has_type_var(el) =>
            {
                elements.push(el.as_ref().clone());
            }
            _ => {}
        }
    }
    (!elements.is_empty()).then(|| TypeSet::union(elements))
}

fn expected_tuple_items(expected: &TypeSet, len: usize) -> Option<Vec<TypeSet>> {
    expected.variants.iter().find_map(|variant| match variant {
        StaticType::Tuple(items)
            if items.len() == len && !items.iter().any(type_set_has_type_var) =>
        {
            Some(items.clone())
        }
        _ => None,
    })
}

fn expected_map_kv(expected: &TypeSet) -> Option<(TypeSet, TypeSet)> {
    let mut keys = Vec::new();
    let mut vals = Vec::new();
    for variant in &expected.variants {
        if let StaticType::Map(k, v) = variant
            && !type_set_has_type_var(k)
            && !type_set_has_type_var(v)
        {
            keys.push(k.as_ref().clone());
            vals.push(v.as_ref().clone());
        }
    }
    (!keys.is_empty()).then(|| (TypeSet::union(keys), TypeSet::union(vals)))
}

fn map_of(key: TypeSet, value: TypeSet) -> TypeSet {
    TypeSet::single(StaticType::Map(Box::new(key), Box::new(value)))
}

fn iterator_of(element: TypeSet) -> TypeSet {
    TypeSet::single(StaticType::Iterator(Box::new(element)))
}

fn iterable_of(element: TypeSet) -> TypeSet {
    TypeSet::single(StaticType::Iterable(Box::new(element)))
}

fn task_of(result: TypeSet) -> TypeSet {
    TypeSet::single(StaticType::Task(Box::new(result)))
}

fn tuple_of(items: Vec<TypeSet>) -> TypeSet {
    TypeSet::single(StaticType::Tuple(items))
}

fn func_of(params: Vec<TypeSet>, result: TypeSet) -> TypeSet {
    FunctionType::fixed(params, result).to_type_set()
}

fn nullable_of(inner: TypeSet) -> TypeSet {
    TypeSet::union(vec![inner, TypeSet::named("空")])
}

fn builtin_scheme(name: &str) -> Option<BuiltinScheme> {
    let a = || TypeSet::type_var("甲");
    let b = || TypeSet::type_var("乙");
    let k = || TypeSet::type_var("键");
    let v = || TypeSet::type_var("值");
    let (type_params, params, result): (&'static [&'static str], Vec<TypeSet>, TypeSet) = match name
    {
        "时刻" => (&[], vec![], TypeSet::named("浮")),
        "长度" => (&[], vec![TypeSet::any()], TypeSet::named("整")),
        "类型" => (&[], vec![TypeSet::any()], TypeSet::named("文")),
        "转整" => (
            &[],
            vec![TypeSet::union(vec![
                TypeSet::named("数"),
                TypeSet::named("文"),
                TypeSet::named("理"),
            ])],
            TypeSet::named("整"),
        ),
        "转浮" => (
            &[],
            vec![TypeSet::union(vec![
                TypeSet::named("数"),
                TypeSet::named("文"),
            ])],
            TypeSet::named("浮"),
        ),
        "追加" => (&["甲"], vec![list_of(a()), a()], list_of(a())),
        "弹出" => (&["甲"], vec![list_of(a())], a()),
        "有键" => (
            &["键", "值"],
            vec![map_of(k(), v()), k()],
            TypeSet::named("理"),
        ),
        "插入" => (
            &["甲"],
            vec![list_of(a()), TypeSet::named("数"), a()],
            list_of(a()),
        ),
        "删除" => (&["甲"], vec![list_of(a()), TypeSet::named("数")], a()),
        "键列" => (&["键", "值"], vec![map_of(k(), v())], list_of(k())),
        "值列" => (&["键", "值"], vec![map_of(k(), v())], list_of(v())),
        "遍" => (&["甲"], vec![iterable_of(a())], iterator_of(a())),
        "续" => (
            &["甲"],
            vec![iterator_of(a())],
            tuple_of(vec![TypeSet::named("理"), nullable_of(a())]),
        ),
        "范围" => (
            &[],
            vec![TypeSet::named("数"), TypeSet::named("数")],
            iterator_of(TypeSet::named("数")),
        ),
        "步进范围" => (
            &[],
            vec![
                TypeSet::named("数"),
                TypeSet::named("数"),
                TypeSet::named("数"),
            ],
            iterator_of(TypeSet::named("数")),
        ),
        "映射" => (
            &["甲", "乙"],
            vec![iterable_of(a()), func_of(vec![a()], b())],
            iterator_of(b()),
        ),
        "筛选" => (
            &["甲"],
            vec![iterable_of(a()), func_of(vec![a()], TypeSet::named("理"))],
            iterator_of(a()),
        ),
        "折叠" => (
            &["甲", "乙"],
            vec![iterable_of(a()), b(), func_of(vec![b(), a()], b())],
            b(),
        ),
        "排序" | "反转" => (&["甲"], vec![iterable_of(a())], list_of(a())),
        "按排序" => (
            &["甲", "乙"],
            vec![iterable_of(a()), func_of(vec![a()], b())],
            list_of(a()),
        ),
        "包含" => (
            &[],
            vec![iterable_of(TypeSet::any()), TypeSet::any()],
            TypeSet::named("理"),
        ),
        "寻找" => (
            &["甲"],
            vec![iterable_of(a()), func_of(vec![a()], TypeSet::named("理"))],
            tuple_of(vec![TypeSet::named("理"), nullable_of(a())]),
        ),
        "取消" => (&["甲"], vec![task_of(a())], TypeSet::named("理")),
        "任务状态" => (&["甲"], vec![task_of(a())], TypeSet::named("文")),
        "并候" => (&["甲"], vec![readonly_list_of(task_of(a()))], list_of(a())),
        _ => return None,
    };
    let canonical_name = BUILTIN_NAMES.iter().copied().find(|&n| n == name)?;
    Some(BuiltinScheme {
        name: canonical_name,
        type_params,
        params,
        result,
    })
}

pub(crate) fn builtin_signatures() -> Vec<(&'static str, String)> {
    BUILTIN_NAMES
        .iter()
        .filter_map(|&name| {
            builtin_scheme(name).map(|scheme| (scheme.name, scheme.display_signature()))
        })
        .collect()
}

pub(crate) fn builtin_signature(name: &str) -> Option<String> {
    builtin_scheme(name).map(|scheme| scheme.display_signature())
}

struct TypeVarBinding {
    ty: TypeSet,
    locked: bool,
}

fn bind_type_vars(
    pattern: &TypeSet,
    actual: &TypeSet,
    bindings: &mut BTreeMap<String, TypeVarBinding>,
    allow_widen: bool,
    lock_var: bool,
) {
    if actual.is_any() {
        return;
    }
    let [single] = pattern.variants.as_slice() else {
        return;
    };
    match single {
        StaticType::TypeVar(var) => match bindings.get_mut(var) {
            None => {
                bindings.insert(
                    var.clone(),
                    TypeVarBinding {
                        ty: actual.clone(),
                        locked: lock_var,
                    },
                );
            }
            Some(existing) => {
                if lock_var {
                    existing.locked = true;
                } else if allow_widen && !existing.locked {
                    existing.ty = TypeSet::union(vec![existing.ty.clone(), actual.clone()]);
                }
            }
        },
        StaticType::Named(NamedType::Declared(pat_id, pat_args)) if !pat_args.is_empty() => {
            for ty in &actual.variants {
                if let StaticType::Named(NamedType::Declared(act_id, act_args)) = ty
                    && act_id == pat_id
                    && act_args.len() == pat_args.len()
                {
                    for (pat, act) in pat_args.iter().zip(act_args) {
                        bind_type_vars(pat, act, bindings, allow_widen, lock_var);
                    }
                }
            }
        }
        StaticType::Iterable(elem_pat) => {
            if let Some(actual_elem) = actual.iterable_element() {
                bind_type_vars(elem_pat, &actual_elem, bindings, allow_widen, lock_var);
            }
        }
        StaticType::List(elem_pat) => {
            let elements = actual
                .variants
                .iter()
                .filter_map(|ty| match ty {
                    StaticType::List(element) => Some(element.as_ref().clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !elements.is_empty() {
                bind_type_vars(elem_pat, &TypeSet::union(elements), bindings, false, true);
            }
        }
        StaticType::ReadOnlyList(elem_pat) => {
            let elements = actual
                .variants
                .iter()
                .filter_map(|ty| match ty {
                    StaticType::List(element) | StaticType::ReadOnlyList(element) => {
                        Some(element.as_ref().clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !elements.is_empty() {
                bind_type_vars(
                    elem_pat,
                    &TypeSet::union(elements),
                    bindings,
                    allow_widen,
                    lock_var,
                );
            }
        }
        StaticType::Iterator(elem_pat) => {
            let elements = actual
                .variants
                .iter()
                .filter_map(|ty| match ty {
                    StaticType::Iterator(element) => Some(element.as_ref().clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !elements.is_empty() {
                bind_type_vars(
                    elem_pat,
                    &TypeSet::union(elements),
                    bindings,
                    allow_widen,
                    lock_var,
                );
            }
        }
        StaticType::Map(key_pat, val_pat) => {
            let mut keys = Vec::new();
            let mut values = Vec::new();
            for ty in &actual.variants {
                if let StaticType::Map(k, v) = ty {
                    keys.push(k.as_ref().clone());
                    values.push(v.as_ref().clone());
                }
            }
            if !keys.is_empty() {
                bind_type_vars(key_pat, &TypeSet::union(keys), bindings, false, true);
                bind_type_vars(val_pat, &TypeSet::union(values), bindings, false, true);
            }
        }
        StaticType::Task(res_pat) => {
            let results = actual
                .variants
                .iter()
                .filter_map(|ty| match ty {
                    StaticType::Task(result) => Some(result.as_ref().clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !results.is_empty() {
                bind_type_vars(
                    res_pat,
                    &TypeSet::union(results),
                    bindings,
                    allow_widen,
                    lock_var,
                );
            }
        }
        StaticType::Tuple(item_pats) => {
            for ty in &actual.variants {
                if let StaticType::Tuple(actual_items) = ty
                    && actual_items.len() == item_pats.len()
                {
                    for (pat, act) in item_pats.iter().zip(actual_items) {
                        bind_type_vars(pat, act, bindings, allow_widen, lock_var);
                    }
                }
            }
        }
        StaticType::Function(pat_fn) => {
            for ty in &actual.variants {
                if let StaticType::Function(actual_fn) = ty
                    && actual_fn.accepts_arity(pat_fn.params.len())
                {
                    for (idx, pat) in pat_fn.params.iter().enumerate() {
                        if let Some(act) = actual_fn.param_type_at(idx) {
                            bind_type_vars(pat, act, bindings, false, false);
                        }
                    }
                    bind_type_vars(
                        &pat_fn.result,
                        &actual_fn.result,
                        bindings,
                        allow_widen,
                        false,
                    );
                }
            }
        }
        StaticType::Named(NamedType::Declared(pat_id, pat_args)) if !pat_args.is_empty() => {
            for ty in &actual.variants {
                if let StaticType::Named(NamedType::Declared(act_id, act_args)) = ty
                    && act_id == pat_id
                    && act_args.len() == pat_args.len()
                {
                    for (pat, act) in pat_args.iter().zip(act_args) {
                        bind_type_vars(pat, act, bindings, false, true);
                    }
                }
            }
        }
        StaticType::Any | StaticType::Named(_) | StaticType::GenericParam(_) => {}
    }
}

fn substitute_type_vars(ty: &TypeSet, bindings: &BTreeMap<String, TypeSet>) -> TypeSet {
    let variants = ty
        .variants
        .iter()
        .map(|variant| substitute_static_type(variant, bindings))
        .collect::<Vec<_>>();
    TypeSet::union(variants)
}

fn substitute_static_type(ty: &StaticType, bindings: &BTreeMap<String, TypeSet>) -> TypeSet {
    match ty {
        StaticType::TypeVar(var) => bindings.get(var).cloned().unwrap_or_else(TypeSet::any),
        StaticType::GenericParam(name) => TypeSet::generic_param(name),
        StaticType::Any => TypeSet::any(),
        StaticType::Named(NamedType::Builtin(name)) => {
            TypeSet::single(StaticType::Named(NamedType::Builtin(name.clone())))
        }
        StaticType::Named(NamedType::Declared(id, args)) => TypeSet::declared_generic(
            id.clone(),
            args.iter()
                .map(|arg| substitute_type_vars(arg, bindings))
                .collect(),
        ),
        StaticType::List(element) => list_of(substitute_type_vars(element, bindings)),
        StaticType::ReadOnlyList(element) => {
            readonly_list_of(substitute_type_vars(element, bindings))
        }
        StaticType::Iterator(element) => iterator_of(substitute_type_vars(element, bindings)),
        StaticType::Iterable(element) => iterable_of(substitute_type_vars(element, bindings)),
        StaticType::Map(key, value) => map_of(
            substitute_type_vars(key, bindings),
            substitute_type_vars(value, bindings),
        ),
        StaticType::Task(result) => task_of(substitute_type_vars(result, bindings)),
        StaticType::Tuple(items) => tuple_of(
            items
                .iter()
                .map(|item| substitute_type_vars(item, bindings))
                .collect(),
        ),
        StaticType::Function(function) => FunctionType {
            type_params: function.type_params.clone(),
            params: function
                .params
                .iter()
                .map(|param| substitute_type_vars(param, bindings))
                .collect(),
            min_arity: function.min_arity,
            variadic: function
                .variadic
                .as_ref()
                .map(|var| substitute_type_vars(var, bindings)),
            result: substitute_type_vars(&function.result, bindings),
        }
        .to_type_set(),
    }
}

fn build_generic_subst(
    type_params: &[TypeParamInfo],
    type_args: &[TypeSet],
) -> BTreeMap<String, TypeSet> {
    let mut subst = BTreeMap::new();
    for (idx, tp) in type_params.iter().enumerate() {
        let arg = type_args.get(idx).cloned().unwrap_or_else(TypeSet::any);
        subst.insert(tp.name.clone(), arg);
    }
    subst
}

fn substitute_generic_params(ty: &TypeSet, subst: &BTreeMap<String, TypeSet>) -> TypeSet {
    if subst.is_empty() {
        return ty.clone();
    }
    let variants = ty
        .variants
        .iter()
        .map(|variant| substitute_generic_static_type(variant, subst))
        .collect::<Vec<_>>();
    TypeSet::union(variants)
}

fn substitute_generic_static_type(ty: &StaticType, subst: &BTreeMap<String, TypeSet>) -> TypeSet {
    match ty {
        StaticType::GenericParam(name) => subst
            .get(name)
            .cloned()
            .unwrap_or_else(|| TypeSet::generic_param(name)),
        StaticType::TypeVar(var) => TypeSet::type_var(var),
        StaticType::Any => TypeSet::any(),
        StaticType::Named(NamedType::Builtin(name)) => {
            TypeSet::single(StaticType::Named(NamedType::Builtin(name.clone())))
        }
        StaticType::Named(NamedType::Declared(id, args)) => TypeSet::declared_generic(
            id.clone(),
            args.iter()
                .map(|arg| substitute_generic_params(arg, subst))
                .collect(),
        ),
        StaticType::List(element) => list_of(substitute_generic_params(element, subst)),
        StaticType::ReadOnlyList(element) => {
            readonly_list_of(substitute_generic_params(element, subst))
        }
        StaticType::Iterator(element) => iterator_of(substitute_generic_params(element, subst)),
        StaticType::Iterable(element) => iterable_of(substitute_generic_params(element, subst)),
        StaticType::Map(key, value) => map_of(
            substitute_generic_params(key, subst),
            substitute_generic_params(value, subst),
        ),
        StaticType::Task(result) => task_of(substitute_generic_params(result, subst)),
        StaticType::Tuple(items) => tuple_of(
            items
                .iter()
                .map(|item| substitute_generic_params(item, subst))
                .collect(),
        ),
        StaticType::Function(function) => {
            let mut inner_subst = subst.clone();
            for tp in &function.type_params {
                inner_subst.remove(&tp.name);
            }
            FunctionType {
                type_params: function.type_params.clone(),
                params: function
                    .params
                    .iter()
                    .map(|param| substitute_generic_params(param, &inner_subst))
                    .collect(),
                min_arity: function.min_arity,
                variadic: function
                    .variadic
                    .as_ref()
                    .map(|var| substitute_generic_params(var, &inner_subst)),
                result: substitute_generic_params(&function.result, &inner_subst),
            }
            .to_type_set()
        }
    }
}

fn generic_params_to_type_vars(ty: &TypeSet, names: &HashSet<String>) -> TypeSet {
    let variants = ty
        .variants
        .iter()
        .map(|variant| match variant {
            StaticType::GenericParam(name) if names.contains(name) => TypeSet::type_var(name),
            StaticType::GenericParam(name) => TypeSet::generic_param(name),
            StaticType::TypeVar(var) => TypeSet::type_var(var),
            StaticType::Any => TypeSet::any(),
            StaticType::Named(NamedType::Builtin(name)) => {
                TypeSet::single(StaticType::Named(NamedType::Builtin(name.clone())))
            }
            StaticType::Named(NamedType::Declared(id, args)) => TypeSet::declared_generic(
                id.clone(),
                args.iter()
                    .map(|arg| generic_params_to_type_vars(arg, names))
                    .collect(),
            ),
            StaticType::List(element) => list_of(generic_params_to_type_vars(element, names)),
            StaticType::ReadOnlyList(element) => {
                readonly_list_of(generic_params_to_type_vars(element, names))
            }
            StaticType::Iterator(element) => {
                iterator_of(generic_params_to_type_vars(element, names))
            }
            StaticType::Iterable(element) => {
                iterable_of(generic_params_to_type_vars(element, names))
            }
            StaticType::Map(key, value) => map_of(
                generic_params_to_type_vars(key, names),
                generic_params_to_type_vars(value, names),
            ),
            StaticType::Task(result) => task_of(generic_params_to_type_vars(result, names)),
            StaticType::Tuple(items) => tuple_of(
                items
                    .iter()
                    .map(|item| generic_params_to_type_vars(item, names))
                    .collect(),
            ),
            StaticType::Function(function) => FunctionType {
                type_params: function.type_params.clone(),
                params: function
                    .params
                    .iter()
                    .map(|param| generic_params_to_type_vars(param, names))
                    .collect(),
                min_arity: function.min_arity,
                variadic: function
                    .variadic
                    .as_ref()
                    .map(|var| generic_params_to_type_vars(var, names)),
                result: generic_params_to_type_vars(&function.result, names),
            }
            .to_type_set(),
        })
        .collect::<Vec<_>>();
    TypeSet::union(variants)
}

fn builtin(name: &str) -> Option<Binding> {
    let scheme = builtin_scheme(name)?;
    let empty = BTreeMap::new();
    let params = scheme
        .params
        .iter()
        .map(|param| substitute_type_vars(param, &empty))
        .collect::<Vec<_>>();
    let result = substitute_type_vars(&scheme.result, &empty);
    let function = FunctionType::fixed(params, result);
    Some(Binding {
        ty: function.to_type_set(),
        mutable: false,
        function: Some(function),
        class_id: None,
        enum_id: None,
        declared_ty: None,
        module: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn check_project(
        name: &str,
        modules: &[(&str, &str)],
        entry: &str,
    ) -> Result<(), Vec<TypeError>> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("yanxu-types-{name}-{unique}"));
        fs::create_dir_all(&root).unwrap();
        for (path, source) in modules {
            fs::write(root.join(path), source).unwrap();
        }
        let entry_path = root.join("main.yx");
        fs::write(&entry_path, entry).unwrap();
        let statements = crate::parse_named(entry, entry_path.display().to_string()).unwrap();
        let result = check_in_directory(&statements, &root);
        fs::remove_dir_all(root).unwrap();
        result
    }

    #[test]
    fn accepts_union_and_rejects_certain_mismatch() {
        let ok = crate::parse("定 值：数|文 为「善」；").unwrap();
        check(&ok).unwrap();

        let bad = crate::parse("定 值：数 为「非数」；").unwrap();
        let errors = check(&bad).unwrap_err();
        assert!(errors[0].to_string().contains("应为 数"));
    }

    #[test]
    fn any_annotation_accepts_and_propagates_dynamic_values() {
        let source = r#"
            定 初值：任意 为 空；
            令 值：任意 为 1；
            置 值 为「文」；
            法 原样（参数：任意）：任意 则 归 参数；终
            定 结果：任意 为 原样（【1，2】）；
        "#;
        check(&crate::parse(source).unwrap()).unwrap();
    }

    #[test]
    fn checks_function_arguments_without_running() {
        let source = "法 加一（值：数）：数 则 归 值 加 1；终 加一（「一」）；";
        let statements = crate::parse(source).unwrap();
        let errors = check(&statements).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("参数应为 数"))
        );
    }

    #[test]
    fn unannotated_function_result_remains_dynamic() {
        let source =
            "法 递归（数）则 若 数 小于 1 则 归 1；终 归 递归（数 减 1） 加 1；终 言 递归（3）；";
        check(&crate::parse(source).unwrap()).unwrap();
    }

    #[test]
    fn infers_container_elements_and_function_annotations() {
        let ok = r#"
            法 加一（值：数）：数 则 归 值 加 1；终
            法 应用（操作：法（数）：数，值：数）：数 则 归 操作（值）；终
            定 数列：列<数> 为【1，2，3】；
            定 所得：数 为 应用（加一，数列【0】）；
        "#;
        check(&crate::parse(ok).unwrap()).unwrap();

        let bad = crate::parse("定 数列：列<数> 为【1，「二」】；").unwrap();
        let errors = check(&bad).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("列<数>")));
    }

    #[test]
    fn narrows_nullable_values_in_control_flow() {
        let source = r#"
            法 加一或零（值：数?）：数 则
                若 值 不等于 空 则 归 值 加 1；终
                归 0；
            终
        "#;
        check(&crate::parse(source).unwrap()).unwrap();
    }

    #[test]
    fn verifies_protocol_conformance_and_member_types() {
        let good = r#"
            协 可命名 则 域 姓名：文；法 显示（）：文；终
            类 用户 纳 可命名 则
                公 只 域 姓名：文；
                法 初始化（姓名：文）则 置 此.姓名 为 姓名；终
                法 显示（）：文 则 归 此.姓名；终
            终
            定 某人：可命名 为 用户（「言序」）；
            定 名字：文 为 某人.显示（）；
        "#;
        check(&crate::parse(good).unwrap()).unwrap();

        let bad = r#"
            协 可命名 则 法 显示（）：文；终
            类 坏 纳 可命名 则 法 显示（）：数 则 归 1；终 终
        "#;
        let errors = check(&crate::parse(bad).unwrap()).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("不符合协"))
        );
    }

    #[test]
    fn checks_expanded_standard_module_signatures() {
        let source = r#"
            引「标准:路径」为 路径；
            引「标准:哈希」为 哈希；
            引「标准:统计」为 统计；
            引「标准:CSV」为 CSV；
            引「标准:随机」为 随机；
            引「标准:标识」为 标识；
            引「标准:模板」为 模板；
            引「标准:校验」为 校验；
            引「标准:Base64」为 Base64；
            引「标准:正则」为 正则；
            引「标准:URL」为 URL；
            引「标准:日期」为 日期；
            定 文件：文? 为 路径.文件名（「甲/乙.yx」）；
            定 摘要：文 为 哈希.SHA256（「言序」）；
            定 平均：数 为 统计.平均（【1，2，3】）；
            定 表：列<列<文>> 为 CSV.解析（「甲,乙」）；
            定 项：文 为 表【0】【1】；
            定 随机数：数 为 随机.整数（42，10，20）；
            定 标号：文 为 标识.稳定UUID（「言序」）；
            定 页面：文 为 模板.插值（「{{name}}」，「name」，「言序」）；
            定 地址可用：理 为 校验.电子邮件（「hello@yanxu.dev」）；
            定 编码值：文 为 Base64.编码（「言序」）；
            定 匹配项：文? 为 正则.首项（「[0-9]+」，「甲12乙」）；
            定 地址主机：文? 为 URL.主机（「https://yanxu.dev/」）；
            定 地址端口：数? 为 URL.端口（「https://yanxu.dev:8443/」）；
            定 明日：文 为 日期.加天（「2024-01-01」，1）；
        "#;
        check(&crate::parse(source).unwrap()).unwrap();

        let bad = crate::parse("引「标准:统计」为 统计；定 坏：数 为 统计.平均（【1，「二」】）；")
            .unwrap();
        let errors = check(&bad).unwrap_err();
        assert!(errors.iter().any(|error| error.message.contains("列<数>")));
    }

    #[test]
    fn infers_async_task_results_and_rejects_awaiting_plain_values() {
        let source = r#"
            异 法 加一（值：数）：数 则 归 值 加 1；终
            定 工作：任务<数> 为 加一（1）；
            定 所得：数 为 候 工作；
            定 状态：文 为 任务状态（工作）；
        "#;
        check(&crate::parse(source).unwrap()).unwrap();

        let errors = check(&crate::parse("定 坏：数 为 候 1；").unwrap()).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("须收任务"))
        );
    }

    #[test]
    fn infers_fold_result_from_the_initial_accumulator() {
        let source = r#"
            法 相加（合计：数，分数：数）：数 则
                归 合计 加 分数；
            终
            定 总分：数 为 折叠（【1，2，3】，0，相加）；
        "#;
        check(&crate::parse(source).unwrap()).unwrap();
    }

    #[test]
    fn checks_cross_module_inheritance_protocols_and_nested_types() {
        let base = r#"
            公 协 可描述 则 法 描述（）：文；终
            公 类 视图 纳 可描述 则
                公 域 标题：文；
                公 法 描述（）：文 则 归 此.标题；终
                公 静 法 种类（）：文 则 归「视图」；终
            终
        "#;
        let entry = r#"
            引「base.yx」为 基础；
            公 类 按钮 承 基础.视图 纳 基础.可描述 则
                公 域 子项：列<基础.视图>；
                公 域 候选：基础.视图?；
                公 法 描述（）：文 则 归 父.描述（）加「按钮」；终
            终
            公 法 包装（内容：基础.视图）：基础.视图 则 归 内容；终
            定 父值：基础.视图 为 按钮（）；
            定 协值：基础.可描述 为 按钮（）；
            定 嵌套：典<文，元<基础.视图，任务<基础.视图>>> 为 {}；
            定 转换：法（基础.视图）：基础.视图 为 包装；
            令 待判：基础.视图|文 为 按钮（）；
            若 待判 是 按钮 则
                定 已窄：按钮 为 待判；
                定 类名：文 为 基础.视图.种类（）；
            终
            若 父值 是 基础.视图 则 定 仍为父：基础.视图 为 父值；终
        "#;
        check_project("cross-module", &[("base.yx", base)], entry).unwrap();
    }

    #[test]
    fn reports_cross_module_override_and_protocol_failures() {
        let base = r#"
            公 协 可描述 则 法 描述（值：文）：文；终
            公 类 视图 则 公 法 描述（值：文）：文 则 归 值；终 终
        "#;
        let entry = r#"
            引「base.yx」为 基础；
            类 坏覆写 承 基础.视图 则
                法 描述（值：数）：文 则 归「坏」；终
            终
            类 坏协议 纳 基础.可描述 则
                法 描述（值：数）：文 则 归「坏」；终
            终
        "#;
        let errors = check_project("bad-oop", &[("base.yx", base)], entry).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("参数或归值须与父类签名一致"))
        );
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("不符合协"))
        );
    }

    #[test]
    fn canonical_ids_separate_same_names_and_ignore_import_aliases() {
        let module = "公 类 节点 则 终";
        let entry = r#"
            引「a.yx」为 甲；
            引「b.yx」为 乙；
            引「a.yx」为 核心；
            定 左：甲.节点 为 甲.节点（）；
            定 同一：核心.节点 为 左；
            定 右：乙.节点 为 乙.节点（）；
            若 左 是 核心.节点 则 定 仍同一：甲.节点 为 左；终
        "#;
        check_project("same-name", &[("a.yx", module), ("b.yx", module)], entry).unwrap();

        let bad = r#"
            引「a.yx」为 甲；引「b.yx」为 乙；
            定 左：甲.节点 为 甲.节点（）；
            定 错：乙.节点 为 左；
        "#;
        let errors =
            check_project("same-name-bad", &[("a.yx", module), ("b.yx", module)], bad).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("变量“错”应为"))
        );
    }

    #[test]
    fn diagnoses_private_bare_and_wrong_kind_qualified_paths() {
        let base = r#"
            类 私类 则 终
            协 私协 则 终
            公 协 可协议 则 终
            公 类 公开类 则 终
            公 定 值：数 为 1；
        "#;
        let entry = r#"
            引「base.yx」为 基础；
            定 裸：公开类 为 基础.公开类（）；
            定 私类值：基础.私类 为 基础.公开类（）；
            定 私协值：基础.私协 为 基础.公开类（）；
            定 非类型：基础.值 为 1；
            定 坏中段：基础.值.内部 为 1；
            定 无别名：未知.公开类 为 基础.公开类（）；
            定 缺成员：基础.不存在 为 基础.公开类（）；
            类 错父 承 基础.可协议 则 终
            类 错纳 纳 基础.公开类 则 终
        "#;
        let errors = check_project("path-errors", &[("base.yx", base)], entry).unwrap_err();
        let messages = errors
            .iter()
            .map(|error| error.message.as_str())
            .collect::<Vec<_>>();
        assert!(messages.iter().any(|message| message.contains("不可裸写")));
        assert!(
            messages
                .iter()
                .filter(|message| message.contains("未公开成员"))
                .count()
                >= 2
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("不是类、枚或协"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("中间段“值”不是模块"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("模块别名“未知”不存在"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("未公开成员“不存在”"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("不可用作类"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("不可用作协"))
        );
    }

    #[test]
    fn follows_three_level_public_module_reexports() {
        let leaf = "公 类 按钮 则 公 法 名称（）：文 则 归「按钮」；终 终";
        let middle = "公 引「leaf.yx」为 组件；";
        let facade = "公 引「middle.yx」为 场景；";
        let entry = r#"
            引「facade.yx」为 界面；
            类 特殊按钮 承 界面.场景.组件.按钮 则
                法 名称（）：文 则 归 父.名称（）加「特别」；终
            终
            定 根：界面.场景.组件.按钮 为 特殊按钮（）；
        "#;
        check_project(
            "facade",
            &[
                ("leaf.yx", leaf),
                ("middle.yx", middle),
                ("facade.yx", facade),
            ],
            entry,
        )
        .unwrap();
    }

    #[test]
    fn rejects_public_api_leaks_and_reports_reexport_cycles() {
        let leaking = r#"
            类 私密 则 终
            公 法 泄漏（值：私密）：私密 则 归 值；终
            公 类 容器 则 公 域 内容：私密；终
        "#;
        let errors = check_project("leak", &[], leaking).unwrap_err();
        assert!(
            errors
                .iter()
                .filter(|error| error.message.contains("泄漏不可访问的私有类型"))
                .count()
                >= 2
        );

        let errors = check_project(
            "cycle",
            &[
                ("a.yx", "公 引「b.yx」为 乙；"),
                ("b.yx", "公 引「a.yx」为 甲；"),
            ],
            "引「a.yx」为 甲；",
        )
        .unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("模块类型检查循环相引")
                    && error.message.contains('→'))
        );
    }

    #[test]
    fn infers_builtin_type_variables_across_iterators_collections_and_tasks() {
        let source = r#"
            引「标准:数学」为 数学；
            法 转文（值：数）：文 则 归「数」；终
            法 宽判（值：数|文）：理 则 归 真；终
            法 拼文（累计：文，项：数）：文 则 归 累计；终
            法 可空累（累计：数?，项：数）：数? 则 归 项；终
            法 窄返累（累计：数?，项：数）：数 则 归 项；终
            异 法 产数（）：数 则 归 1；终
            异 法 产文（）：文 则 归「甲」；终

            定 数列：列<数> 为【1，2，3】；
            定 文流：遍器<文> 为 映射（数列，转文）；
            定 绝对流：遍器<数> 为 映射（数列，数学.绝对值）；
            定 筛流：遍器<数> 为 筛选（数列，宽判）；
            定 排后：列<数> 为 排序（筛流）；
            定 反后：列<文> 为 反转（文流）；
            定 长流：遍器<数> 为 映射（【「甲」，「乙丙」】，长度）；
            定 范围流：遍器<数> 为 范围（1，5）；
            定 步进流：遍器<数> 为 步进范围（0，10，2）；
            定 首步：元<理，数|空> 为 续（遍（数列））；
            定 寻果：元<理，数|空> 为 寻找（数列，宽判）；
            定 折文：文 为 折叠（数列，「初」，拼文）；
            定 折可空：数? 为 折叠（数列，空，可空累）；
            定 折窄返：数? 为 折叠（数列，空，窄返累）；

            逐 项 于 文流 则
                定 单项：文 为 项；
            终
            逐 正数 于 绝对流 则
                定 正值：数 为 正数；
            终

            令 可变列：列<数> 为【1，2】；
            定 追后：列<数> 为 追加（可变列，3）；
            定 插后：列<数> 为 插入（可变列，0，4）；
            定 弹项：数 为 弹出（可变列）；
            定 删项：数 为 删除（可变列，0）；

            定 字典：典<文，数> 为 {「甲」：1，「乙」：2}；
            定 有甲：理 为 有键（字典，「甲」）；
            定 全部键：列<文> 为 键列（字典）；
            定 全部值：列<数> 为 值列（字典）；
            定 含数：理 为 包含（数列，2）；

            定 任务一：任务<数> 为 产数（）；
            定 任务二：任务<数> 为 产数（）；
            定 取消果：理 为 取消（任务一）；
            定 状态文：文 为 任务状态（任务一）；
            定 并果：列<数> 为 并候（【任务一，任务二】）；
            定 混合任务：列<任务<数>|任务<文>> 为【产数（），产文（）】；
            定 混合果：列<数|文> 为 并候（混合任务）；
        "#;
        let statements = crate::parse(source).unwrap();
        check(&statements).unwrap();
    }

    #[test]
    fn rejects_builtin_type_variable_conflicts_and_container_widening() {
        let cases = [
            (
                "法 需文（值：文）：数 则 归 1；终\n定 错：遍器<数> 为 映射（【1，2】，需文）；",
                "参数应为 法（整）：数，实为 法（文）：数",
            ),
            (
                "法 转文（值：数）：文 则 归「甲」；终\n定 错：遍器<数> 为 映射（【1，2】，转文）；",
                "应为 遍器<数>，实为 遍器<文>",
            ),
            (
                "引「标准:数学」为 数学；\n定 错：遍器<数> 为 映射（【「甲」】，数学.绝对值）；",
                "参数应为 法（文）：数，实为 法（数）：数",
            ),
            (
                "法 非理（值：数）：文 则 归「假」；终\n定 错 为 筛选（【1，2】，非理）；",
                "参数应为 法（整）：理，实为 法（数）：文",
            ),
            (
                "法 恒真（值：数）：理 则 归 真；终\n定 错 为 筛选（123，恒真）；",
                "参数应为 可遍<数>，实为 整",
            ),
            (
                "法 原样（值：数）：数 则 归 值；终\n定 可空列：列<数>? 为 空；\n定 错 为 映射（可空列，原样）；",
                "参数应为 可遍<数>，实为 空|列<数>",
            ),
            (
                "法 错累（累计：文，项：数）：文 则 归 累计；终\n定 错 为 折叠（【1，2】，0，错累）；",
                "参数应为 法（整|文，整）：整|文，实为 法（文，数）：文",
            ),
            (
                "法 扩返（累计：数，项：数）：数|文 则 归「坏」；终\n定 错 为 折叠（【1，2】，0，扩返）；",
                "参数应为 法（数|文，整）：数|文，实为 法（数，数）：数|文",
            ),
            (
                "令 列表：列<数> 为【1，2】；\n定 混：数|文 为 1；\n追加（列表，混）；",
                "参数应为 数，实为 数|文",
            ),
            (
                "令 列表：列<数> 为【1，2】；\n定 混：数|文 为 1；\n插入（列表，0，混）；",
                "参数应为 数，实为 数|文",
            ),
            (
                "令 列表：列<数> 为【1，2】；\n定 错：文 为 弹出（列表）；",
                "应为 文，实为 数",
            ),
            (
                "令 列表：列<数> 为【1，2】；\n定 错：文 为 删除（列表，0）；",
                "应为 文，实为 数",
            ),
            (
                "定 字典：典<文，数> 为 {「甲」：1}；\n定 错：理 为 有键（字典，1）；",
                "参数应为 文，实为 整",
            ),
            (
                "定 字典：典<文，数> 为 {「甲」：1}；\n定 错：列<数> 为 键列（字典）；",
                "应为 列<数>，实为 列<文>",
            ),
            (
                "定 字典：典<文，数> 为 {「甲」：1}；\n定 错：列<文> 为 值列（字典）；",
                "应为 列<文>，实为 列<数>",
            ),
            (
                "定 错 为 并候（【1，2】）；",
                "参数应为 只读列<任务<任意>>，实为 列<整>",
            ),
            (
                "异 法 产数（）：数 则 归 1；终\n定 坏列：列<任务<数>|数> 为【产数（），1】；\n定 错 为 并候（坏列）；",
                "参数应为 只读列<任务<数>>，实为 列<数|任务<数>>",
            ),
            ("定 错 为 包含（123，1）；", "参数应为 可遍<任意>，实为 整"),
        ];
        for (source, expected_snippet) in cases {
            let statements = crate::parse(source).unwrap();
            let errors =
                check(&statements).expect_err(&format!("预期以下源码报类型错：\n{source}"));
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains(expected_snippet)),
                "源码：\n{source}\n实际错误：{errors:?}"
            );
        }
    }

    #[test]
    fn preserves_dynamic_unannotated_builtin_calls_and_local_shadowing() {
        let source = r#"
            法 倍（项） 则 归 项 乘 2；终
            法 大于一（项） 则 归 项 大于 1；终
            法 累加（累计，项） 则 归 累计 加 项；终
            定 流 为 映射（【1，2，3】，倍）；
            定 筛 为 筛选（流，大于一）；
            定 总：数 为 折叠（【1，2，3】，0，累加）；
            定 寻 为 寻找（【1，2，3】，大于一）；
            定 补后：列<数> 为 追加（【】，1）；

            法 排序（值：数）：文 则 归「局部覆盖」；终
            定 覆盖果：文 为 排序（42）；
        "#;
        let statements = crate::parse(source).unwrap();
        check(&statements).unwrap();
    }

    fn run_checked_with_cache(
        entry: &Path,
        cache_root: &Path,
    ) -> (Result<(), Vec<TypeError>>, usize, usize) {
        let source = fs::read_to_string(entry).unwrap();
        let statements = crate::parse_named(&source, entry.display().to_string()).unwrap();
        let mut checker = Checker::new();
        checker.cache_root = Some(cache_root.to_path_buf());
        let dir = entry.parent().unwrap_or_else(|| Path::new("."));
        checker.configure_directory(&statements, dir);
        checker.check_root_module(&statements);
        let hits = checker.disk_cache_hits;
        let misses = checker.disk_cache_misses;
        (checker.finish(), hits, misses)
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "yanxu-type-cache-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn persistent_summary_cache_reuses_classes_protocols_and_early_cutoffs() {
        let root = unique_temp_dir("hit-and-early-cutoff");
        let cache = root.join("cache");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();

        let base = src.join("基.yx");
        let mid = src.join("中.yx");
        let main = src.join("主.yx");

        fs::write(
            &base,
            r#"
                公 协 可读 则 法 取（）：数；终
                公 类 盒 纳 可读 则
                    公 域 值：数 为 1；
                    公 法 取（）：数 则 归 此.值；终
                终
                公 法 造（）：数 则 归 10；终
            "#,
        )
        .unwrap();
        fs::write(
            &mid,
            r#"
                引「基.yx」为 基；
                公 类 子盒 承 基.盒 则
                    公 法 双倍（）：数 则 归 此.取（）乘 2；终
                终
                公 定 常量：数 为 基.造（）；
            "#,
        )
        .unwrap();
        fs::write(
            &main,
            r#"
                引「基.yx」为 基；
                引「中.yx」为 中；
                定 器：基.可读 为 中.子盒（）；
                定 乙：数 为 器.取（）加 中.常量；
            "#,
        )
        .unwrap();

        // 1. Cold run: both 基.yx and 中.yx miss and populate disk cache.
        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!(hits, 0);
        assert_eq!(misses, 2);

        // 2. Warm run: both 基.yx and 中.yx hit disk cache, preserving class/protocol hierarchy.
        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!(hits, 2);
        assert_eq!(misses, 0);

        // 3. Private body change in 基.yx without changing public API:
        //    基.yx misses and re-checks, while 中.yx still hits via early-cutoff!
        fs::write(
            &base,
            r#"
                公 协 可读 则 法 取（）：数；终
                公 类 盒 纳 可读 则
                    公 域 值：数 为 99；
                    公 法 取（）：数 则 归 此.值 加 1；终
                终
                公 法 造（）：数 则 归 42；终
            "#,
        )
        .unwrap();
        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!(misses, 1);
        assert_eq!(hits, 1);

        // 4. Breaking public API change in 基.yx invalidates 中.yx transitively and reports error!
        fs::write(
            &base,
            r#"
                公 协 可读 则 法 取（）：数；终
                公 类 盒 纳 可读 则
                    公 域 值：数 为 99；
                    公 法 取（）：数 则 归 此.值；终
                终
                公 法 造（）：文 则 归「变了」；终
            "#,
        )
        .unwrap();
        let (res, _, misses) = run_checked_with_cache(&main, &cache);
        let errors = res.expect_err("expected transitive type error after public API change");
        assert!(misses >= 2);
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("数") && e.message.contains("文"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_summary_cache_fails_closed_on_corrupt_or_mismatched_entries() {
        let root = unique_temp_dir("corrupt-fail-closed");
        let cache = root.join("cache");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();

        let dep = src.join("子.yx");
        let main = src.join("主.yx");
        fs::write(&dep, "公 定 值：数 为 7；\n").unwrap();
        fs::write(&main, "引「子.yx」为 子；\n定 甲：数 为 子.值；\n").unwrap();

        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!((hits, misses), (0, 1));

        let canonical_dep = fs::canonicalize(&dep).unwrap();
        let entry_path = summary_cache::cache_entry_path(&cache, &canonical_dep);
        assert!(entry_path.is_file());

        // 1. Corrupt JSON -> fail closed, re-check cleanly, overwrite with valid cache.
        fs::write(&entry_path, b"{not-valid-json").unwrap();
        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!((hits, misses), (0, 1));

        // 2. Tampered compiler_version -> fail closed and refresh.
        let raw = fs::read_to_string(&entry_path).unwrap();
        let tampered = raw.replace(env!("CARGO_PKG_VERSION"), "0.0.0-old");
        fs::write(&entry_path, tampered).unwrap();
        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!((hits, misses), (0, 1));

        // 3. Subsequent run hits the refreshed entry cleanly.
        let (res, hits, misses) = run_checked_with_cache(&main, &cache);
        res.unwrap();
        assert_eq!((hits, misses), (1, 0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn narrows_negated_type_tests_and_guard_clause_fallthrough() {
        let source = r#"
            类 迁移 则
                公 域 编号：文 为「001」；
            终

            法 收集（项：迁移?，备：文?，入：任意）：列<迁移> 则
                定 结果：列<迁移> 为【】；
                若 非（项 是 迁移） 则
                    抛「缺失」；
                终
                追加（结果，项）；
                若 备 == 空 则
                    归 结果；
                终
                定 文本：文 为 备；
                言 文本；

                令 可变：任意 为 入；
                若 （（可变 是 理） 且 （文本 不等于 「x」）） 则
                    若 可变 则
                        置 可变 为 「true」；
                    否则
                        置 可变 为 「false」；
                    终
                终

                令 否则位：数? 为 空；
                若 （否则位 是 数） 则
                    抛 「重复」；
                终
                置 否则位 为 1；
                归 结果；
            终
        "#;
        let statements = crate::parse(source).unwrap();
        check(&statements).expect("guard-clause and mutable narrowing should succeed");

        let bad = crate::parse(
            r#"
            法 误写（）：空 则
                令 位：数? 为 空；
                若 （位 是 数） 则
                    抛 「重复」；
                终
                置 位 为 「非数」；
            终
        "#,
        )
        .unwrap();
        let errors = check(&bad).unwrap_err();
        assert!(errors.iter().any(|e| e.message.contains("应为")));
    }
}
