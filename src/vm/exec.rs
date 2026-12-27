use super::{EnvRef, VmClosure, VmValue};
use crate::ast::Visibility;
use crate::bytecode::{
    Chunk, ClassPrototype, Constant, EnumPrototype, FieldPrototype, FunctionPrototype, Instruction,
    ProtocolPrototype,
};
use crate::source::Span;
use crate::type_model::{ModuleId, RuntimeType, RuntimeTypePath, TypeId, TypeLink};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::ops::BitXor;
use std::rc::Rc;

pub(super) const NO_TYPE: u32 = u32::MAX;
pub(super) const IC_EMPTY_HOPS: u8 = u8::MAX;

#[derive(Default, Clone, Copy)]
pub(super) struct FastBuildHasher;

pub(super) struct FastHasher {
    hash: u64,
}

impl FastHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.hash = self.hash.rotate_left(5).bitxor(word).wrapping_mul(Self::K);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let word = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            self.add_word(word);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add_word(u64::from(word));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let word = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add_word(u64::from(word));
            bytes = &bytes[2..];
        }
        if let Some(&byte) = bytes.first() {
            self.add_word(u64::from(byte));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }
}

impl BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FastHasher { hash: 0 }
    }
}

pub(super) type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;

#[derive(Clone)]
pub(super) enum FastType {
    Any,
    Int,
    Float,
    Number,
    String,
    Bytes,
    Bool,
    Nil,
    NamedFunction,
    Class,
    Protocol,
    Enum,
    Module,
    Object,
    List,
    Tuple,
    Map,
    Iterator,
    Error,
    Task,
    Socket,
    NativeModuleV2,
    NativeResource,
    Function(RuntimeType),
    Complex(RuntimeType),
}

impl FastType {
    pub(super) fn from_runtime(rt: &RuntimeType) -> Self {
        match rt {
            RuntimeType::Named { link }
                if link.target.is_none() && link.source.single_name().is_some() =>
            {
                match link.source.single_name().unwrap() {
                    "任意" => Self::Any,
                    "整" => Self::Int,
                    "浮" => Self::Float,
                    "数" => Self::Number,
                    "文" => Self::String,
                    "字节串" => Self::Bytes,
                    "理" => Self::Bool,
                    "空" => Self::Nil,
                    "法" => Self::NamedFunction,
                    "类" => Self::Class,
                    "协" => Self::Protocol,
                    "枚" => Self::Enum,
                    "模块" => Self::Module,
                    "对象" => Self::Object,
                    "列" => Self::List,
                    "元" => Self::Tuple,
                    "典" => Self::Map,
                    "遍器" => Self::Iterator,
                    "误" => Self::Error,
                    "任务" => Self::Task,
                    "套接字" => Self::Socket,
                    "原生模块" => Self::NativeModuleV2,
                    "原生资源" => Self::NativeResource,
                    _ => Self::Complex(rt.clone()),
                }
            }
            RuntimeType::Function { .. } => Self::Function(rt.clone()),
            _ => Self::Complex(rt.clone()),
        }
    }

    #[inline]
    pub(super) fn fast_matches(&self, value: &VmValue) -> Option<bool> {
        Some(match self {
            Self::Any => true,
            Self::Int => matches!(value, VmValue::Int(_)),
            Self::Float => matches!(value, VmValue::Number(_)),
            Self::Number => matches!(value, VmValue::Int(_) | VmValue::Number(_)),
            Self::String => matches!(value, VmValue::String(_)),
            Self::Bytes => matches!(value, VmValue::Bytes(_)),
            Self::Bool => matches!(value, VmValue::Bool(_)),
            Self::Nil => matches!(value, VmValue::Nil),
            Self::NamedFunction | Self::Function(_) => matches!(
                value,
                VmValue::Closure(_)
                    | VmValue::BoundMethod(_, _)
                    | VmValue::BoundEnumMethod(_, _)
                    | VmValue::EnumVariantCtor(_, _)
                    | VmValue::Native(_)
                    | VmValue::Class(_)
            ),
            Self::Class => matches!(value, VmValue::Class(_)),
            Self::Protocol => matches!(value, VmValue::Protocol(_)),
            Self::Enum => matches!(value, VmValue::Enum(_)),
            Self::Module => matches!(value, VmValue::Module(_)),
            Self::Object => matches!(value, VmValue::Instance(_)),
            Self::List => matches!(value, VmValue::List(_)),
            Self::Tuple => matches!(value, VmValue::Tuple(_)),
            Self::Map => matches!(value, VmValue::Map(_)),
            Self::Iterator => matches!(value, VmValue::Iterator(_)),
            Self::Error => matches!(value, VmValue::Error(_)),
            Self::Task => matches!(value, VmValue::Task(_)),
            Self::Socket => matches!(value, VmValue::Socket(_)),
            Self::NativeModuleV2 => matches!(value, VmValue::NativeModuleV2(_)),
            Self::NativeResource => matches!(value, VmValue::NativeResource(_)),
            Self::Complex(_) => return None,
        })
    }

    pub(super) fn display_expected(&self) -> Cow<'static, str> {
        match self {
            Self::Any => Cow::Borrowed("任意"),
            Self::Int => Cow::Borrowed("整"),
            Self::Float => Cow::Borrowed("浮"),
            Self::Number => Cow::Borrowed("数"),
            Self::String => Cow::Borrowed("文"),
            Self::Bytes => Cow::Borrowed("字节串"),
            Self::Bool => Cow::Borrowed("理"),
            Self::Nil => Cow::Borrowed("空"),
            Self::NamedFunction => Cow::Borrowed("法"),
            Self::Class => Cow::Borrowed("类"),
            Self::Protocol => Cow::Borrowed("协"),
            Self::Enum => Cow::Borrowed("枚"),
            Self::Module => Cow::Borrowed("模块"),
            Self::Object => Cow::Borrowed("对象"),
            Self::List => Cow::Borrowed("列"),
            Self::Tuple => Cow::Borrowed("元"),
            Self::Map => Cow::Borrowed("典"),
            Self::Iterator => Cow::Borrowed("遍器"),
            Self::Error => Cow::Borrowed("误"),
            Self::Task => Cow::Borrowed("任务"),
            Self::Socket => Cow::Borrowed("套接字"),
            Self::NativeModuleV2 => Cow::Borrowed("原生模块"),
            Self::NativeResource => Cow::Borrowed("原生资源"),
            Self::Function(rt) | Self::Complex(rt) => Cow::Owned(rt.to_string()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct EnvIc {
    pub(super) env_id: u64,
    pub(super) env_version: u64,
    pub(super) parent_id: u64,
    pub(super) parent_version: u64,
    pub(super) slot_idx: u32,
    pub(super) hops: u8,
}

impl Default for EnvIc {
    fn default() -> Self {
        Self {
            env_id: 0,
            env_version: 0,
            parent_id: 0,
            parent_version: 0,
            slot_idx: 0,
            hops: IC_EMPTY_HOPS,
        }
    }
}

#[derive(Clone)]
pub(super) enum PropIcTarget {
    Empty,
    InstanceField {
        slot: usize,
        visibility: Visibility,
        owner: TypeId,
        readonly: bool,
        fast_type: FastType,
        type_environment: EnvRef,
    },
    InstanceMethod {
        closure: Rc<VmClosure>,
        visibility: Visibility,
        owner: TypeId,
    },
}

#[derive(Clone)]
pub(super) struct PropIc {
    pub(super) class_id: u64,
    pub(super) is_static: bool,
    pub(super) target: PropIcTarget,
}

impl Default for PropIc {
    fn default() -> Self {
        Self {
            class_id: 0,
            is_static: false,
            target: PropIcTarget::Empty,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct LoopExitSpec {
    pub(super) target: usize,
    pub(super) target_env_depth: usize,
    pub(super) target_handler_depth: usize,
    pub(super) target_finally_depth: usize,
    pub(super) pop_stack: usize,
}

#[derive(Clone, Copy)]
pub(super) enum ExecOp {
    Constant(u32),
    LoadLocal(u16),
    StoreLocal(u16),
    DefineLocal(u16),
    LoadEnv {
        name: u32,
        ic: u32,
    },
    StoreEnv {
        name: u32,
        ic: u32,
    },
    DefineEnv {
        name: u32,
        mutable: bool,
        type_idx: u32,
    },
    EnterScope,
    ExitScope,
    Nop,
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
    BuildList(u32),
    BuildTuple(u32),
    BuildMap(u32),
    FormatString(u32),
    CheckLen {
        is_tuple: bool,
        min: u32,
        exact: bool,
    },
    SliceRest {
        prefix: u32,
        suffix: u32,
    },
    IndexFromEnd(u32),
    Index,
    IndexLocalLocal {
        obj: u16,
        idx: u16,
    },
    IndexLocalConst {
        obj: u16,
        constant: u32,
    },
    Slice,
    SliceLocal {
        obj: u16,
        start: u16,
        end: u16,
    },
    SetIndex,
    GetProperty {
        name: u32,
        ic: u32,
    },
    GetSuper(u32),
    SetProperty {
        name: u32,
        ic: u32,
    },
    IsType(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    JumpIfArgPresent(u32),
    Jump(u32),
    LoopExit(u32),
    MakeClosure(u32),
    Call(u32),
    Await,
    Return,
    GetIterator,
    IteratorNext(u32),
    DefineClass(u32),
    DefineProtocol(u32),
    DeclareEnum(u32),
    TestEnumVariant(u32),
    ExtractEnumField(u32),
    TestLen {
        is_tuple: bool,
        min: u32,
        exact: bool,
    },
    Import {
        path: u32,
        alias: u32,
    },
    TryBegin(u32),
    TryEnd,
    FinallyBegin(u32),
    FinallyNormal,
    FinallyEnd,
    BindError(u32),
    BindErrorLocal(u16),
    Throw,
    Halt,
}

pub(super) struct LocalSlotMeta {
    pub(super) name: Rc<str>,
    pub(super) mutable: bool,
    pub(super) type_idx: u32,
}

pub(super) struct ExecFunction {
    pub(super) name: Rc<str>,
    pub(super) frame_name: Rc<str>,
    pub(super) return_subject: Rc<str>,
    pub(super) param_names: Vec<Rc<str>>,
    pub(super) param_types: Vec<Option<FastType>>,
    pub(super) min_arity: usize,
    pub(super) variadic: bool,
    pub(super) variadic_elem_type: Option<FastType>,
    pub(super) return_type: Option<FastType>,
    pub(super) exec_chunk: Rc<ExecChunk>,
    pub(super) span: Span,
    pub(super) owner_class: Option<TypeId>,
    pub(super) is_static: bool,
    pub(super) is_async: bool,
    pub(super) visibility: Visibility,
}

pub(super) struct CompiledFieldPrototype {
    pub(super) prototype: FieldPrototype,
    pub(super) fast_type: FastType,
}

pub(super) struct CompiledClassPrototype {
    pub(super) type_id: TypeId,
    pub(super) superclass: Option<TypeLink>,
    pub(super) protocols: Vec<TypeLink>,
    pub(super) fields: Vec<CompiledFieldPrototype>,
    pub(super) methods: Vec<Rc<ExecFunction>>,
}

pub(super) struct CompiledEnumVariant {
    pub(super) name: String,
    pub(super) field_names: Vec<Option<String>>,
    pub(super) field_types: Vec<FastType>,
}

pub(super) struct CompiledEnumPrototype {
    pub(super) type_id: TypeId,
    pub(super) variants: Vec<CompiledEnumVariant>,
    pub(super) method_indices: Vec<usize>,
}

pub(super) struct EnumVariantTestSpec {
    pub(super) enum_link: Option<TypeLink>,
    pub(super) variant: Rc<str>,
    pub(super) arity: usize,
}

pub(super) struct ExecChunk {
    pub(super) format_version: u32,
    pub(super) module_id: ModuleId,
    pub(super) exports: Vec<String>,
    pub(super) ops: Vec<ExecOp>,
    pub(super) spans: Vec<Span>,
    pub(super) constants: Vec<VmValue>,
    pub(super) names: Vec<Rc<str>>,
    pub(super) types: Vec<FastType>,
    pub(super) loop_exits: Vec<LoopExitSpec>,
    pub(super) functions: Vec<Rc<ExecFunction>>,
    pub(super) classes: Vec<Rc<CompiledClassPrototype>>,
    pub(super) protocols: Vec<ProtocolPrototype>,
    pub(super) enums: Vec<Rc<CompiledEnumPrototype>>,
    pub(super) enum_tests: Vec<EnumVariantTestSpec>,
    pub(super) local_meta: Vec<LocalSlotMeta>,
    pub(super) uses_fast_slots: bool,
    pub(super) has_this_slot: bool,
    pub(super) env_ics: Vec<Cell<EnvIc>>,
    pub(super) prop_ics: RefCell<Vec<PropIc>>,
}

struct FunctionParamSpec<'a> {
    names: &'a [Rc<str>],
    types: &'a [Option<FastType>],
    has_this_slot: bool,
}

impl ExecFunction {
    pub(super) fn compile(proto: &FunctionPrototype) -> Rc<Self> {
        let name: Rc<str> = Rc::from(proto.name.as_str());
        let frame_name: Rc<str> = Rc::from(format!("法“{}”", proto.name));
        let return_subject: Rc<str> = Rc::from(format!("法“{}”之归值", proto.name));
        let variadic = proto.parameters.last().is_some_and(|p| p.variadic);
        let min_arity = proto
            .parameters
            .iter()
            .filter(|p| !p.has_default && !p.variadic)
            .count();
        let variadic_elem_type = if variadic {
            proto
                .parameters
                .last()
                .and_then(|p| p.type_ref.as_ref())
                .map(FastType::from_runtime)
        } else {
            None
        };
        let param_names = proto
            .parameters
            .iter()
            .map(|param| Rc::from(param.name.as_str()))
            .collect::<Vec<_>>();
        let param_types = proto
            .parameters
            .iter()
            .map(|param| {
                if param.variadic {
                    param.type_ref.as_ref().map(|elem| {
                        FastType::from_runtime(&RuntimeType::Generic {
                            base: TypeLink {
                                source: RuntimeTypePath::new(vec!["列".into()]),
                                target: None,
                            },
                            arguments: vec![elem.clone()],
                        })
                    })
                } else {
                    param.type_ref.as_ref().map(FastType::from_runtime)
                }
            })
            .collect::<Vec<_>>();
        let return_type = proto.return_type.as_ref().map(FastType::from_runtime);
        let has_this_slot = proto.owner_class.is_some() && !proto.is_static;
        let exec_chunk = ExecChunk::compile_inner(
            &proto.chunk,
            Some(FunctionParamSpec {
                names: &param_names,
                types: &param_types,
                has_this_slot,
            }),
        );
        Rc::new(Self {
            name,
            frame_name,
            return_subject,
            param_names,
            param_types,
            min_arity,
            variadic,
            variadic_elem_type,
            return_type,
            exec_chunk,
            span: proto.span.clone(),
            owner_class: proto.owner_class.clone(),
            is_static: proto.is_static,
            is_async: proto.is_async,
            visibility: proto.visibility,
        })
    }

    pub(super) fn fixed_arity(&self) -> usize {
        if self.variadic {
            self.param_names.len().saturating_sub(1)
        } else {
            self.param_names.len()
        }
    }

    pub(super) fn accepts_arity(&self, count: usize) -> bool {
        if count < self.min_arity {
            return false;
        }
        self.variadic || count <= self.param_names.len()
    }

    pub(super) fn arity_description(&self) -> String {
        if self.variadic {
            format!("至少 {}", self.min_arity)
        } else if self.min_arity == self.param_names.len() {
            format!("{}", self.param_names.len())
        } else {
            format!("{} 至 {}", self.min_arity, self.param_names.len())
        }
    }
}

impl ExecChunk {
    pub(super) fn compile_top_level(chunk: &Chunk) -> Rc<Self> {
        Self::compile_inner(chunk, None)
    }

    fn compile_inner(chunk: &Chunk, function_params: Option<FunctionParamSpec<'_>>) -> Rc<Self> {
        let constants = chunk
            .constants
            .iter()
            .map(|constant| match constant {
                Constant::Int(value) => VmValue::Int(*value),
                Constant::Number(value) => VmValue::Number(*value),
                Constant::String(value) => VmValue::String(value.clone()),
                Constant::Bool(value) => VmValue::Bool(*value),
                Constant::Nil => VmValue::Nil,
            })
            .collect::<Vec<_>>();
        let functions = chunk
            .functions
            .iter()
            .map(ExecFunction::compile)
            .collect::<Vec<_>>();
        let classes = chunk
            .classes
            .iter()
            .map(compile_class_prototype)
            .collect::<Vec<_>>();

        let mut names = Vec::<Rc<str>>::new();
        let mut name_map = FastMap::<String, u32>::default();
        let mut types = Vec::<FastType>::new();
        let mut loop_exits = Vec::<LoopExitSpec>::new();
        let mut enums = Vec::<Rc<CompiledEnumPrototype>>::new();
        let mut enum_tests = Vec::<EnumVariantTestSpec>::new();
        let mut env_ic_count = 0_u32;
        let mut prop_ic_count = 0_u32;

        let mut intern_name = |name: &str| -> u32 {
            if let Some(&idx) = name_map.get(name) {
                idx
            } else {
                let idx = names.len() as u32;
                names.push(Rc::from(name));
                name_map.insert(name.to_owned(), idx);
                idx
            }
        };

        let can_fast_slots = function_params.is_some() && can_use_fast_slots(&chunk.code);
        let mut local_meta = Vec::<LocalSlotMeta>::new();
        let mut uses_fast_slots = false;
        let mut has_this_slot = false;
        let mut ops = Vec::with_capacity(chunk.code.len());

        if can_fast_slots && let Some(params) = function_params {
            let FunctionParamSpec {
                names: param_names,
                types: param_types,
                has_this_slot: want_this,
            } = params;
            let mut scopes: Vec<FastMap<String, u16>> = vec![FastMap::default()];
            if want_this {
                let slot = local_meta.len() as u16;
                local_meta.push(LocalSlotMeta {
                    name: Rc::from("此"),
                    mutable: false,
                    type_idx: NO_TYPE,
                });
                scopes[0].insert("此".to_owned(), slot);
            }
            let mut overflow = false;
            for (name, ty) in param_names.iter().zip(param_types.iter()) {
                if local_meta.len() >= usize::from(u16::MAX) {
                    overflow = true;
                    break;
                }
                let slot = local_meta.len() as u16;
                let type_idx = match ty {
                    Some(ft) => {
                        let idx = types.len() as u32;
                        types.push(ft.clone());
                        idx
                    }
                    None => NO_TYPE,
                };
                local_meta.push(LocalSlotMeta {
                    name: name.clone(),
                    mutable: true,
                    type_idx,
                });
                scopes[0].insert(name.to_string(), slot);
            }

            if !overflow {
                let mut push_type = |rt: Option<&RuntimeType>| -> u32 {
                    match rt {
                        Some(rt) => {
                            let idx = types.len() as u32;
                            types.push(FastType::from_runtime(rt));
                            idx
                        }
                        None => NO_TYPE,
                    }
                };
                let mut temp_ops = Vec::with_capacity(chunk.code.len());
                let mut try_catch_depths: HashMap<usize, usize> = HashMap::new();
                let mut ok = true;
                for (ip, instruction) in chunk.code.iter().enumerate() {
                    if let Some(&outer_depth) = try_catch_depths.get(&ip) {
                        scopes.truncate(outer_depth);
                        scopes.push(FastMap::default());
                    }
                    let op = match instruction {
                        Instruction::Constant(i) => ExecOp::Constant(*i as u32),
                        Instruction::Load(name) => {
                            if let Some(slot) = lookup_local(&scopes, name) {
                                ExecOp::LoadLocal(slot)
                            } else {
                                let name_idx = intern_name(name);
                                let ic = env_ic_count;
                                env_ic_count += 1;
                                ExecOp::LoadEnv { name: name_idx, ic }
                            }
                        }
                        Instruction::Store(name) => {
                            if let Some(slot) = lookup_local(&scopes, name) {
                                ExecOp::StoreLocal(slot)
                            } else {
                                let name_idx = intern_name(name);
                                let ic = env_ic_count;
                                env_ic_count += 1;
                                ExecOp::StoreEnv { name: name_idx, ic }
                            }
                        }
                        Instruction::Define {
                            name,
                            mutable,
                            type_ref,
                        } => {
                            if local_meta.len() >= usize::from(u16::MAX) {
                                ok = false;
                                break;
                            }
                            let slot = local_meta.len() as u16;
                            let type_idx = push_type(type_ref.as_ref());
                            local_meta.push(LocalSlotMeta {
                                name: Rc::from(name.as_str()),
                                mutable: *mutable,
                                type_idx,
                            });
                            if let Some(top) = scopes.last_mut() {
                                top.insert(name.clone(), slot);
                            }
                            ExecOp::DefineLocal(slot)
                        }
                        Instruction::TryBegin(target) => {
                            try_catch_depths.insert(*target, scopes.len().saturating_sub(1));
                            ExecOp::TryBegin(*target as u32)
                        }
                        Instruction::BindError(name) => {
                            if local_meta.len() >= usize::from(u16::MAX) {
                                ok = false;
                                break;
                            }
                            let slot = local_meta.len() as u16;
                            local_meta.push(LocalSlotMeta {
                                name: Rc::from(name.as_str()),
                                mutable: false,
                                type_idx: NO_TYPE,
                            });
                            if let Some(top) = scopes.last_mut() {
                                top.insert(name.clone(), slot);
                            }
                            ExecOp::BindErrorLocal(slot)
                        }
                        Instruction::EnterScope => {
                            scopes.push(FastMap::default());
                            ExecOp::Nop
                        }
                        Instruction::ExitScope => {
                            scopes.pop();
                            ExecOp::Nop
                        }
                        other => lower_common_op(
                            other,
                            &mut intern_name,
                            &mut push_type,
                            &mut loop_exits,
                            &mut enums,
                            &mut enum_tests,
                            &mut prop_ic_count,
                        ),
                    };
                    temp_ops.push(op);
                }
                if ok {
                    fuse_fast_slot_ops(&mut temp_ops, &loop_exits);
                    ops = temp_ops;
                    uses_fast_slots = true;
                    has_this_slot = want_this;
                } else {
                    local_meta.clear();
                    loop_exits.clear();
                    enums.clear();
                    enum_tests.clear();
                    env_ic_count = 0;
                    prop_ic_count = 0;
                }
            } else {
                local_meta.clear();
            }
        }

        if !uses_fast_slots {
            ops.clear();
            loop_exits.clear();
            enums.clear();
            enum_tests.clear();
            let mut push_type = |rt: Option<&RuntimeType>| -> u32 {
                match rt {
                    Some(rt) => {
                        let idx = types.len() as u32;
                        types.push(FastType::from_runtime(rt));
                        idx
                    }
                    None => NO_TYPE,
                }
            };
            let nop_scopes = find_empty_scope_pairs(&chunk.code);
            for (ip, instruction) in chunk.code.iter().enumerate() {
                let op = match instruction {
                    Instruction::Constant(i) => ExecOp::Constant(*i as u32),
                    Instruction::Load(name) => {
                        let name_idx = intern_name(name);
                        let ic = env_ic_count;
                        env_ic_count += 1;
                        ExecOp::LoadEnv { name: name_idx, ic }
                    }
                    Instruction::Store(name) => {
                        let name_idx = intern_name(name);
                        let ic = env_ic_count;
                        env_ic_count += 1;
                        ExecOp::StoreEnv { name: name_idx, ic }
                    }
                    Instruction::Define {
                        name,
                        mutable,
                        type_ref,
                    } => ExecOp::DefineEnv {
                        name: intern_name(name),
                        mutable: *mutable,
                        type_idx: push_type(type_ref.as_ref()),
                    },
                    Instruction::EnterScope => {
                        if nop_scopes.get(ip).copied().unwrap_or(false) {
                            ExecOp::Nop
                        } else {
                            ExecOp::EnterScope
                        }
                    }
                    Instruction::ExitScope => {
                        if nop_scopes.get(ip).copied().unwrap_or(false) {
                            ExecOp::Nop
                        } else {
                            ExecOp::ExitScope
                        }
                    }
                    other => lower_common_op(
                        other,
                        &mut intern_name,
                        &mut push_type,
                        &mut loop_exits,
                        &mut enums,
                        &mut enum_tests,
                        &mut prop_ic_count,
                    ),
                };
                ops.push(op);
            }
        }

        Rc::new(Self {
            format_version: chunk.format_version,
            module_id: chunk.module_id.clone(),
            exports: chunk.exports.clone(),
            ops,
            spans: chunk.spans.clone(),
            constants,
            names,
            types,
            loop_exits,
            functions,
            classes,
            protocols: chunk.protocols.clone(),
            enums,
            enum_tests,
            local_meta,
            uses_fast_slots,
            has_this_slot,
            env_ics: vec![Cell::new(EnvIc::default()); env_ic_count as usize],
            prop_ics: RefCell::new(vec![PropIc::default(); prop_ic_count as usize]),
        })
    }
}

fn compile_enum_prototype(proto: &EnumPrototype) -> Rc<CompiledEnumPrototype> {
    let variants = proto
        .variants
        .iter()
        .map(|variant| CompiledEnumVariant {
            name: variant.name.clone(),
            field_names: variant.field_names.clone(),
            field_types: variant
                .field_types
                .iter()
                .map(FastType::from_runtime)
                .collect(),
        })
        .collect();
    Rc::new(CompiledEnumPrototype {
        type_id: proto.type_id.clone(),
        variants,
        method_indices: proto.method_indices.clone(),
    })
}

fn compile_class_prototype(proto: &ClassPrototype) -> Rc<CompiledClassPrototype> {
    let fields = proto
        .fields
        .iter()
        .map(|field| CompiledFieldPrototype {
            fast_type: FastType::from_runtime(&field.type_ref),
            prototype: field.clone(),
        })
        .collect();
    let methods = proto.methods.iter().map(ExecFunction::compile).collect();
    Rc::new(CompiledClassPrototype {
        type_id: proto.type_id.clone(),
        superclass: proto.superclass.clone(),
        protocols: proto.protocols.clone(),
        fields,
        methods,
    })
}

fn lookup_local(scopes: &[FastMap<String, u16>], name: &str) -> Option<u16> {
    for scope in scopes.iter().rev() {
        if let Some(&slot) = scope.get(name) {
            return Some(slot);
        }
    }
    None
}

fn lower_common_op(
    instruction: &Instruction,
    intern_name: &mut impl FnMut(&str) -> u32,
    push_type: &mut impl FnMut(Option<&RuntimeType>) -> u32,
    loop_exits: &mut Vec<LoopExitSpec>,
    enums: &mut Vec<Rc<CompiledEnumPrototype>>,
    enum_tests: &mut Vec<EnumVariantTestSpec>,
    prop_ic_count: &mut u32,
) -> ExecOp {
    match instruction {
        Instruction::Pop => ExecOp::Pop,
        Instruction::Dup => ExecOp::Dup,
        Instruction::Dup2 => ExecOp::Dup2,
        Instruction::Print => ExecOp::Print,
        Instruction::Negate => ExecOp::Negate,
        Instruction::Not => ExecOp::Not,
        Instruction::BitNot => ExecOp::BitNot,
        Instruction::Add => ExecOp::Add,
        Instruction::Subtract => ExecOp::Subtract,
        Instruction::Multiply => ExecOp::Multiply,
        Instruction::Divide => ExecOp::Divide,
        Instruction::FloorDiv => ExecOp::FloorDiv,
        Instruction::Modulo => ExecOp::Modulo,
        Instruction::BitAnd => ExecOp::BitAnd,
        Instruction::BitOr => ExecOp::BitOr,
        Instruction::BitXor => ExecOp::BitXor,
        Instruction::ShiftLeft => ExecOp::ShiftLeft,
        Instruction::ShiftRight => ExecOp::ShiftRight,
        Instruction::UnsignedShiftRight => ExecOp::UnsignedShiftRight,
        Instruction::Equal => ExecOp::Equal,
        Instruction::NotEqual => ExecOp::NotEqual,
        Instruction::Greater => ExecOp::Greater,
        Instruction::GreaterEqual => ExecOp::GreaterEqual,
        Instruction::Less => ExecOp::Less,
        Instruction::LessEqual => ExecOp::LessEqual,
        Instruction::BuildList(count) => ExecOp::BuildList(*count as u32),
        Instruction::BuildTuple(count) => ExecOp::BuildTuple(*count as u32),
        Instruction::BuildMap(count) => ExecOp::BuildMap(*count as u32),
        Instruction::FormatString(count) => ExecOp::FormatString(*count as u32),
        Instruction::CheckLen {
            is_tuple,
            min,
            exact,
        } => ExecOp::CheckLen {
            is_tuple: *is_tuple,
            min: *min as u32,
            exact: *exact,
        },
        Instruction::SliceRest { prefix, suffix } => ExecOp::SliceRest {
            prefix: *prefix as u32,
            suffix: *suffix as u32,
        },
        Instruction::IndexFromEnd(offset) => ExecOp::IndexFromEnd(*offset as u32),
        Instruction::Index => ExecOp::Index,
        Instruction::Slice => ExecOp::Slice,
        Instruction::SetIndex => ExecOp::SetIndex,
        Instruction::GetProperty(name) => {
            let name_idx = intern_name(name);
            let ic = *prop_ic_count;
            *prop_ic_count += 1;
            ExecOp::GetProperty { name: name_idx, ic }
        }
        Instruction::GetSuper(name) => ExecOp::GetSuper(intern_name(name)),
        Instruction::SetProperty(name) => {
            let name_idx = intern_name(name);
            let ic = *prop_ic_count;
            *prop_ic_count += 1;
            ExecOp::SetProperty { name: name_idx, ic }
        }
        Instruction::IsType(rt) => ExecOp::IsType(push_type(Some(rt))),
        Instruction::JumpIfFalse(target) => ExecOp::JumpIfFalse(*target as u32),
        Instruction::JumpIfTrue(target) => ExecOp::JumpIfTrue(*target as u32),
        Instruction::JumpIfArgPresent(target) => ExecOp::JumpIfArgPresent(*target as u32),
        Instruction::Jump(target) => ExecOp::Jump(*target as u32),
        Instruction::LoopExit {
            target,
            target_env_depth,
            target_handler_depth,
            target_finally_depth,
            pop_stack,
        } => {
            let idx = loop_exits.len() as u32;
            loop_exits.push(LoopExitSpec {
                target: *target,
                target_env_depth: *target_env_depth,
                target_handler_depth: *target_handler_depth,
                target_finally_depth: *target_finally_depth,
                pop_stack: *pop_stack,
            });
            ExecOp::LoopExit(idx)
        }
        Instruction::MakeClosure(index) => ExecOp::MakeClosure(*index as u32),
        Instruction::Call(count) => ExecOp::Call(*count as u32),
        Instruction::Await => ExecOp::Await,
        Instruction::Return => ExecOp::Return,
        Instruction::GetIterator => ExecOp::GetIterator,
        Instruction::IteratorNext(target) => ExecOp::IteratorNext(*target as u32),
        Instruction::DefineClass(index) => ExecOp::DefineClass(*index as u32),
        Instruction::DefineProtocol(index) => ExecOp::DefineProtocol(*index as u32),
        Instruction::DeclareEnum(proto) => {
            let idx = enums.len() as u32;
            enums.push(compile_enum_prototype(proto));
            ExecOp::DeclareEnum(idx)
        }
        Instruction::TestEnumVariant {
            enum_link,
            variant,
            arity,
        } => {
            let idx = enum_tests.len() as u32;
            enum_tests.push(EnumVariantTestSpec {
                enum_link: enum_link.clone(),
                variant: Rc::from(variant.as_str()),
                arity: *arity,
            });
            ExecOp::TestEnumVariant(idx)
        }
        Instruction::ExtractEnumField(index) => ExecOp::ExtractEnumField(*index as u32),
        Instruction::TestLen {
            is_tuple,
            min,
            exact,
        } => ExecOp::TestLen {
            is_tuple: *is_tuple,
            min: *min as u32,
            exact: *exact,
        },
        Instruction::Import { path, alias } => ExecOp::Import {
            path: intern_name(path),
            alias: intern_name(alias),
        },
        Instruction::TryBegin(target) => ExecOp::TryBegin(*target as u32),
        Instruction::TryEnd => ExecOp::TryEnd,
        Instruction::FinallyBegin(target) => ExecOp::FinallyBegin(*target as u32),
        Instruction::FinallyNormal => ExecOp::FinallyNormal,
        Instruction::FinallyEnd => ExecOp::FinallyEnd,
        Instruction::BindError(name) => ExecOp::BindError(intern_name(name)),
        Instruction::Throw => ExecOp::Throw,
        Instruction::Halt => ExecOp::Halt,
        Instruction::Constant(_)
        | Instruction::Load(_)
        | Instruction::Store(_)
        | Instruction::Define { .. }
        | Instruction::EnterScope
        | Instruction::ExitScope => unreachable!("handled by caller"),
    }
}

/// Verifies whether a function chunk can safely use static flat local slots
/// with 100% lexical-scoping equivalence to heap `Environment`s.
fn can_use_fast_slots(code: &[Instruction]) -> bool {
    let len = code.len();
    let mut scope_paths: Vec<Vec<u32>> = Vec::with_capacity(len + 1);
    let mut active: Vec<u32> = vec![0];
    let mut next_scope_id = 1_u32;
    let mut jumps: Vec<(usize, usize, bool)> = Vec::new();
    let mut defines_at: Vec<(usize, Vec<u32>)> = Vec::new();
    let mut try_catch_outer: HashMap<usize, Vec<u32>> = HashMap::new();

    for (ip, instruction) in code.iter().enumerate() {
        if let Some(outer_path) = try_catch_outer.get(&ip) {
            if ip == 0 || !matches!(code[ip - 1], Instruction::Jump(_)) || active != *outer_path {
                return false;
            }
            active.push(next_scope_id);
            next_scope_id += 1;
        }
        scope_paths.push(active.clone());
        match instruction {
            Instruction::MakeClosure(_)
            | Instruction::DefineClass(_)
            | Instruction::DefineProtocol(_)
            | Instruction::DeclareEnum(_)
            | Instruction::Import { .. }
            | Instruction::FinallyBegin(_)
            | Instruction::FinallyNormal
            | Instruction::FinallyEnd => return false,
            Instruction::EnterScope => {
                active.push(next_scope_id);
                next_scope_id += 1;
            }
            Instruction::ExitScope => {
                if active.len() <= 1 {
                    return false;
                }
                active.pop();
            }
            Instruction::Define { .. } | Instruction::BindError(_) => {
                defines_at.push((ip, active.clone()));
            }
            Instruction::TryBegin(target) => {
                if active.len() < 2
                    || *target <= ip
                    || *target > len
                    || try_catch_outer.contains_key(target)
                {
                    return false;
                }
                try_catch_outer.insert(*target, active[..active.len() - 1].to_vec());
            }
            Instruction::Jump(target)
            | Instruction::JumpIfFalse(target)
            | Instruction::JumpIfTrue(target)
            | Instruction::JumpIfArgPresent(target)
            | Instruction::IteratorNext(target) => {
                if *target > len {
                    return false;
                }
                jumps.push((ip, *target, false));
            }
            Instruction::LoopExit { target, .. } => {
                if *target > len {
                    return false;
                }
                jumps.push((ip, *target, true));
            }
            _ => {}
        }
    }
    scope_paths.push(active.clone());
    if active.len() != 1 {
        return false;
    }

    for (src, dst, is_loop_exit) in jumps {
        let src_path = &scope_paths[src];
        let dst_path = &scope_paths[dst];
        if is_loop_exit {
            if !src_path.starts_with(dst_path) {
                return false;
            }
        } else if src_path != dst_path {
            return false;
        }
        let lo = src.min(dst);
        let hi = src.max(dst);
        // Reject if any jump skips over or loops back past a Define/BindError at the destination scope path.
        for (def_ip, def_path) in &defines_at {
            if *def_ip >= lo && *def_ip < hi && def_path == dst_path {
                return false;
            }
        }
    }
    true
}

/// Fuses common local-slot indexing and slicing sequences into zero-clone super-ops
/// without shifting instruction offsets or invalidating any jump/handler targets.
fn fuse_fast_slot_ops(ops: &mut [ExecOp], loop_exits: &[LoopExitSpec]) {
    let len = ops.len();
    let mut is_jump_target = vec![false; len + 1];
    for op in ops.iter() {
        let target = match *op {
            ExecOp::Jump(target)
            | ExecOp::JumpIfFalse(target)
            | ExecOp::JumpIfTrue(target)
            | ExecOp::JumpIfArgPresent(target)
            | ExecOp::IteratorNext(target)
            | ExecOp::TryBegin(target)
            | ExecOp::FinallyBegin(target) => Some(target as usize),
            ExecOp::LoopExit(idx) => loop_exits.get(idx as usize).map(|spec| spec.target),
            _ => None,
        };
        if let Some(target) = target
            && target <= len
        {
            is_jump_target[target] = true;
        }
    }

    let mut ip = 0;
    while ip < len {
        if ip + 3 < len
            && !is_jump_target[ip + 1]
            && !is_jump_target[ip + 2]
            && !is_jump_target[ip + 3]
            && let (
                ExecOp::LoadLocal(obj),
                ExecOp::LoadLocal(start),
                ExecOp::LoadLocal(end),
                ExecOp::Slice,
            ) = (ops[ip], ops[ip + 1], ops[ip + 2], ops[ip + 3])
        {
            ops[ip] = ExecOp::SliceLocal { obj, start, end };
            ip += 4;
            continue;
        }
        if ip + 2 < len
            && !is_jump_target[ip + 1]
            && !is_jump_target[ip + 2]
            && let (ExecOp::LoadLocal(obj), second, ExecOp::Index) =
                (ops[ip], ops[ip + 1], ops[ip + 2])
        {
            match second {
                ExecOp::LoadLocal(idx) => {
                    ops[ip] = ExecOp::IndexLocalLocal { obj, idx };
                    ip += 3;
                    continue;
                }
                ExecOp::Constant(constant) => {
                    ops[ip] = ExecOp::IndexLocalConst { obj, constant };
                    ip += 3;
                    continue;
                }
                _ => {}
            }
        }
        ip += 1;
    }
}

/// Identifies balanced `EnterScope`..`ExitScope` pairs in environment-mode chunks
/// that define no variables, capture no closures, install no try handlers, and are
/// not crossed by jumps, so they can be lowered to `ExecOp::Nop` (preserving step counts).
fn find_empty_scope_pairs(code: &[Instruction]) -> Vec<bool> {
    let len = code.len();
    if code.iter().any(|op| {
        matches!(
            op,
            Instruction::LoopExit { .. } | Instruction::FinallyBegin(_)
        )
    }) {
        return vec![false; len];
    }
    let mut nop = vec![false; len];
    let mut stack: Vec<(usize, bool)> = Vec::new();
    let mut pairs: Vec<(usize, usize, bool)> = Vec::new();
    let mut scope_depth = Vec::with_capacity(len + 1);
    let mut depth = 0_usize;

    for (ip, instruction) in code.iter().enumerate() {
        scope_depth.push(depth);
        match instruction {
            Instruction::EnterScope => {
                stack.push((ip, false));
                depth += 1;
            }
            Instruction::ExitScope => {
                let Some((enter_ip, dirty)) = stack.pop() else {
                    return vec![false; len];
                };
                depth -= 1;
                pairs.push((enter_ip, ip, dirty));
            }
            Instruction::Define { .. }
            | Instruction::DefineClass(_)
            | Instruction::DefineProtocol(_)
            | Instruction::DeclareEnum(_)
            | Instruction::Import { .. }
            | Instruction::BindError(_)
            | Instruction::MakeClosure(_)
            | Instruction::TryBegin(_)
            | Instruction::TryEnd => {
                for entry in &mut stack {
                    entry.1 = true;
                }
            }
            _ => {}
        }
    }
    scope_depth.push(depth);
    if !stack.is_empty() {
        return vec![false; len];
    }

    // Ensure no jump crosses an empty scope boundary unsafely.
    let mut jumps: Vec<(usize, usize)> = Vec::new();
    for (ip, instruction) in code.iter().enumerate() {
        match instruction {
            Instruction::Jump(t)
            | Instruction::JumpIfFalse(t)
            | Instruction::JumpIfTrue(t)
            | Instruction::JumpIfArgPresent(t)
            | Instruction::IteratorNext(t)
            | Instruction::TryBegin(t) => {
                if *t > len {
                    return vec![false; len];
                }
                jumps.push((ip, *t));
            }
            _ => {}
        }
    }

    for (enter_ip, exit_ip, dirty) in pairs {
        if dirty {
            continue;
        }
        let crossed = jumps.iter().any(|&(src, dst)| {
            let src_in = src > enter_ip && src <= exit_ip;
            let dst_in = dst > enter_ip && dst <= exit_ip;
            src_in != dst_in
        });
        if !crossed {
            nop[enter_ip] = true;
            nop[exit_ip] = true;
        }
    }
    nop
}
