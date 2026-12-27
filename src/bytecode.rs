//! 言序 0.6 字节码编译器。
//!
//! 编译结果不保留 AST，也没有解释器回退。法、类、协和模块均降为独立原型；
//! 控制流、异常处理和迭代使用可定位的跳转指令。

use crate::ast::{
    Expr, ExprKind, FieldDecl, InterpolationPart, LambdaBody, Literal, MatchArm, MatchArmBody,
    Parameter, Pattern, PatternKind, Stmt, StmtKind, TypeKind, TypeParam, TypePath, TypeRef,
    Visibility,
};
use crate::source::Span;
use crate::token::TokenKind;
use crate::type_model::{
    ModuleId, RuntimeType, RuntimeTypePath, TypeDeclarationKind, TypeId, TypeLink,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

pub const BYTECODE_FORMAT_VERSION: u32 = 2;
const BYTECODE_FORMAT_UNSUPPORTED_CODE: &str = "BYTECODE_FORMAT_UNSUPPORTED";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Constant {
    Int(i64),
    Number(f64),
    String(String),
    Bool(bool),
    Nil,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParameterSpec {
    pub name: String,
    pub type_ref: Option<RuntimeType>,
    #[serde(default)]
    pub has_default: bool,
    #[serde(default)]
    pub variadic: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionPrototype {
    pub name: String,
    pub parameters: Vec<ParameterSpec>,
    pub return_type: Option<RuntimeType>,
    pub chunk: Chunk,
    pub span: Span,
    pub owner_class: Option<TypeId>,
    pub is_static: bool,
    pub is_async: bool,
    pub visibility: Visibility,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldPrototype {
    pub name: String,
    pub type_ref: RuntimeType,
    pub visibility: Visibility,
    pub readonly: bool,
    pub is_static: bool,
    pub initial_slot: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassPrototype {
    pub type_id: TypeId,
    pub superclass: Option<TypeLink>,
    pub protocols: Vec<TypeLink>,
    pub fields: Vec<FieldPrototype>,
    pub methods: Vec<FunctionPrototype>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProtocolPrototype {
    pub type_id: TypeId,
    pub fields: Vec<(String, RuntimeType)>,
    pub methods: Vec<(String, Vec<ParameterSpec>, Option<RuntimeType>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumVariantPrototype {
    pub name: String,
    pub field_names: Vec<Option<String>>,
    pub field_types: Vec<RuntimeType>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnumPrototype {
    pub type_id: TypeId,
    pub variants: Vec<EnumVariantPrototype>,
    pub method_indices: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Instruction {
    Constant(usize),
    Load(String),
    Define {
        name: String,
        mutable: bool,
        type_ref: Option<RuntimeType>,
    },
    Store(String),
    EnterScope,
    ExitScope,
    Pop,
    Dup,
    Dup2,
    Print,
    Negate,
    Not,
    BitNot,
    Add,
    Subtract,
    Multiply,
    Divide,
    FloorDiv,
    Modulo,
    BitAnd,
    BitOr,
    BitXor,
    ShiftLeft,
    ShiftRight,
    UnsignedShiftRight,
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    BuildList(usize),
    BuildTuple(usize),
    BuildMap(usize),
    FormatString(usize),
    CheckLen {
        is_tuple: bool,
        min: usize,
        exact: bool,
    },
    SliceRest {
        prefix: usize,
        suffix: usize,
    },
    IndexFromEnd(usize),
    Index,
    Slice,
    SetIndex,
    GetProperty(String),
    GetSuper(String),
    SetProperty(String),
    IsType(RuntimeType),
    JumpIfFalse(usize),
    JumpIfTrue(usize),
    JumpIfArgPresent(usize),
    Jump(usize),
    LoopExit {
        target: usize,
        target_env_depth: usize,
        target_handler_depth: usize,
        target_finally_depth: usize,
        pop_stack: usize,
    },
    MakeClosure(usize),
    Call(usize),
    Await,
    Return,
    GetIterator,
    IteratorNext(usize),
    DefineClass(usize),
    DefineProtocol(usize),
    DeclareEnum(Box<EnumPrototype>),
    TestEnumVariant {
        enum_link: Option<TypeLink>,
        variant: String,
        arity: usize,
    },
    ExtractEnumField(usize),
    TestLen {
        is_tuple: bool,
        min: usize,
        exact: bool,
    },
    Import {
        path: String,
        alias: String,
    },
    TryBegin(usize),
    TryEnd,
    FinallyBegin(usize),
    FinallyNormal,
    FinallyEnd,
    BindError(String),
    Throw,
    Halt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    pub format_version: u32,
    pub module_id: ModuleId,
    pub constants: Vec<Constant>,
    pub code: Vec<Instruction>,
    pub spans: Vec<Span>,
    pub functions: Vec<FunctionPrototype>,
    pub classes: Vec<ClassPrototype>,
    pub protocols: Vec<ProtocolPrototype>,
    pub exports: Vec<String>,
}

impl Chunk {
    fn empty(module_id: ModuleId) -> Self {
        Self {
            format_version: BYTECODE_FORMAT_VERSION,
            module_id,
            constants: Vec::new(),
            code: Vec::new(),
            spans: Vec::new(),
            functions: Vec::new(),
            classes: Vec::new(),
            protocols: Vec::new(),
            exports: Vec::new(),
        }
    }

    pub fn disassemble(&self) -> String {
        let mut output = self
            .code
            .iter()
            .enumerate()
            .map(|(offset, instruction)| format!("{offset:04} {instruction:?}"))
            .collect::<Vec<_>>()
            .join("\n");
        for function in &self.functions {
            output.push_str(&format!(
                "\n\n== 法 {} ==\n{}",
                function.name,
                function.chunk.disassemble()
            ));
        }
        for class in &self.classes {
            for method in &class.methods {
                output.push_str(&format!(
                    "\n\n== {}.{} ==\n{}",
                    class.type_id.name,
                    method.name,
                    method.chunk.disassemble()
                ));
            }
        }
        output
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.span.render("编译有误", &self.message))
    }
}

impl std::error::Error for CompileError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveError {
    pub message: String,
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "字节码归档有误：{}", self.message)
    }
}

impl std::error::Error for ArchiveError {}

pub fn serialize(chunk: &Chunk) -> Result<Vec<u8>, ArchiveError> {
    validate_format(chunk)?;
    serde_json::to_vec(chunk).map_err(|error| archive_error(format!("不能序列化：{error}")))
}

pub fn deserialize(bytes: &[u8]) -> Result<Chunk, ArchiveError> {
    let document: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| archive_error(format!("JSON 无效：{error}")))?;
    let version = document
        .get("format_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| archive_error("缺少整数 format_version"))?;
    if version != u64::from(BYTECODE_FORMAT_VERSION) {
        return Err(unsupported_format_error(version));
    }
    let chunk: Chunk = serde_json::from_value(document)
        .map_err(|error| archive_error(format!("结构无效：{error}")))?;
    validate_format(&chunk)?;
    Ok(chunk)
}

pub fn validate_format(chunk: &Chunk) -> Result<(), ArchiveError> {
    validate_chunk(chunk, None)
}

fn validate_chunk(chunk: &Chunk, parent_module: Option<&ModuleId>) -> Result<(), ArchiveError> {
    if chunk.format_version != BYTECODE_FORMAT_VERSION {
        return Err(unsupported_format_error(u64::from(chunk.format_version)));
    }
    if !chunk.module_id.is_valid() {
        return Err(archive_error(format!(
            "无效的规范模块身份：{}",
            chunk.module_id
        )));
    }
    if parent_module.is_some_and(|module| module != &chunk.module_id) {
        return Err(archive_error(format!(
            "嵌套字节码模块身份 {} 与外层 {} 不一致",
            chunk.module_id,
            parent_module.expect("parent module checked above")
        )));
    }
    let mut enum_method_owners: BTreeMap<usize, TypeId> = BTreeMap::new();
    for instruction in &chunk.code {
        match instruction {
            Instruction::Define {
                type_ref: Some(ty), ..
            }
            | Instruction::IsType(ty) => validate_runtime_type(ty)?,
            Instruction::DeclareEnum(proto) => {
                validate_type_id(&proto.type_id, TypeDeclarationKind::Enum, &chunk.module_id)?;
                for variant in &proto.variants {
                    if variant.field_names.len() != variant.field_types.len() {
                        return Err(archive_error(format!(
                            "枚举变体“{}.{}”字段名与类型数量不一致",
                            proto.type_id.name, variant.name
                        )));
                    }
                    for ty in &variant.field_types {
                        validate_runtime_type(ty)?;
                    }
                }
                for &method_index in &proto.method_indices {
                    if method_index >= chunk.functions.len() {
                        return Err(archive_error(format!(
                            "枚举“{}”的方法原型下标越界",
                            proto.type_id.name
                        )));
                    }
                    if enum_method_owners
                        .insert(method_index, proto.type_id.clone())
                        .is_some()
                    {
                        return Err(archive_error(format!(
                            "枚举“{}”重复引用方法原型下标 {method_index}",
                            proto.type_id.name
                        )));
                    }
                }
            }
            Instruction::TestEnumVariant {
                enum_link: Some(link),
                ..
            } => validate_type_link(link, Some(TypeDeclarationKind::Enum))?,
            _ => {}
        }
    }
    for (index, function) in chunk.functions.iter().enumerate() {
        validate_function(function, &chunk.module_id, enum_method_owners.get(&index))?;
    }
    for class in &chunk.classes {
        validate_type_id(&class.type_id, TypeDeclarationKind::Class, &chunk.module_id)?;
        if let Some(superclass) = &class.superclass {
            validate_type_link(superclass, Some(TypeDeclarationKind::Class))?;
        }
        for protocol in &class.protocols {
            validate_type_link(protocol, Some(TypeDeclarationKind::Protocol))?;
        }
        for field in &class.fields {
            validate_runtime_type(&field.type_ref)?;
        }
        for method in &class.methods {
            validate_function(method, &chunk.module_id, Some(&class.type_id))?;
        }
    }
    for protocol in &chunk.protocols {
        validate_type_id(
            &protocol.type_id,
            TypeDeclarationKind::Protocol,
            &chunk.module_id,
        )?;
        for (_, ty) in &protocol.fields {
            validate_runtime_type(ty)?;
        }
        for (_, parameters, return_type) in &protocol.methods {
            for parameter in parameters {
                if let Some(ty) = &parameter.type_ref {
                    validate_runtime_type(ty)?;
                }
            }
            if let Some(ty) = return_type {
                validate_runtime_type(ty)?;
            }
        }
    }
    Ok(())
}

fn validate_function(
    function: &FunctionPrototype,
    module_id: &ModuleId,
    expected_owner: Option<&TypeId>,
) -> Result<(), ArchiveError> {
    if function.owner_class.as_ref() != expected_owner {
        return Err(archive_error(format!(
            "法“{}”的类型所有者身份无效",
            function.name
        )));
    }
    for parameter in &function.parameters {
        if let Some(ty) = &parameter.type_ref {
            validate_runtime_type(ty)?;
        }
    }
    if let Some(ty) = &function.return_type {
        validate_runtime_type(ty)?;
    }
    validate_chunk(&function.chunk, Some(module_id))
}

fn validate_type_id(
    type_id: &TypeId,
    expected_kind: TypeDeclarationKind,
    module_id: &ModuleId,
) -> Result<(), ArchiveError> {
    if !type_id.is_valid() || type_id.kind != expected_kind || &type_id.module != module_id {
        return Err(archive_error(format!("无效的规范类型身份：{type_id}")));
    }
    Ok(())
}

fn validate_type_link(
    link: &TypeLink,
    expected_kind: Option<TypeDeclarationKind>,
) -> Result<(), ArchiveError> {
    if !link.is_valid()
        || expected_kind.is_some_and(|kind| link.target.as_ref().is_some_and(|id| id.kind != kind))
    {
        return Err(archive_error(format!("无效的字节码类型链接：{link}")));
    }
    Ok(())
}

fn validate_runtime_type(ty: &RuntimeType) -> Result<(), ArchiveError> {
    if !ty.is_valid() {
        return Err(archive_error(format!("无效的运行时类型：{ty}")));
    }
    Ok(())
}

fn archive_error(message: impl Into<String>) -> ArchiveError {
    ArchiveError {
        message: message.into(),
    }
}

fn unsupported_format_error(detected: u64) -> ArchiveError {
    archive_error(format!(
        "[{BYTECODE_FORMAT_UNSUPPORTED_CODE}] 检测到字节码格式 {detected}；当前支持字节码格式 {BYTECODE_FORMAT_VERSION}；安全自动迁移：否。请用当前言序从源码重新编译"
    ))
}

pub fn compile(statements: &[Stmt]) -> Result<Chunk, CompileError> {
    let module_id = statements
        .first()
        .map(|statement| ModuleId::for_source(&statement.span.source.name))
        .unwrap_or_else(|| ModuleId::for_source("<空模块>"));
    compile_with_module_id(statements, module_id)
}

pub fn compile_with_module_id(
    statements: &[Stmt],
    module_id: ModuleId,
) -> Result<Chunk, CompileError> {
    let fallback_span = statements
        .first()
        .map(|statement| statement.span.clone())
        .unwrap_or_else(Span::synthetic);
    if !module_id.is_valid() {
        return Err(CompileError {
            message: format!("无效的规范模块身份：{module_id}"),
            span: fallback_span,
        });
    }
    let local_types = Rc::new(local_type_ids(statements, &module_id));
    let mut compiler = Compiler::new(module_id, local_types);
    for statement in statements {
        compiler.statement(statement)?;
        if statement.public {
            match &statement.kind {
                StmtKind::Import { alias, .. } => {
                    compiler.chunk.exports.push(alias.clone());
                }
                StmtKind::ImportMembers { members, .. } => {
                    for member in members {
                        compiler.chunk.exports.push(member.alias.clone());
                    }
                }
                StmtKind::Destructure { pattern, .. } => {
                    for (name, _) in pattern.bound_names() {
                        compiler.chunk.exports.push(name.to_owned());
                    }
                }
                _ => {
                    if let Some(name) = declared_name(statement) {
                        compiler.chunk.exports.push(name.into());
                    }
                }
            }
        }
    }
    let span = statements
        .last()
        .map(|statement| statement.span.clone())
        .unwrap_or_else(Span::synthetic);
    compiler.emit(Instruction::Halt, span);
    Ok(compiler.chunk)
}

struct LoopContext {
    continue_target: usize,
    break_patches: Vec<usize>,
    env_depth: usize,
    handler_depth: usize,
    finally_depth: usize,
    pop_stack_on_break: usize,
}

struct Compiler {
    chunk: Chunk,
    local_types: Rc<BTreeMap<String, TypeId>>,
    type_params: BTreeSet<String>,
    import_counter: usize,
    lambda_counter: usize,
    env_depth: usize,
    handler_depth: usize,
    finally_depth: usize,
    loops: Vec<LoopContext>,
}

impl Compiler {
    fn new(module_id: ModuleId, local_types: Rc<BTreeMap<String, TypeId>>) -> Self {
        Self::with_type_params(module_id, local_types, BTreeSet::new())
    }

    fn with_type_params(
        module_id: ModuleId,
        local_types: Rc<BTreeMap<String, TypeId>>,
        type_params: BTreeSet<String>,
    ) -> Self {
        Self {
            chunk: Chunk::empty(module_id),
            local_types,
            type_params,
            import_counter: 0,
            lambda_counter: 0,
            env_depth: 0,
            handler_depth: 0,
            finally_depth: 0,
            loops: Vec::new(),
        }
    }

    fn extend_type_params(&self, extra: &[TypeParam]) -> BTreeSet<String> {
        let mut merged = self.type_params.clone();
        for param in extra {
            merged.insert(param.name.clone());
        }
        merged
    }

    fn emit_enter_scope(&mut self, span: Span) {
        self.env_depth += 1;
        self.emit(Instruction::EnterScope, span);
    }

    fn emit_exit_scope(&mut self, span: Span) {
        self.env_depth = self.env_depth.saturating_sub(1);
        self.emit(Instruction::ExitScope, span);
    }

    fn runtime_type(&self, type_ref: &TypeRef) -> RuntimeType {
        runtime_type(&type_ref.kind, &self.local_types, &self.type_params)
    }

    fn type_link(&self, path: &TypePath) -> TypeLink {
        type_link(path, &self.local_types)
    }

    fn emit_default_param_prologue(&mut self, params: &[Parameter]) -> Result<(), CompileError> {
        for parameter in params {
            if let Some(default_expr) = &parameter.default {
                self.emit(
                    Instruction::Load(parameter.name.clone()),
                    parameter.span.clone(),
                );
                let present_jump = self.emit(
                    Instruction::JumpIfArgPresent(usize::MAX),
                    parameter.span.clone(),
                );
                self.expression(default_expr)?;
                self.emit(
                    Instruction::Store(parameter.name.clone()),
                    parameter.span.clone(),
                );
                self.patch(present_jump);
            }
        }
        Ok(())
    }

    fn compile_function(
        &self,
        statement: &Stmt,
        owner_class: Option<TypeId>,
    ) -> Result<FunctionPrototype, CompileError> {
        let StmtKind::Function {
            name,
            type_params,
            params,
            return_type,
            body,
            is_async,
        } = &statement.kind
        else {
            unreachable!("only function statements are compiled as functions")
        };
        let fn_type_params = self.extend_type_params(type_params);
        let mut compiler = Compiler::with_type_params(
            self.chunk.module_id.clone(),
            self.local_types.clone(),
            fn_type_params.clone(),
        );
        compiler.emit_default_param_prologue(params)?;
        for child in body {
            compiler.statement(child)?;
        }
        let index = compiler.constant(Constant::Nil);
        compiler.emit(Instruction::Constant(index), statement.span.clone());
        compiler.emit(Instruction::Return, statement.span.clone());
        Ok(FunctionPrototype {
            name: name.clone(),
            parameters: parameter_specs(params, &self.local_types, &fn_type_params),
            return_type: return_type
                .as_ref()
                .map(|ty| runtime_type(&ty.kind, &self.local_types, &fn_type_params)),
            chunk: compiler.chunk,
            span: statement.span.clone(),
            owner_class,
            is_static: statement.is_static,
            is_async: *is_async,
            visibility: statement.member_visibility,
        })
    }

    fn compile_lambda(
        &mut self,
        params: &[Parameter],
        return_type: Option<&TypeRef>,
        body: &LambdaBody,
        is_async: bool,
        span: &Span,
    ) -> Result<FunctionPrototype, CompileError> {
        self.lambda_counter += 1;
        let name = format!("<匿名法#{}>", self.lambda_counter);
        let mut compiler = Compiler::with_type_params(
            self.chunk.module_id.clone(),
            self.local_types.clone(),
            self.type_params.clone(),
        );
        compiler.emit_default_param_prologue(params)?;
        match body {
            LambdaBody::Expr(expr) => {
                compiler.expression(expr)?;
                compiler.emit(Instruction::Return, expr.span.clone());
            }
            LambdaBody::Block(statements) => {
                for child in statements {
                    compiler.statement(child)?;
                }
                let index = compiler.constant(Constant::Nil);
                compiler.emit(Instruction::Constant(index), span.clone());
                compiler.emit(Instruction::Return, span.clone());
            }
        }
        Ok(FunctionPrototype {
            name,
            parameters: parameter_specs(params, &self.local_types, &self.type_params),
            return_type: return_type.map(|ty| self.runtime_type(ty)),
            chunk: compiler.chunk,
            span: span.clone(),
            owner_class: None,
            is_static: false,
            is_async,
            visibility: Visibility::Public,
        })
    }

    fn compile_pattern(&mut self, pattern: &Pattern, mutable: bool) -> Result<(), CompileError> {
        match &pattern.kind {
            PatternKind::Wildcard => {
                self.emit(Instruction::Pop, pattern.span.clone());
            }
            PatternKind::Identifier { name, type_ref } => {
                self.emit(
                    Instruction::Define {
                        name: name.clone(),
                        mutable,
                        type_ref: type_ref.as_ref().map(|ty| self.runtime_type(ty)),
                    },
                    pattern.span.clone(),
                );
            }
            PatternKind::Tuple(items) => {
                self.emit(
                    Instruction::CheckLen {
                        is_tuple: true,
                        min: items.len(),
                        exact: true,
                    },
                    pattern.span.clone(),
                );
                for (idx, item) in items.iter().enumerate() {
                    self.emit(Instruction::Dup, item.span.clone());
                    let const_idx = self.constant(Constant::Int(idx as i64));
                    self.emit(Instruction::Constant(const_idx), item.span.clone());
                    self.emit(Instruction::Index, item.span.clone());
                    self.compile_pattern(item, mutable)?;
                }
                self.emit(Instruction::Pop, pattern.span.clone());
            }
            PatternKind::List {
                prefix,
                rest,
                suffix,
            } => {
                self.emit(
                    Instruction::CheckLen {
                        is_tuple: false,
                        min: prefix.len() + suffix.len(),
                        exact: rest.is_none(),
                    },
                    pattern.span.clone(),
                );
                for (idx, item) in prefix.iter().enumerate() {
                    self.emit(Instruction::Dup, item.span.clone());
                    let const_idx = self.constant(Constant::Int(idx as i64));
                    self.emit(Instruction::Constant(const_idx), item.span.clone());
                    self.emit(Instruction::Index, item.span.clone());
                    self.compile_pattern(item, mutable)?;
                }
                if let Some(rest_pat) = rest
                    && !matches!(rest_pat.kind, PatternKind::Wildcard)
                {
                    self.emit(Instruction::Dup, rest_pat.span.clone());
                    self.emit(
                        Instruction::SliceRest {
                            prefix: prefix.len(),
                            suffix: suffix.len(),
                        },
                        rest_pat.span.clone(),
                    );
                    self.compile_pattern(rest_pat, mutable)?;
                }
                for (offset, item) in suffix.iter().enumerate() {
                    let from_end = suffix.len() - offset;
                    self.emit(Instruction::Dup, item.span.clone());
                    self.emit(Instruction::IndexFromEnd(from_end), item.span.clone());
                    self.compile_pattern(item, mutable)?;
                }
                self.emit(Instruction::Pop, pattern.span.clone());
            }
            PatternKind::WildcardTyped(_)
            | PatternKind::Literal(_)
            | PatternKind::Variant { .. }
            | PatternKind::Or(_) => {
                return Err(CompileError {
                    message: "解构声明不支持可失败模式，请使用“匹 / 案”".into(),
                    span: pattern.span.clone(),
                });
            }
        }
        Ok(())
    }

    /// Consumes a boolean value on top of stack: falls through if truthy, or jumps to a
    /// newly appended fail jump if falsy. Stack depth drops by 1 on both paths.
    fn emit_branch_if_false(&mut self, span: &Span, fail_jumps: &mut Vec<usize>) {
        let ok_jump = self.emit_jump(true, span.clone());
        self.emit(Instruction::Pop, span.clone());
        fail_jumps.push(self.emit_jump_always(span.clone()));
        self.patch(ok_jump);
        self.emit(Instruction::Pop, span.clone());
    }

    /// Compiles a refutable or irrefutable match pattern against the value on top of stack.
    /// Invariant: consumes the tested value on BOTH the fall-through (match) path and every
    /// jump pushed into `fail_jumps` (mismatch) path.
    fn compile_match_pattern(
        &mut self,
        pattern: &Pattern,
        fail_jumps: &mut Vec<usize>,
    ) -> Result<(), CompileError> {
        let span = &pattern.span;
        match &pattern.kind {
            PatternKind::Wildcard => {
                self.emit(Instruction::Pop, span.clone());
            }
            PatternKind::WildcardTyped(type_ref) => {
                self.emit(
                    Instruction::IsType(self.runtime_type(type_ref)),
                    span.clone(),
                );
                self.emit_branch_if_false(span, fail_jumps);
            }
            PatternKind::Literal(literal) => {
                let const_idx = self.constant(Self::literal_constant(literal));
                self.emit(Instruction::Constant(const_idx), span.clone());
                self.emit(Instruction::Equal, span.clone());
                self.emit_branch_if_false(span, fail_jumps);
            }
            PatternKind::Identifier { name, type_ref } => {
                if let Some(ty) = type_ref {
                    let rt = self.runtime_type(ty);
                    self.emit(Instruction::Dup, span.clone());
                    self.emit(Instruction::IsType(rt.clone()), span.clone());
                    let ok_jump = self.emit_jump(true, span.clone());
                    self.emit(Instruction::Pop, span.clone());
                    self.emit(Instruction::Pop, span.clone());
                    fail_jumps.push(self.emit_jump_always(span.clone()));
                    self.patch(ok_jump);
                    self.emit(Instruction::Pop, span.clone());
                    self.emit(
                        Instruction::Define {
                            name: name.clone(),
                            mutable: false,
                            type_ref: Some(rt),
                        },
                        span.clone(),
                    );
                } else {
                    self.emit(
                        Instruction::Define {
                            name: name.clone(),
                            mutable: false,
                            type_ref: None,
                        },
                        span.clone(),
                    );
                }
            }
            PatternKind::Variant {
                enum_path,
                variant,
                args,
            } => {
                let enum_link = enum_path.as_ref().map(|path| self.type_link(path));
                self.emit(
                    Instruction::TestEnumVariant {
                        enum_link,
                        variant: variant.clone(),
                        arity: args.len(),
                    },
                    span.clone(),
                );
                let ok_jump = self.emit_jump(true, span.clone());
                self.emit(Instruction::Pop, span.clone());
                self.emit(Instruction::Pop, span.clone());
                fail_jumps.push(self.emit_jump_always(span.clone()));
                self.patch(ok_jump);
                self.emit(Instruction::Pop, span.clone());

                let mut sub_fails = Vec::new();
                for (idx, arg) in args.iter().enumerate() {
                    self.emit(Instruction::ExtractEnumField(idx), arg.span.clone());
                    self.compile_match_pattern(arg, &mut sub_fails)?;
                }
                self.emit(Instruction::Pop, span.clone());
                if !sub_fails.is_empty() {
                    let done_jump = self.emit_jump_always(span.clone());
                    for fail in sub_fails {
                        self.patch(fail);
                    }
                    self.emit(Instruction::Pop, span.clone());
                    fail_jumps.push(self.emit_jump_always(span.clone()));
                    self.patch(done_jump);
                }
            }
            PatternKind::Tuple(items) => {
                self.emit(
                    Instruction::TestLen {
                        is_tuple: true,
                        min: items.len(),
                        exact: true,
                    },
                    span.clone(),
                );
                let ok_jump = self.emit_jump(true, span.clone());
                self.emit(Instruction::Pop, span.clone());
                self.emit(Instruction::Pop, span.clone());
                fail_jumps.push(self.emit_jump_always(span.clone()));
                self.patch(ok_jump);
                self.emit(Instruction::Pop, span.clone());

                let mut sub_fails = Vec::new();
                for (idx, item) in items.iter().enumerate() {
                    self.emit(Instruction::Dup, item.span.clone());
                    let const_idx = self.constant(Constant::Int(idx as i64));
                    self.emit(Instruction::Constant(const_idx), item.span.clone());
                    self.emit(Instruction::Index, item.span.clone());
                    self.compile_match_pattern(item, &mut sub_fails)?;
                }
                self.emit(Instruction::Pop, span.clone());
                if !sub_fails.is_empty() {
                    let done_jump = self.emit_jump_always(span.clone());
                    for fail in sub_fails {
                        self.patch(fail);
                    }
                    self.emit(Instruction::Pop, span.clone());
                    fail_jumps.push(self.emit_jump_always(span.clone()));
                    self.patch(done_jump);
                }
            }
            PatternKind::List {
                prefix,
                rest,
                suffix,
            } => {
                self.emit(
                    Instruction::TestLen {
                        is_tuple: false,
                        min: prefix.len() + suffix.len(),
                        exact: rest.is_none(),
                    },
                    span.clone(),
                );
                let ok_jump = self.emit_jump(true, span.clone());
                self.emit(Instruction::Pop, span.clone());
                self.emit(Instruction::Pop, span.clone());
                fail_jumps.push(self.emit_jump_always(span.clone()));
                self.patch(ok_jump);
                self.emit(Instruction::Pop, span.clone());

                let mut sub_fails = Vec::new();
                for (idx, item) in prefix.iter().enumerate() {
                    self.emit(Instruction::Dup, item.span.clone());
                    let const_idx = self.constant(Constant::Int(idx as i64));
                    self.emit(Instruction::Constant(const_idx), item.span.clone());
                    self.emit(Instruction::Index, item.span.clone());
                    self.compile_match_pattern(item, &mut sub_fails)?;
                }
                if let Some(rest_pat) = rest
                    && !matches!(rest_pat.kind, PatternKind::Wildcard)
                {
                    self.emit(Instruction::Dup, rest_pat.span.clone());
                    self.emit(
                        Instruction::SliceRest {
                            prefix: prefix.len(),
                            suffix: suffix.len(),
                        },
                        rest_pat.span.clone(),
                    );
                    self.compile_match_pattern(rest_pat, &mut sub_fails)?;
                }
                for (offset, item) in suffix.iter().enumerate() {
                    let from_end = suffix.len() - offset;
                    self.emit(Instruction::Dup, item.span.clone());
                    self.emit(Instruction::IndexFromEnd(from_end), item.span.clone());
                    self.compile_match_pattern(item, &mut sub_fails)?;
                }
                self.emit(Instruction::Pop, span.clone());
                if !sub_fails.is_empty() {
                    let done_jump = self.emit_jump_always(span.clone());
                    for fail in sub_fails {
                        self.patch(fail);
                    }
                    self.emit(Instruction::Pop, span.clone());
                    fail_jumps.push(self.emit_jump_always(span.clone()));
                    self.patch(done_jump);
                }
            }
            PatternKind::Or(alternatives) => {
                let mut ok_jumps = Vec::new();
                for (idx, alt) in alternatives.iter().enumerate() {
                    if idx + 1 < alternatives.len() {
                        self.emit(Instruction::Dup, alt.span.clone());
                        let mut alt_fails = Vec::new();
                        self.compile_match_pattern(alt, &mut alt_fails)?;
                        self.emit(Instruction::Pop, alt.span.clone());
                        ok_jumps.push(self.emit_jump_always(alt.span.clone()));
                        for fail in alt_fails {
                            self.patch(fail);
                        }
                    } else {
                        self.compile_match_pattern(alt, fail_jumps)?;
                    }
                }
                for ok in ok_jumps {
                    self.patch(ok);
                }
            }
        }
        Ok(())
    }

    fn compile_match(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        is_expr: bool,
        span: &Span,
    ) -> Result<(), CompileError> {
        self.expression(subject)?;
        let mut end_jumps = Vec::with_capacity(arms.len());
        for arm in arms {
            self.emit_enter_scope(arm.span.clone());
            self.emit(Instruction::Dup, arm.pattern.span.clone());
            let mut arm_fails = Vec::new();
            self.compile_match_pattern(&arm.pattern, &mut arm_fails)?;
            if let Some(guard) = &arm.guard {
                self.expression(guard)?;
                self.emit_branch_if_false(&guard.span, &mut arm_fails);
            }
            // Pop subject before running arm body so break/continue/return leave no subject on stack.
            self.emit(Instruction::Pop, arm.span.clone());
            match &arm.body {
                MatchArmBody::Expr(expr) => {
                    self.expression(expr)?;
                    if !is_expr {
                        self.emit(Instruction::Pop, expr.span.clone());
                    }
                }
                MatchArmBody::Stmt(stmt) => {
                    if is_expr {
                        if let StmtKind::Expression(expr) = &stmt.kind {
                            self.expression(expr)?;
                        } else {
                            self.statement(stmt)?;
                            self.nil(arm.span.clone());
                        }
                    } else {
                        self.statement(stmt)?;
                    }
                }
                MatchArmBody::Block(stmts) => {
                    if is_expr {
                        if let Some((last, init)) = stmts.split_last() {
                            for child in init {
                                self.statement(child)?;
                            }
                            if let StmtKind::Expression(expr) = &last.kind {
                                self.expression(expr)?;
                            } else {
                                self.statement(last)?;
                                self.nil(arm.span.clone());
                            }
                        } else {
                            self.nil(arm.span.clone());
                        }
                    } else {
                        for child in stmts {
                            self.statement(child)?;
                        }
                    }
                }
            }
            self.emit_exit_scope(arm.span.clone());
            end_jumps.push(self.emit_jump_always(arm.span.clone()));
            if !arm_fails.is_empty() {
                // Fail path jumped from inside this arm's scope; close it before trying the next arm.
                self.env_depth += 1;
                for fail in arm_fails {
                    self.patch(fail);
                }
                self.emit_exit_scope(arm.span.clone());
            }
        }
        self.emit(Instruction::Pop, span.clone());
        if is_expr {
            let msg_idx = self.constant(Constant::String(
                "[MATCH_EXHAUSTED] 模式匹配未命中任何分支".into(),
            ));
            self.emit(Instruction::Constant(msg_idx), span.clone());
            self.emit(Instruction::Throw, span.clone());
        }
        for end_jump in end_jumps {
            self.patch(end_jump);
        }
        Ok(())
    }

    fn literal_constant(literal: &Literal) -> Constant {
        match literal {
            Literal::Int(value) => Constant::Int(*value),
            Literal::Number(value) => Constant::Number(*value),
            Literal::String(value) => Constant::String(value.clone()),
            Literal::Bool(value) => Constant::Bool(*value),
            Literal::Nil => Constant::Nil,
        }
    }

    fn binary_instruction(operator: &TokenKind) -> Instruction {
        match operator {
            TokenKind::Plus => Instruction::Add,
            TokenKind::Minus => Instruction::Subtract,
            TokenKind::Star => Instruction::Multiply,
            TokenKind::Slash => Instruction::Divide,
            TokenKind::FloorDiv => Instruction::FloorDiv,
            TokenKind::Percent => Instruction::Modulo,
            TokenKind::Ampersand => Instruction::BitAnd,
            TokenKind::Pipe => Instruction::BitOr,
            TokenKind::Caret => Instruction::BitXor,
            TokenKind::LessLess => Instruction::ShiftLeft,
            TokenKind::GreaterGreater => Instruction::ShiftRight,
            TokenKind::GreaterGreaterGreater => Instruction::UnsignedShiftRight,
            TokenKind::EqualEqual => Instruction::Equal,
            TokenKind::BangEqual => Instruction::NotEqual,
            TokenKind::Greater => Instruction::Greater,
            TokenKind::GreaterEqual => Instruction::GreaterEqual,
            TokenKind::Less => Instruction::Less,
            TokenKind::LessEqual => Instruction::LessEqual,
            _ => unreachable!("parser limits binary operators"),
        }
    }

    fn statement(&mut self, statement: &Stmt) -> Result<(), CompileError> {
        match &statement.kind {
            StmtKind::Let {
                name,
                type_ref,
                value,
                mutable,
            } => {
                self.expression(value)?;
                self.emit(
                    Instruction::Define {
                        name: name.clone(),
                        mutable: *mutable,
                        type_ref: type_ref.as_ref().map(|ty| self.runtime_type(ty)),
                    },
                    statement.span.clone(),
                );
            }
            StmtKind::Destructure {
                pattern,
                value,
                mutable,
            } => {
                self.expression(value)?;
                self.compile_pattern(pattern, *mutable)?;
            }
            StmtKind::Set { target, value } => match &target.kind {
                ExprKind::Variable(name) => {
                    self.expression(value)?;
                    self.emit(Instruction::Store(name.clone()), statement.span.clone());
                }
                ExprKind::Get { object, name } => {
                    self.expression(object)?;
                    self.expression(value)?;
                    self.emit(
                        Instruction::SetProperty(name.clone()),
                        statement.span.clone(),
                    );
                }
                ExprKind::Index { object, index } => {
                    self.expression(object)?;
                    self.expression(index)?;
                    self.expression(value)?;
                    self.emit(Instruction::SetIndex, statement.span.clone());
                }
                _ => unreachable!("parser permits only assignable targets"),
            },
            StmtKind::CompoundSet {
                target,
                operator,
                value,
            } => {
                let op_instruction = Self::binary_instruction(operator);
                match &target.kind {
                    ExprKind::Variable(name) => {
                        self.emit(Instruction::Load(name.clone()), target.span.clone());
                        self.expression(value)?;
                        self.emit(op_instruction, statement.span.clone());
                        self.emit(Instruction::Store(name.clone()), statement.span.clone());
                    }
                    ExprKind::Get { object, name } => {
                        self.expression(object)?;
                        self.emit(Instruction::Dup, target.span.clone());
                        self.emit(Instruction::GetProperty(name.clone()), target.span.clone());
                        self.expression(value)?;
                        self.emit(op_instruction, statement.span.clone());
                        self.emit(
                            Instruction::SetProperty(name.clone()),
                            statement.span.clone(),
                        );
                    }
                    ExprKind::Index { object, index } => {
                        self.expression(object)?;
                        self.expression(index)?;
                        self.emit(Instruction::Dup2, target.span.clone());
                        self.emit(Instruction::Index, target.span.clone());
                        self.expression(value)?;
                        self.emit(op_instruction, statement.span.clone());
                        self.emit(Instruction::SetIndex, statement.span.clone());
                    }
                    _ => unreachable!("parser permits only assignable targets"),
                }
            }
            StmtKind::Print(expression) => {
                self.expression(expression)?;
                self.emit(Instruction::Print, statement.span.clone());
            }
            StmtKind::Expression(expression) => {
                self.expression(expression)?;
                self.emit(Instruction::Pop, statement.span.clone());
            }
            StmtKind::If {
                condition,
                then_branch,
                else_if_branches,
                else_branch,
            } => {
                let mut end_jumps = Vec::with_capacity(else_if_branches.len() + 1);
                self.expression(condition)?;
                let false_jump = self.emit_jump(false, statement.span.clone());
                self.emit(Instruction::Pop, condition.span.clone());
                self.scoped_block(then_branch, statement.span.clone())?;
                end_jumps.push(self.emit_jump_always(statement.span.clone()));
                self.patch(false_jump);
                self.emit(Instruction::Pop, condition.span.clone());

                for (elif_condition, elif_body) in else_if_branches {
                    self.expression(elif_condition)?;
                    let elif_false = self.emit_jump(false, elif_condition.span.clone());
                    self.emit(Instruction::Pop, elif_condition.span.clone());
                    self.scoped_block(elif_body, elif_condition.span.clone())?;
                    end_jumps.push(self.emit_jump_always(elif_condition.span.clone()));
                    self.patch(elif_false);
                    self.emit(Instruction::Pop, elif_condition.span.clone());
                }

                self.scoped_block(else_branch, statement.span.clone())?;
                for end_jump in end_jumps {
                    self.patch(end_jump);
                }
            }
            StmtKind::Match { subject, arms } => {
                self.compile_match(subject, arms, false, &statement.span)?;
            }
            StmtKind::While { condition, body } => {
                let loop_start = self.chunk.code.len();
                self.expression(condition)?;
                let exit_jump = self.emit_jump(false, statement.span.clone());
                self.emit(Instruction::Pop, condition.span.clone());
                self.loops.push(LoopContext {
                    continue_target: loop_start,
                    break_patches: Vec::new(),
                    env_depth: self.env_depth,
                    handler_depth: self.handler_depth,
                    finally_depth: self.finally_depth,
                    pop_stack_on_break: 0,
                });
                self.scoped_block(body, statement.span.clone())?;
                let loop_ctx = self.loops.pop().expect("balanced loop context");
                self.emit(Instruction::Jump(loop_start), statement.span.clone());
                self.patch(exit_jump);
                self.emit(Instruction::Pop, condition.span.clone());
                for break_patch in loop_ctx.break_patches {
                    self.patch(break_patch);
                }
            }
            StmtKind::For {
                name,
                type_ref,
                iterable,
                body,
            } => {
                self.expression(iterable)?;
                self.emit(Instruction::GetIterator, iterable.span.clone());
                let loop_start = self.chunk.code.len();
                let next = self.emit(
                    Instruction::IteratorNext(usize::MAX),
                    statement.span.clone(),
                );
                self.loops.push(LoopContext {
                    continue_target: loop_start,
                    break_patches: Vec::new(),
                    env_depth: self.env_depth,
                    handler_depth: self.handler_depth,
                    finally_depth: self.finally_depth,
                    pop_stack_on_break: 1,
                });
                self.emit_enter_scope(statement.span.clone());
                self.emit(
                    Instruction::Define {
                        name: name.clone(),
                        mutable: false,
                        type_ref: type_ref.as_ref().map(|ty| self.runtime_type(ty)),
                    },
                    statement.span.clone(),
                );
                for child in body {
                    self.statement(child)?;
                }
                self.emit_exit_scope(statement.span.clone());
                let loop_ctx = self.loops.pop().expect("balanced loop context");
                self.emit(Instruction::Jump(loop_start), statement.span.clone());
                self.patch(next);
                for break_patch in loop_ctx.break_patches {
                    self.patch(break_patch);
                }
            }
            StmtKind::Break => {
                let Some(ctx) = self.loops.last_mut() else {
                    return Err(CompileError {
                        message: "“跳出”只能用于循环体内部".into(),
                        span: statement.span.clone(),
                    });
                };
                let target_env_depth = ctx.env_depth;
                let target_handler_depth = ctx.handler_depth;
                let target_finally_depth = ctx.finally_depth;
                let pop_stack = ctx.pop_stack_on_break;
                let patch_offset = self.emit(
                    Instruction::LoopExit {
                        target: usize::MAX,
                        target_env_depth,
                        target_handler_depth,
                        target_finally_depth,
                        pop_stack,
                    },
                    statement.span.clone(),
                );
                self.loops
                    .last_mut()
                    .expect("loop context exists")
                    .break_patches
                    .push(patch_offset);
            }
            StmtKind::Continue => {
                let Some(ctx) = self.loops.last() else {
                    return Err(CompileError {
                        message: "“继续”只能用于循环体内部".into(),
                        span: statement.span.clone(),
                    });
                };
                let target = ctx.continue_target;
                let target_env_depth = ctx.env_depth;
                let target_handler_depth = ctx.handler_depth;
                let target_finally_depth = ctx.finally_depth;
                self.emit(
                    Instruction::LoopExit {
                        target,
                        target_env_depth,
                        target_handler_depth,
                        target_finally_depth,
                        pop_stack: 0,
                    },
                    statement.span.clone(),
                );
            }
            StmtKind::Function { name, .. } => {
                let prototype = self.compile_function(statement, None)?;
                let index = self.chunk.functions.len();
                self.chunk.functions.push(prototype);
                self.emit(Instruction::MakeClosure(index), statement.span.clone());
                self.emit(
                    Instruction::Define {
                        name: name.clone(),
                        mutable: false,
                        type_ref: Some(RuntimeType::named("法")),
                    },
                    statement.span.clone(),
                );
            }
            StmtKind::Class {
                name,
                type_params,
                superclass,
                protocols,
                fields,
                methods,
                ..
            } => {
                let type_id = self
                    .local_types
                    .get(name)
                    .cloned()
                    .expect("local class identity was precomputed");
                let next_type_params = self.extend_type_params(type_params);
                let prev_type_params = std::mem::replace(&mut self.type_params, next_type_params);
                let mut initial_slot = 0;
                let field_prototypes = fields
                    .iter()
                    .map(|field| {
                        let slot = field.initial.as_ref().map(|_| {
                            let slot = initial_slot;
                            initial_slot += 1;
                            slot
                        });
                        field_prototype(field, slot, &self.local_types, &self.type_params)
                    })
                    .collect::<Vec<_>>();
                let mut compile_res = Ok(());
                for field in fields {
                    if let Some(initial) = &field.initial
                        && let Err(err) = self.expression(initial)
                    {
                        compile_res = Err(err);
                        break;
                    }
                }
                let method_prototypes = if compile_res.is_ok() {
                    methods
                        .iter()
                        .map(|method| self.compile_function(method, Some(type_id.clone())))
                        .collect::<Result<Vec<_>, _>>()
                } else {
                    Ok(Vec::new())
                };
                self.type_params = prev_type_params;
                compile_res?;
                let method_prototypes = method_prototypes?;
                let index = self.chunk.classes.len();
                self.chunk.classes.push(ClassPrototype {
                    type_id,
                    superclass: superclass.as_ref().map(|path| self.type_link(path)),
                    protocols: protocols.iter().map(|path| self.type_link(path)).collect(),
                    fields: field_prototypes,
                    methods: method_prototypes,
                });
                self.emit(Instruction::DefineClass(index), statement.span.clone());
            }
            StmtKind::Enum {
                name,
                type_params,
                variants,
                methods,
            } => {
                let type_id = self
                    .local_types
                    .get(name)
                    .cloned()
                    .expect("local enum identity was precomputed");
                let next_type_params = self.extend_type_params(type_params);
                let prev_type_params = std::mem::replace(&mut self.type_params, next_type_params);
                let variant_prototypes = variants
                    .iter()
                    .map(|variant| EnumVariantPrototype {
                        name: variant.name.clone(),
                        field_names: variant.fields.iter().map(|f| f.name.clone()).collect(),
                        field_types: variant
                            .fields
                            .iter()
                            .map(|f| self.runtime_type(&f.type_ref))
                            .collect(),
                    })
                    .collect();
                let method_prototypes = methods
                    .iter()
                    .map(|method| self.compile_function(method, Some(type_id.clone())))
                    .collect::<Result<Vec<_>, _>>();
                self.type_params = prev_type_params;
                let method_prototypes = method_prototypes?;
                let mut method_indices = Vec::with_capacity(method_prototypes.len());
                for method_proto in method_prototypes {
                    let index = self.chunk.functions.len();
                    self.chunk.functions.push(method_proto);
                    method_indices.push(index);
                }
                self.emit(
                    Instruction::DeclareEnum(Box::new(EnumPrototype {
                        type_id,
                        variants: variant_prototypes,
                        method_indices,
                    })),
                    statement.span.clone(),
                );
            }
            StmtKind::Protocol {
                name,
                type_params,
                fields,
                methods,
            } => {
                let type_id = self
                    .local_types
                    .get(name)
                    .cloned()
                    .expect("local protocol identity was precomputed");
                let proto_type_params = self.extend_type_params(type_params);
                let methods = methods
                    .iter()
                    .map(|method| {
                        let StmtKind::Function {
                            name,
                            type_params: method_type_params,
                            params,
                            return_type,
                            ..
                        } = &method.kind
                        else {
                            unreachable!("protocol contains function signatures")
                        };
                        let mut merged_params = proto_type_params.clone();
                        for tp in method_type_params {
                            merged_params.insert(tp.name.clone());
                        }
                        (
                            name.clone(),
                            parameter_specs(params, &self.local_types, &merged_params),
                            return_type.as_ref().map(|ty| {
                                runtime_type(&ty.kind, &self.local_types, &merged_params)
                            }),
                        )
                    })
                    .collect();
                let index = self.chunk.protocols.len();
                self.chunk.protocols.push(ProtocolPrototype {
                    type_id,
                    fields: fields
                        .iter()
                        .map(|field| {
                            (
                                field.name.clone(),
                                runtime_type(
                                    &field.type_ref.kind,
                                    &self.local_types,
                                    &proto_type_params,
                                ),
                            )
                        })
                        .collect(),
                    methods,
                });
                self.emit(Instruction::DefineProtocol(index), statement.span.clone());
            }
            StmtKind::Import { path, alias } => {
                self.emit(
                    Instruction::Import {
                        path: path.clone(),
                        alias: alias.clone(),
                    },
                    statement.span.clone(),
                );
            }
            StmtKind::ImportMembers { path, members } => {
                let module_alias = format!("<引模块#{}>", self.import_counter);
                self.import_counter += 1;
                self.emit(
                    Instruction::Import {
                        path: path.clone(),
                        alias: module_alias.clone(),
                    },
                    statement.span.clone(),
                );
                for member in members {
                    self.emit(Instruction::Load(module_alias.clone()), member.span.clone());
                    self.emit(
                        Instruction::GetProperty(member.name.clone()),
                        member.span.clone(),
                    );
                    self.emit(
                        Instruction::Define {
                            name: member.alias.clone(),
                            mutable: false,
                            type_ref: None,
                        },
                        member.span.clone(),
                    );
                }
            }
            StmtKind::Try {
                try_branch,
                error_name,
                catch_branch,
                finally_branch,
            } => {
                let fin_handler = if finally_branch.is_some() {
                    self.handler_depth += 1;
                    Some(self.emit(
                        Instruction::FinallyBegin(usize::MAX),
                        statement.span.clone(),
                    ))
                } else {
                    None
                };

                if let Some(error_name) = error_name {
                    self.emit_enter_scope(statement.span.clone());
                    self.handler_depth += 1;
                    let handler =
                        self.emit(Instruction::TryBegin(usize::MAX), statement.span.clone());
                    for child in try_branch {
                        self.statement(child)?;
                    }
                    self.emit(Instruction::TryEnd, statement.span.clone());
                    self.handler_depth -= 1;
                    self.emit_exit_scope(statement.span.clone());
                    let end = self.emit_jump_always(statement.span.clone());
                    self.patch(handler);
                    self.env_depth += 1;
                    self.emit(
                        Instruction::BindError(error_name.clone()),
                        statement.span.clone(),
                    );
                    for child in catch_branch {
                        self.statement(child)?;
                    }
                    self.emit_exit_scope(statement.span.clone());
                    self.patch(end);
                } else {
                    self.scoped_block(try_branch, statement.span.clone())?;
                }

                if let (Some(fin_handler), Some(finally_body)) = (fin_handler, finally_branch) {
                    self.emit(Instruction::FinallyNormal, statement.span.clone());
                    self.handler_depth -= 1;
                    self.patch(fin_handler);
                    self.finally_depth += 1;
                    self.scoped_block(finally_body, statement.span.clone())?;
                    self.finally_depth -= 1;
                    self.emit(Instruction::FinallyEnd, statement.span.clone());
                }
            }
            StmtKind::Throw(expression) => {
                self.expression(expression)?;
                self.emit(Instruction::Throw, statement.span.clone());
            }
            StmtKind::Return(expression) => {
                if let Some(expression) = expression {
                    self.expression(expression)?;
                } else {
                    self.nil(statement.span.clone());
                }
                self.emit(Instruction::Return, statement.span.clone());
            }
        }
        Ok(())
    }

    fn scoped_block(&mut self, statements: &[Stmt], span: Span) -> Result<(), CompileError> {
        self.emit_enter_scope(span.clone());
        for statement in statements {
            self.statement(statement)?;
        }
        self.emit_exit_scope(span);
        Ok(())
    }

    fn expression(&mut self, expression: &Expr) -> Result<(), CompileError> {
        match &expression.kind {
            ExprKind::Literal(literal) => {
                let value = match literal {
                    Literal::Int(value) => Constant::Int(*value),
                    Literal::Number(value) => Constant::Number(*value),
                    Literal::String(value) => Constant::String(value.clone()),
                    Literal::Bool(value) => Constant::Bool(*value),
                    Literal::Nil => Constant::Nil,
                };
                let index = self.constant(value);
                self.emit(Instruction::Constant(index), expression.span.clone());
            }
            ExprKind::StringInterpolation(parts) => match parts.as_slice() {
                [] => {
                    let index = self.constant(Constant::String(String::new()));
                    self.emit(Instruction::Constant(index), expression.span.clone());
                }
                [InterpolationPart::Literal(text)] => {
                    let index = self.constant(Constant::String(text.clone()));
                    self.emit(Instruction::Constant(index), expression.span.clone());
                }
                _ => {
                    for part in parts {
                        match part {
                            InterpolationPart::Literal(text) => {
                                let index = self.constant(Constant::String(text.clone()));
                                self.emit(Instruction::Constant(index), expression.span.clone());
                            }
                            InterpolationPart::Expr(expr) => {
                                self.expression(expr)?;
                            }
                        }
                    }
                    self.emit(
                        Instruction::FormatString(parts.len()),
                        expression.span.clone(),
                    );
                }
            },
            ExprKind::Lambda {
                params,
                return_type,
                body,
                is_async,
            } => {
                let prototype = self.compile_lambda(
                    params,
                    return_type.as_ref(),
                    body,
                    *is_async,
                    &expression.span,
                )?;
                let index = self.chunk.functions.len();
                self.chunk.functions.push(prototype);
                self.emit(Instruction::MakeClosure(index), expression.span.clone());
            }
            ExprKind::Match { subject, arms } => {
                self.compile_match(subject, arms, true, &expression.span)?;
            }
            ExprKind::Variable(name) => {
                self.emit(Instruction::Load(name.clone()), expression.span.clone());
            }
            ExprKind::This => {
                self.emit(Instruction::Load("此".into()), expression.span.clone());
            }
            ExprKind::Super { method } => {
                self.emit(
                    Instruction::GetSuper(method.clone()),
                    expression.span.clone(),
                );
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                for item in items {
                    self.expression(item)?;
                }
                let instruction = if matches!(expression.kind, ExprKind::List(_)) {
                    Instruction::BuildList(items.len())
                } else {
                    Instruction::BuildTuple(items.len())
                };
                self.emit(instruction, expression.span.clone());
            }
            ExprKind::Map(entries) => {
                for (key, value) in entries {
                    self.expression(key)?;
                    self.expression(value)?;
                }
                self.emit(
                    Instruction::BuildMap(entries.len()),
                    expression.span.clone(),
                );
            }
            ExprKind::Unary { operator, right } => {
                self.expression(right)?;
                self.emit(
                    match operator {
                        TokenKind::Minus => Instruction::Negate,
                        TokenKind::Bang | TokenKind::Not => Instruction::Not,
                        TokenKind::Tilde => Instruction::BitNot,
                        _ => unreachable!("parser limits unary operators"),
                    },
                    expression.span.clone(),
                );
            }
            ExprKind::Binary {
                left,
                operator,
                right,
            } => {
                self.expression(left)?;
                if matches!(operator, TokenKind::And | TokenKind::Or) {
                    let jump =
                        self.emit_jump(matches!(operator, TokenKind::Or), expression.span.clone());
                    self.emit(Instruction::Pop, left.span.clone());
                    self.expression(right)?;
                    self.patch(jump);
                    return Ok(());
                }
                self.expression(right)?;
                self.emit(Self::binary_instruction(operator), expression.span.clone());
            }
            ExprKind::TypeTest { value, type_ref } => {
                self.expression(value)?;
                self.emit(
                    Instruction::IsType(self.runtime_type(type_ref)),
                    expression.span.clone(),
                );
            }
            ExprKind::TypeApply { target, .. } => {
                // Generics are statically checked and erased at runtime.
                self.expression(target)?;
            }
            ExprKind::Call { callee, arguments } => {
                self.expression(callee)?;
                for argument in arguments {
                    self.expression(argument)?;
                }
                self.emit(Instruction::Call(arguments.len()), expression.span.clone());
            }
            ExprKind::Await { task } => {
                self.expression(task)?;
                self.emit(Instruction::Await, expression.span.clone());
            }
            ExprKind::Get { object, name } => {
                self.expression(object)?;
                self.emit(
                    Instruction::GetProperty(name.clone()),
                    expression.span.clone(),
                );
            }
            ExprKind::Index { object, index } => {
                self.expression(object)?;
                self.expression(index)?;
                self.emit(Instruction::Index, expression.span.clone());
            }
            ExprKind::Slice { object, start, end } => {
                self.expression(object)?;
                if let Some(start) = start {
                    self.expression(start)?;
                } else {
                    self.nil(expression.span.clone());
                }
                if let Some(end) = end {
                    self.expression(end)?;
                } else {
                    self.nil(expression.span.clone());
                }
                self.emit(Instruction::Slice, expression.span.clone());
            }
        }
        Ok(())
    }

    fn nil(&mut self, span: Span) {
        let index = self.constant(Constant::Nil);
        self.emit(Instruction::Constant(index), span);
    }

    fn constant(&mut self, value: Constant) -> usize {
        self.chunk.constants.push(value);
        self.chunk.constants.len() - 1
    }

    fn emit(&mut self, instruction: Instruction, span: Span) -> usize {
        self.chunk.code.push(instruction);
        self.chunk.spans.push(span);
        self.chunk.code.len() - 1
    }

    fn emit_jump(&mut self, truthy: bool, span: Span) -> usize {
        self.emit(
            if truthy {
                Instruction::JumpIfTrue(usize::MAX)
            } else {
                Instruction::JumpIfFalse(usize::MAX)
            },
            span,
        )
    }

    fn emit_jump_always(&mut self, span: Span) -> usize {
        self.emit(Instruction::Jump(usize::MAX), span)
    }

    fn patch(&mut self, offset: usize) {
        let target = self.chunk.code.len();
        match &mut self.chunk.code[offset] {
            Instruction::JumpIfFalse(destination)
            | Instruction::JumpIfTrue(destination)
            | Instruction::JumpIfArgPresent(destination)
            | Instruction::Jump(destination)
            | Instruction::IteratorNext(destination)
            | Instruction::TryBegin(destination)
            | Instruction::FinallyBegin(destination)
            | Instruction::LoopExit {
                target: destination,
                ..
            } => *destination = target,
            _ => unreachable!("only patchable instructions are patched"),
        }
    }
}

fn parameter_specs(
    params: &[Parameter],
    local_types: &BTreeMap<String, TypeId>,
    type_params: &BTreeSet<String>,
) -> Vec<ParameterSpec> {
    params
        .iter()
        .map(|parameter| ParameterSpec {
            name: parameter.name.clone(),
            type_ref: parameter
                .type_ref
                .as_ref()
                .map(|ty| runtime_type(&ty.kind, local_types, type_params)),
            has_default: parameter.default.is_some(),
            variadic: parameter.variadic,
        })
        .collect()
}

fn field_prototype(
    field: &FieldDecl,
    initial_slot: Option<usize>,
    local_types: &BTreeMap<String, TypeId>,
    type_params: &BTreeSet<String>,
) -> FieldPrototype {
    FieldPrototype {
        name: field.name.clone(),
        type_ref: runtime_type(&field.type_ref.kind, local_types, type_params),
        visibility: field.visibility,
        readonly: field.readonly,
        is_static: field.is_static,
        initial_slot,
    }
}

fn local_type_ids(statements: &[Stmt], module_id: &ModuleId) -> BTreeMap<String, TypeId> {
    statements
        .iter()
        .filter_map(|statement| match &statement.kind {
            StmtKind::Class { name, .. } => Some((
                name.clone(),
                TypeId::new(module_id.clone(), name.clone(), TypeDeclarationKind::Class),
            )),
            StmtKind::Protocol { name, .. } => Some((
                name.clone(),
                TypeId::new(
                    module_id.clone(),
                    name.clone(),
                    TypeDeclarationKind::Protocol,
                ),
            )),
            StmtKind::Enum { name, .. } => Some((
                name.clone(),
                TypeId::new(module_id.clone(), name.clone(), TypeDeclarationKind::Enum),
            )),
            _ => None,
        })
        .collect()
}

fn runtime_type(
    kind: &TypeKind,
    local_types: &BTreeMap<String, TypeId>,
    type_params: &BTreeSet<String>,
) -> RuntimeType {
    match kind {
        TypeKind::Named(path) => {
            if path
                .single_name()
                .is_some_and(|name| type_params.contains(name))
            {
                RuntimeType::named("任意")
            } else {
                RuntimeType::Named {
                    link: type_link(path, local_types),
                }
            }
        }
        TypeKind::Union(types) => RuntimeType::Union {
            variants: types
                .iter()
                .map(|ty| runtime_type(ty, local_types, type_params))
                .collect(),
        },
        TypeKind::Nullable(inner) => RuntimeType::Nullable {
            inner: Box::new(runtime_type(inner, local_types, type_params)),
        },
        TypeKind::Generic { base, arguments } => {
            if base
                .single_name()
                .is_some_and(|name| type_params.contains(name))
            {
                RuntimeType::named("任意")
            } else {
                RuntimeType::Generic {
                    base: type_link(base, local_types),
                    arguments: arguments
                        .iter()
                        .map(|ty| runtime_type(ty, local_types, type_params))
                        .collect(),
                }
            }
        }
        TypeKind::Function { parameters, result } => RuntimeType::Function {
            parameters: parameters
                .iter()
                .map(|ty| runtime_type(ty, local_types, type_params))
                .collect(),
            result: Box::new(runtime_type(result, local_types, type_params)),
        },
    }
}

fn type_link(path: &TypePath, local_types: &BTreeMap<String, TypeId>) -> TypeLink {
    let source = RuntimeTypePath::new(path.names().map(str::to_owned).collect());
    match path
        .single_name()
        .and_then(|name| local_types.get(name))
        .cloned()
    {
        Some(target) => TypeLink::resolved(source, target),
        None => TypeLink::unresolved(source),
    }
}

fn declared_name(statement: &Stmt) -> Option<&str> {
    match &statement.kind {
        StmtKind::Let { name, .. }
        | StmtKind::Function { name, .. }
        | StmtKind::Class { name, .. }
        | StmtKind::Enum { name, .. }
        | StmtKind::Protocol { name, .. } => Some(name),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_calls_closures_classes_handlers_and_real_jumps() {
        let source = r#"
            法 加一（值：数）：数 则 归 值 加 1；终
            类 盒 则 域 值：数；法 初始化（值：数）则 置 此.值 为 值；终 终
            试 则 逐 值 于【1，2】则 言 加一（值）；终 救 错 则 言 错；终
        "#;
        let chunk = compile(&crate::parse(source).unwrap()).unwrap();
        assert!(
            chunk
                .code
                .iter()
                .any(|op| matches!(op, Instruction::MakeClosure(_)))
        );
        assert!(
            chunk
                .code
                .iter()
                .any(|op| matches!(op, Instruction::DefineClass(_)))
        );
        assert!(
            chunk
                .code
                .iter()
                .any(|op| matches!(op, Instruction::TryBegin(_)))
        );
        assert!(
            chunk
                .code
                .iter()
                .any(|op| matches!(op, Instruction::IteratorNext(_)))
        );
    }

    #[test]
    fn bytecode_archives_round_trip_and_reject_unknown_versions() {
        let chunk =
            compile(&crate::parse("法 倍（值：数）：数 则 归 值 乘 2；终 言 倍（4）；").unwrap())
                .unwrap();
        let bytes = serialize(&chunk).unwrap();
        let decoded = deserialize(&bytes).unwrap();
        assert_eq!(decoded, chunk);

        let mut document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        document["format_version"] = serde_json::json!(1);
        let error = deserialize(&serde_json::to_vec(&document).unwrap()).unwrap_err();
        assert!(error.message.contains("检测到字节码格式 1"));
        assert!(error.message.contains(BYTECODE_FORMAT_UNSUPPORTED_CODE));
        assert!(error.message.contains("当前支持字节码格式 2"));
        assert!(error.message.contains("安全自动迁移：否"));
        assert!(deserialize(b"not-json").is_err());
    }

    #[test]
    fn format_two_preserves_canonical_and_source_type_links() {
        let source = r#"
            公 协 可描述 则 法 描述（）：文；终
            公 类 视图 纳 可描述 则
                公 法 描述（）：文 则 归 「视图」；终
            终
            公 类 按钮 承 视图 纳 可描述 则
                域 父项：视图；
                公 法 接受（值：列<视图?>）：视图 则 归 此.父项；终
                公 法 是视图（值：任意）：理 则 归 值 是 视图；终
            终
            公 引「facade.yx」为 门面；
        "#;
        let module_id = ModuleId::archive("app:controls.yx");
        let chunk =
            compile_with_module_id(&crate::parse(source).unwrap(), module_id.clone()).unwrap();
        let view_id = TypeId::new(module_id.clone(), "视图", TypeDeclarationKind::Class);
        let protocol_id = TypeId::new(module_id.clone(), "可描述", TypeDeclarationKind::Protocol);
        let button = chunk
            .classes
            .iter()
            .find(|class| class.type_id.name == "按钮")
            .unwrap();
        assert_eq!(chunk.module_id, module_id);
        assert_eq!(
            button.superclass.as_ref().unwrap().target,
            Some(view_id.clone())
        );
        assert_eq!(button.protocols[0].target, Some(protocol_id));
        assert_eq!(button.fields[0].type_ref.to_string(), "视图");
        let accepts = button
            .methods
            .iter()
            .find(|method| method.name == "接受")
            .unwrap();
        assert_eq!(accepts.owner_class.as_ref(), Some(&button.type_id));
        assert_eq!(
            accepts.parameters[0].type_ref.as_ref().unwrap().to_string(),
            "列<视图?>"
        );
        assert_eq!(accepts.return_type.as_ref().unwrap().to_string(), "视图");
        assert!(button.methods.iter().any(|method| {
            method.chunk.code.iter().any(|instruction| {
                matches!(instruction, Instruction::IsType(RuntimeType::Named { link })
                    if link.target.as_ref() == Some(&view_id))
            })
        }));
        assert!(chunk.exports.contains(&"门面".to_owned()));

        let decoded = deserialize(&serialize(&chunk).unwrap()).unwrap();
        assert_eq!(decoded, chunk);
    }

    #[test]
    fn qualified_links_remain_structured_and_corrupt_identities_are_rejected() {
        let source = r#"
            引「base.yx」为 基础；
            类 按钮 承 基础.视图 纳 基础.可描述 则
                域 内容：典<文，基础.视图?>；
            终
        "#;
        let chunk = compile_with_module_id(
            &crate::parse(source).unwrap(),
            ModuleId::archive("app:controls.yx"),
        )
        .unwrap();
        let class = &chunk.classes[0];
        assert_eq!(
            class.superclass.as_ref().unwrap().source.segments,
            ["基础", "视图"]
        );
        assert!(class.superclass.as_ref().unwrap().target.is_none());
        assert_eq!(class.protocols[0].source.segments, ["基础", "可描述"]);
        assert_eq!(class.fields[0].type_ref.to_string(), "典<文，基础.视图?>");

        let mut document: serde_json::Value =
            serde_json::from_slice(&serialize(&chunk).unwrap()).unwrap();
        document["classes"][0]["type_id"]["name"] = serde_json::json!("");
        let error = deserialize(&serde_json::to_vec(&document).unwrap()).unwrap_err();
        assert!(error.message.contains("无效的规范类型身份"), "{error}");
    }
}
