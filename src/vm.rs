//! 言序栈式虚拟机。
//!
//! VM 只消费字节码和原型，不调用树解释器。词法环境、闭包、对象与模块
//! 都有独立的运行时表示。

mod exec;
mod native;

use crate::ast::Visibility;
use crate::bytecode::{Chunk, FieldPrototype};
use crate::source::Span;
use crate::type_model::{ModuleId, RuntimeType, TypeId, TypeLink};
use crate::{host_events, host_handles, native_abi_v2};
use exec::{
    CompiledClassPrototype, CompiledEnumPrototype, EnvIc, ExecChunk, ExecFunction, ExecOp, FastMap,
    FastType, LoopExitSpec, NO_TYPE, PropIc, PropIcTarget,
};
pub use native::VmNative;
use native::{NativeKind, StandardNative};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering as AtomicOrdering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ENV_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_CLASS_ID: AtomicU64 = AtomicU64::new(1);

type EnvRef = Rc<RefCell<Environment>>;

#[derive(Clone)]
#[non_exhaustive]
pub enum VmValue {
    Int(i64),
    Number(f64),
    String(String),
    Bytes(Rc<Vec<u8>>),
    Bool(bool),
    Nil,
    List(Rc<RefCell<Vec<VmValue>>>),
    Tuple(Rc<Vec<VmValue>>),
    Map(Rc<RefCell<VmMap>>),
    Closure(Rc<VmClosure>),
    BoundMethod(Rc<VmClosure>, Rc<RefCell<VmInstance>>),
    BoundEnumMethod(Rc<VmClosure>, Rc<VmEnumVariant>),
    Native(Rc<VmNative>),
    Class(Rc<VmClass>),
    Instance(Rc<RefCell<VmInstance>>),
    Enum(Rc<VmEnum>),
    EnumVariantCtor(Rc<VmEnum>, usize),
    EnumVariant(Rc<VmEnumVariant>),
    Module(Rc<VmModule>),
    Protocol(Rc<VmProtocol>),
    Iterator(Rc<RefCell<VmIterator>>),
    Error(Rc<VmErrorValue>),
    Task(Rc<RefCell<VmTask>>),
    Socket(Rc<RefCell<crate::stdlib::SocketHandle>>),
    NativeModuleV2(Rc<native_abi_v2::NativeExtensionV2>),
    NativeResource(u64),
    MissingArg,
}

impl fmt::Debug for VmValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self}")
    }
}

impl PartialEq for VmValue {
    fn eq(&self, other: &Self) -> bool {
        values_equal(self, other)
    }
}

impl VmValue {
    fn truthy(&self) -> bool {
        !matches!(self, Self::Nil | Self::Bool(false) | Self::MissingArg)
    }

    pub fn type_name(&self) -> String {
        match self {
            Self::Int(_) => "整".into(),
            Self::Number(_) => "浮".into(),
            Self::String(_) => "文".into(),
            Self::Bytes(_) => "字节串".into(),
            Self::Bool(_) => "理".into(),
            Self::Nil => "空".into(),
            Self::List(_) => "列".into(),
            Self::Tuple(_) => "元".into(),
            Self::Map(_) => "典".into(),
            Self::Closure(_)
            | Self::BoundMethod(_, _)
            | Self::BoundEnumMethod(_, _)
            | Self::EnumVariantCtor(_, _)
            | Self::Native(_) => "法".into(),
            Self::Class(_) => "类".into(),
            Self::Instance(instance) => instance.borrow().class.type_id.name.clone(),
            Self::Enum(_) => "枚".into(),
            Self::EnumVariant(variant) => variant.enum_def.type_id.name.clone(),
            Self::Module(_) => "模块".into(),
            Self::Protocol(_) => "协".into(),
            Self::Iterator(_) => "遍器".into(),
            Self::Error(_) => "误".into(),
            Self::Task(_) => "任务".into(),
            Self::Socket(_) => "套接字".into(),
            Self::NativeModuleV2(_) => "原生模块".into(),
            Self::NativeResource(_) => "原生资源".into(),
            Self::MissingArg => "<缺失参数>".into(),
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }
}

impl fmt::Display for VmValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut active = Vec::new();
        self.fmt_with_visited(formatter, &mut active)
    }
}

impl VmValue {
    fn fmt_with_visited(
        &self,
        formatter: &mut fmt::Formatter<'_>,
        active: &mut Vec<usize>,
    ) -> fmt::Result {
        match self {
            Self::Int(number) => write!(formatter, "{number}"),
            Self::Number(number) if number.fract() == 0.0 => write!(formatter, "{number:.0}"),
            Self::Number(number) => write!(formatter, "{number}"),
            Self::String(text) => write!(formatter, "{text}"),
            Self::Bytes(bytes) => write!(formatter, "<字节串 {} 字节>", bytes.len()),
            Self::Bool(true) => formatter.write_str("真"),
            Self::Bool(false) => formatter.write_str("假"),
            Self::Nil => formatter.write_str("空"),
            Self::List(items) => {
                let ptr = Rc::as_ptr(items) as usize;
                if active.contains(&ptr) {
                    return formatter.write_str("【<循环引用>】");
                }
                active.push(ptr);
                let result = render_items(formatter, &items.borrow(), '【', '】', active);
                active.pop();
                result
            }
            Self::Tuple(items) => render_items(formatter, items, '（', '）', active),
            Self::Map(map) => {
                let ptr = Rc::as_ptr(map) as usize;
                if active.contains(&ptr) {
                    return formatter.write_str("{<循环引用>}");
                }
                active.push(ptr);
                let result = (|| {
                    formatter.write_str("{")?;
                    let borrow = map.borrow();
                    for (index, (key, value)) in borrow.entries.iter().enumerate() {
                        if index > 0 {
                            formatter.write_str("，")?;
                        }
                        key.fmt_with_visited(formatter, active)?;
                        formatter.write_str("：")?;
                        value.fmt_with_visited(formatter, active)?;
                    }
                    formatter.write_str("}")
                })();
                active.pop();
                result
            }
            Self::Closure(function) => write!(formatter, "<法 {}>", function.function.name),
            Self::BoundMethod(function, _) | Self::BoundEnumMethod(function, _) => {
                write!(formatter, "<法 {}>", function.function.name)
            }
            Self::Native(function) => write!(formatter, "<天授之法 {}>", function.name),
            Self::Class(class) => write!(formatter, "<类 {}>", class.type_id.name),
            Self::Instance(instance) => {
                write!(
                    formatter,
                    "<{}之实例>",
                    instance.borrow().class.type_id.name
                )
            }
            Self::Enum(enum_def) => write!(formatter, "<枚 {}>", enum_def.type_id.name),
            Self::EnumVariantCtor(enum_def, idx) => {
                let vname = enum_def.variants.get(*idx).map_or("?", |v| v.name.as_str());
                write!(formatter, "<枚构 {}.{}>", enum_def.type_id.name, vname)
            }
            Self::EnumVariant(variant) => {
                let vname = variant
                    .enum_def
                    .variants
                    .get(variant.variant_index)
                    .map_or("?", |v| v.name.as_str());
                write!(formatter, "{}.{}", variant.enum_def.type_id.name, vname)?;
                if !variant.fields.is_empty() {
                    let ptr = Rc::as_ptr(variant) as usize;
                    if active.contains(&ptr) {
                        return formatter.write_str("（<循环引用>）");
                    }
                    active.push(ptr);
                    let result = render_items(formatter, &variant.fields, '（', '）', active);
                    active.pop();
                    return result;
                }
                Ok(())
            }
            Self::Module(module) => write!(formatter, "<模块 {}>", module.name),
            Self::Protocol(protocol) => write!(formatter, "<协 {}>", protocol.type_id.name),
            Self::Iterator(_) => formatter.write_str("<遍器>"),
            Self::Error(error) => write!(formatter, "<误 {}>", error.message),
            Self::Task(task) => write!(formatter, "<任务 {}>", task.borrow().status()),
            Self::Socket(socket) => {
                write!(formatter, "<套接字 {}>", socket.borrow().kind_name())
            }
            Self::NativeModuleV2(module) => write!(formatter, "<原生模块 {}>", module.name()),
            Self::NativeResource(handle) => write!(formatter, "<原生资源 {handle}>"),
            Self::MissingArg => formatter.write_str("<缺失参数>"),
        }
    }
}

#[cfg(feature = "full-toolchain")]
#[cold]
fn vm_debug_value(value: &VmValue) -> String {
    match value {
        VmValue::List(items) => format!("<列，{} 项>", items.borrow().len()),
        VmValue::Tuple(items) => format!("<元，{} 项>", items.len()),
        VmValue::Map(map) => format!("<典，{} 项>", map.borrow().entries.len()),
        VmValue::Iterator(_) => "<遍器>".into(),
        VmValue::Class(class) => format!("<类 {}>", class.type_id),
        VmValue::Protocol(protocol) => format!("<协 {}>", protocol.type_id),
        VmValue::Enum(enum_def) => format!("<枚 {}>", enum_def.type_id),
        VmValue::Instance(instance) => format!("<{}之实例>", instance.borrow().class.type_id),
        VmValue::Module(module) => format!("<模块 {}>", module.module_id),
        value => value.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmError {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub frames: Vec<String>,
}

impl fmt::Display for VmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}",
            self.span
                .render("VM 运行有误", &format!("[{}] {}", self.code, self.message))
        )?;
        for frame in &self.frames {
            write!(formatter, "\n  经 {frame}")?;
        }
        Ok(())
    }
}

impl std::error::Error for VmError {}

impl VmError {
    pub fn process_exit_code(&self) -> Option<i32> {
        if self.code == "PROCESS_EXIT" {
            self.message.trim().parse::<i32>().ok()
        } else {
            None
        }
    }

    fn category(&self) -> &'static str {
        if self.code.starts_with("NET_") {
            "网络"
        } else if self.code.starts_with("SOCKET_") {
            "套接字"
        } else if self.code.starts_with("BYTES_") {
            "字节"
        } else {
            "运行"
        }
    }
}

#[derive(Clone)]
struct Binding {
    value: VmValue,
    mutable: bool,
    fast_type: Option<FastType>,
    type_environment: Option<Weak<RefCell<Environment>>>,
}

struct Environment {
    id: u64,
    version: u64,
    values: FastMap<String, usize>,
    slots: Vec<Binding>,
    parent: Option<EnvRef>,
}

impl Default for Environment {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Environment {
    fn new(parent: Option<EnvRef>) -> Self {
        Self {
            id: NEXT_ENV_ID.fetch_add(1, AtomicOrdering::Relaxed),
            version: 1,
            values: FastMap::default(),
            slots: Vec::new(),
            parent,
        }
    }

    #[inline]
    fn insert(&mut self, name: String, binding: Binding) {
        if let Some(&slot_idx) = self.values.get(&name) {
            self.slots[slot_idx] = binding;
        } else {
            let slot_idx = self.slots.len();
            self.slots.push(binding);
            self.values.insert(name, slot_idx);
        }
        self.version = self.version.wrapping_add(1);
    }

    #[inline]
    fn get_local_value(&self, name: &str) -> Option<VmValue> {
        self.values
            .get(name)
            .map(|&idx| self.slots[idx].value.clone())
    }

    fn get(&self, name: &str) -> Option<VmValue> {
        self.get_local_value(name)
            .or_else(|| self.parent.as_ref()?.borrow().get(name))
    }

    fn clear(&mut self) {
        self.values.clear();
        self.slots.clear();
        self.parent = None;
        self.version = self.version.wrapping_add(1);
    }
}

pub struct VmClosure {
    function: Rc<ExecFunction>,
    closure: EnvRef,
    directory: Rc<PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum MapKey {
    Int(i64),
    Number(u64),
    String(String),
    Bool(bool),
    Nil,
    EnumVariant {
        type_id: TypeId,
        variant_index: usize,
        fields: Vec<MapKey>,
    },
}

impl MapKey {
    #[inline]
    fn from_value(value: &VmValue) -> Option<Self> {
        match value {
            VmValue::Int(number) => Some(Self::Int(*number)),
            VmValue::Number(number) => {
                if number.is_nan() {
                    None
                } else if number.is_finite()
                    && number.fract() == 0.0
                    && *number >= i64::MIN as f64
                    && *number < 9_223_372_036_854_775_808.0
                {
                    Some(Self::Int(*number as i64))
                } else {
                    let canonical = if *number == 0.0 { 0.0_f64 } else { *number };
                    Some(Self::Number(canonical.to_bits()))
                }
            }
            VmValue::String(text) => Some(Self::String(text.clone())),
            VmValue::Bool(flag) => Some(Self::Bool(*flag)),
            VmValue::Nil => Some(Self::Nil),
            VmValue::EnumVariant(variant) => {
                let mut fields = Vec::with_capacity(variant.fields.len());
                for field in &variant.fields {
                    fields.push(Self::from_value(field)?);
                }
                Some(Self::EnumVariant {
                    type_id: variant.enum_def.type_id.clone(),
                    variant_index: variant.variant_index,
                    fields,
                })
            }
            _ => None,
        }
    }
}

pub struct VmMap {
    entries: Vec<(VmValue, VmValue)>,
    index: Option<FastMap<MapKey, usize>>,
}

impl VmMap {
    const HASH_THRESHOLD: usize = 16;

    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: None,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.index = None;
    }

    fn from_entries(entries: Vec<(VmValue, VmValue)>) -> Self {
        let mut map = Self {
            entries,
            index: None,
        };
        if map.entries.len() >= Self::HASH_THRESHOLD {
            map.rebuild_index();
        }
        map
    }

    fn rebuild_index(&mut self) {
        let mut index = FastMap::with_capacity_and_hasher(self.entries.len(), Default::default());
        for (slot, (key, _)) in self.entries.iter().enumerate() {
            if let Some(map_key) = MapKey::from_value(key) {
                index.insert(map_key, slot);
            }
        }
        self.index = Some(index);
    }

    #[inline]
    fn get(&self, key: &VmValue) -> Option<&VmValue> {
        if let Some(index) = &self.index
            && let Some(map_key) = MapKey::from_value(key)
        {
            return index.get(&map_key).map(|&slot| &self.entries[slot].1);
        }
        self.entries
            .iter()
            .find(|(existing, _)| values_equal(existing, key))
            .map(|(_, value)| value)
    }

    #[inline]
    fn contains_key(&self, key: &VmValue) -> bool {
        self.get(key).is_some()
    }

    fn insert_checked(&mut self, key: VmValue, value: VmValue) {
        if let Some(index) = &mut self.index {
            if let Some(map_key) = MapKey::from_value(&key) {
                if let Some(&slot) = index.get(&map_key) {
                    self.entries[slot].1 = value;
                } else {
                    let slot = self.entries.len();
                    self.entries.push((key, value));
                    index.insert(map_key, slot);
                }
                return;
            }
            if let Some((_, old_value)) = self
                .entries
                .iter_mut()
                .find(|(old_key, _)| values_equal(old_key, &key))
            {
                *old_value = value;
            } else {
                self.entries.push((key, value));
            }
            return;
        }
        if let Some((_, old_value)) = self
            .entries
            .iter_mut()
            .find(|(old_key, _)| values_equal(old_key, &key))
        {
            *old_value = value;
        } else {
            self.entries.push((key, value));
            if self.entries.len() >= Self::HASH_THRESHOLD {
                self.rebuild_index();
            }
        }
    }
}

struct RuntimeField {
    prototype: FieldPrototype,
    fast_type: FastType,
    owner: TypeId,
    type_environment: EnvRef,
}

#[derive(Clone)]
struct InstanceFieldMeta {
    visibility: Visibility,
    owner: TypeId,
    readonly: bool,
    fast_type: FastType,
    initial: Option<VmValue>,
    type_environment: EnvRef,
}

struct RuntimeMethod {
    closure: Rc<VmClosure>,
    owner: TypeId,
}

pub struct VmClass {
    id: u64,
    type_id: TypeId,
    superclass: Option<Rc<VmClass>>,
    protocols: HashSet<TypeId>,
    fields: FastMap<String, RuntimeField>,
    methods: FastMap<String, RuntimeMethod>,
    static_values: RefCell<FastMap<String, VmValue>>,
    has_instance_fields_cached: bool,
    instance_field_slots: FastMap<String, usize>,
    instance_field_metas: Vec<InstanceFieldMeta>,
}

impl VmClass {
    fn field(&self, name: &str) -> Option<&RuntimeField> {
        self.fields
            .get(name)
            .or_else(|| self.superclass.as_ref()?.field(name))
    }

    fn method(&self, name: &str) -> Option<&RuntimeMethod> {
        self.methods
            .get(name)
            .or_else(|| self.superclass.as_ref()?.method(name))
    }

    #[inline]
    fn has_instance_fields(&self) -> bool {
        self.has_instance_fields_cached
    }

    fn initial_field_slots(&self) -> Vec<Option<VmValue>> {
        self.instance_field_metas
            .iter()
            .map(|meta| meta.initial.as_ref().map(deep_clone))
            .collect()
    }

    fn static_storage(&self, name: &str) -> Option<&RefCell<FastMap<String, VmValue>>> {
        if self
            .fields
            .get(name)
            .is_some_and(|field| field.prototype.is_static)
        {
            Some(&self.static_values)
        } else {
            self.superclass.as_ref()?.static_storage(name)
        }
    }

    fn is_a(&self, type_id: &TypeId) -> bool {
        &self.type_id == type_id
            || self.protocols.contains(type_id)
            || self
                .superclass
                .as_ref()
                .is_some_and(|class| class.is_a(type_id))
    }

    fn superclass_of(&self, owner: &TypeId) -> Option<Rc<VmClass>> {
        if &self.type_id == owner {
            self.superclass.clone()
        } else {
            self.superclass
                .as_ref()
                .and_then(|class| class.superclass_of(owner))
        }
    }
}

pub struct VmInstance {
    class: Rc<VmClass>,
    field_slots: Vec<Option<VmValue>>,
    extra_fields: FastMap<String, VmValue>,
}

pub struct VmProtocol {
    type_id: TypeId,
}

pub struct VmEnumVariantDef {
    name: String,
    #[allow(dead_code)]
    field_names: Vec<Option<String>>,
    field_types: Vec<FastType>,
}

pub struct VmEnum {
    type_id: TypeId,
    variants: Vec<VmEnumVariantDef>,
    variant_indices: FastMap<String, usize>,
    methods: FastMap<String, RuntimeMethod>,
    type_environment: EnvRef,
}

pub struct VmEnumVariant {
    enum_def: Rc<VmEnum>,
    variant_index: usize,
    fields: Vec<VmValue>,
}

pub struct VmModule {
    name: String,
    module_id: ModuleId,
    environment: EnvRef,
    exports: HashSet<String>,
}

pub struct VmErrorValue {
    code: &'static str,
    category: String,
    message: String,
    frames: Vec<String>,
    span: Span,
}

pub enum VmIterator {
    Values {
        values: Vec<VmValue>,
        index: usize,
    },
    Range {
        current: f64,
        end: f64,
        step: f64,
    },
    IntRange {
        current: i64,
        end: i64,
        step: i64,
        exhausted: bool,
    },
    Object(Rc<RefCell<VmInstance>>),
    Mapped {
        source: Rc<RefCell<VmIterator>>,
        mapper: VmValue,
    },
    Filtered {
        source: Rc<RefCell<VmIterator>>,
        predicate: VmValue,
    },
}

pub struct VmTask {
    state: VmTaskState,
}

enum VmTaskState {
    Pending {
        closure: Rc<VmClosure>,
        receiver: Option<VmValue>,
        arguments: Vec<VmValue>,
        directory: Rc<PathBuf>,
    },
    Running,
    Completed(VmValue),
    Failed(VmError),
    Cancelled,
}

impl VmTask {
    fn status(&self) -> &'static str {
        match self.state {
            VmTaskState::Pending { .. } => "待行",
            VmTaskState::Running => "运行",
            VmTaskState::Completed(_) => "完成",
            VmTaskState::Failed(_) => "失败",
            VmTaskState::Cancelled => "取消",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcStats {
    pub allocated_environments: usize,
    pub collected_environments: usize,
    pub live_environments: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub property_hits: usize,
    pub property_misses: usize,
    pub module_hits: usize,
    pub module_misses: usize,
}

struct CallFrame {
    exec_chunk: Rc<ExecChunk>,
    ip: usize,
    stack_base: usize,
    local_base: usize,
    handler_base: usize,
    finally_base: usize,
    env_depth: usize,
    current_env: EnvRef,
    last: VmValue,
    pending_error: Option<VmValue>,
    name: Rc<str>,
    span: Span,
    call_span: Option<Span>,
    directory: Rc<PathBuf>,
    owner_class: Option<TypeId>,
    return_type: Option<FastType>,
    return_subject: Option<Rc<str>>,
    return_env: Option<EnvRef>,
    charged_call_depth: bool,
    initializer_instance: Option<Rc<RefCell<VmInstance>>>,
    #[cfg(feature = "full-toolchain")]
    debug_param_slots: u16,
    #[cfg(feature = "full-toolchain")]
    debug_last_step: Option<(usize, usize)>,
}

struct Handler {
    target: usize,
    stack_len: usize,
    environment: EnvRef,
    env_depth: usize,
    finally_len: usize,
    is_finally: bool,
}

enum FinallyCompletion {
    Normal,
    Throw(VmError),
    Return(VmValue),
    LoopExit(LoopExitSpec),
}

struct CachedChunk {
    length: u64,
    modified: Option<SystemTime>,
    exec_chunk: Rc<ExecChunk>,
}

struct VmHostShared {
    event_loop: host_events::BoundedHostEventLoop,
    callback_validity: host_handles::CallbackValidity,
    owner: AtomicPtr<VmHostState>,
    owner_thread: std::thread::ThreadId,
    permissions: std::sync::RwLock<crate::permissions::PermissionSet>,
}

struct VmHostState {
    shared: Box<VmHostShared>,
    host: native_abi_v2::YanxuNativeHostV2,
    callbacks: RefCell<host_handles::CallbackRegistry<VmValue>>,
    resources: RefCell<host_handles::ResourceRegistry>,
    vm: Cell<*mut Vm>,
    pumping: Cell<bool>,
    active_extension: RefCell<Option<String>>,
    current_directory: RefCell<PathBuf>,
    last_pump_error: RefCell<Option<VmError>>,
}

impl VmHostState {
    fn new(permissions: crate::permissions::PermissionSet) -> Box<Self> {
        let callbacks = host_handles::CallbackRegistry::new();
        let callback_validity = callbacks.validity();
        let event_loop = host_events::BoundedHostEventLoop::default();
        let event_loop_id = event_loop.id();
        let shared = Box::new(VmHostShared {
            event_loop,
            callback_validity,
            owner: AtomicPtr::new(std::ptr::null_mut()),
            owner_thread: std::thread::current().id(),
            permissions: std::sync::RwLock::new(permissions),
        });
        let mut state = Box::new(Self {
            shared,
            host: native_abi_v2::YanxuNativeHostV2 {
                abi_version: native_abi_v2::NATIVE_ABI_VERSION_V2,
                struct_size: std::mem::size_of::<native_abi_v2::YanxuNativeHostV2>(),
                context: std::ptr::null_mut(),
                callback_retain: Some(native_host_callback_retain),
                callback_release: Some(native_host_callback_release),
                callback_post: Some(native_host_callback_post),
                wake: Some(native_host_wake),
                pump: Some(native_host_pump),
                has_permission: Some(native_host_has_permission),
                resource_get: Some(native_host_resource_get),
                event_loop_id,
                owner_thread_token: event_loop_id,
            },
            callbacks: RefCell::new(callbacks),
            resources: RefCell::new(host_handles::ResourceRegistry::new(event_loop_id)),
            vm: Cell::new(std::ptr::null_mut()),
            pumping: Cell::new(false),
            active_extension: RefCell::new(None),
            current_directory: RefCell::new(
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            ),
            last_pump_error: RefCell::new(None),
        });
        let state_pointer = (&mut *state) as *mut VmHostState;
        state
            .shared
            .owner
            .store(state_pointer, AtomicOrdering::Release);
        state.host.context = (&*state.shared as *const VmHostShared).cast_mut().cast();
        state
    }

    fn set_permissions(&self, permissions: crate::permissions::PermissionSet) {
        *self
            .shared
            .permissions
            .write()
            .expect("native host permissions poisoned") = permissions;
    }
}

impl Drop for VmHostState {
    fn drop(&mut self) {
        self.vm.set(std::ptr::null_mut());
        self.shared
            .owner
            .store(std::ptr::null_mut(), AtomicOrdering::Release);
        let _ = self.callbacks.get_mut().close();
        let _ = self.resources.get_mut().close_all();
        host_events::HostEventLoop::quit(&self.shared.event_loop);
    }
}

static NATIVE_HOST_ERROR_CODE: &[u8] = b"GUI_HOST_ERROR";
static NATIVE_HOST_ERROR_MESSAGE: &[u8] = b"host callback operation failed";

fn write_native_host_error(error: *mut native_abi_v2::YanxuNativeErrorV2) {
    if let Some(error) = unsafe { error.as_mut() } {
        *error = native_abi_v2::YanxuNativeErrorV2 {
            code: NATIVE_HOST_ERROR_CODE.as_ptr(),
            code_length: NATIVE_HOST_ERROR_CODE.len(),
            message: NATIVE_HOST_ERROR_MESSAGE.as_ptr(),
            message_length: NATIVE_HOST_ERROR_MESSAGE.len(),
        };
    }
}

unsafe fn native_host_shared<'a>(context: *mut std::ffi::c_void) -> Option<&'a VmHostShared> {
    unsafe { context.cast::<VmHostShared>().as_ref() }
}

unsafe fn native_host_state<'a>(context: *mut std::ffi::c_void) -> Option<&'a VmHostState> {
    let shared = unsafe { native_host_shared(context) }?;
    if std::thread::current().id() != shared.owner_thread {
        return None;
    }
    let state = shared.owner.load(AtomicOrdering::Acquire);
    unsafe { state.as_ref() }
}

unsafe extern "C" fn native_host_callback_retain(
    context: *mut std::ffi::c_void,
    callback: u64,
) -> i32 {
    let Some(state) = (unsafe { native_host_state(context) }) else {
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    match state.callbacks.borrow_mut().retain(callback) {
        Ok(()) => native_abi_v2::NATIVE_V2_OK,
        Err(_) => native_abi_v2::NATIVE_V2_ERROR,
    }
}

unsafe extern "C" fn native_host_callback_release(
    context: *mut std::ffi::c_void,
    callback: u64,
) -> i32 {
    let Some(state) = (unsafe { native_host_state(context) }) else {
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    match state.callbacks.borrow_mut().release(callback) {
        Ok(()) => native_abi_v2::NATIVE_V2_OK,
        Err(_) => native_abi_v2::NATIVE_V2_ERROR,
    }
}

unsafe extern "C" fn native_host_callback_post(
    context: *mut std::ffi::c_void,
    callback: u64,
    arguments: *const native_abi_v2::YanxuValueV2,
    argument_count: usize,
    error: *mut native_abi_v2::YanxuNativeErrorV2,
) -> i32 {
    let Some(shared) = (unsafe { native_host_shared(context) }) else {
        write_native_host_error(error);
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    if !shared.callback_validity.is_live(callback) {
        write_native_host_error(error);
        return native_abi_v2::NATIVE_V2_ERROR;
    }
    let arguments = match unsafe { native_abi_v2::copy_posted_arguments(arguments, argument_count) }
    {
        Ok(arguments) => arguments,
        Err(_) => {
            write_native_host_error(error);
            return native_abi_v2::NATIVE_V2_ERROR;
        }
    };
    match shared
        .callback_validity
        .post(&shared.event_loop, callback, arguments)
    {
        Ok(()) => native_abi_v2::NATIVE_V2_OK,
        Err(_) => {
            write_native_host_error(error);
            native_abi_v2::NATIVE_V2_ERROR
        }
    }
}

unsafe extern "C" fn native_host_wake(context: *mut std::ffi::c_void) {
    if let Some(shared) = unsafe { native_host_shared(context) } {
        host_events::HostEventLoop::wake(&shared.event_loop);
    }
}

unsafe extern "C" fn native_host_pump(
    context: *mut std::ffi::c_void,
    maximum_events: usize,
    error: *mut native_abi_v2::YanxuNativeErrorV2,
) -> i32 {
    let Some(state) = (unsafe { native_host_state(context) }) else {
        write_native_host_error(error);
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    // Native callbacks may synchronously request another pump while the owner
    // thread is already draining the queue. The request is already covered by
    // the outer pump, so treat a nested request as a successful no-op.
    if state.pumping.get() {
        return native_abi_v2::NATIVE_V2_OK;
    }
    state.pumping.set(true);
    let vm = state.vm.get();
    if vm.is_null() {
        state.pumping.set(false);
        write_native_host_error(error);
        return native_abi_v2::NATIVE_V2_ERROR;
    }
    let maximum_events = maximum_events.clamp(1, host_events::DEFAULT_HOST_EVENT_CAPACITY);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `vm` is installed only for the duration of an owner-thread native call.
        unsafe { (&mut *vm).pump_host_events(maximum_events) }
    }));
    state.pumping.set(false);
    match result {
        Ok(Ok(_)) => native_abi_v2::NATIVE_V2_OK,
        Ok(Err(runtime_error)) => {
            *state.last_pump_error.borrow_mut() = Some(runtime_error);
            write_native_host_error(error);
            native_abi_v2::NATIVE_V2_ERROR
        }
        Err(_) => {
            *state.last_pump_error.borrow_mut() = Some(VmError {
                code: "NATIVE_PANIC",
                message: "宿主事件泵 panic 已在 FFI 边界隔离".into(),
                span: Span::synthetic(),
                frames: Vec::new(),
            });
            write_native_host_error(error);
            native_abi_v2::NATIVE_V2_ERROR
        }
    }
}

unsafe extern "C" fn native_host_has_permission(
    context: *mut std::ffi::c_void,
    capability: *const u8,
    capability_length: usize,
) -> i32 {
    let Some(shared) = (unsafe { native_host_shared(context) }) else {
        return 0;
    };
    if capability.is_null() || capability_length == 0 || capability_length > 1_024 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(capability, capability_length) };
    let Ok(capability) = std::str::from_utf8(bytes) else {
        return 0;
    };
    let permissions = shared
        .permissions
        .read()
        .expect("native host permissions poisoned");
    let granted = match capability {
        "图形界面" | "gui" => permissions.graphical_interface_allowed(),
        "剪贴板" | "clipboard" => permissions.clipboard_allowed(),
        "文件对话框" | "file_dialog" => permissions.file_dialog_allowed(),
        "系统通知" | "system_notifications" => permissions.system_notifications_allowed(),
        "托盘" | "tray" => permissions.tray_allowed(),
        "打开外部地址" | "open_external_url" => permissions.open_external_url_allowed(),
        "全局快捷键" | "global_shortcuts" => permissions.global_shortcuts_allowed(),
        "原生扩展" | "native_extensions" => permissions.native_extensions_allowed(),
        _ => false,
    };
    i32::from(granted)
}

unsafe extern "C" fn native_host_resource_get(
    context: *mut std::ffi::c_void,
    resource: u64,
    raw_resource: *mut *mut std::ffi::c_void,
) -> i32 {
    let Some(state) = (unsafe { native_host_state(context) }) else {
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    let Some(raw_resource) = (unsafe { raw_resource.as_mut() }) else {
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    let Some(extension) = state.active_extension.borrow().clone() else {
        return native_abi_v2::NATIVE_V2_ERROR;
    };
    match state.resources.borrow().raw_pointer(resource, &extension) {
        Ok(pointer) => {
            *raw_resource = pointer;
            native_abi_v2::NATIVE_V2_OK
        }
        Err(_) => native_abi_v2::NATIVE_V2_ERROR,
    }
}

pub struct Vm {
    stack: Vec<VmValue>,
    locals: Vec<VmValue>,
    handlers: Vec<Handler>,
    finally_completions: Vec<FinallyCompletion>,
    globals: EnvRef,
    output: Vec<String>,
    echo: bool,
    frames: Vec<CallFrame>,
    heap_environments: Vec<Weak<RefCell<Environment>>>,
    heap_lists: Vec<Weak<RefCell<Vec<VmValue>>>>,
    heap_maps: Vec<Weak<RefCell<VmMap>>>,
    heap_instances: Vec<Weak<RefCell<VmInstance>>>,
    heap_classes: Vec<Weak<VmClass>>,
    heap_tasks: Vec<Weak<RefCell<VmTask>>>,
    heap_iterators: Vec<Weak<RefCell<VmIterator>>>,
    gc_allocations_since_sweep: usize,
    gc_threshold: usize,
    gc_stats: GcStats,
    property_cache: HashSet<(u64, String, bool)>,
    cache_stats: CacheStats,
    module_cache: HashMap<PathBuf, Rc<VmModule>>,
    bytecode_cache: HashMap<PathBuf, CachedChunk>,
    loading_modules: Vec<PathBuf>,
    application_modules: HashMap<String, Rc<crate::application::ApplicationModule>>,
    application_module_cache: HashMap<String, Rc<VmModule>>,
    loading_application_modules: Vec<String>,
    application_resources: Option<Rc<std::collections::BTreeMap<String, Vec<u8>>>>,
    application_native_modules:
        Option<Rc<std::collections::BTreeMap<String, crate::application::DecodedNativeModule>>>,
    package_root: Option<PathBuf>,
    package_module_roots: crate::package::TrustedPackageRoots,
    opened_module_roots_only: bool,
    permissions: crate::permissions::PermissionSet,
    socket_quota: crate::stdlib::SocketQuota,
    arguments: Vec<String>,
    resources: crate::budget::ResourceMeter,
    native_extensions_v2: HashMap<String, Rc<native_abi_v2::NativeExtensionV2>>,
    host_state: Box<VmHostState>,
    #[cfg(feature = "full-toolchain")]
    debug_hook: Option<Box<dyn crate::debugger::DebugHook>>,
    #[cfg(feature = "full-toolchain")]
    vm_debug_hook: Option<Box<dyn VmDebugHook>>,
    output_hook: Option<OutputHook>,
    #[cfg(feature = "full-toolchain")]
    debug_defined_locals: HashSet<(usize, u16)>,
    utf8_slot_cache: Vec<Utf8SlotEntry>,
    source_module_loader: Option<SourceModuleLoader>,
    file_streams: crate::stdlib_v15::FileStreamTable,
    in_fiber_scheduler: bool,
    fiber_yield_allowed: bool,
    pending_suspension: Option<FiberSuspension>,
    #[cfg(not(target_family = "wasm"))]
    fiber_wake: Option<std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>>,
}

type OutputHook = Box<dyn FnMut(&str)>;

enum FiberSuspension {
    YieldOnce,
    SleepUntil {
        deadline: std::time::Instant,
    },
    #[cfg(not(target_family = "wasm"))]
    BackgroundOp {
        rx: std::sync::mpsc::Receiver<BackgroundOpResult>,
        span: Span,
    },
}

#[cfg(not(target_family = "wasm"))]
enum BackgroundOpResult {
    Process(Result<crate::stdlib::ProcessOutput, String>),
    HttpText(Result<crate::stdlib::HttpResponse, crate::stdlib::NetworkError>),
    HttpBytes(Result<crate::stdlib::HttpBytesResponse, crate::stdlib::NetworkError>),
    HttpDownload(Result<crate::stdlib::HttpDownloadResult, crate::stdlib::NetworkError>),
    TcpConnect(Result<crate::stdlib::SocketHandle, crate::stdlib::SocketError>),
}

#[cfg(feature = "full-toolchain")]
pub(crate) struct VmDebugVariable {
    pub(crate) name: String,
    pub(crate) value: VmValue,
}

#[cfg(feature = "full-toolchain")]
pub(crate) struct VmDebugFrame {
    pub(crate) id: usize,
    pub(crate) name: String,
    pub(crate) span: Span,
    pub(crate) variables: Vec<VmDebugVariable>,
}

#[cfg(feature = "full-toolchain")]
pub(crate) struct VmDebugSnapshot {
    pub(crate) span: Span,
    pub(crate) frames: Vec<VmDebugFrame>,
}

#[cfg(feature = "full-toolchain")]
pub(crate) trait VmDebugHook {
    fn before_statement(&mut self, snapshot: &VmDebugSnapshot) -> Result<(), String>;
}

type SourceModuleLoader = fn(&mut Vm, &str, &Path, &Span) -> Result<Rc<VmModule>, VmError>;

const DEFAULT_GC_THRESHOLD: usize = 4096;
const UTF8_SLOT_STRIDE: usize = 64;
const UTF8_SLOT_CACHE_CAPACITY: usize = 8;

struct Utf8SlotEntry {
    abs_slot: usize,
    ptr: usize,
    byte_len: usize,
    char_len: usize,
    checkpoints: Vec<usize>,
}

impl Utf8SlotEntry {
    fn build(abs_slot: usize, text: &str) -> Self {
        let mut checkpoints = Vec::with_capacity(text.len() / UTF8_SLOT_STRIDE + 1);
        let mut char_len = 0_usize;
        for (byte_idx, _) in text.char_indices() {
            if char_len.is_multiple_of(UTF8_SLOT_STRIDE) {
                checkpoints.push(byte_idx);
            }
            char_len += 1;
        }
        Self {
            abs_slot,
            ptr: text.as_ptr() as usize,
            byte_len: text.len(),
            char_len,
            checkpoints,
        }
    }

    fn byte_offset_for_char(&self, text: &str, index: usize) -> Option<usize> {
        if index == self.char_len {
            return Some(text.len());
        }
        if index > self.char_len {
            return None;
        }
        let base_byte = self.checkpoints[index / UTF8_SLOT_STRIDE];
        let rem = index % UTF8_SLOT_STRIDE;
        if rem == 0 {
            return Some(base_byte);
        }
        text[base_byte..]
            .char_indices()
            .nth(rem)
            .map(|(rel, _)| base_byte + rel)
    }
}

impl Vm {
    pub fn new() -> Self {
        Self::with_echo(true)
    }

    pub fn silent() -> Self {
        Self::with_echo(false)
    }

    pub fn with_permissions(permissions: crate::permissions::PermissionSet) -> Self {
        let mut vm = Self::with_echo(true);
        vm.set_permissions(permissions);
        vm
    }

    pub fn silent_with_permissions(permissions: crate::permissions::PermissionSet) -> Self {
        let mut vm = Self::with_echo(false);
        vm.set_permissions(permissions);
        vm
    }

    pub fn set_permissions(&mut self, permissions: crate::permissions::PermissionSet) {
        self.host_state.set_permissions(permissions.clone());
        self.permissions = permissions;
    }

    fn with_echo(echo: bool) -> Self {
        let globals = Rc::new(RefCell::new(Environment::default()));
        let permissions = crate::permissions::PermissionSet::unrestricted();
        let host_state = VmHostState::new(permissions.clone());
        let vm = Self {
            stack: Vec::with_capacity(64),
            locals: Vec::with_capacity(64),
            handlers: Vec::new(),
            finally_completions: Vec::new(),
            globals: globals.clone(),
            output: Vec::new(),
            echo,
            frames: Vec::with_capacity(16),
            heap_environments: vec![Rc::downgrade(&globals)],
            heap_lists: Vec::new(),
            heap_maps: Vec::new(),
            heap_instances: Vec::new(),
            heap_classes: Vec::new(),
            heap_tasks: Vec::new(),
            heap_iterators: Vec::new(),
            gc_allocations_since_sweep: 0,
            gc_threshold: DEFAULT_GC_THRESHOLD,
            gc_stats: GcStats {
                allocated_environments: 1,
                collected_environments: 0,
                live_environments: 1,
            },
            property_cache: HashSet::new(),
            cache_stats: CacheStats::default(),
            module_cache: HashMap::new(),
            bytecode_cache: HashMap::new(),
            loading_modules: Vec::new(),
            application_modules: HashMap::new(),
            application_module_cache: HashMap::new(),
            loading_application_modules: Vec::new(),
            application_resources: None,
            application_native_modules: None,
            package_root: None,
            package_module_roots: crate::package::TrustedPackageRoots::default(),
            opened_module_roots_only: false,
            permissions,
            socket_quota: crate::stdlib::SocketQuota::default(),
            arguments: Vec::new(),
            resources: crate::budget::ResourceMeter::new(crate::budget::ExecutionBudget::default()),
            native_extensions_v2: HashMap::new(),
            host_state,
            #[cfg(feature = "full-toolchain")]
            debug_hook: None,
            #[cfg(feature = "full-toolchain")]
            vm_debug_hook: None,
            output_hook: None,
            #[cfg(feature = "full-toolchain")]
            debug_defined_locals: HashSet::new(),
            utf8_slot_cache: Vec::with_capacity(UTF8_SLOT_CACHE_CAPACITY),
            source_module_loader: None,
            file_streams: crate::stdlib_v15::FileStreamTable::default(),
            in_fiber_scheduler: false,
            fiber_yield_allowed: false,
            pending_suspension: None,
            #[cfg(not(target_family = "wasm"))]
            fiber_wake: None,
        };
        for (name, arity, kind) in [
            ("时刻", 0, NativeKind::Clock),
            ("长度", 1, NativeKind::Length),
            ("类型", 1, NativeKind::Type),
            ("转整", 1, NativeKind::ToInt),
            ("转浮", 1, NativeKind::ToFloat),
            ("追加", 2, NativeKind::Append),
            ("弹出", 1, NativeKind::Pop),
            ("有键", 2, NativeKind::HasKey),
            ("插入", 3, NativeKind::Insert),
            ("删除", 2, NativeKind::Remove),
            ("键列", 1, NativeKind::Keys),
            ("值列", 1, NativeKind::Values),
            ("遍", 1, NativeKind::Iterator),
            ("续", 1, NativeKind::Next),
            ("范围", 2, NativeKind::Range),
            ("步进范围", 3, NativeKind::SteppedRange),
            ("映射", 2, NativeKind::Map),
            ("筛选", 2, NativeKind::Filter),
            ("折叠", 3, NativeKind::Fold),
            ("排序", 1, NativeKind::Sort),
            ("按排序", 2, NativeKind::SortBy),
            ("反转", 1, NativeKind::Reverse),
            ("包含", 2, NativeKind::Contains),
            ("寻找", 2, NativeKind::Find),
            ("取消", 1, NativeKind::CancelTask),
            ("任务状态", 1, NativeKind::TaskStatus),
            ("并候", 1, NativeKind::JoinTasks),
        ] {
            vm.define_native(&globals, name, arity, kind);
        }
        vm
    }

    #[cfg(feature = "full-toolchain")]
    pub fn set_debug_hook(&mut self, hook: Box<dyn crate::debugger::DebugHook>) {
        self.debug_hook = Some(hook);
        self.debug_defined_locals.clear();
    }

    #[cfg(feature = "full-toolchain")]
    pub fn clear_debug_hook(&mut self) {
        self.debug_hook = None;
        self.debug_defined_locals.clear();
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn set_vm_debug_hook(&mut self, hook: Box<dyn VmDebugHook>) {
        self.vm_debug_hook = Some(hook);
        self.debug_defined_locals.clear();
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn clear_vm_debug_hook(&mut self) {
        self.vm_debug_hook = None;
        self.debug_defined_locals.clear();
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn set_output_hook(&mut self, hook: Box<dyn FnMut(&str)>) {
        self.output_hook = Some(hook);
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn clear_output_hook(&mut self) {
        self.output_hook = None;
    }

    #[cfg(feature = "full-toolchain")]
    #[inline]
    fn has_debug_hook(&self) -> bool {
        self.debug_hook.is_some() || self.vm_debug_hook.is_some()
    }

    pub fn output(&self) -> &[String] {
        &self.output
    }

    pub fn set_budget(&mut self, budget: crate::budget::ExecutionBudget) {
        self.resources.set_budget(budget);
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn set_time_limit(&mut self, limit: std::time::Duration) {
        self.resources.set_time_limit(Some(limit));
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn set_host_resource_limits(&mut self, limits: crate::budget::HostResourceLimits) {
        self.resources.set_host_limits(limits);
    }

    pub fn set_arguments(&mut self, arguments: Vec<String>) {
        self.arguments = arguments;
    }

    pub fn budget(&self) -> crate::budget::ExecutionBudget {
        self.resources.budget()
    }

    pub fn take_output(&mut self) -> Vec<String> {
        std::mem::take(&mut self.output)
    }

    pub fn call_stack(&self) -> Vec<String> {
        self.frames
            .iter()
            .map(|frame| format!("{}（{}）", frame.name, frame.span))
            .collect()
    }

    pub fn gc_stats(&self) -> GcStats {
        self.gc_stats
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache_stats
    }

    pub fn execute(&mut self, chunk: &Chunk) -> Result<VmValue, VmError> {
        let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        self.execute_in_directory(chunk, &directory)
    }

    pub fn execute_in_directory(
        &mut self,
        chunk: &Chunk,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        self.execute_in_directory_with_optional_roots(chunk, directory, None)
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn execute_in_directory_with_opened_roots(
        &mut self,
        chunk: &Chunk,
        directory: &Path,
        opened_roots: &crate::package::TrustedPackageRoots,
    ) -> Result<VmValue, VmError> {
        self.execute_in_directory_with_optional_roots(chunk, directory, Some(opened_roots))
    }

    fn execute_in_directory_with_optional_roots(
        &mut self,
        chunk: &Chunk,
        directory: &Path,
        opened_roots: Option<&crate::package::TrustedPackageRoots>,
    ) -> Result<VmValue, VmError> {
        if chunk.format_version == crate::bytecode::BYTECODE_FORMAT_VERSION {
            crate::bytecode::validate_format(chunk)
                .map_err(|archive_error| error(&Span::synthetic(), archive_error.to_string()))?;
        }
        self.resources.reset();
        let absolute_directory = if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(directory)
        };
        let directory = if opened_roots.is_some() {
            absolute_directory
        } else {
            fs::canonicalize(&absolute_directory).unwrap_or(absolute_directory)
        };
        let package_root = if let Some(opened_roots) = opened_roots {
            opened_roots
                .matching_root(&directory)
                .map(Path::to_path_buf)
        } else {
            crate::package::discover(&directory)
                .map_err(|runtime_error| package_error(&Span::synthetic(), runtime_error))?
                .map(|manifest| {
                    fs::canonicalize(&manifest.root).map_err(|runtime_error| {
                        error(
                            &Span::synthetic(),
                            format!(
                                "不能定位包根目录“{}”：{runtime_error}",
                                manifest.root.display()
                            ),
                        )
                    })
                })
                .transpose()?
        };
        let _resolution_cache_scope = package_root
            .as_deref()
            .map(crate::package::resolution_cache_scope);
        let mut package_module_roots = opened_roots.cloned().unwrap_or_default();
        if opened_roots.is_none()
            && let Some(root) = &package_root
        {
            package_module_roots
                .insert(root)
                .map_err(|runtime_error| package_path_error(&Span::synthetic(), runtime_error))?;
        }
        let previous_package_root = std::mem::replace(&mut self.package_root, package_root);
        let previous_package_module_roots =
            std::mem::replace(&mut self.package_module_roots, package_module_roots);
        let previous_opened_module_roots_only =
            std::mem::replace(&mut self.opened_module_roots_only, opened_roots.is_some());
        let previous_source_loader = self.source_module_loader.replace(Self::load_source_module);
        let exec_chunk = ExecChunk::compile_top_level(chunk);
        let result = self.run_exec_chunk(
            exec_chunk,
            self.globals.clone(),
            Rc::from("<顶层>"),
            Span::synthetic(),
            Rc::new(directory),
            None,
        );
        self.source_module_loader = previous_source_loader;
        self.package_root = previous_package_root;
        self.package_module_roots = previous_package_module_roots;
        self.opened_module_roots_only = previous_opened_module_roots_only;
        result
    }

    pub fn execute_application(
        &mut self,
        archive: &crate::application::ApplicationArchive,
    ) -> Result<VmValue, VmError> {
        crate::application::validate_archive(archive)
            .map_err(|runtime_error| error(&Span::synthetic(), runtime_error.to_string()))?;
        let entry = archive
            .modules
            .get(&archive.entry_module)
            .ok_or_else(|| error(&Span::synthetic(), "YXB 应用缺少入口模块"))?;
        let resources = crate::application::decode_resources(archive)
            .map_err(|runtime_error| error(&Span::synthetic(), runtime_error.to_string()))?;
        let native_modules = crate::application::decode_native_modules(archive)
            .map_err(|runtime_error| error(&Span::synthetic(), runtime_error.to_string()))?;
        let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let application_permissions = archive.permissions.to_permissions(&directory);
        let effective_permissions = self.permissions.intersect(&application_permissions);
        let previous_permissions = std::mem::replace(&mut self.permissions, effective_permissions);
        self.host_state.set_permissions(self.permissions.clone());
        let previous_modules = std::mem::replace(
            &mut self.application_modules,
            archive
                .modules
                .iter()
                .map(|(id, module)| (id.clone(), Rc::new(module.clone())))
                .collect(),
        );
        let previous_cache = std::mem::take(&mut self.application_module_cache);
        let previous_loading = std::mem::take(&mut self.loading_application_modules);
        let previous_resources = self.application_resources.replace(resources);
        let previous_native_modules = self.application_native_modules.replace(native_modules);
        let previous_native_extensions = std::mem::take(&mut self.native_extensions_v2);
        self.resources.reset();
        let exec_chunk = ExecChunk::compile_top_level(&entry.chunk);
        let result = self.run_exec_chunk(
            exec_chunk,
            self.globals.clone(),
            Rc::from(format!("应用“{}”", archive.package.name)),
            Span::synthetic(),
            Rc::new(directory),
            None,
        );
        self.permissions = previous_permissions;
        self.host_state.set_permissions(self.permissions.clone());
        self.application_modules = previous_modules;
        self.application_module_cache = previous_cache;
        self.loading_application_modules = previous_loading;
        self.application_resources = previous_resources;
        self.application_native_modules = previous_native_modules;
        self.native_extensions_v2 = previous_native_extensions;
        result
    }

    fn run_exec_chunk(
        &mut self,
        exec_chunk: Rc<ExecChunk>,
        environment: EnvRef,
        name: Rc<str>,
        frame_span: Span,
        directory: Rc<PathBuf>,
        owner_class: Option<TypeId>,
    ) -> Result<VmValue, VmError> {
        if exec_chunk.format_version != crate::bytecode::BYTECODE_FORMAT_VERSION {
            return Err(error(
                &frame_span,
                format!(
                    "不支持字节码格式版本 {}，本运行时仅支持版本 {}",
                    exec_chunk.format_version,
                    crate::bytecode::BYTECODE_FORMAT_VERSION
                ),
            ));
        }
        let target_depth = self.frames.len();
        self.frames.push(CallFrame {
            exec_chunk,
            ip: 0,
            stack_base: self.stack.len(),
            local_base: self.locals.len(),
            handler_base: self.handlers.len(),
            finally_base: self.finally_completions.len(),
            env_depth: 0,
            current_env: environment,
            last: VmValue::Nil,
            pending_error: None,
            name,
            span: frame_span,
            call_span: None,
            directory,
            owner_class,
            return_type: None,
            return_subject: None,
            return_env: None,
            charged_call_depth: false,
            initializer_instance: None,
            #[cfg(feature = "full-toolchain")]
            debug_param_slots: 0,
            #[cfg(feature = "full-toolchain")]
            debug_last_step: None,
        });
        self.run_frames_until(target_depth)
    }

    fn run_frames_until(&mut self, target_depth: usize) -> Result<VmValue, VmError> {
        let mut exec = self.frames.last().expect("active frame").exec_chunk.clone();
        let mut ip = self.frames.last().expect("active frame").ip;
        let mut local_base = self.frames.last().expect("active frame").local_base;
        let mut current_env = self
            .frames
            .last()
            .expect("active frame")
            .current_env
            .clone();
        let mut last = std::mem::replace(
            &mut self.frames.last_mut().expect("active frame").last,
            VmValue::Nil,
        );
        let mut pending_error = self
            .frames
            .last_mut()
            .expect("active frame")
            .pending_error
            .take();
        let mut directory = self.frames.last().expect("active frame").directory.clone();

        loop {
            if target_depth == 0
                && !self.in_fiber_scheduler
                && self.gc_allocations_since_sweep >= self.gc_threshold
            {
                self.collect_garbage_with_active(Some((
                    &current_env,
                    &last,
                    pending_error.as_ref(),
                )));
            }
            let op = match exec.ops.get(ip) {
                Some(&op) => op,
                None => {
                    let return_value = last;
                    last = VmValue::Nil;
                    match self.finish_active_frame(
                        return_value,
                        target_depth,
                        &mut exec,
                        &mut ip,
                        &mut local_base,
                        &mut current_env,
                        &mut last,
                        &mut pending_error,
                        &mut directory,
                    ) {
                        Ok(Some(finished)) => return Ok(finished),
                        Ok(None) => continue,
                        Err(err) => {
                            if self.frames.len() == target_depth {
                                return Err(err);
                            }
                            self.handle_or_unwind(
                                err,
                                target_depth,
                                &mut exec,
                                &mut ip,
                                &mut local_base,
                                &mut current_env,
                                &mut last,
                                &mut pending_error,
                                &mut directory,
                            )?;
                            continue;
                        }
                    }
                }
            };

            let offset = ip;
            ip += 1;

            if let Err(message) = self.resources.charge_step() {
                let err = error(&exec.spans[offset], message);
                self.handle_or_unwind(
                    err,
                    target_depth,
                    &mut exec,
                    &mut ip,
                    &mut local_base,
                    &mut current_env,
                    &mut last,
                    &mut pending_error,
                    &mut directory,
                )?;
                continue;
            }

            #[cfg(feature = "full-toolchain")]
            if self.has_debug_hook()
                && !matches!(op, ExecOp::Halt | ExecOp::Nop)
                && let Err(message) = self.notify_debug_hook(&exec, offset, &current_env)
            {
                return Err(error(&exec.spans[offset], message));
            }

            let step_result: Result<(), VmError> = match op {
                ExecOp::Nop => Ok(()),
                ExecOp::Constant(index) => {
                    if let Some(val) = exec.constants.get(index as usize) {
                        self.stack.push(val.clone());
                        Ok(())
                    } else {
                        Err(error(&exec.spans[offset], "常量池下标越界"))
                    }
                }
                ExecOp::LoadLocal(slot) => {
                    let value = self.locals[local_base + usize::from(slot)].clone();
                    self.stack.push(value);
                    Ok(())
                }
                ExecOp::StoreLocal(slot) => {
                    let value = match self.stack.pop() {
                        Some(value) => value,
                        None => Err(error(&exec.spans[offset], "值栈为空"))?,
                    };
                    let meta = &exec.local_meta[usize::from(slot)];
                    if !meta.mutable {
                        Err(error(
                            &exec.spans[offset],
                            format!("“{}”乃定值，不可改写", meta.name),
                        ))
                    } else if meta.type_idx == NO_TYPE {
                        let abs_slot = local_base + usize::from(slot);
                        self.invalidate_utf8_slot(abs_slot);
                        self.locals[abs_slot] = value.clone();
                        last = value;
                        Ok(())
                    } else {
                        let expected = &exec.types[meta.type_idx as usize];
                        match expected.fast_matches(&value) {
                            Some(true) => {
                                let abs_slot = local_base + usize::from(slot);
                                self.invalidate_utf8_slot(abs_slot);
                                self.locals[abs_slot] = value.clone();
                                last = value;
                                Ok(())
                            }
                            Some(false) => Err(self.type_mismatch_error(
                                &format!("变量“{}”", meta.name),
                                expected,
                                &value,
                                &exec.spans[offset],
                            )),
                            None => self
                                .ensure_fast_type_slow(
                                    &format!("变量“{}”", meta.name),
                                    expected,
                                    &value,
                                    &current_env,
                                    &exec.spans[offset],
                                )
                                .map(|()| {
                                    let abs_slot = local_base + usize::from(slot);
                                    self.invalidate_utf8_slot(abs_slot);
                                    self.locals[abs_slot] = value.clone();
                                    last = value;
                                }),
                        }
                    }
                }
                ExecOp::DefineLocal(slot) => {
                    let value = match self.stack.pop() {
                        Some(value) => value,
                        None => Err(error(&exec.spans[offset], "值栈为空"))?,
                    };
                    let meta = &exec.local_meta[usize::from(slot)];
                    let check = if meta.type_idx == NO_TYPE {
                        Ok(())
                    } else {
                        let expected = &exec.types[meta.type_idx as usize];
                        match expected.fast_matches(&value) {
                            Some(true) => Ok(()),
                            Some(false) => Err(self.type_mismatch_error(
                                &format!("变量“{}”", meta.name),
                                expected,
                                &value,
                                &exec.spans[offset],
                            )),
                            None => self.ensure_fast_type_slow(
                                &format!("变量“{}”", meta.name),
                                expected,
                                &value,
                                &current_env,
                                &exec.spans[offset],
                            ),
                        }
                    };
                    if let Ok(()) = check {
                        let abs_slot = local_base + usize::from(slot);
                        self.invalidate_utf8_slot(abs_slot);
                        self.locals[abs_slot] = value.clone();
                        #[cfg(feature = "full-toolchain")]
                        if self.has_debug_hook() {
                            self.debug_defined_locals.insert((self.frames.len(), slot));
                        }
                        last = value;
                    }
                    check
                }
                ExecOp::LoadEnv { name, ic } => {
                    match self.load_env_ic(&exec, name, ic, &current_env, &exec.spans[offset]) {
                        Ok(value) => {
                            self.stack.push(value);
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
                ExecOp::StoreEnv { name, ic } => {
                    let value = match self.stack.pop() {
                        Some(value) => value,
                        None => Err(error(&exec.spans[offset], "值栈为空"))?,
                    };
                    match self.store_env_ic(
                        &exec,
                        name,
                        ic,
                        &current_env,
                        value.clone(),
                        &exec.spans[offset],
                    ) {
                        Ok(()) => {
                            last = value;
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
                ExecOp::DefineEnv {
                    name,
                    mutable,
                    type_idx,
                } => {
                    let value = match self.stack.pop() {
                        Some(value) => value,
                        None => Err(error(&exec.spans[offset], "值栈为空"))?,
                    };
                    let name_str = &exec.names[name as usize];
                    let fast_type = if type_idx == NO_TYPE {
                        None
                    } else {
                        let expected = &exec.types[type_idx as usize];
                        if let Err(err) = self.ensure_fast_type_for_var(
                            name_str,
                            expected,
                            &value,
                            &current_env,
                            &exec.spans[offset],
                        ) {
                            self.handle_or_unwind(
                                err,
                                target_depth,
                                &mut exec,
                                &mut ip,
                                &mut local_base,
                                &mut current_env,
                                &mut last,
                                &mut pending_error,
                                &mut directory,
                            )?;
                            continue;
                        }
                        Some(expected.clone())
                    };
                    current_env.borrow_mut().insert(
                        name_str.to_string(),
                        Binding {
                            value: value.clone(),
                            mutable,
                            fast_type,
                            type_environment: Some(Rc::downgrade(&current_env)),
                        },
                    );
                    last = value;
                    Ok(())
                }
                ExecOp::EnterScope => {
                    current_env = self.child_env(current_env);
                    self.frames.last_mut().expect("active frame").env_depth += 1;
                    Ok(())
                }
                ExecOp::ExitScope => {
                    let parent = current_env.borrow().parent.clone();
                    match parent {
                        Some(parent) => {
                            current_env = parent;
                            let active = self.frames.last_mut().expect("active frame");
                            active.env_depth = active.env_depth.saturating_sub(1);
                            Ok(())
                        }
                        None => Err(error(&exec.spans[offset], "不可退出根作用域")),
                    }
                }
                ExecOp::Pop => match self.stack.pop() {
                    Some(value) => {
                        last = value;
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Dup => match self.stack.last().cloned() {
                    Some(value) => {
                        self.stack.push(value);
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Dup2 => {
                    let len = self.stack.len();
                    if len < 2 {
                        Err(error(&exec.spans[offset], "值栈为空"))
                    } else {
                        let first = self.stack[len - 2].clone();
                        let second = self.stack[len - 1].clone();
                        self.stack.push(first);
                        self.stack.push(second);
                        Ok(())
                    }
                }
                ExecOp::Print => match self.stack.pop() {
                    Some(value) => {
                        let line = value.to_string();
                        if self.echo {
                            println!("{line}");
                        }
                        if let Some(mut hook) = self.output_hook.take() {
                            hook(&line);
                            self.output_hook = Some(hook);
                        }
                        self.output.push(line);
                        last = value;
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Negate => match self.stack.pop() {
                    Some(VmValue::Int(number)) => match number.checked_neg() {
                        Some(negated) => {
                            self.stack.push(VmValue::Int(negated));
                            Ok(())
                        }
                        None => Err(coded_error(
                            &exec.spans[offset],
                            "INT_OVERFLOW",
                            "64 位整数求负溢出",
                        )),
                    },
                    Some(VmValue::Number(number)) => {
                        self.stack.push(VmValue::Number(-number));
                        Ok(())
                    }
                    Some(value) => Err(error(
                        &exec.spans[offset],
                        format!("不可求负于{}", value.type_name()),
                    )),
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Not => match self.stack.pop() {
                    Some(value) => {
                        self.stack.push(VmValue::Bool(!value.truthy()));
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::BitNot => match self.stack.pop() {
                    Some(VmValue::Int(value)) => {
                        self.stack.push(VmValue::Int(!value));
                        Ok(())
                    }
                    Some(VmValue::Number(_)) => Err(coded_error(
                        &exec.spans[offset],
                        "BIT_ARGUMENT",
                        "按位取反须作用于整（64 位整数）",
                    )),
                    Some(value) => Err(error(
                        &exec.spans[offset],
                        format!("不可按位取反于{}", value.type_name()),
                    )),
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Add => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        match left.checked_add(right) {
                            Some(sum) => {
                                self.stack.push(VmValue::Int(sum));
                                Ok(())
                            }
                            None => Err(coded_error(
                                &exec.spans[offset],
                                "INT_OVERFLOW",
                                "64 位整数加法溢出",
                            )),
                        }
                    }
                    (Some(VmValue::Int(right)), Some(VmValue::Number(left))) => {
                        self.stack.push(VmValue::Number(left + right as f64));
                        Ok(())
                    }
                    (Some(VmValue::Number(right)), Some(VmValue::Int(left))) => {
                        self.stack.push(VmValue::Number(left as f64 + right));
                        Ok(())
                    }
                    (Some(VmValue::Number(right)), Some(VmValue::Number(left))) => {
                        self.stack.push(VmValue::Number(left + right));
                        Ok(())
                    }
                    (Some(VmValue::String(right)), Some(VmValue::String(mut left))) => {
                        left.push_str(&right);
                        self.stack.push(VmValue::String(left));
                        Ok(())
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 相加", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Subtract => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        match left.checked_sub(right) {
                            Some(diff) => {
                                self.stack.push(VmValue::Int(diff));
                                Ok(())
                            }
                            None => Err(coded_error(
                                &exec.spans[offset],
                                "INT_OVERFLOW",
                                "64 位整数减法溢出",
                            )),
                        }
                    }
                    (Some(VmValue::Int(right)), Some(VmValue::Number(left))) => {
                        self.stack.push(VmValue::Number(left - right as f64));
                        Ok(())
                    }
                    (Some(VmValue::Number(right)), Some(VmValue::Int(left))) => {
                        self.stack.push(VmValue::Number(left as f64 - right));
                        Ok(())
                    }
                    (Some(VmValue::Number(right)), Some(VmValue::Number(left))) => {
                        self.stack.push(VmValue::Number(left - right));
                        Ok(())
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 相减", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Multiply => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        match left.checked_mul(right) {
                            Some(prod) => {
                                self.stack.push(VmValue::Int(prod));
                                Ok(())
                            }
                            None => Err(coded_error(
                                &exec.spans[offset],
                                "INT_OVERFLOW",
                                "64 位整数乘法溢出",
                            )),
                        }
                    }
                    (Some(VmValue::Int(right)), Some(VmValue::Number(left))) => {
                        self.stack.push(VmValue::Number(left * right as f64));
                        Ok(())
                    }
                    (Some(VmValue::Number(right)), Some(VmValue::Int(left))) => {
                        self.stack.push(VmValue::Number(left as f64 * right));
                        Ok(())
                    }
                    (Some(VmValue::Number(right)), Some(VmValue::Number(left))) => {
                        self.stack.push(VmValue::Number(left * right));
                        Ok(())
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 相乘", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Divide => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => {
                        match (as_f64_numeric(&left), as_f64_numeric(&right)) {
                            (Some(_), Some(0.0)) => Err(error(&exec.spans[offset], "不可除以零")),
                            (Some(l), Some(r)) => {
                                self.stack.push(VmValue::Number(l / r));
                                Ok(())
                            }
                            _ => Err(error(
                                &exec.spans[offset],
                                format!("不可以{} 与 {} 相除", left.type_name(), right.type_name()),
                            )),
                        }
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::FloorDiv => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(0)), Some(VmValue::Int(_))) => {
                        Err(error(&exec.spans[offset], "不可除以零"))
                    }
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        match left.checked_div(right) {
                            Some(quot) => {
                                self.stack.push(VmValue::Int(quot));
                                Ok(())
                            }
                            None => Err(coded_error(
                                &exec.spans[offset],
                                "INT_OVERFLOW",
                                "64 位整数除法溢出",
                            )),
                        }
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 整除", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Modulo => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(0)), Some(VmValue::Int(_))) => {
                        Err(error(&exec.spans[offset], "不可对零取模"))
                    }
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        match left.checked_rem(right) {
                            Some(rem) => {
                                self.stack.push(VmValue::Int(rem));
                                Ok(())
                            }
                            None => Err(coded_error(
                                &exec.spans[offset],
                                "INT_OVERFLOW",
                                "64 位整数取模溢出",
                            )),
                        }
                    }
                    (Some(right), Some(left)) => {
                        match (as_f64_numeric(&left), as_f64_numeric(&right)) {
                            (Some(_), Some(0.0)) => Err(error(&exec.spans[offset], "不可对零取模")),
                            (Some(l), Some(r)) => {
                                let rem = l % r;
                                self.stack.push(VmValue::Number(if rem == 0.0 {
                                    0.0
                                } else {
                                    rem
                                }));
                                Ok(())
                            }
                            _ => Err(error(
                                &exec.spans[offset],
                                format!("不可以{} 与 {} 取模", left.type_name(), right.type_name()),
                            )),
                        }
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::BitAnd => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        self.stack.push(VmValue::Int(left & right));
                        Ok(())
                    }
                    (Some(right), Some(left))
                        if as_f64_numeric(&left).is_some() && as_f64_numeric(&right).is_some() =>
                    {
                        Err(coded_error(
                            &exec.spans[offset],
                            "BIT_ARGUMENT",
                            "按位与须作用于整（64 位整数）",
                        ))
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 按位与", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::BitOr => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        self.stack.push(VmValue::Int(left | right));
                        Ok(())
                    }
                    (Some(right), Some(left))
                        if as_f64_numeric(&left).is_some() && as_f64_numeric(&right).is_some() =>
                    {
                        Err(coded_error(
                            &exec.spans[offset],
                            "BIT_ARGUMENT",
                            "按位或须作用于整（64 位整数）",
                        ))
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 按位或", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::BitXor => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        self.stack.push(VmValue::Int(left ^ right));
                        Ok(())
                    }
                    (Some(right), Some(left))
                        if as_f64_numeric(&left).is_some() && as_f64_numeric(&right).is_some() =>
                    {
                        Err(coded_error(
                            &exec.spans[offset],
                            "BIT_ARGUMENT",
                            "按位异或须作用于整（64 位整数）",
                        ))
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!(
                            "不可以{} 与 {} 按位异或",
                            left.type_name(),
                            right.type_name()
                        ),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::ShiftLeft => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        i64_shift_amount(right, &exec.spans[offset])
                            .map(|shift| self.stack.push(VmValue::Int(left.wrapping_shl(shift))))
                    }
                    (Some(right), Some(left))
                        if as_f64_numeric(&left).is_some() && as_f64_numeric(&right).is_some() =>
                    {
                        Err(coded_error(
                            &exec.spans[offset],
                            "BIT_ARGUMENT",
                            "左移须作用于整（64 位整数）",
                        ))
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 左移", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::ShiftRight => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        i64_shift_amount(right, &exec.spans[offset])
                            .map(|shift| self.stack.push(VmValue::Int(left.wrapping_shr(shift))))
                    }
                    (Some(right), Some(left))
                        if as_f64_numeric(&left).is_some() && as_f64_numeric(&right).is_some() =>
                    {
                        Err(coded_error(
                            &exec.spans[offset],
                            "BIT_ARGUMENT",
                            "右移须作用于整（64 位整数）",
                        ))
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!("不可以{} 与 {} 右移", left.type_name(), right.type_name()),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::UnsignedShiftRight => match (self.stack.pop(), self.stack.pop()) {
                    (Some(VmValue::Int(right)), Some(VmValue::Int(left))) => {
                        i64_shift_amount(right, &exec.spans[offset]).map(|shift| {
                            self.stack
                                .push(VmValue::Int((left as u64).wrapping_shr(shift) as i64))
                        })
                    }
                    (Some(right), Some(left))
                        if as_f64_numeric(&left).is_some() && as_f64_numeric(&right).is_some() =>
                    {
                        Err(coded_error(
                            &exec.spans[offset],
                            "BIT_ARGUMENT",
                            "无符号右移须作用于整（64 位整数）",
                        ))
                    }
                    (Some(right), Some(left)) => Err(error(
                        &exec.spans[offset],
                        format!(
                            "不可以{} 与 {} 无符号右移",
                            left.type_name(),
                            right.type_name()
                        ),
                    )),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Equal => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => {
                        self.stack.push(VmValue::Bool(values_equal(&left, &right)));
                        Ok(())
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::NotEqual => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => {
                        self.stack.push(VmValue::Bool(!values_equal(&left, &right)));
                        Ok(())
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Greater => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => match compare_numeric(&left, &right) {
                        Some(ord) => {
                            self.stack.push(VmValue::Bool(ord == Ordering::Greater));
                            Ok(())
                        }
                        None => Err(error(
                            &exec.spans[offset],
                            format!("不可比较{} 与 {}", left.type_name(), right.type_name()),
                        )),
                    },
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::GreaterEqual => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => match compare_numeric(&left, &right) {
                        Some(ord) => {
                            self.stack.push(VmValue::Bool(matches!(
                                ord,
                                Ordering::Greater | Ordering::Equal
                            )));
                            Ok(())
                        }
                        None => Err(error(
                            &exec.spans[offset],
                            format!("不可比较{} 与 {}", left.type_name(), right.type_name()),
                        )),
                    },
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Less => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => match compare_numeric(&left, &right) {
                        Some(ord) => {
                            self.stack.push(VmValue::Bool(ord == Ordering::Less));
                            Ok(())
                        }
                        None => Err(error(
                            &exec.spans[offset],
                            format!("不可比较{} 与 {}", left.type_name(), right.type_name()),
                        )),
                    },
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::LessEqual => match (self.stack.pop(), self.stack.pop()) {
                    (Some(right), Some(left)) => match compare_numeric(&left, &right) {
                        Some(ord) => {
                            self.stack.push(VmValue::Bool(matches!(
                                ord,
                                Ordering::Less | Ordering::Equal
                            )));
                            Ok(())
                        }
                        None => Err(error(
                            &exec.spans[offset],
                            format!("不可比较{} 与 {}", left.type_name(), right.type_name()),
                        )),
                    },
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::JumpIfFalse(target) => match self.stack.last() {
                    Some(value) => {
                        if !value.truthy() {
                            ip = target as usize;
                        }
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::JumpIfTrue(target) => match self.stack.last() {
                    Some(value) => {
                        if value.truthy() {
                            ip = target as usize;
                        }
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::JumpIfArgPresent(target) => match self.stack.pop() {
                    Some(value) => {
                        if !matches!(value, VmValue::MissingArg) {
                            ip = target as usize;
                        }
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Jump(target) => {
                    ip = target as usize;
                    Ok(())
                }
                ExecOp::Call(count) => {
                    let arg_count = count as usize;
                    if self.stack.len() < arg_count + 1 {
                        Err(error(&exec.spans[offset], "值栈不足"))
                    } else {
                        let callee_idx = self.stack.len() - arg_count - 1;
                        let fast_call_kind = match &self.stack[callee_idx] {
                            VmValue::Closure(closure) if !closure.function.is_async => {
                                Some((closure.clone(), None))
                            }
                            VmValue::BoundMethod(closure, instance)
                                if !closure.function.is_async =>
                            {
                                Some((closure.clone(), Some(VmValue::Instance(instance.clone()))))
                            }
                            VmValue::BoundEnumMethod(closure, variant)
                                if !closure.function.is_async =>
                            {
                                Some((closure.clone(), Some(VmValue::EnumVariant(variant.clone()))))
                            }
                            _ => None,
                        };

                        if let Some((closure, receiver)) = fast_call_kind {
                            let func = &closure.function;
                            if !func.accepts_arity(arg_count) {
                                Err(error(
                                    &exec.spans[offset],
                                    format!(
                                        "“{}”应收 {} 个参数，实得 {} 个",
                                        func.name,
                                        func.arity_description(),
                                        arg_count
                                    ),
                                ))
                            } else if let Err(message) = self.resources.enter_call() {
                                Err(error(&exec.spans[offset], message))
                            } else {
                                let push_res = self.push_closure_frame_from_stack(
                                    &closure,
                                    receiver,
                                    callee_idx,
                                    arg_count,
                                    &exec.spans[offset],
                                    None,
                                );
                                match push_res {
                                    Ok(()) => {
                                        // Save caller state into caller's frame (now second from top).
                                        let caller_idx = self.frames.len() - 2;
                                        let caller = &mut self.frames[caller_idx];
                                        caller.ip = ip;
                                        caller.current_env = current_env;
                                        caller.last = last;
                                        caller.pending_error = pending_error;

                                        let top = self.frames.last_mut().expect("pushed frame");
                                        exec = top.exec_chunk.clone();
                                        ip = 0;
                                        local_base = top.local_base;
                                        current_env = top.current_env.clone();
                                        last = VmValue::Nil;
                                        pending_error = None;
                                        directory = top.directory.clone();
                                        Ok(())
                                    }
                                    Err(err) => {
                                        self.resources.leave_call();
                                        Err(err)
                                    }
                                }
                            }
                        } else if let VmValue::Native(native) = &self.stack[callee_idx] {
                            let native = native.clone();
                            if arg_count != native.arity {
                                Err(error(
                                    &exec.spans[offset],
                                    format!(
                                        "“{}”应收 {} 个参数，实得 {} 个",
                                        native.name, native.arity, arg_count
                                    ),
                                ))
                            } else {
                                // Sync frame state before re-entrant native call.
                                {
                                    let active = self.frames.last_mut().expect("active frame");
                                    active.ip = ip;
                                    active.current_env = current_env.clone();
                                }
                                let span = exec.spans[offset].clone();
                                let prev_yield = self.fiber_yield_allowed;
                                self.fiber_yield_allowed =
                                    self.in_fiber_scheduler && target_depth == 0;
                                let call_res = match arg_count {
                                    0 => {
                                        self.stack.pop();
                                        self.call_native(native.kind, &[], &span, &directory)
                                    }
                                    1 => {
                                        let a0 = self.stack.pop().expect("arg0");
                                        self.stack.pop();
                                        self.call_native(native.kind, &[a0], &span, &directory)
                                    }
                                    2 => {
                                        let a1 = self.stack.pop().expect("arg1");
                                        let a0 = self.stack.pop().expect("arg0");
                                        self.stack.pop();
                                        self.call_native(native.kind, &[a0, a1], &span, &directory)
                                    }
                                    3 => {
                                        let a2 = self.stack.pop().expect("arg2");
                                        let a1 = self.stack.pop().expect("arg1");
                                        let a0 = self.stack.pop().expect("arg0");
                                        self.stack.pop();
                                        self.call_native(
                                            native.kind,
                                            &[a0, a1, a2],
                                            &span,
                                            &directory,
                                        )
                                    }
                                    _ => {
                                        let arguments = self.stack.split_off(callee_idx + 1);
                                        self.stack.pop();
                                        self.call_native(native.kind, &arguments, &span, &directory)
                                    }
                                };
                                self.fiber_yield_allowed = prev_yield;
                                match call_res {
                                    Ok(value) => {
                                        self.ensure_value_budget_fast(&value, &span)?;
                                        self.stack.push(value);
                                        Ok(())
                                    }
                                    Err(err) => Err(err),
                                }
                            }
                        } else {
                            // Slow path: Class constructor, async Closure/BoundMethod, or non-callable error.
                            let arguments = self.stack.split_off(callee_idx + 1);
                            let callee = self.stack.pop().expect("callee");
                            let span = exec.spans[offset].clone();
                            {
                                let active = self.frames.last_mut().expect("active frame");
                                active.ip = ip;
                                active.current_env = current_env.clone();
                            }
                            match self.call_value(callee, arguments, &span, &directory) {
                                Ok(value) => {
                                    self.stack.push(value);
                                    Ok(())
                                }
                                Err(err) => Err(err),
                            }
                        }
                    }
                }
                ExecOp::Return => match self.stack.pop() {
                    Some(return_value) => {
                        let Some(return_value) =
                            self.defer_return_to_finally(return_value, &mut ip, &mut current_env)
                        else {
                            continue;
                        };
                        match self.finish_active_frame(
                            return_value,
                            target_depth,
                            &mut exec,
                            &mut ip,
                            &mut local_base,
                            &mut current_env,
                            &mut last,
                            &mut pending_error,
                            &mut directory,
                        ) {
                            Ok(Some(finished)) => return Ok(finished),
                            Ok(None) => continue,
                            Err(err) => {
                                if self.frames.len() == target_depth {
                                    return Err(err);
                                }
                                self.handle_or_unwind(
                                    err,
                                    target_depth,
                                    &mut exec,
                                    &mut ip,
                                    &mut local_base,
                                    &mut current_env,
                                    &mut last,
                                    &mut pending_error,
                                    &mut directory,
                                )?;
                                continue;
                            }
                        }
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::Halt => {
                    let return_value = last;
                    last = VmValue::Nil;
                    match self.finish_active_frame(
                        return_value,
                        target_depth,
                        &mut exec,
                        &mut ip,
                        &mut local_base,
                        &mut current_env,
                        &mut last,
                        &mut pending_error,
                        &mut directory,
                    ) {
                        Ok(Some(finished)) => return Ok(finished),
                        Ok(None) => continue,
                        Err(err) => {
                            if self.frames.len() == target_depth {
                                return Err(err);
                            }
                            self.handle_or_unwind(
                                err,
                                target_depth,
                                &mut exec,
                                &mut ip,
                                &mut local_base,
                                &mut current_env,
                                &mut last,
                                &mut pending_error,
                                &mut directory,
                            )?;
                            continue;
                        }
                    }
                }
                ExecOp::GetProperty { name, ic } => match self.stack.pop() {
                    Some(object) => {
                        match self.get_property_ic(object, &exec, name, ic, &exec.spans[offset]) {
                            Ok(value) => {
                                self.stack.push(value);
                                Ok(())
                            }
                            Err(err) => Err(err),
                        }
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::SetProperty { name, ic } => match (self.stack.pop(), self.stack.pop()) {
                    (Some(value), Some(object)) => {
                        match self.set_property_ic(
                            object,
                            &exec,
                            name,
                            ic,
                            value.clone(),
                            &exec.spans[offset],
                        ) {
                            Ok(()) => {
                                last = value;
                                Ok(())
                            }
                            Err(err) => Err(err),
                        }
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::BuildList(count) => {
                    let count = count as usize;
                    let span = &exec.spans[offset];
                    self.resources
                        .check_collection(count)
                        .map_err(|message| error(span, message))
                        .and_then(|()| {
                            let values = self.take(count, span)?;
                            let list = self.alloc_list(values);
                            self.stack.push(list);
                            Ok(())
                        })
                }
                ExecOp::BuildTuple(count) => {
                    let count = count as usize;
                    let span = &exec.spans[offset];
                    self.resources
                        .check_collection(count)
                        .map_err(|message| error(span, message))
                        .and_then(|()| {
                            let values = self.take(count, span)?;
                            self.stack.push(VmValue::Tuple(Rc::new(values)));
                            Ok(())
                        })
                }
                ExecOp::BuildMap(count) => {
                    let count = count as usize;
                    let span = &exec.spans[offset];
                    self.resources
                        .check_collection(count)
                        .map_err(|message| error(span, message))
                        .and_then(|()| {
                            let values = self.take(count * 2, span)?;
                            let mut map = VmMap::new();
                            for pair in values.as_chunks::<2>().0 {
                                map_insert(&mut map, pair[0].clone(), pair[1].clone(), span)?;
                            }
                            let map_val = self.alloc_map(map);
                            self.stack.push(map_val);
                            Ok(())
                        })
                }
                ExecOp::FormatString(count) => {
                    let count = count as usize;
                    let span = &exec.spans[offset];
                    self.take(count, span).and_then(|values| {
                        use std::fmt::Write as _;
                        let mut buf = String::new();
                        for value in &values {
                            let _ = write!(buf, "{value}");
                        }
                        let result = VmValue::String(buf);
                        self.ensure_value_budget_fast(&result, span)?;
                        self.stack.push(result);
                        Ok(())
                    })
                }
                ExecOp::CheckLen {
                    is_tuple,
                    min,
                    exact,
                } => {
                    let min = min as usize;
                    let span = &exec.spans[offset];
                    match self.stack.last() {
                        Some(VmValue::Tuple(items)) if is_tuple => {
                            let len = items.len();
                            if (exact && len != min) || (!exact && len < min) {
                                Err(error(
                                    span,
                                    if exact {
                                        format!("解构元须含 {min} 项，实含 {len} 项")
                                    } else {
                                        format!("解构元须至少含 {min} 项，实含 {len} 项")
                                    },
                                ))
                            } else {
                                Ok(())
                            }
                        }
                        Some(VmValue::List(items)) if !is_tuple => {
                            let len = items.borrow().len();
                            if (exact && len != min) || (!exact && len < min) {
                                Err(error(
                                    span,
                                    if exact {
                                        format!("解构列须含 {min} 项，实含 {len} 项")
                                    } else {
                                        format!("解构列须至少含 {min} 项，实含 {len} 项")
                                    },
                                ))
                            } else {
                                Ok(())
                            }
                        }
                        Some(value) => Err(error(
                            span,
                            format!(
                                "解构须为{}，实为 {}",
                                if is_tuple { "元" } else { "列" },
                                value.type_name()
                            ),
                        )),
                        None => Err(error(span, "值栈为空")),
                    }
                }
                ExecOp::SliceRest { prefix, suffix } => {
                    let prefix = prefix as usize;
                    let suffix = suffix as usize;
                    let span = &exec.spans[offset];
                    match self.stack.pop() {
                        Some(VmValue::List(items)) => {
                            let rest = {
                                let borrow = items.borrow();
                                let len = borrow.len();
                                if prefix + suffix > len {
                                    Err(error(
                                        span,
                                        format!(
                                            "解构列须至少含 {} 项，实含 {len} 项",
                                            prefix + suffix
                                        ),
                                    ))
                                } else {
                                    Ok(borrow[prefix..len - suffix].to_vec())
                                }
                            };
                            rest.and_then(|rest_items| {
                                self.resources
                                    .check_collection(rest_items.len())
                                    .map_err(|message| error(span, message))?;
                                let list = self.alloc_list(rest_items);
                                self.stack.push(list);
                                Ok(())
                            })
                        }
                        Some(value) => Err(error(
                            span,
                            format!("解构须为列，实为 {}", value.type_name()),
                        )),
                        None => Err(error(span, "值栈为空")),
                    }
                }
                ExecOp::IndexFromEnd(from_end) => {
                    let from_end = from_end as usize;
                    let span = &exec.spans[offset];
                    match self.stack.pop() {
                        Some(VmValue::List(items)) => {
                            let borrow = items.borrow();
                            if from_end == 0 || from_end > borrow.len() {
                                Err(error(span, "列表下标越界"))
                            } else {
                                let value = borrow[borrow.len() - from_end].clone();
                                drop(borrow);
                                self.stack.push(value);
                                Ok(())
                            }
                        }
                        Some(VmValue::Tuple(items)) => {
                            if from_end == 0 || from_end > items.len() {
                                Err(error(span, "元组下标越界"))
                            } else {
                                self.stack.push(items[items.len() - from_end].clone());
                                Ok(())
                            }
                        }
                        Some(value) => Err(error(
                            span,
                            format!("{}不可按尾部下标读取", value.type_name()),
                        )),
                        None => Err(error(span, "值栈为空")),
                    }
                }
                ExecOp::Index => match (self.stack.pop(), self.stack.pop()) {
                    (Some(index), Some(object)) => {
                        index_value(&object, &index, &exec.spans[offset])
                            .map(|v| self.stack.push(v))
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::IndexLocalLocal { obj, idx } => {
                    ip += 2;
                    let span = &exec.spans[offset + 2];
                    let res = self
                        .resources
                        .charge_step()
                        .and_then(|()| self.resources.charge_step())
                        .map_err(|message| error(span, message))
                        .and_then(|()| {
                            self.index_local_with_slot(
                                local_base + usize::from(obj),
                                local_base + usize::from(idx),
                                span,
                            )
                        });
                    res.map(|v| self.stack.push(v))
                }
                ExecOp::IndexLocalConst { obj, constant } => {
                    ip += 2;
                    let span = &exec.spans[offset + 2];
                    let res = self
                        .resources
                        .charge_step()
                        .and_then(|()| self.resources.charge_step())
                        .map_err(|message| error(span, message))
                        .and_then(|()| {
                            let idx_val = exec
                                .constants
                                .get(constant as usize)
                                .ok_or_else(|| error(span, "常量池下标越界"))?;
                            self.index_local_with_value(
                                local_base + usize::from(obj),
                                idx_val,
                                span,
                            )
                        });
                    res.map(|v| self.stack.push(v))
                }
                ExecOp::Slice => match (self.stack.pop(), self.stack.pop(), self.stack.pop()) {
                    (Some(end), Some(start), Some(object)) => {
                        let span = &exec.spans[offset];
                        slice_value(&object, &start, &end, span).and_then(|value| {
                            self.ensure_value_budget_fast(&value, span)?;
                            self.track_value_tree(&value);
                            self.stack.push(value);
                            Ok(())
                        })
                    }
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::SliceLocal { obj, start, end } => {
                    ip += 3;
                    let span = &exec.spans[offset + 3];
                    self.resources
                        .charge_step()
                        .and_then(|()| self.resources.charge_step())
                        .and_then(|()| self.resources.charge_step())
                        .map_err(|message| error(span, message))
                        .and_then(|()| {
                            let value = self.slice_local_slots(
                                local_base + usize::from(obj),
                                local_base + usize::from(start),
                                local_base + usize::from(end),
                                span,
                            )?;
                            self.ensure_value_budget_fast(&value, span)?;
                            self.track_value_tree(&value);
                            self.stack.push(value);
                            Ok(())
                        })
                }
                ExecOp::SetIndex => match (self.stack.pop(), self.stack.pop(), self.stack.pop()) {
                    (Some(value), Some(index), Some(object)) => self
                        .set_index(object, index, value.clone(), &exec.spans[offset])
                        .map(|()| last = value),
                    _ => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::GetSuper(name) => {
                    let this_slot = exec
                        .has_this_slot
                        .then(|| self.locals.get(local_base))
                        .flatten();
                    self.get_super(
                        &current_env,
                        this_slot,
                        &exec.names[name as usize],
                        &exec.spans[offset],
                    )
                    .map(|value| self.stack.push(value))
                }
                ExecOp::IsType(type_idx) => match self.stack.pop() {
                    Some(value) => {
                        let expected = &exec.types[type_idx as usize];
                        let matches = match expected.fast_matches(&value) {
                            Some(m) => Ok(m),
                            None => match expected {
                                FastType::Complex(rt) => self.value_matches_type(
                                    &value,
                                    rt,
                                    current_env.clone(),
                                    &exec.spans[offset],
                                ),
                                _ => unreachable!(),
                            },
                        };
                        matches.map(|m| self.stack.push(VmValue::Bool(m)))
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::MakeClosure(index) => match exec.functions.get(index as usize) {
                    Some(function) => {
                        self.stack.push(VmValue::Closure(Rc::new(VmClosure {
                            function: function.clone(),
                            closure: current_env.clone(),
                            directory: directory.clone(),
                        })));
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "法原型下标越界")),
                },
                ExecOp::Await => match self.stack.pop() {
                    Some(VmValue::Task(task)) => {
                        {
                            let active = self.frames.last_mut().expect("active frame");
                            active.ip = ip;
                            active.current_env = current_env.clone();
                        }
                        let span = exec.spans[offset].clone();
                        self.await_task(&task, &span)
                            .map(|value| self.stack.push(value))
                    }
                    Some(value) => Err(error(
                        &exec.spans[offset],
                        format!("“候”须收任务，不可收{}", value.type_name()),
                    )),
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::GetIterator => match self.stack.pop() {
                    Some(value) => {
                        {
                            let active = self.frames.last_mut().expect("active frame");
                            active.ip = ip;
                            active.current_env = current_env.clone();
                        }
                        let span = exec.spans[offset].clone();
                        self.make_iterator(value, &span, &directory)
                            .map(|iterator| self.stack.push(VmValue::Iterator(iterator)))
                    }
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::IteratorNext(target) => match self.stack.last() {
                    Some(VmValue::Iterator(iterator)) => {
                        let iterator = iterator.clone();
                        {
                            let active = self.frames.last_mut().expect("active frame");
                            active.ip = ip;
                            active.current_env = current_env.clone();
                        }
                        let span = exec.spans[offset].clone();
                        match self.next_iterator(&iterator, &span, &directory) {
                            Ok(Some(value)) => {
                                self.stack.push(value);
                                Ok(())
                            }
                            Ok(None) => {
                                self.stack.pop();
                                ip = target as usize;
                                Ok(())
                            }
                            Err(err) => Err(err),
                        }
                    }
                    Some(value) => Err(error(
                        &exec.spans[offset],
                        format!("{}不可作为遍器", value.type_name()),
                    )),
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
                ExecOp::DefineClass(index) => {
                    let span = exec.spans[offset].clone();
                    self.define_class(&exec, index as usize, &current_env, &span, &directory)
                }
                ExecOp::DefineProtocol(index) => match exec.protocols.get(index as usize) {
                    Some(protocol) => {
                        current_env.borrow_mut().insert(
                            protocol.type_id.name.clone(),
                            Binding {
                                value: VmValue::Protocol(Rc::new(VmProtocol {
                                    type_id: protocol.type_id.clone(),
                                })),
                                mutable: false,
                                fast_type: Some(FastType::Protocol),
                                type_environment: Some(Rc::downgrade(&current_env)),
                            },
                        );
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "协原型下标越界")),
                },
                ExecOp::DeclareEnum(index) => {
                    let span = exec.spans[offset].clone();
                    self.declare_enum(&exec, index as usize, &current_env, &span, &directory)
                }
                ExecOp::TestEnumVariant(index) => {
                    let span = &exec.spans[offset];
                    self.test_enum_variant(&exec, index as usize, &current_env, span)
                        .map(|matched| self.stack.push(VmValue::Bool(matched)))
                }
                ExecOp::ExtractEnumField(field_index) => {
                    let span = &exec.spans[offset];
                    match self.stack.last() {
                        Some(VmValue::EnumVariant(variant)) => {
                            match variant.fields.get(field_index as usize) {
                                Some(value) => {
                                    let value = value.clone();
                                    self.stack.push(value);
                                    Ok(())
                                }
                                None => Err(error(span, "枚举变体字段下标越界")),
                            }
                        }
                        Some(other) => Err(error(
                            span,
                            format!("{}非枚举变体值，不可提取字段", other.type_name()),
                        )),
                        None => Err(error(span, "值栈为空")),
                    }
                }
                ExecOp::TestLen {
                    is_tuple,
                    min,
                    exact,
                } => {
                    let min = min as usize;
                    let span = &exec.spans[offset];
                    match self.stack.last() {
                        Some(VmValue::Tuple(items)) if is_tuple => {
                            let len = items.len();
                            let ok = if exact { len == min } else { len >= min };
                            self.stack.push(VmValue::Bool(ok));
                            Ok(())
                        }
                        Some(VmValue::List(items)) if !is_tuple => {
                            let len = items.borrow().len();
                            let ok = if exact { len == min } else { len >= min };
                            self.stack.push(VmValue::Bool(ok));
                            Ok(())
                        }
                        Some(_) => {
                            self.stack.push(VmValue::Bool(false));
                            Ok(())
                        }
                        None => Err(error(span, "值栈为空")),
                    }
                }
                ExecOp::Import { path, alias } => {
                    {
                        let active = self.frames.last_mut().expect("active frame");
                        active.ip = ip;
                        active.current_env = current_env.clone();
                    }
                    let path_str = exec.names[path as usize].clone();
                    let alias_str = exec.names[alias as usize].clone();
                    let span = exec.spans[offset].clone();
                    self.load_module(&path_str, &directory, &span)
                        .map(|module| {
                            current_env.borrow_mut().insert(
                                alias_str.to_string(),
                                Binding {
                                    value: VmValue::Module(module),
                                    mutable: false,
                                    fast_type: Some(FastType::Module),
                                    type_environment: Some(Rc::downgrade(&current_env)),
                                },
                            );
                        })
                }
                ExecOp::LoopExit(index) => match exec.loop_exits.get(index as usize).copied() {
                    Some(spec) => {
                        let span = exec.spans[offset].clone();
                        self.execute_loop_exit(spec, &exec, &mut ip, &mut current_env, &span)
                    }
                    None => Err(error(&exec.spans[offset], "循环跳转表下标越界")),
                },
                ExecOp::TryBegin(target) => {
                    let env_depth = self.frames.last().expect("active frame").env_depth;
                    self.handlers.push(Handler {
                        target: target as usize,
                        stack_len: self.stack.len(),
                        environment: current_env.clone(),
                        env_depth,
                        finally_len: self.finally_completions.len(),
                        is_finally: false,
                    });
                    Ok(())
                }
                ExecOp::TryEnd => {
                    let base = self.frames.last().expect("active frame").handler_base;
                    if self.handlers.len() > base {
                        self.handlers.pop();
                    }
                    Ok(())
                }
                ExecOp::FinallyBegin(target) => {
                    let env_depth = self.frames.last().expect("active frame").env_depth;
                    self.handlers.push(Handler {
                        target: target as usize,
                        stack_len: self.stack.len(),
                        environment: current_env.clone(),
                        env_depth,
                        finally_len: self.finally_completions.len(),
                        is_finally: true,
                    });
                    Ok(())
                }
                ExecOp::FinallyNormal => {
                    let base = self.frames.last().expect("active frame").handler_base;
                    if self.handlers.len() > base {
                        self.handlers.pop();
                    }
                    self.finally_completions.push(FinallyCompletion::Normal);
                    Ok(())
                }
                ExecOp::FinallyEnd => {
                    let base = self.frames.last().expect("active frame").finally_base;
                    if self.finally_completions.len() <= base {
                        Err(error(&exec.spans[offset], "缺少匹配的终了状态"))
                    } else {
                        match self.finally_completions.pop().expect("finally completion") {
                            FinallyCompletion::Normal => Ok(()),
                            FinallyCompletion::Throw(err) => Err(err),
                            FinallyCompletion::LoopExit(spec) => {
                                let span = exec.spans[offset].clone();
                                self.execute_loop_exit(
                                    spec,
                                    &exec,
                                    &mut ip,
                                    &mut current_env,
                                    &span,
                                )
                            }
                            FinallyCompletion::Return(return_value) => {
                                let Some(return_value) = self.defer_return_to_finally(
                                    return_value,
                                    &mut ip,
                                    &mut current_env,
                                ) else {
                                    continue;
                                };
                                match self.finish_active_frame(
                                    return_value,
                                    target_depth,
                                    &mut exec,
                                    &mut ip,
                                    &mut local_base,
                                    &mut current_env,
                                    &mut last,
                                    &mut pending_error,
                                    &mut directory,
                                ) {
                                    Ok(Some(finished)) => return Ok(finished),
                                    Ok(None) => continue,
                                    Err(err) => {
                                        if self.frames.len() == target_depth {
                                            return Err(err);
                                        }
                                        self.handle_or_unwind(
                                            err,
                                            target_depth,
                                            &mut exec,
                                            &mut ip,
                                            &mut local_base,
                                            &mut current_env,
                                            &mut last,
                                            &mut pending_error,
                                            &mut directory,
                                        )?;
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
                ExecOp::BindError(name) => match pending_error.take() {
                    Some(value) => {
                        current_env.borrow_mut().insert(
                            exec.names[name as usize].to_string(),
                            Binding {
                                value,
                                mutable: false,
                                fast_type: Some(FastType::Error),
                                type_environment: Some(Rc::downgrade(&current_env)),
                            },
                        );
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "没有待绑定之误")),
                },
                ExecOp::BindErrorLocal(slot) => match pending_error.take() {
                    Some(value) => {
                        let abs_slot = local_base + usize::from(slot);
                        self.invalidate_utf8_slot(abs_slot);
                        self.locals[abs_slot] = value;
                        #[cfg(feature = "full-toolchain")]
                        if self.has_debug_hook() {
                            self.debug_defined_locals.insert((self.frames.len(), slot));
                        }
                        Ok(())
                    }
                    None => Err(error(&exec.spans[offset], "没有待绑定之误")),
                },
                ExecOp::Throw => match self.stack.pop() {
                    Some(value) => Err(thrown(value, &exec.spans[offset])),
                    None => Err(error(&exec.spans[offset], "值栈为空")),
                },
            };

            if let Err(runtime_error) = step_result {
                if self.pending_suspension.is_some() {
                    let active = self.frames.last_mut().expect("active frame");
                    active.ip = ip;
                    active.current_env = current_env;
                    active.last = last;
                    active.pending_error = pending_error;
                    return Err(runtime_error);
                }
                self.handle_or_unwind(
                    runtime_error,
                    target_depth,
                    &mut exec,
                    &mut ip,
                    &mut local_base,
                    &mut current_env,
                    &mut last,
                    &mut pending_error,
                    &mut directory,
                )?;
            }
        }
    }

    fn defer_return_to_finally(
        &mut self,
        return_value: VmValue,
        ip: &mut usize,
        current_env: &mut EnvRef,
    ) -> Option<VmValue> {
        let handler_base = self.frames.last().expect("active frame").handler_base;
        let has_finally = self.handlers[handler_base..]
            .iter()
            .any(|handler| handler.is_finally);
        if !has_finally {
            return Some(return_value);
        }
        while self.handlers.len() > handler_base {
            let handler = self.handlers.pop().expect("handler");
            if handler.is_finally {
                self.stack.truncate(handler.stack_len);
                *current_env = handler.environment;
                self.frames.last_mut().expect("active frame").env_depth = handler.env_depth;
                self.finally_completions.truncate(handler.finally_len);
                self.finally_completions
                    .push(FinallyCompletion::Return(return_value));
                *ip = handler.target;
                return None;
            }
        }
        Some(return_value)
    }

    fn execute_loop_exit(
        &mut self,
        spec: LoopExitSpec,
        exec: &ExecChunk,
        ip: &mut usize,
        current_env: &mut EnvRef,
        span: &Span,
    ) -> Result<(), VmError> {
        let (handler_base, finally_base) = {
            let active = self.frames.last().expect("active frame");
            (active.handler_base, active.finally_base)
        };
        let target_abs_handlers = handler_base + spec.target_handler_depth;
        while self.handlers.len() > target_abs_handlers {
            let handler = self.handlers.pop().expect("handler");
            if handler.is_finally {
                self.stack.truncate(handler.stack_len);
                *current_env = handler.environment;
                self.frames.last_mut().expect("active frame").env_depth = handler.env_depth;
                self.finally_completions.truncate(handler.finally_len);
                self.finally_completions
                    .push(FinallyCompletion::LoopExit(spec));
                *ip = handler.target;
                return Ok(());
            }
        }
        self.finally_completions
            .truncate(finally_base + spec.target_finally_depth);
        if !exec.uses_fast_slots {
            let active_depth = self.frames.last().expect("active frame").env_depth;
            if active_depth > spec.target_env_depth {
                for _ in 0..(active_depth - spec.target_env_depth) {
                    let parent = current_env.borrow().parent.clone();
                    match parent {
                        Some(parent) => *current_env = parent,
                        None => return Err(error(span, "不可退出根作用域")),
                    }
                }
                self.frames.last_mut().expect("active frame").env_depth = spec.target_env_depth;
            }
        }
        for _ in 0..spec.pop_stack {
            if self.stack.pop().is_none() {
                return Err(error(span, "值栈为空"));
            }
        }
        *ip = spec.target;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_active_frame(
        &mut self,
        mut return_value: VmValue,
        target_depth: usize,
        exec: &mut Rc<ExecChunk>,
        ip: &mut usize,
        local_base: &mut usize,
        current_env: &mut EnvRef,
        last: &mut VmValue,
        pending_error: &mut Option<VmValue>,
        directory: &mut Rc<PathBuf>,
    ) -> Result<Option<VmValue>, VmError> {
        let popped = self.frames.pop().expect("active frame");
        #[cfg(feature = "full-toolchain")]
        if self.has_debug_hook() {
            let popped_depth = self.frames.len() + 1;
            self.debug_defined_locals
                .retain(|&(depth, _)| depth < popped_depth);
        }
        self.stack.truncate(popped.stack_base);
        self.invalidate_utf8_slots_from(popped.local_base);
        self.locals.truncate(popped.local_base);
        self.handlers.truncate(popped.handler_base);
        self.finally_completions.truncate(popped.finally_base);
        if popped.charged_call_depth {
            self.resources.leave_call();
        }
        let returning_to_rust = self.frames.len() == target_depth;
        if !returning_to_rust {
            let caller = self.frames.last_mut().expect("caller frame");
            *exec = caller.exec_chunk.clone();
            *ip = caller.ip;
            *local_base = caller.local_base;
            *current_env = caller.current_env.clone();
            *last = std::mem::replace(&mut caller.last, VmValue::Nil);
            *pending_error = caller.pending_error.take();
            *directory = caller.directory.clone();
        }
        if let Some(expected) = &popped.return_type {
            let span = popped.call_span.as_ref().unwrap_or(&popped.span);
            let subject = popped.return_subject.as_deref().unwrap_or("");
            let env = popped.return_env.as_ref().unwrap_or(&popped.current_env);
            self.ensure_fast_type_with_subject(subject, expected, &return_value, env, span)?;
        }
        if let Some(instance) = popped.initializer_instance {
            return_value = VmValue::Instance(instance);
        }
        if popped.charged_call_depth {
            let span = popped.call_span.as_ref().unwrap_or(&popped.span);
            self.ensure_value_budget_fast(&return_value, span)?;
        }
        if returning_to_rust {
            return Ok(Some(return_value));
        }
        self.stack.push(return_value);
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    fn handle_or_unwind(
        &mut self,
        mut runtime_error: VmError,
        target_depth: usize,
        exec: &mut Rc<ExecChunk>,
        ip: &mut usize,
        local_base: &mut usize,
        current_env: &mut EnvRef,
        last: &mut VmValue,
        pending_error: &mut Option<VmValue>,
        directory: &mut Rc<PathBuf>,
    ) -> Result<(), VmError> {
        loop {
            let handler_base = self.frames.last().expect("active frame").handler_base;
            if runtime_error.process_exit_code().is_none() && self.handlers.len() > handler_base {
                let handler = self.handlers.pop().expect("handler");
                self.stack.truncate(handler.stack_len);
                *current_env = handler.environment;
                self.frames.last_mut().expect("active frame").env_depth = handler.env_depth;
                self.finally_completions.truncate(handler.finally_len);
                *ip = handler.target;
                if handler.is_finally {
                    self.finally_completions
                        .push(FinallyCompletion::Throw(runtime_error));
                } else {
                    *pending_error = Some(VmValue::Error(Rc::new(VmErrorValue {
                        code: runtime_error.code,
                        category: runtime_error.category().into(),
                        message: runtime_error.message,
                        frames: runtime_error.frames,
                        span: runtime_error.span,
                    })));
                }
                return Ok(());
            }
            let popped = self.frames.pop().expect("active frame");
            #[cfg(feature = "full-toolchain")]
            if self.has_debug_hook() {
                let popped_depth = self.frames.len() + 1;
                self.debug_defined_locals
                    .retain(|&(depth, _)| depth < popped_depth);
            }
            runtime_error
                .frames
                .push(format!("{}（{}）", popped.name, popped.span));
            self.stack.truncate(popped.stack_base);
            self.invalidate_utf8_slots_from(popped.local_base);
            self.locals.truncate(popped.local_base);
            self.handlers.truncate(popped.handler_base);
            self.finally_completions.truncate(popped.finally_base);
            if popped.charged_call_depth {
                self.resources.leave_call();
            }
            if self.frames.len() == target_depth {
                return Err(runtime_error);
            }
            let caller = self.frames.last_mut().expect("caller frame");
            *exec = caller.exec_chunk.clone();
            *ip = caller.ip;
            *local_base = caller.local_base;
            *current_env = caller.current_env.clone();
            *last = std::mem::replace(&mut caller.last, VmValue::Nil);
            *pending_error = caller.pending_error.take();
            *directory = caller.directory.clone();
        }
    }

    #[cfg(feature = "full-toolchain")]
    #[cold]
    fn notify_debug_hook(
        &mut self,
        exec: &Rc<ExecChunk>,
        offset: usize,
        active_env: &EnvRef,
    ) -> Result<(), String> {
        let Some(span) = exec.spans.get(offset) else {
            return Ok(());
        };
        if span.line == 0 || span.source.name == "<合成>" {
            return Ok(());
        }
        let should_fire = match self.frames.last().and_then(|frame| frame.debug_last_step) {
            Some((last_line, last_offset)) => span.line != last_line || offset <= last_offset,
            None => true,
        };
        if !should_fire {
            return Ok(());
        }
        if let Some(frame) = self.frames.last_mut() {
            frame.debug_last_step = Some((span.line, offset));
        }
        if self.vm_debug_hook.is_some() {
            let rich = self.vm_rich_debug_snapshot(span, active_env);
            let mut hook = self.vm_debug_hook.take().expect("vm debug hook checked");
            let result = hook.before_statement(&rich);
            self.vm_debug_hook = Some(hook);
            result?;
        }
        if self.debug_hook.is_some() {
            let snapshot = self.vm_debug_snapshot(span, active_env);
            let mut hook = self.debug_hook.take().expect("debug hook checked");
            let result = hook.before_statement(&snapshot);
            self.debug_hook = Some(hook);
            return result;
        }
        Ok(())
    }

    #[cfg(feature = "full-toolchain")]
    #[cold]
    fn vm_rich_debug_snapshot(&self, current_span: &Span, active_env: &EnvRef) -> VmDebugSnapshot {
        let total = self.frames.len();
        let frames = self
            .frames
            .iter()
            .enumerate()
            .rev()
            .enumerate()
            .map(|(display_idx, (frame_idx, frame))| {
                let is_active = frame_idx + 1 == total;
                let frame_span = if is_active {
                    current_span.clone()
                } else {
                    frame
                        .exec_chunk
                        .spans
                        .get(frame.ip.saturating_sub(1))
                        .filter(|span| span.line > 0 && span.source.name != "<合成>")
                        .cloned()
                        .unwrap_or_else(|| frame.span.clone())
                };
                let env = if is_active {
                    active_env
                } else {
                    &frame.current_env
                };
                VmDebugFrame {
                    id: display_idx + 1,
                    name: frame.name.to_string(),
                    span: frame_span,
                    variables: self.vm_rich_debug_variables(frame, frame_idx + 1, env),
                }
            })
            .collect();
        VmDebugSnapshot {
            span: current_span.clone(),
            frames,
        }
    }

    #[cfg(feature = "full-toolchain")]
    #[cold]
    fn vm_rich_debug_variables(
        &self,
        frame: &CallFrame,
        depth: usize,
        environment: &EnvRef,
    ) -> Vec<VmDebugVariable> {
        let mut variables = HashMap::<String, VmDebugVariable>::new();
        if frame.exec_chunk.uses_fast_slots {
            for (slot, meta) in frame.exec_chunk.local_meta.iter().enumerate() {
                let slot_u16 = slot as u16;
                let is_defined = slot < usize::from(frame.debug_param_slots)
                    || self.debug_defined_locals.contains(&(depth, slot_u16));
                if !is_defined {
                    continue;
                }
                if let Some(value) = self.locals.get(frame.local_base + slot) {
                    variables
                        .entry(meta.name.to_string())
                        .or_insert_with(|| VmDebugVariable {
                            name: meta.name.to_string(),
                            value: value.clone(),
                        });
                }
            }
        }
        let mut current = Some(environment.clone());
        while let Some(scope) = current {
            let borrowed = scope.borrow();
            for (name, &slot_idx) in &borrowed.values {
                if let Some(binding) = borrowed.slots.get(slot_idx) {
                    variables
                        .entry(name.clone())
                        .or_insert_with(|| VmDebugVariable {
                            name: name.clone(),
                            value: binding.value.clone(),
                        });
                }
            }
            current = borrowed.parent.clone();
        }
        let mut list = variables.into_values().collect::<Vec<_>>();
        list.sort_by(|left, right| left.name.cmp(&right.name));
        list
    }

    #[cfg(feature = "full-toolchain")]
    #[cold]
    fn vm_debug_snapshot(
        &self,
        current_span: &Span,
        active_env: &EnvRef,
    ) -> crate::debugger::DebugSnapshot {
        let total = self.frames.len();
        let frames = self
            .frames
            .iter()
            .enumerate()
            .rev()
            .enumerate()
            .map(|(display_idx, (frame_idx, frame))| {
                let is_active = frame_idx + 1 == total;
                let frame_span = if is_active {
                    current_span.clone()
                } else {
                    frame
                        .exec_chunk
                        .spans
                        .get(frame.ip.saturating_sub(1))
                        .filter(|span| span.line > 0 && span.source.name != "<合成>")
                        .cloned()
                        .unwrap_or_else(|| frame.span.clone())
                };
                let env = if is_active {
                    active_env
                } else {
                    &frame.current_env
                };
                crate::debugger::DebugFrame {
                    id: display_idx + 1,
                    name: frame.name.to_string(),
                    span: frame_span,
                    variables: self.vm_debug_variables(frame, frame_idx + 1, env),
                }
            })
            .collect();
        crate::debugger::DebugSnapshot {
            span: current_span.clone(),
            frames,
        }
    }

    #[cfg(feature = "full-toolchain")]
    #[cold]
    fn vm_debug_variables(
        &self,
        frame: &CallFrame,
        depth: usize,
        environment: &EnvRef,
    ) -> Vec<crate::debugger::DebugVariable> {
        self.vm_rich_debug_variables(frame, depth, environment)
            .into_iter()
            .map(|variable| crate::debugger::DebugVariable {
                name: variable.name,
                value: vm_debug_value(&variable.value),
                type_name: variable.value.type_name(),
            })
            .collect()
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn evaluate_debug_expression(
        variables: &[VmDebugVariable],
        expression: &str,
    ) -> Result<VmValue, String> {
        let trimmed = expression.trim().trim_end_matches(['；', ';']).trim();
        if trimmed.is_empty() {
            return Err("求值表达式不能为空".into());
        }
        let source = format!("{trimmed}；");
        let statements =
            crate::parse_named(&source, "<调试求值>").map_err(|error| error.to_string())?;
        let chunk = crate::bytecode::compile(&statements).map_err(|error| error.to_string())?;
        let mut eval_vm = Vm::silent();
        eval_vm.set_budget(crate::budget::ExecutionBudget::new(50_000, 64, 10_000));
        {
            let mut globals = eval_vm.globals.borrow_mut();
            for variable in variables {
                globals.insert(
                    variable.name.clone(),
                    Binding {
                        value: variable.value.clone(),
                        mutable: false,
                        fast_type: None,
                        type_environment: None,
                    },
                );
            }
        }
        eval_vm.execute(&chunk).map_err(|error| error.message)
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn format_debug_value(value: &VmValue) -> String {
        vm_debug_value(value)
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn debug_is_expandable(value: &VmValue) -> bool {
        match value {
            VmValue::List(items) => !items.borrow().is_empty(),
            VmValue::Tuple(items) => !items.is_empty(),
            VmValue::Map(map) => !map.borrow().entries.is_empty(),
            VmValue::Instance(_) => true,
            _ => false,
        }
    }

    #[cfg(feature = "full-toolchain")]
    pub(crate) fn debug_children(value: &VmValue, max_items: usize) -> Vec<(String, VmValue)> {
        let mut children = Vec::new();
        match value {
            VmValue::List(items) => {
                for (index, item) in items.borrow().iter().take(max_items).enumerate() {
                    children.push((format!("[{index}]"), item.clone()));
                }
            }
            VmValue::Tuple(items) => {
                for (index, item) in items.iter().take(max_items).enumerate() {
                    children.push((format!("[{index}]"), item.clone()));
                }
            }
            VmValue::Map(map) => {
                for (key, item) in map.borrow().entries.iter().take(max_items) {
                    children.push((vm_debug_value(key), item.clone()));
                }
            }
            VmValue::Instance(instance) => {
                let borrowed = instance.borrow();
                children.push((
                    "<类>".into(),
                    VmValue::String(borrowed.class.type_id.name.clone()),
                ));
                let mut pairs = Vec::new();
                for (name, &slot) in &borrowed.class.instance_field_slots {
                    if let Some(Some(field_val)) = borrowed.field_slots.get(slot) {
                        pairs.push((name.clone(), field_val.clone()));
                    }
                }
                for (name, field_val) in &borrowed.extra_fields {
                    pairs.push((name.clone(), field_val.clone()));
                }
                pairs.sort_by(|left, right| left.0.cmp(&right.0));
                for (name, field_val) in pairs.into_iter().take(max_items) {
                    children.push((name, field_val));
                }
            }
            _ => {}
        }
        children
    }

    fn push_closure_frame_from_stack(
        &mut self,
        closure: &Rc<VmClosure>,
        receiver: Option<VmValue>,
        callee_idx: usize,
        arg_count: usize,
        call_span: &Span,
        initializer_instance: Option<Rc<RefCell<VmInstance>>>,
    ) -> Result<(), VmError> {
        let func = &closure.function;
        let exec_chunk = &func.exec_chunk;
        if exec_chunk.format_version != crate::bytecode::BYTECODE_FORMAT_VERSION {
            return Err(error(
                &func.span,
                format!(
                    "不支持字节码格式版本 {}，本运行时仅支持版本 {}",
                    exec_chunk.format_version,
                    crate::bytecode::BYTECODE_FORMAT_VERSION
                ),
            ));
        }

        let fixed = func.fixed_arity();
        let provided_fixed = arg_count.min(fixed);

        // Validate parameter types before mutating stack/locals so errors leave caller stack intact.
        for (idx, param_type) in func.param_types.iter().take(provided_fixed).enumerate() {
            if let Some(expected) = param_type {
                let value = &self.stack[callee_idx + 1 + idx];
                match expected.fast_matches(value) {
                    Some(true) => {}
                    Some(false) => {
                        return Err(self.type_mismatch_error(
                            &format!("变量“{}”", func.param_names[idx]),
                            expected,
                            value,
                            call_span,
                        ));
                    }
                    None => {
                        self.ensure_fast_type_slow(
                            &format!("变量“{}”", func.param_names[idx]),
                            expected,
                            value,
                            &closure.closure,
                            call_span,
                        )?;
                    }
                }
            }
        }
        if func.variadic
            && arg_count > fixed
            && let Some(elem_type) = &func.variadic_elem_type
        {
            let var_name = &func.param_names[fixed];
            for idx in fixed..arg_count {
                let value = &self.stack[callee_idx + 1 + idx];
                match elem_type.fast_matches(value) {
                    Some(true) => {}
                    Some(false) => {
                        return Err(self.type_mismatch_error(
                            &format!("变长参数“{var_name}”"),
                            elem_type,
                            value,
                            call_span,
                        ));
                    }
                    None => {
                        self.ensure_fast_type_slow(
                            &format!("变长参数“{var_name}”"),
                            elem_type,
                            value,
                            &closure.closure,
                            call_span,
                        )?;
                    }
                }
            }
        }

        let needs_pack = func.variadic || arg_count < func.param_names.len();
        let packed_args: Option<Vec<VmValue>> = if needs_pack {
            let mut raw = self.stack.split_off(callee_idx + 1);
            self.stack.pop(); // pop callee
            let mut bound = Vec::with_capacity(func.param_names.len());
            let rest = if raw.len() > fixed {
                raw.split_off(fixed)
            } else {
                Vec::new()
            };
            bound.extend(raw);
            while bound.len() < fixed {
                bound.push(VmValue::MissingArg);
            }
            if func.variadic {
                self.resources
                    .check_collection(rest.len())
                    .map_err(|message| error(call_span, message))?;
                bound.push(self.alloc_list(rest));
            }
            Some(bound)
        } else {
            None
        };

        let new_local_base = self.locals.len();
        #[cfg(feature = "full-toolchain")]
        let mut debug_param_slots = 0u16;
        let param_count = func.param_names.len();
        let frame_env =
            if exec_chunk.uses_fast_slots && exec_chunk.has_this_slot == receiver.is_some() {
                let total_slots = exec_chunk.local_meta.len();
                self.locals.reserve(total_slots);
                if let Some(recv) = receiver {
                    self.locals.push(recv);
                }
                if let Some(bound) = packed_args {
                    self.locals.extend(bound);
                } else {
                    self.locals.extend(self.stack.drain(callee_idx + 1..));
                    self.stack.pop(); // pop callee
                }
                let filled = usize::from(exec_chunk.has_this_slot) + param_count;
                #[cfg(feature = "full-toolchain")]
                {
                    debug_param_slots = filled.min(usize::from(u16::MAX)) as u16;
                }
                if total_slots > filled {
                    self.locals
                        .resize(new_local_base + total_slots, VmValue::Nil);
                }
                closure.closure.clone()
            } else {
                let environment = self.child_env(closure.closure.clone());
                {
                    let mut env_mut = environment.borrow_mut();
                    if let Some(recv) = receiver {
                        env_mut.insert(
                            "此".into(),
                            Binding {
                                value: recv,
                                mutable: false,
                                fast_type: None,
                                type_environment: None,
                            },
                        );
                    }
                    if let Some(bound) = packed_args {
                        for ((name, fast_type), value) in func
                            .param_names
                            .iter()
                            .zip(func.param_types.iter())
                            .zip(bound)
                        {
                            env_mut.insert(
                                name.to_string(),
                                Binding {
                                    value,
                                    mutable: true,
                                    fast_type: fast_type.clone(),
                                    type_environment: Some(Rc::downgrade(&closure.closure)),
                                },
                            );
                        }
                    } else {
                        for ((name, fast_type), value) in func
                            .param_names
                            .iter()
                            .zip(func.param_types.iter())
                            .zip(self.stack.drain(callee_idx + 1..))
                        {
                            env_mut.insert(
                                name.to_string(),
                                Binding {
                                    value,
                                    mutable: true,
                                    fast_type: fast_type.clone(),
                                    type_environment: Some(Rc::downgrade(&closure.closure)),
                                },
                            );
                        }
                        self.stack.pop(); // pop callee
                    }
                }
                environment
            };

        self.frames.push(CallFrame {
            exec_chunk: exec_chunk.clone(),
            ip: 0,
            stack_base: self.stack.len(),
            local_base: new_local_base,
            handler_base: self.handlers.len(),
            finally_base: self.finally_completions.len(),
            env_depth: 0,
            current_env: frame_env,
            last: VmValue::Nil,
            pending_error: None,
            name: func.frame_name.clone(),
            span: func.span.clone(),
            call_span: Some(call_span.clone()),
            directory: closure.directory.clone(),
            owner_class: func.owner_class.clone(),
            return_type: func.return_type.clone(),
            return_subject: Some(func.return_subject.clone()),
            return_env: Some(closure.closure.clone()),
            charged_call_depth: true,
            initializer_instance,
            #[cfg(feature = "full-toolchain")]
            debug_param_slots,
            #[cfg(feature = "full-toolchain")]
            debug_last_step: None,
        });
        Ok(())
    }

    #[inline]
    fn load_env_ic(
        &self,
        exec: &ExecChunk,
        name_idx: u32,
        ic_idx: u32,
        current_env: &EnvRef,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let ic_cell = &exec.env_ics[ic_idx as usize];
        let ic = ic_cell.get();
        if ic.hops == 0 {
            let env = current_env.borrow();
            if env.id == ic.env_id && env.version == ic.env_version {
                return Ok(env.slots[ic.slot_idx as usize].value.clone());
            }
        } else if ic.hops == 1 {
            let env = current_env.borrow();
            if env.id == ic.env_id
                && env.version == ic.env_version
                && let Some(parent) = &env.parent
            {
                let parent_ref = parent.borrow();
                if parent_ref.id == ic.parent_id && parent_ref.version == ic.parent_version {
                    return Ok(parent_ref.slots[ic.slot_idx as usize].value.clone());
                }
            }
        }
        self.load_env_slow(exec, name_idx, ic_cell, current_env, span)
    }

    #[cold]
    fn load_env_slow(
        &self,
        exec: &ExecChunk,
        name_idx: u32,
        ic_cell: &Cell<EnvIc>,
        current_env: &EnvRef,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let name: &str = &exec.names[name_idx as usize];
        {
            let env = current_env.borrow();
            if let Some(&slot_idx) = env.values.get(name) {
                ic_cell.set(EnvIc {
                    env_id: env.id,
                    env_version: env.version,
                    parent_id: 0,
                    parent_version: 0,
                    slot_idx: slot_idx as u32,
                    hops: 0,
                });
                return Ok(env.slots[slot_idx].value.clone());
            }
            if let Some(parent) = &env.parent {
                let parent_ref = parent.borrow();
                if let Some(&slot_idx) = parent_ref.values.get(name) {
                    ic_cell.set(EnvIc {
                        env_id: env.id,
                        env_version: env.version,
                        parent_id: parent_ref.id,
                        parent_version: parent_ref.version,
                        slot_idx: slot_idx as u32,
                        hops: 1,
                    });
                    return Ok(parent_ref.slots[slot_idx].value.clone());
                }
            }
        }
        current_env
            .borrow()
            .get(name)
            .ok_or_else(|| error(span, format!("未曾定义“{name}”")))
    }

    #[inline]
    fn store_env_ic(
        &self,
        exec: &ExecChunk,
        name_idx: u32,
        ic_idx: u32,
        current_env: &EnvRef,
        value: VmValue,
        span: &Span,
    ) -> Result<(), VmError> {
        let ic_cell = &exec.env_ics[ic_idx as usize];
        let ic = ic_cell.get();
        if ic.hops == 0 {
            let mut env = current_env.borrow_mut();
            if env.id == ic.env_id && env.version == ic.env_version {
                let slot = &mut env.slots[ic.slot_idx as usize];
                if !slot.mutable {
                    let name = &exec.names[name_idx as usize];
                    return Err(error(span, format!("“{name}”乃定值，不可改写")));
                }
                match &slot.fast_type {
                    None => {
                        slot.value = value;
                        return Ok(());
                    }
                    Some(expected) => match expected.fast_matches(&value) {
                        Some(true) => {
                            slot.value = value;
                            return Ok(());
                        }
                        Some(false) => {
                            let name = &exec.names[name_idx as usize];
                            return Err(self.type_mismatch_error(
                                &format!("变量“{name}”"),
                                expected,
                                &value,
                                span,
                            ));
                        }
                        None => {
                            let expected_clone = expected.clone();
                            let type_env = slot
                                .type_environment
                                .as_ref()
                                .and_then(Weak::upgrade)
                                .unwrap_or_else(|| current_env.clone());
                            drop(env);
                            let name = &exec.names[name_idx as usize];
                            self.ensure_fast_type_slow(
                                &format!("变量“{name}”"),
                                &expected_clone,
                                &value,
                                &type_env,
                                span,
                            )?;
                            current_env.borrow_mut().slots[ic.slot_idx as usize].value = value;
                            return Ok(());
                        }
                    },
                }
            }
        } else if ic.hops == 1 {
            let parent_opt = {
                let env = current_env.borrow();
                if env.id == ic.env_id && env.version == ic.env_version {
                    env.parent.clone()
                } else {
                    None
                }
            };
            if let Some(parent) = parent_opt {
                let mut parent_mut = parent.borrow_mut();
                if parent_mut.id == ic.parent_id && parent_mut.version == ic.parent_version {
                    let slot = &mut parent_mut.slots[ic.slot_idx as usize];
                    if !slot.mutable {
                        let name = &exec.names[name_idx as usize];
                        return Err(error(span, format!("“{name}”乃定值，不可改写")));
                    }
                    match &slot.fast_type {
                        None => {
                            slot.value = value;
                            return Ok(());
                        }
                        Some(expected) => match expected.fast_matches(&value) {
                            Some(true) => {
                                slot.value = value;
                                return Ok(());
                            }
                            Some(false) => {
                                let name = &exec.names[name_idx as usize];
                                return Err(self.type_mismatch_error(
                                    &format!("变量“{name}”"),
                                    expected,
                                    &value,
                                    span,
                                ));
                            }
                            None => {
                                let expected_clone = expected.clone();
                                let type_env = slot
                                    .type_environment
                                    .as_ref()
                                    .and_then(Weak::upgrade)
                                    .unwrap_or_else(|| parent.clone());
                                drop(parent_mut);
                                let name = &exec.names[name_idx as usize];
                                self.ensure_fast_type_slow(
                                    &format!("变量“{name}”"),
                                    &expected_clone,
                                    &value,
                                    &type_env,
                                    span,
                                )?;
                                parent.borrow_mut().slots[ic.slot_idx as usize].value = value;
                                return Ok(());
                            }
                        },
                    }
                }
            }
        }
        self.store_env_slow(exec, name_idx, ic_cell, current_env, value, span)
    }

    #[cold]
    fn store_env_slow(
        &self,
        exec: &ExecChunk,
        name_idx: u32,
        ic_cell: &Cell<EnvIc>,
        current_env: &EnvRef,
        value: VmValue,
        span: &Span,
    ) -> Result<(), VmError> {
        let name: &str = &exec.names[name_idx as usize];
        let mut current = current_env.clone();
        let mut hops = 0_usize;
        let (root_id, root_version) = {
            let env = current_env.borrow();
            (env.id, env.version)
        };
        loop {
            let found = {
                let env = current.borrow();
                env.values
                    .get(name)
                    .copied()
                    .map(|slot_idx| (slot_idx, env.id, env.version))
            };
            if let Some((slot_idx, target_id, target_version)) = found {
                if hops == 0 {
                    ic_cell.set(EnvIc {
                        env_id: target_id,
                        env_version: target_version,
                        parent_id: 0,
                        parent_version: 0,
                        slot_idx: slot_idx as u32,
                        hops: 0,
                    });
                } else if hops == 1 {
                    ic_cell.set(EnvIc {
                        env_id: root_id,
                        env_version: root_version,
                        parent_id: target_id,
                        parent_version: target_version,
                        slot_idx: slot_idx as u32,
                        hops: 1,
                    });
                }
                let (mutable, fast_type, type_environment) = {
                    let env = current.borrow();
                    let binding = &env.slots[slot_idx];
                    (
                        binding.mutable,
                        binding.fast_type.clone(),
                        binding.type_environment.as_ref().and_then(Weak::upgrade),
                    )
                };
                if !mutable {
                    return Err(error(span, format!("“{name}”乃定值，不可改写")));
                }
                if let Some(expected) = &fast_type {
                    let type_env = type_environment.unwrap_or_else(|| current.clone());
                    self.ensure_fast_type_for_var(name, expected, &value, &type_env, span)?;
                }
                current.borrow_mut().slots[slot_idx].value = value;
                return Ok(());
            }
            let parent = current.borrow().parent.clone();
            let Some(parent) = parent else {
                return Err(error(span, format!("不可改写未定义之名“{name}”")));
            };
            current = parent;
            hops += 1;
        }
    }

    fn resolve_type_link(
        &self,
        environment: EnvRef,
        link: &TypeLink,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let Some(first) = link.source.segments.first() else {
            return Err(error(span, "字节码类型路径不可为空"));
        };
        let mut value = environment
            .borrow()
            .get(first)
            .ok_or_else(|| error(span, format!("类型路径“{link}”的首段“{first}”未定义")))?;
        for segment in link.source.segments.iter().skip(1) {
            let VmValue::Module(module) = value else {
                return Err(error(span, format!("类型路径“{link}”的中间成员不是模块")));
            };
            if !module.module_id.is_valid() {
                return Err(error(
                    span,
                    format!("模块“{}”携带无效规范身份", module.name),
                ));
            }
            if !module.exports.contains(segment) {
                return Err(error(
                    span,
                    format!("模块“{}”未导出“{segment}”（类型路径“{link}”）", module.name),
                ));
            }
            value = module
                .environment
                .borrow()
                .get_local_value(segment)
                .ok_or_else(|| {
                    error(
                        span,
                        format!("模块“{}”未导出“{segment}”（类型路径“{link}”）", module.name),
                    )
                })?;
        }
        if let Some(target) = &link.target {
            let linked = match &value {
                VmValue::Class(class) => &class.type_id,
                VmValue::Protocol(protocol) => &protocol.type_id,
                VmValue::Enum(enum_def) => &enum_def.type_id,
                other => {
                    return Err(error(
                        span,
                        format!(
                            "字节码类型引用“{link}”链接到{}而非类、协或枚",
                            other.type_name()
                        ),
                    ));
                }
            };
            if linked != target {
                return Err(error(
                    span,
                    format!("字节码类型引用“{link}”的规范身份不一致：期望 {target}，实得 {linked}"),
                ));
            }
        }
        Ok(value)
    }

    #[inline]
    fn ensure_fast_type_for_var(
        &self,
        var_name: &str,
        expected: &FastType,
        value: &VmValue,
        environment: &EnvRef,
        span: &Span,
    ) -> Result<(), VmError> {
        match expected.fast_matches(value) {
            Some(true) => Ok(()),
            Some(false) => {
                Err(self.type_mismatch_error(&format!("变量“{var_name}”"), expected, value, span))
            }
            None => self.ensure_fast_type_slow(
                &format!("变量“{var_name}”"),
                expected,
                value,
                environment,
                span,
            ),
        }
    }

    #[inline]
    fn ensure_fast_type_with_subject(
        &self,
        subject: &str,
        expected: &FastType,
        value: &VmValue,
        environment: &EnvRef,
        span: &Span,
    ) -> Result<(), VmError> {
        match expected.fast_matches(value) {
            Some(true) => Ok(()),
            Some(false) => Err(self.type_mismatch_error(subject, expected, value, span)),
            None => self.ensure_fast_type_slow(subject, expected, value, environment, span),
        }
    }

    #[cold]
    fn type_mismatch_error(
        &self,
        subject: &str,
        expected: &FastType,
        value: &VmValue,
        span: &Span,
    ) -> VmError {
        error(
            span,
            format!(
                "{subject}注为{}，不可纳入{}",
                expected.display_expected(),
                value.type_name()
            ),
        )
    }

    #[cold]
    fn ensure_fast_type_slow(
        &self,
        subject: &str,
        expected: &FastType,
        value: &VmValue,
        environment: &EnvRef,
        span: &Span,
    ) -> Result<(), VmError> {
        let FastType::Complex(rt) = expected else {
            return Err(self.type_mismatch_error(subject, expected, value, span));
        };
        if self.value_matches_type(value, rt, environment.clone(), span)? {
            return Ok(());
        }
        Err(error(
            span,
            format!("{subject}注为{rt}，不可纳入{}", value.type_name()),
        ))
    }

    fn value_matches_type(
        &self,
        value: &VmValue,
        expected: &RuntimeType,
        environment: EnvRef,
        span: &Span,
    ) -> Result<bool, VmError> {
        match expected {
            RuntimeType::Union { variants } => {
                for variant in variants {
                    if self.value_matches_type(value, variant, environment.clone(), span)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            RuntimeType::Nullable { inner } => Ok(matches!(value, VmValue::Nil)
                || self.value_matches_type(value, inner, environment, span)?),
            RuntimeType::Function { .. } => Ok(matches!(
                value,
                VmValue::Closure(_)
                    | VmValue::BoundMethod(_, _)
                    | VmValue::BoundEnumMethod(_, _)
                    | VmValue::EnumVariantCtor(_, _)
                    | VmValue::Native(_)
                    | VmValue::Class(_)
            )),
            RuntimeType::Generic { base, arguments } => {
                let Some(base_name) = base.source.single_name() else {
                    return self.matches_object_link(value, base, environment, span);
                };
                match (base_name, value) {
                    ("列" | "只读列", VmValue::List(items)) if arguments.len() == 1 => {
                        for item in items.borrow().iter() {
                            if !self.value_matches_type(
                                item,
                                &arguments[0],
                                environment.clone(),
                                span,
                            )? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    ("可遍", VmValue::List(items)) if arguments.len() == 1 => {
                        for item in items.borrow().iter() {
                            if !self.value_matches_type(
                                item,
                                &arguments[0],
                                environment.clone(),
                                span,
                            )? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    ("可遍", VmValue::Tuple(items)) if arguments.len() == 1 => {
                        for item in items.iter() {
                            if !self.value_matches_type(
                                item,
                                &arguments[0],
                                environment.clone(),
                                span,
                            )? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    ("可遍", VmValue::Map(map)) if arguments.len() == 1 => {
                        for (key, _) in &map.borrow().entries {
                            if !self.value_matches_type(
                                key,
                                &arguments[0],
                                environment.clone(),
                                span,
                            )? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    ("可遍", VmValue::String(_)) if arguments.len() == 1 => self
                        .value_matches_type(
                            &VmValue::String(String::new()),
                            &arguments[0],
                            environment,
                            span,
                        ),
                    ("可遍", VmValue::Iterator(_)) if arguments.len() == 1 => Ok(true),
                    ("可遍", VmValue::Instance(instance)) if arguments.len() == 1 => {
                        Ok(instance.borrow().class.method("遍").is_some())
                    }
                    ("典", VmValue::Map(map)) if arguments.len() == 2 => {
                        for (key, item) in &map.borrow().entries {
                            if !self.value_matches_type(
                                key,
                                &arguments[0],
                                environment.clone(),
                                span,
                            )? || !self.value_matches_type(
                                item,
                                &arguments[1],
                                environment.clone(),
                                span,
                            )? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    ("元", VmValue::Tuple(items)) if arguments.len() == items.len() => {
                        for (item, item_type) in items.iter().zip(arguments) {
                            if !self.value_matches_type(
                                item,
                                item_type,
                                environment.clone(),
                                span,
                            )? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                    ("遍器", VmValue::Iterator(_)) if arguments.len() == 1 => Ok(true),
                    ("任务", VmValue::Task(_)) if arguments.len() == 1 => Ok(true),
                    ("套接字", VmValue::Socket(_)) if arguments.is_empty() => Ok(true),
                    _ if !matches!(
                        base_name,
                        "列" | "只读列" | "可遍" | "典" | "元" | "遍器" | "任务" | "套接字"
                    ) =>
                    {
                        self.matches_object_link(value, base, environment, span)
                    }
                    _ => Ok(false),
                }
            }
            RuntimeType::Named { link } => {
                if let Some(expected) = link.source.single_name()
                    && link.target.is_none()
                {
                    let builtin = match expected {
                        "任意" => Some(true),
                        "整" => Some(matches!(value, VmValue::Int(_))),
                        "浮" => Some(matches!(value, VmValue::Number(_))),
                        "数" => Some(matches!(value, VmValue::Int(_) | VmValue::Number(_))),
                        "文" => Some(matches!(value, VmValue::String(_))),
                        "字节串" => Some(matches!(value, VmValue::Bytes(_))),
                        "理" => Some(matches!(value, VmValue::Bool(_))),
                        "空" => Some(matches!(value, VmValue::Nil)),
                        "法" => Some(matches!(
                            value,
                            VmValue::Closure(_)
                                | VmValue::BoundMethod(_, _)
                                | VmValue::BoundEnumMethod(_, _)
                                | VmValue::EnumVariantCtor(_, _)
                                | VmValue::Native(_)
                                | VmValue::Class(_)
                        )),
                        "类" => Some(matches!(value, VmValue::Class(_))),
                        "协" => Some(matches!(value, VmValue::Protocol(_))),
                        "枚" => Some(matches!(value, VmValue::Enum(_))),
                        "模块" => Some(matches!(value, VmValue::Module(_))),
                        "对象" => Some(matches!(value, VmValue::Instance(_))),
                        "列" | "只读列" => Some(matches!(value, VmValue::List(_))),
                        "可遍" => Some(match value {
                            VmValue::List(_)
                            | VmValue::Tuple(_)
                            | VmValue::Map(_)
                            | VmValue::String(_)
                            | VmValue::Iterator(_) => true,
                            VmValue::Instance(inst) => inst.borrow().class.method("遍").is_some(),
                            _ => false,
                        }),
                        "元" => Some(matches!(value, VmValue::Tuple(_))),
                        "典" => Some(matches!(value, VmValue::Map(_))),
                        "遍器" => Some(matches!(value, VmValue::Iterator(_))),
                        "误" => Some(matches!(value, VmValue::Error(_))),
                        "任务" => Some(matches!(value, VmValue::Task(_))),
                        "套接字" => Some(matches!(value, VmValue::Socket(_))),
                        "原生模块" => Some(matches!(value, VmValue::NativeModuleV2(_))),
                        "原生资源" => Some(matches!(value, VmValue::NativeResource(_))),
                        _ => None,
                    };
                    if let Some(matches) = builtin {
                        return Ok(matches);
                    }
                }
                self.matches_object_link(value, link, environment, span)
            }
        }
    }

    fn matches_object_link(
        &self,
        value: &VmValue,
        link: &TypeLink,
        environment: EnvRef,
        span: &Span,
    ) -> Result<bool, VmError> {
        match self.resolve_type_link(environment, link, span)? {
            VmValue::Class(class) => Ok(matches!(value, VmValue::Instance(instance)
                if instance.borrow().class.is_a(&class.type_id))),
            VmValue::Protocol(protocol) => Ok(matches!(value, VmValue::Instance(instance)
                if instance.borrow().class.is_a(&protocol.type_id))),
            VmValue::Enum(enum_def) => Ok(matches!(value, VmValue::EnumVariant(variant)
                if variant.enum_def.type_id == enum_def.type_id)),
            other => Err(error(
                span,
                format!("类型路径“{link}”指向{}而非类、协或枚", other.type_name()),
            )),
        }
    }

    fn declare_enum(
        &mut self,
        exec: &ExecChunk,
        index: usize,
        environment: &EnvRef,
        span: &Span,
        directory: &Rc<PathBuf>,
    ) -> Result<(), VmError> {
        let prototype: Rc<CompiledEnumPrototype> = exec
            .enums
            .get(index)
            .cloned()
            .ok_or_else(|| error(span, "枚举原型下标越界"))?;
        let mut variants = Vec::with_capacity(prototype.variants.len());
        let mut variant_indices = FastMap::default();
        for (idx, variant) in prototype.variants.iter().enumerate() {
            variant_indices.insert(variant.name.clone(), idx);
            variants.push(VmEnumVariantDef {
                name: variant.name.clone(),
                field_names: variant.field_names.clone(),
                field_types: variant.field_types.clone(),
            });
        }
        let mut methods = FastMap::default();
        for &method_index in &prototype.method_indices {
            let func = exec
                .functions
                .get(method_index)
                .cloned()
                .ok_or_else(|| error(span, "枚举方法原型下标越界"))?;
            let closure = Rc::new(VmClosure {
                function: func.clone(),
                closure: environment.clone(),
                directory: directory.clone(),
            });
            methods.insert(
                func.name.to_string(),
                RuntimeMethod {
                    closure,
                    owner: prototype.type_id.clone(),
                },
            );
        }
        let enum_def = Rc::new(VmEnum {
            type_id: prototype.type_id.clone(),
            variants,
            variant_indices,
            methods,
            type_environment: environment.clone(),
        });
        environment.borrow_mut().insert(
            prototype.type_id.name.clone(),
            Binding {
                value: VmValue::Enum(enum_def),
                mutable: false,
                fast_type: Some(FastType::Enum),
                type_environment: Some(Rc::downgrade(environment)),
            },
        );
        Ok(())
    }

    fn test_enum_variant(
        &self,
        exec: &ExecChunk,
        index: usize,
        environment: &EnvRef,
        span: &Span,
    ) -> Result<bool, VmError> {
        let spec = exec
            .enum_tests
            .get(index)
            .ok_or_else(|| error(span, "枚举匹配规格下标越界"))?;
        let Some(top) = self.stack.last() else {
            return Err(error(span, "值栈为空"));
        };
        let VmValue::EnumVariant(variant) = top else {
            return Ok(false);
        };
        if let Some(link) = &spec.enum_link {
            match self.resolve_type_link(environment.clone(), link, span)? {
                VmValue::Enum(target_enum) => {
                    if variant.enum_def.type_id != target_enum.type_id {
                        return Ok(false);
                    }
                }
                other => {
                    return Err(error(
                        span,
                        format!("类型路径“{link}”指向{}而非枚", other.type_name()),
                    ));
                }
            }
        }
        let Some(vdef) = variant.enum_def.variants.get(variant.variant_index) else {
            return Ok(false);
        };
        Ok(vdef.name == spec.variant.as_ref() && variant.fields.len() == spec.arity)
    }

    fn define_class(
        &mut self,
        exec: &ExecChunk,
        index: usize,
        environment: &EnvRef,
        span: &Span,
        directory: &Rc<PathBuf>,
    ) -> Result<(), VmError> {
        let prototype: Rc<CompiledClassPrototype> = exec
            .classes
            .get(index)
            .cloned()
            .ok_or_else(|| error(span, "类原型下标越界"))?;
        let initial_count = prototype
            .fields
            .iter()
            .filter(|field| field.prototype.initial_slot.is_some())
            .count();
        let initials = self.take(initial_count, span)?;
        let superclass = prototype
            .superclass
            .as_ref()
            .map(
                |link| match self.resolve_type_link(environment.clone(), link, span)? {
                    VmValue::Class(class) => Ok(class),
                    value => Err(error(
                        span,
                        format!("“{link}”为{}，不可作父类", value.type_name()),
                    )),
                },
            )
            .transpose()?;
        let mut protocols = HashSet::new();
        for link in &prototype.protocols {
            match self.resolve_type_link(environment.clone(), link, span)? {
                VmValue::Protocol(protocol) => {
                    protocols.insert(protocol.type_id.clone());
                }
                value => {
                    return Err(error(
                        span,
                        format!("“{link}”为{}，不可作协议", value.type_name()),
                    ));
                }
            }
        }

        let methods = prototype
            .methods
            .iter()
            .map(|method| {
                let closure = Rc::new(VmClosure {
                    function: method.clone(),
                    closure: environment.clone(),
                    directory: directory.clone(),
                });
                (
                    method.name.to_string(),
                    RuntimeMethod {
                        closure,
                        owner: prototype.type_id.clone(),
                    },
                )
            })
            .collect::<FastMap<_, _>>();

        let mut static_values = FastMap::default();
        let mut fields = FastMap::default();
        let mut instance_field_slots = superclass
            .as_ref()
            .map_or_else(FastMap::default, |sc| sc.instance_field_slots.clone());
        let mut instance_field_metas = superclass
            .as_ref()
            .map_or_else(Vec::new, |sc| sc.instance_field_metas.clone());

        for field in &prototype.fields {
            let initial = field
                .prototype
                .initial_slot
                .map(|slot| initials[slot].clone());
            if let Some(value) = &initial {
                self.ensure_fast_type_with_subject(
                    &format!("域“{}”", field.prototype.name),
                    &field.fast_type,
                    value,
                    environment,
                    span,
                )?;
            }
            if field.prototype.is_static {
                if let Some(value) = &initial {
                    static_values.insert(field.prototype.name.clone(), value.clone());
                }
            } else if let Some(&existing_slot) = instance_field_slots.get(&field.prototype.name) {
                let preserved_initial = initial
                    .clone()
                    .or_else(|| instance_field_metas[existing_slot].initial.clone());
                instance_field_metas[existing_slot] = InstanceFieldMeta {
                    visibility: field.prototype.visibility,
                    owner: prototype.type_id.clone(),
                    readonly: field.prototype.readonly,
                    fast_type: field.fast_type.clone(),
                    initial: preserved_initial,
                    type_environment: environment.clone(),
                };
            } else {
                let slot = instance_field_metas.len();
                instance_field_slots.insert(field.prototype.name.clone(), slot);
                instance_field_metas.push(InstanceFieldMeta {
                    visibility: field.prototype.visibility,
                    owner: prototype.type_id.clone(),
                    readonly: field.prototype.readonly,
                    fast_type: field.fast_type.clone(),
                    initial: initial.clone(),
                    type_environment: environment.clone(),
                });
            }
            fields.insert(
                field.prototype.name.clone(),
                RuntimeField {
                    prototype: field.prototype.clone(),
                    fast_type: field.fast_type.clone(),
                    owner: prototype.type_id.clone(),
                    type_environment: environment.clone(),
                },
            );
        }

        let has_instance_fields_cached = !instance_field_metas.is_empty();
        let class = self.alloc_class(VmClass {
            id: NEXT_CLASS_ID.fetch_add(1, AtomicOrdering::Relaxed),
            type_id: prototype.type_id.clone(),
            superclass,
            protocols,
            fields,
            methods,
            static_values: RefCell::new(static_values),
            has_instance_fields_cached,
            instance_field_slots,
            instance_field_metas,
        });
        environment.borrow_mut().insert(
            prototype.type_id.name.clone(),
            Binding {
                value: VmValue::Class(class),
                mutable: false,
                fast_type: Some(FastType::Class),
                type_environment: Some(Rc::downgrade(environment)),
            },
        );
        Ok(())
    }

    fn call_value(
        &mut self,
        callee: VmValue,
        arguments: Vec<VmValue>,
        span: &Span,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        let value = self.call_value_inner(callee, arguments, span, directory)?;
        self.ensure_value_budget_fast(&value, span)?;
        Ok(value)
    }

    fn call_value_inner(
        &mut self,
        callee: VmValue,
        arguments: Vec<VmValue>,
        span: &Span,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        match callee {
            VmValue::Closure(closure) if closure.function.is_async => {
                self.make_task(closure, None, arguments, span, directory)
            }
            VmValue::Closure(closure) => {
                self.call_closure(closure, None, arguments, span, directory)
            }
            VmValue::BoundMethod(closure, instance) if closure.function.is_async => self.make_task(
                closure,
                Some(VmValue::Instance(instance)),
                arguments,
                span,
                directory,
            ),
            VmValue::BoundMethod(closure, instance) => self.call_closure(
                closure,
                Some(VmValue::Instance(instance)),
                arguments,
                span,
                directory,
            ),
            VmValue::BoundEnumMethod(closure, variant) if closure.function.is_async => self
                .make_task(
                    closure,
                    Some(VmValue::EnumVariant(variant)),
                    arguments,
                    span,
                    directory,
                ),
            VmValue::BoundEnumMethod(closure, variant) => self.call_closure(
                closure,
                Some(VmValue::EnumVariant(variant)),
                arguments,
                span,
                directory,
            ),
            VmValue::EnumVariantCtor(enum_def, variant_index) => {
                let Some(vdef) = enum_def.variants.get(variant_index) else {
                    return Err(error(span, "枚举变体下标越界"));
                };
                if arguments.len() != vdef.field_types.len() {
                    return Err(error(
                        span,
                        format!(
                            "“{}.{}”应收 {} 个参数，实得 {} 个",
                            enum_def.type_id.name,
                            vdef.name,
                            vdef.field_types.len(),
                            arguments.len()
                        ),
                    ));
                }
                for (idx, (expected, value)) in
                    vdef.field_types.iter().zip(arguments.iter()).enumerate()
                {
                    let subject = format!(
                        "枚举变体“{}.{}”第 {} 项",
                        enum_def.type_id.name,
                        vdef.name,
                        idx + 1
                    );
                    self.ensure_fast_type_with_subject(
                        &subject,
                        expected,
                        value,
                        &enum_def.type_environment,
                        span,
                    )?;
                }
                Ok(VmValue::EnumVariant(Rc::new(VmEnumVariant {
                    enum_def,
                    variant_index,
                    fields: arguments,
                })))
            }
            VmValue::Native(native) => {
                if arguments.len() != native.arity {
                    return Err(error(
                        span,
                        format!(
                            "“{}”应收 {} 个参数，实得 {} 个",
                            native.name,
                            native.arity,
                            arguments.len()
                        ),
                    ));
                }
                self.call_native(native.kind, &arguments, span, directory)
            }
            VmValue::Class(class) => {
                let field_slots = class.initial_field_slots();
                for value in field_slots.iter().flatten() {
                    self.track_value_tree(value);
                }
                let instance = self.alloc_instance(VmInstance {
                    field_slots,
                    extra_fields: FastMap::default(),
                    class: class.clone(),
                });
                if let Some(initializer) = class.method("初始化") {
                    if initializer.closure.function.is_static {
                        return Err(error(span, "初始化不可为静法"));
                    }
                    if initializer.closure.function.is_async {
                        return Err(error(span, "初始化不可为异法"));
                    }
                    self.call_closure(
                        initializer.closure.clone(),
                        Some(VmValue::Instance(instance.clone())),
                        arguments,
                        span,
                        directory,
                    )?;
                } else if !arguments.is_empty() {
                    return Err(error(
                        span,
                        format!("“{}”应收 0 个参数", class.type_id.name),
                    ));
                }
                Ok(VmValue::Instance(instance))
            }
            value => Err(error(span, format!("{}不可调用", value.type_name()))),
        }
    }

    fn make_task(
        &mut self,
        closure: Rc<VmClosure>,
        receiver: Option<VmValue>,
        arguments: Vec<VmValue>,
        span: &Span,
        _directory: &Path,
    ) -> Result<VmValue, VmError> {
        if !closure.function.accepts_arity(arguments.len()) {
            return Err(error(
                span,
                format!(
                    "“{}”应收 {} 个参数，实得 {} 个",
                    closure.function.name,
                    closure.function.arity_description(),
                    arguments.len()
                ),
            ));
        }
        let directory = closure.directory.clone();
        Ok(self.alloc_task(VmTask {
            state: VmTaskState::Pending {
                closure,
                receiver,
                arguments,
                directory,
            },
        }))
    }

    fn call_closure(
        &mut self,
        closure: Rc<VmClosure>,
        receiver: Option<VmValue>,
        arguments: Vec<VmValue>,
        span: &Span,
        _directory: &Path,
    ) -> Result<VmValue, VmError> {
        let target_depth = self.frames.len();
        self.push_closure_frame(closure, receiver, arguments, span)?;
        let prev_yield = self.fiber_yield_allowed;
        self.fiber_yield_allowed = false;
        let result = self.run_frames_until(target_depth);
        self.fiber_yield_allowed = prev_yield;
        result
    }

    fn push_closure_frame(
        &mut self,
        closure: Rc<VmClosure>,
        receiver: Option<VmValue>,
        mut arguments: Vec<VmValue>,
        span: &Span,
    ) -> Result<(), VmError> {
        let func = &closure.function;
        if !func.accepts_arity(arguments.len()) {
            return Err(error(
                span,
                format!(
                    "“{}”应收 {} 个参数，实得 {} 个",
                    func.name,
                    func.arity_description(),
                    arguments.len()
                ),
            ));
        }
        if func.exec_chunk.format_version != crate::bytecode::BYTECODE_FORMAT_VERSION {
            return Err(error(
                &func.span,
                format!(
                    "不支持字节码格式版本 {}，本运行时仅支持版本 {}",
                    func.exec_chunk.format_version,
                    crate::bytecode::BYTECODE_FORMAT_VERSION
                ),
            ));
        }
        self.resources
            .enter_call()
            .map_err(|message| error(span, message))?;
        let stack_base = self.stack.len();
        let new_local_base = self.locals.len();

        let fixed = func.fixed_arity();
        let provided_fixed = arguments.len().min(fixed);
        for (idx, (param_type, value)) in func
            .param_types
            .iter()
            .take(provided_fixed)
            .zip(arguments.iter())
            .enumerate()
        {
            if let Some(expected) = param_type
                && let Err(err) = self.ensure_fast_type_for_var(
                    &func.param_names[idx],
                    expected,
                    value,
                    &closure.closure,
                    span,
                )
            {
                self.resources.leave_call();
                return Err(err);
            }
        }
        if func.variadic
            && arguments.len() > fixed
            && let Some(elem_type) = &func.variadic_elem_type
        {
            let var_name = &func.param_names[fixed];
            for value in &arguments[fixed..] {
                if let Err(err) = self.ensure_fast_type_with_subject(
                    &format!("变长参数“{var_name}”"),
                    elem_type,
                    value,
                    &closure.closure,
                    span,
                ) {
                    self.resources.leave_call();
                    return Err(err);
                }
            }
        }

        let bound_args = if func.variadic || arguments.len() < func.param_names.len() {
            let mut bound = Vec::with_capacity(func.param_names.len());
            let rest = if arguments.len() > fixed {
                arguments.split_off(fixed)
            } else {
                Vec::new()
            };
            bound.extend(arguments);
            while bound.len() < fixed {
                bound.push(VmValue::MissingArg);
            }
            if func.variadic {
                if let Err(message) = self.resources.check_collection(rest.len()) {
                    self.resources.leave_call();
                    return Err(error(span, message));
                }
                bound.push(self.alloc_list(rest));
            }
            bound
        } else {
            arguments
        };

        let exec_chunk = &func.exec_chunk;
        #[cfg(feature = "full-toolchain")]
        let mut debug_param_slots = 0u16;
        let frame_env =
            if exec_chunk.uses_fast_slots && exec_chunk.has_this_slot == receiver.is_some() {
                let total_slots = exec_chunk.local_meta.len();
                self.locals.reserve(total_slots);
                if let Some(recv) = receiver {
                    self.locals.push(recv);
                }
                let param_count = bound_args.len();
                self.locals.extend(bound_args);
                let filled = usize::from(exec_chunk.has_this_slot) + param_count;
                #[cfg(feature = "full-toolchain")]
                {
                    debug_param_slots = filled.min(usize::from(u16::MAX)) as u16;
                }
                if total_slots > filled {
                    self.locals
                        .resize(new_local_base + total_slots, VmValue::Nil);
                }
                closure.closure.clone()
            } else {
                let environment = self.child_env(closure.closure.clone());
                {
                    let mut env_mut = environment.borrow_mut();
                    if let Some(recv) = receiver {
                        env_mut.insert(
                            "此".into(),
                            Binding {
                                value: recv,
                                mutable: false,
                                fast_type: None,
                                type_environment: None,
                            },
                        );
                    }
                    for ((name, fast_type), value) in func
                        .param_names
                        .iter()
                        .zip(func.param_types.iter())
                        .zip(bound_args)
                    {
                        env_mut.insert(
                            name.to_string(),
                            Binding {
                                value,
                                mutable: true,
                                fast_type: fast_type.clone(),
                                type_environment: Some(Rc::downgrade(&closure.closure)),
                            },
                        );
                    }
                }
                environment
            };

        self.frames.push(CallFrame {
            exec_chunk: exec_chunk.clone(),
            ip: 0,
            stack_base,
            local_base: new_local_base,
            handler_base: self.handlers.len(),
            finally_base: self.finally_completions.len(),
            env_depth: 0,
            current_env: frame_env,
            last: VmValue::Nil,
            pending_error: None,
            name: func.frame_name.clone(),
            span: func.span.clone(),
            call_span: Some(span.clone()),
            directory: closure.directory.clone(),
            owner_class: func.owner_class.clone(),
            return_type: func.return_type.clone(),
            return_subject: Some(func.return_subject.clone()),
            return_env: Some(closure.closure.clone()),
            charged_call_depth: true,
            initializer_instance: None,
            #[cfg(feature = "full-toolchain")]
            debug_param_slots,
            #[cfg(feature = "full-toolchain")]
            debug_last_step: None,
        });
        Ok(())
    }

    #[inline]
    fn get_property_ic(
        &mut self,
        object: VmValue,
        exec: &ExecChunk,
        name_idx: u32,
        ic_idx: u32,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        if let VmValue::Instance(instance) = &object {
            let class_id = instance.borrow().class.id;
            let hit = {
                let ics = exec.prop_ics.borrow();
                let ic = &ics[ic_idx as usize];
                if ic.class_id == class_id && !ic.is_static {
                    match &ic.target {
                        PropIcTarget::InstanceField {
                            slot,
                            visibility,
                            owner,
                            ..
                        } => Some((true, *slot, *visibility, owner.clone(), None)),
                        PropIcTarget::InstanceMethod {
                            closure,
                            visibility,
                            owner,
                        } => Some((false, 0, *visibility, owner.clone(), Some(closure.clone()))),
                        PropIcTarget::Empty => None,
                    }
                } else {
                    None
                }
            };
            if let Some((is_field, slot, visibility, owner, method_closure)) = hit {
                let name = &exec.names[name_idx as usize];
                self.cache_stats.property_hits += 1;
                if visibility != Visibility::Public {
                    self.check_access(visibility, &owner, name, span)?;
                }
                if is_field {
                    if let Some(val) = instance.borrow().field_slots[slot].clone() {
                        return Ok(val);
                    }
                    // Field slot is None (uninitialized); fall back to slow path.
                } else if let Some(closure) = method_closure {
                    return Ok(VmValue::BoundMethod(closure, instance.clone()));
                }
            }
        }
        let name = exec.names[name_idx as usize].clone();
        self.get_property_slow(object, &name, exec, ic_idx, span)
    }

    fn get_property_slow(
        &mut self,
        object: VmValue,
        name: &str,
        exec: &ExecChunk,
        ic_idx: u32,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        match object {
            VmValue::Instance(instance) => {
                let class = instance.borrow().class.clone();
                self.touch_property_cache(&class, name, false);
                if let Some(&slot) = class.instance_field_slots.get(name) {
                    let meta = &class.instance_field_metas[slot];
                    self.check_access(meta.visibility, &meta.owner, name, span)?;
                    {
                        let mut ics = exec.prop_ics.borrow_mut();
                        ics[ic_idx as usize] = PropIc {
                            class_id: class.id,
                            is_static: false,
                            target: PropIcTarget::InstanceField {
                                slot,
                                visibility: meta.visibility,
                                owner: meta.owner.clone(),
                                readonly: meta.readonly,
                                fast_type: meta.fast_type.clone(),
                                type_environment: meta.type_environment.clone(),
                            },
                        };
                    }
                    if let Some(value) = instance.borrow().field_slots[slot].clone() {
                        return Ok(value);
                    }
                } else {
                    if let Some(field) = class.field(name) {
                        self.check_access(field.prototype.visibility, &field.owner, name, span)?;
                    }
                    if let Some(value) = instance.borrow().extra_fields.get(name).cloned() {
                        return Ok(value);
                    }
                }
                let method = class
                    .method(name)
                    .ok_or_else(|| error(span, format!("实例无成员“{name}”")))?;
                if method.closure.function.is_static {
                    return Err(error(span, format!("“{name}”乃静法")));
                }
                self.check_access(
                    method.closure.function.visibility,
                    &method.owner,
                    name,
                    span,
                )?;
                if class.has_instance_fields_cached
                    && !class.instance_field_slots.contains_key(name)
                {
                    let mut ics = exec.prop_ics.borrow_mut();
                    ics[ic_idx as usize] = PropIc {
                        class_id: class.id,
                        is_static: false,
                        target: PropIcTarget::InstanceMethod {
                            closure: method.closure.clone(),
                            visibility: method.closure.function.visibility,
                            owner: method.owner.clone(),
                        },
                    };
                }
                Ok(VmValue::BoundMethod(method.closure.clone(), instance))
            }
            VmValue::Class(class) => {
                self.touch_property_cache(&class, name, true);
                if let Some(field) = class.field(name).filter(|field| field.prototype.is_static) {
                    self.check_access(field.prototype.visibility, &field.owner, name, span)?;
                    return class
                        .static_storage(name)
                        .and_then(|storage| storage.borrow().get(name).cloned())
                        .ok_or_else(|| error(span, format!("静域“{name}”尚未赋值")));
                }
                let method = class
                    .method(name)
                    .filter(|method| method.closure.function.is_static)
                    .ok_or_else(|| {
                        error(span, format!("类“{}”无静成员“{name}”", class.type_id.name))
                    })?;
                self.check_access(
                    method.closure.function.visibility,
                    &method.owner,
                    name,
                    span,
                )?;
                Ok(VmValue::Closure(method.closure.clone()))
            }
            VmValue::Enum(enum_def) => {
                if let Some(&variant_index) = enum_def.variant_indices.get(name) {
                    if enum_def.variants[variant_index].field_types.is_empty() {
                        return Ok(VmValue::EnumVariant(Rc::new(VmEnumVariant {
                            enum_def,
                            variant_index,
                            fields: Vec::new(),
                        })));
                    }
                    return Ok(VmValue::EnumVariantCtor(enum_def, variant_index));
                }
                let method = enum_def
                    .methods
                    .get(name)
                    .filter(|method| method.closure.function.is_static)
                    .ok_or_else(|| {
                        error(
                            span,
                            format!("枚“{}”无变体或静法“{name}”", enum_def.type_id.name),
                        )
                    })?;
                self.check_access(
                    method.closure.function.visibility,
                    &method.owner,
                    name,
                    span,
                )?;
                Ok(VmValue::Closure(method.closure.clone()))
            }
            VmValue::EnumVariant(variant) => {
                let method = variant.enum_def.methods.get(name).ok_or_else(|| {
                    error(
                        span,
                        format!("枚“{}”无成员法“{name}”", variant.enum_def.type_id.name),
                    )
                })?;
                if method.closure.function.is_static {
                    return Err(error(span, format!("“{name}”乃静法")));
                }
                self.check_access(
                    method.closure.function.visibility,
                    &method.owner,
                    name,
                    span,
                )?;
                Ok(VmValue::BoundEnumMethod(method.closure.clone(), variant))
            }
            VmValue::Module(module) => {
                if !module.exports.contains(name) {
                    return Err(error(span, format!("模块“{}”未导出“{name}”", module.name)));
                }
                let value = module.environment.borrow().get_local_value(name);
                value.ok_or_else(|| error(span, format!("模块“{}”未导出“{name}”", module.name)))
            }
            VmValue::Error(value) => match name {
                "代码" => Ok(VmValue::String(value.code.into())),
                "类别" => Ok(VmValue::String(value.category.clone())),
                "消息" => Ok(VmValue::String(value.message.clone())),
                "踪迹" => Ok(VmValue::List(Rc::new(RefCell::new(
                    value.frames.iter().cloned().map(VmValue::String).collect(),
                )))),
                "位置" => Ok(VmValue::String(value.span.to_string())),
                _ => Err(error(span, format!("误值无成员“{name}”"))),
            },
            value => Err(error(
                span,
                format!("{}无可访问之成员“{name}”", value.type_name()),
            )),
        }
    }

    fn get_super(
        &self,
        environment: &EnvRef,
        this_slot: Option<&VmValue>,
        name: &str,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let owner = self
            .frames
            .last()
            .and_then(|frame| frame.owner_class.as_ref())
            .ok_or_else(|| error(span, "“父”只可用于类之法内"))?;
        let instance = this_slot
            .cloned()
            .or_else(|| environment.borrow().get("此"))
            .ok_or_else(|| error(span, "“父”只可用于实例法"))?;
        let VmValue::Instance(instance) = instance else {
            return Err(error(span, "“父”只可用于实例法"));
        };
        let parent = instance
            .borrow()
            .class
            .superclass_of(owner)
            .ok_or_else(|| error(span, format!("类“{owner}”没有父类")))?;
        let method = parent
            .method(name)
            .ok_or_else(|| error(span, format!("父类“{}”无方法“{name}”", parent.type_id.name)))?;
        if method.closure.function.is_static {
            return Err(error(
                span,
                format!("父类方法“{name}”乃静法，不可绑定此实例"),
            ));
        }
        if method.closure.function.visibility == Visibility::Private && &method.owner != owner {
            return Err(error(span, format!("父类私法“{name}”不可由子类调用")));
        }
        Ok(VmValue::BoundMethod(method.closure.clone(), instance))
    }

    fn set_index(
        &mut self,
        object: VmValue,
        index: VmValue,
        value: VmValue,
        span: &Span,
    ) -> Result<(), VmError> {
        match object {
            VmValue::List(items) => {
                let index = list_index(&index, span)?;
                let mut items = items.borrow_mut();
                let slot = items
                    .get_mut(index)
                    .ok_or_else(|| error(span, format!("列下标 {index} 超出范围")))?;
                *slot = value;
                Ok(())
            }
            VmValue::Map(map) => {
                let adds_key = !map.borrow().contains_key(&index);
                if adds_key {
                    self.resources
                        .check_collection(map.borrow().entries.len().saturating_add(1))
                        .map_err(|message| error(span, message))?;
                }
                map_insert(&mut map.borrow_mut(), index, value, span)
            }
            value => Err(error(span, format!("{}不可用下标改写", value.type_name()))),
        }
    }

    #[inline]
    fn ensure_value_budget_fast(&self, value: &VmValue, span: &Span) -> Result<(), VmError> {
        if matches!(
            value,
            VmValue::List(_)
                | VmValue::Tuple(_)
                | VmValue::Map(_)
                | VmValue::Bytes(_)
                | VmValue::EnumVariant(_)
        ) {
            self.ensure_value_budget(value, span)
        } else {
            Ok(())
        }
    }

    fn ensure_value_budget(&self, value: &VmValue, span: &Span) -> Result<(), VmError> {
        self.ensure_value_budget_inner(value, span, &mut HashSet::new())
    }

    fn ensure_value_budget_inner(
        &self,
        value: &VmValue,
        span: &Span,
        visited: &mut HashSet<usize>,
    ) -> Result<(), VmError> {
        match value {
            VmValue::List(items) => {
                if !visited.insert(Rc::as_ptr(items) as usize) {
                    return Ok(());
                }
                let items = items.borrow();
                self.resources
                    .check_collection(items.len())
                    .map_err(|message| error(span, message))?;
                for item in items.iter() {
                    self.ensure_value_budget_inner(item, span, visited)?;
                }
            }
            VmValue::Tuple(items) => {
                if !visited.insert(Rc::as_ptr(items) as usize) {
                    return Ok(());
                }
                self.resources
                    .check_collection(items.len())
                    .map_err(|message| error(span, message))?;
                for item in items.iter() {
                    self.ensure_value_budget_inner(item, span, visited)?;
                }
            }
            VmValue::EnumVariant(variant) => {
                if !visited.insert(Rc::as_ptr(variant) as usize) {
                    return Ok(());
                }
                for field in &variant.fields {
                    self.ensure_value_budget_inner(field, span, visited)?;
                }
            }
            VmValue::Map(map) => {
                if !visited.insert(Rc::as_ptr(map) as usize) {
                    return Ok(());
                }
                let map = map.borrow();
                self.resources
                    .check_collection(map.entries.len())
                    .map_err(|message| error(span, message))?;
                for (key, item) in &map.entries {
                    self.ensure_value_budget_inner(key, span, visited)?;
                    self.ensure_value_budget_inner(item, span, visited)?;
                }
            }
            VmValue::Bytes(bytes)
                if bytes.len() as u64 > self.resources.host_limits().max_byte_value_bytes() =>
            {
                return Err(bytes_error(
                    span,
                    "BYTES_LIMIT",
                    format!(
                        "字节串不得超过宿主 {} 字节上限",
                        self.resources.host_limits().max_byte_value_bytes()
                    ),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    #[inline]
    fn set_property_ic(
        &mut self,
        object: VmValue,
        exec: &ExecChunk,
        name_idx: u32,
        ic_idx: u32,
        value: VmValue,
        span: &Span,
    ) -> Result<(), VmError> {
        if let VmValue::Instance(instance) = &object {
            let class_id = instance.borrow().class.id;
            let hit = {
                let ics = exec.prop_ics.borrow();
                let ic = &ics[ic_idx as usize];
                if ic.class_id == class_id && !ic.is_static {
                    if let PropIcTarget::InstanceField {
                        slot,
                        visibility,
                        owner,
                        readonly,
                        fast_type,
                        type_environment,
                    } = &ic.target
                    {
                        Some((
                            *slot,
                            *visibility,
                            owner.clone(),
                            *readonly,
                            fast_type.clone(),
                            type_environment.clone(),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((slot, visibility, owner, readonly, fast_type, type_env)) = hit {
                let name = &exec.names[name_idx as usize];
                self.cache_stats.property_hits += 1;
                if visibility != Visibility::Public {
                    self.check_access(visibility, &owner, name, span)?;
                }
                if readonly && instance.borrow().field_slots[slot].is_some() {
                    return Err(error(span, format!("只读域“{name}”不可再次改写")));
                }
                match fast_type.fast_matches(&value) {
                    Some(true) => {
                        instance.borrow_mut().field_slots[slot] = Some(value);
                        return Ok(());
                    }
                    Some(false) => {
                        return Err(self.type_mismatch_error(
                            &format!("域“{name}”"),
                            &fast_type,
                            &value,
                            span,
                        ));
                    }
                    None => {
                        self.ensure_fast_type_slow(
                            &format!("域“{name}”"),
                            &fast_type,
                            &value,
                            &type_env,
                            span,
                        )?;
                        instance.borrow_mut().field_slots[slot] = Some(value);
                        return Ok(());
                    }
                }
            }
        }
        let name = exec.names[name_idx as usize].clone();
        self.set_property_slow(object, &name, exec, ic_idx, value, span)
    }

    fn set_property_slow(
        &mut self,
        object: VmValue,
        name: &str,
        exec: &ExecChunk,
        ic_idx: u32,
        value: VmValue,
        span: &Span,
    ) -> Result<(), VmError> {
        match object {
            VmValue::Instance(instance) => {
                let class = instance.borrow().class.clone();
                self.touch_property_cache(&class, name, false);
                if let Some(&slot) = class.instance_field_slots.get(name) {
                    let meta = &class.instance_field_metas[slot];
                    self.check_access(meta.visibility, &meta.owner, name, span)?;
                    if meta.readonly && instance.borrow().field_slots[slot].is_some() {
                        return Err(error(span, format!("只读域“{name}”不可再次改写")));
                    }
                    self.ensure_fast_type_with_subject(
                        &format!("域“{name}”"),
                        &meta.fast_type,
                        &value,
                        &meta.type_environment,
                        span,
                    )?;
                    {
                        let mut ics = exec.prop_ics.borrow_mut();
                        ics[ic_idx as usize] = PropIc {
                            class_id: class.id,
                            is_static: false,
                            target: PropIcTarget::InstanceField {
                                slot,
                                visibility: meta.visibility,
                                owner: meta.owner.clone(),
                                readonly: meta.readonly,
                                fast_type: meta.fast_type.clone(),
                                type_environment: meta.type_environment.clone(),
                            },
                        };
                    }
                    instance.borrow_mut().field_slots[slot] = Some(value);
                    return Ok(());
                }
                if let Some(field) = class.field(name) {
                    if field.prototype.is_static {
                        return Err(error(span, format!("“{name}”乃静域")));
                    }
                } else if class.has_instance_fields() {
                    return Err(error(
                        span,
                        format!("类“{}”未声明域“{name}”", class.type_id.name),
                    ));
                }
                instance
                    .borrow_mut()
                    .extra_fields
                    .insert(name.into(), value);
                Ok(())
            }
            VmValue::Class(class) => {
                self.touch_property_cache(&class, name, true);
                let field = class
                    .field(name)
                    .filter(|field| field.prototype.is_static)
                    .ok_or_else(|| {
                        error(span, format!("类“{}”无静域“{name}”", class.type_id.name))
                    })?;
                self.check_access(field.prototype.visibility, &field.owner, name, span)?;
                let storage = class
                    .static_storage(name)
                    .expect("static field has storage");
                if field.prototype.readonly && storage.borrow().contains_key(name) {
                    return Err(error(span, format!("只读静域“{name}”不可再次改写")));
                }
                self.ensure_fast_type_with_subject(
                    &format!("静域“{name}”"),
                    &field.fast_type,
                    &value,
                    &field.type_environment,
                    span,
                )?;
                storage.borrow_mut().insert(name.into(), value);
                Ok(())
            }
            value => Err(error(
                span,
                format!("{}不可拥有字段“{name}”", value.type_name()),
            )),
        }
    }

    #[inline]
    fn check_access(
        &self,
        visibility: Visibility,
        owner: &TypeId,
        name: &str,
        span: &Span,
    ) -> Result<(), VmError> {
        if visibility == Visibility::Public
            || self
                .frames
                .last()
                .and_then(|frame| frame.owner_class.as_ref())
                == Some(owner)
        {
            Ok(())
        } else {
            Err(error(span, format!("私成员“{name}”不可从类外访问")))
        }
    }

    fn touch_property_cache(&mut self, class: &Rc<VmClass>, name: &str, is_static: bool) {
        let key = (class.id, name.into(), is_static);
        if self.property_cache.insert(key) {
            self.cache_stats.property_misses += 1;
        } else {
            self.cache_stats.property_hits += 1;
        }
    }

    fn make_iterator(
        &mut self,
        value: VmValue,
        span: &Span,
        directory: &Path,
    ) -> Result<Rc<RefCell<VmIterator>>, VmError> {
        let iterator = match value {
            VmValue::Iterator(iterator) => return Ok(iterator),
            VmValue::List(values) => VmIterator::Values {
                values: values.borrow().clone(),
                index: 0,
            },
            VmValue::Tuple(values) => VmIterator::Values {
                values: values.as_ref().clone(),
                index: 0,
            },
            VmValue::String(text) => VmIterator::Values {
                values: text
                    .chars()
                    .map(|character| VmValue::String(character.to_string()))
                    .collect(),
                index: 0,
            },
            VmValue::Map(map) => VmIterator::Values {
                values: map
                    .borrow()
                    .entries
                    .iter()
                    .map(|(key, _)| key.clone())
                    .collect(),
                index: 0,
            },
            VmValue::Instance(instance) => {
                let start = instance
                    .borrow()
                    .class
                    .method("遍始")
                    .map(|method| method.closure.clone());
                if let Some(start) = start {
                    let started = self.call_closure(
                        start,
                        Some(VmValue::Instance(instance.clone())),
                        Vec::new(),
                        span,
                        directory,
                    )?;
                    if !matches!(&started, VmValue::Instance(value) if Rc::ptr_eq(value, &instance))
                    {
                        return self.make_iterator(started, span, directory);
                    }
                }
                if instance.borrow().class.method("遍次").is_none() {
                    return Err(error(span, "对象未实现“遍次”"));
                }
                VmIterator::Object(instance)
            }
            value => return Err(error(span, format!("{}不可遍历", value.type_name()))),
        };
        Ok(self.alloc_iterator(iterator))
    }

    fn next_iterator(
        &mut self,
        iterator: &Rc<RefCell<VmIterator>>,
        span: &Span,
        directory: &Path,
    ) -> Result<Option<VmValue>, VmError> {
        match &mut *iterator.borrow_mut() {
            VmIterator::Values { values, index } => {
                let value = values.get(*index).cloned();
                *index += usize::from(value.is_some());
                Ok(value)
            }
            VmIterator::Range { current, end, step } => {
                let valid = if *step > 0.0 {
                    *current < *end
                } else {
                    *current > *end
                };
                if !valid {
                    return Ok(None);
                }
                let value = *current;
                *current += *step;
                Ok(Some(VmValue::Number(value)))
            }
            VmIterator::IntRange {
                current,
                end,
                step,
                exhausted,
            } => {
                if *exhausted {
                    return Ok(None);
                }
                let valid = if *step > 0 {
                    *current < *end
                } else {
                    *current > *end
                };
                if !valid {
                    *exhausted = true;
                    return Ok(None);
                }
                let value = *current;
                match current.checked_add(*step) {
                    Some(next) => *current = next,
                    None => *exhausted = true,
                }
                Ok(Some(VmValue::Int(value)))
            }
            VmIterator::Object(instance) => {
                let method = instance
                    .borrow()
                    .class
                    .method("遍次")
                    .map(|method| method.closure.clone())
                    .ok_or_else(|| error(span, "对象未实现“遍次”"))?;
                let value = self.call_closure(
                    method,
                    Some(VmValue::Instance(instance.clone())),
                    Vec::new(),
                    span,
                    directory,
                )?;
                parse_iterator_result(value, span)
            }
            VmIterator::Mapped { source, mapper } => self
                .next_iterator(source, span, directory)?
                .map(|value| self.call_value(mapper.clone(), vec![value], span, directory))
                .transpose(),
            VmIterator::Filtered { source, predicate } => loop {
                let Some(value) = self.next_iterator(source, span, directory)? else {
                    return Ok(None);
                };
                if self
                    .call_value(predicate.clone(), vec![value.clone()], span, directory)?
                    .truthy()
                {
                    return Ok(Some(value));
                }
            },
        }
    }

    fn call_native(
        &mut self,
        kind: NativeKind,
        arguments: &[VmValue],
        span: &Span,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        match kind {
            NativeKind::Clock => Ok(VmValue::Number(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| error(span, "无法取得时刻"))?
                    .as_secs_f64(),
            )),
            NativeKind::Length => match &arguments[0] {
                VmValue::String(value) => Ok(VmValue::Int(string_char_len(value) as i64)),
                VmValue::Bytes(value) => Ok(VmValue::Int(value.len() as i64)),
                VmValue::List(value) => Ok(VmValue::Int(value.borrow().len() as i64)),
                VmValue::Tuple(value) => Ok(VmValue::Int(value.len() as i64)),
                VmValue::Map(value) => Ok(VmValue::Int(value.borrow().entries.len() as i64)),
                value => Err(error(span, format!("“长度”不适用于{}", value.type_name()))),
            },
            NativeKind::Type => Ok(VmValue::String(arguments[0].type_name())),
            NativeKind::ToInt => convert_to_int(&arguments[0], span).map(VmValue::Int),
            NativeKind::ToFloat => convert_to_float(&arguments[0], span).map(VmValue::Number),
            NativeKind::Append => match &arguments[0] {
                VmValue::List(value) => {
                    self.resources
                        .check_collection(value.borrow().len().saturating_add(1))
                        .map_err(|message| error(span, message))?;
                    value.borrow_mut().push(arguments[1].clone());
                    Ok(arguments[0].clone())
                }
                value => Err(error(span, format!("“追加”不适用于{}", value.type_name()))),
            },
            NativeKind::Pop => match &arguments[0] {
                VmValue::List(value) => value
                    .borrow_mut()
                    .pop()
                    .ok_or_else(|| error(span, "不可从空列弹出")),
                value => Err(error(span, format!("“弹出”不适用于{}", value.type_name()))),
            },
            NativeKind::HasKey => match &arguments[0] {
                VmValue::Map(value) => {
                    Ok(VmValue::Bool(value.borrow().contains_key(&arguments[1])))
                }
                value => Err(error(span, format!("“有键”不适用于{}", value.type_name()))),
            },
            NativeKind::Insert => match &arguments[0] {
                VmValue::List(value) => {
                    let index = list_index(&arguments[1], span)?;
                    if index > value.borrow().len() {
                        return Err(error(span, format!("列下标 {index} 超出可插入范围")));
                    }
                    self.resources
                        .check_collection(value.borrow().len().saturating_add(1))
                        .map_err(|message| error(span, message))?;
                    value.borrow_mut().insert(index, arguments[2].clone());
                    Ok(arguments[0].clone())
                }
                value => Err(error(span, format!("“插入”不适用于{}", value.type_name()))),
            },
            NativeKind::Remove => match &arguments[0] {
                VmValue::List(value) => {
                    let index = list_index(&arguments[1], span)?;
                    if index >= value.borrow().len() {
                        return Err(error(span, format!("列下标 {index} 超出范围")));
                    }
                    Ok(value.borrow_mut().remove(index))
                }
                value => Err(error(span, format!("“删除”不适用于{}", value.type_name()))),
            },
            NativeKind::Keys | NativeKind::Values => match &arguments[0] {
                VmValue::Map(value) => {
                    let take_keys = matches!(kind, NativeKind::Keys);
                    let items = value
                        .borrow()
                        .entries
                        .iter()
                        .map(|(key, value)| {
                            if take_keys {
                                key.clone()
                            } else {
                                value.clone()
                            }
                        })
                        .collect();
                    Ok(self.alloc_list(items))
                }
                value => Err(error(span, format!("典原语不适用于{}", value.type_name()))),
            },
            NativeKind::Iterator => Ok(VmValue::Iterator(self.make_iterator(
                arguments[0].clone(),
                span,
                directory,
            )?)),
            NativeKind::Next => {
                let VmValue::Iterator(iterator) = &arguments[0] else {
                    return Err(error(span, "“续”须收遍器"));
                };
                let result = iterator_result(self.next_iterator(iterator, span, directory)?);
                self.track_value_tree(&result);
                Ok(result)
            }
            NativeKind::Range | NativeKind::SteppedRange => {
                if let (VmValue::Int(start), VmValue::Int(end)) = (&arguments[0], &arguments[1]) {
                    let int_step = if matches!(kind, NativeKind::SteppedRange) {
                        match &arguments[2] {
                            VmValue::Int(step) => Some(*step),
                            _ => None,
                        }
                    } else {
                        Some(1)
                    };
                    if let Some(step) = int_step {
                        if step == 0 {
                            return Err(error(span, "范围步长不可为零"));
                        }
                        return Ok(VmValue::Iterator(self.alloc_iterator(
                            VmIterator::IntRange {
                                current: *start,
                                end: *end,
                                step,
                                exhausted: false,
                            },
                        )));
                    }
                }
                let start = number(&arguments[0], span)?;
                let end = number(&arguments[1], span)?;
                let step = if matches!(kind, NativeKind::SteppedRange) {
                    number(&arguments[2], span)?
                } else {
                    1.0
                };
                if step == 0.0 {
                    return Err(error(span, "范围步长不可为零"));
                }
                Ok(VmValue::Iterator(self.alloc_iterator(VmIterator::Range {
                    current: start,
                    end,
                    step,
                })))
            }
            NativeKind::Map | NativeKind::Filter => {
                ensure_callable(&arguments[1], span)?;
                let source = self.make_iterator(arguments[0].clone(), span, directory)?;
                let iterator = if matches!(kind, NativeKind::Map) {
                    VmIterator::Mapped {
                        source,
                        mapper: arguments[1].clone(),
                    }
                } else {
                    VmIterator::Filtered {
                        source,
                        predicate: arguments[1].clone(),
                    }
                };
                Ok(VmValue::Iterator(self.alloc_iterator(iterator)))
            }
            NativeKind::Fold => {
                ensure_callable(&arguments[2], span)?;
                let iterator = self.make_iterator(arguments[0].clone(), span, directory)?;
                let mut value = arguments[1].clone();
                while let Some(item) = self.next_iterator(&iterator, span, directory)? {
                    value =
                        self.call_value(arguments[2].clone(), vec![value, item], span, directory)?;
                }
                Ok(value)
            }
            NativeKind::Sort | NativeKind::Reverse => {
                let iterator = self.make_iterator(arguments[0].clone(), span, directory)?;
                let mut values = Vec::new();
                while let Some(value) = self.next_iterator(&iterator, span, directory)? {
                    values.push(value);
                }
                if matches!(kind, NativeKind::Sort) {
                    values.sort_by(compare_values_for_sort);
                } else {
                    values.reverse();
                }
                Ok(self.alloc_list(values))
            }
            NativeKind::SortBy => {
                ensure_callable(&arguments[1], span)?;
                let iterator = self.make_iterator(arguments[0].clone(), span, directory)?;
                let mut keyed = Vec::new();
                while let Some(value) = self.next_iterator(&iterator, span, directory)? {
                    let key = self.call_value(
                        arguments[1].clone(),
                        vec![value.clone()],
                        span,
                        directory,
                    )?;
                    keyed.push((key, value));
                }
                keyed.sort_by(|(left, _), (right, _)| compare_values_for_sort(left, right));
                let sorted = keyed.into_iter().map(|(_, value)| value).collect();
                Ok(self.alloc_list(sorted))
            }
            NativeKind::Contains => {
                let iterator = self.make_iterator(arguments[0].clone(), span, directory)?;
                while let Some(value) = self.next_iterator(&iterator, span, directory)? {
                    if values_equal(&value, &arguments[1]) {
                        return Ok(VmValue::Bool(true));
                    }
                }
                Ok(VmValue::Bool(false))
            }
            NativeKind::Find => {
                ensure_callable(&arguments[1], span)?;
                let iterator = self.make_iterator(arguments[0].clone(), span, directory)?;
                while let Some(value) = self.next_iterator(&iterator, span, directory)? {
                    if self
                        .call_value(arguments[1].clone(), vec![value.clone()], span, directory)?
                        .truthy()
                    {
                        return Ok(iterator_result(Some(value)));
                    }
                }
                Ok(iterator_result(None))
            }
            NativeKind::Abs => Ok(VmValue::Number(number(&arguments[0], span)?.abs())),
            NativeKind::Sqrt => {
                let value = number(&arguments[0], span)?;
                if value < 0.0 {
                    return Err(error(span, "负数不可求实平方根"));
                }
                Ok(VmValue::Number(value.sqrt()))
            }
            NativeKind::Pow => Ok(VmValue::Number(
                number(&arguments[0], span)?.powf(number(&arguments[1], span)?),
            )),
            NativeKind::CancelTask => {
                let VmValue::Task(task) = &arguments[0] else {
                    return Err(error(
                        span,
                        format!("“取消”须收任务，不可收{}", arguments[0].type_name()),
                    ));
                };
                let mut task = task.borrow_mut();
                let cancelled = matches!(task.state, VmTaskState::Pending { .. });
                if cancelled {
                    task.state = VmTaskState::Cancelled;
                }
                Ok(VmValue::Bool(cancelled))
            }
            NativeKind::TaskStatus => {
                let VmValue::Task(task) = &arguments[0] else {
                    return Err(error(
                        span,
                        format!("“任务状态”须收任务，不可收{}", arguments[0].type_name()),
                    ));
                };
                Ok(VmValue::String(task.borrow().status().into()))
            }
            NativeKind::JoinTasks => self.join_tasks(&arguments[0], span),
            NativeKind::Standard(function) => {
                self.call_standard_native(function, arguments, span, directory)
            }
        }
    }

    fn await_task(&mut self, task: &Rc<RefCell<VmTask>>, span: &Span) -> Result<VmValue, VmError> {
        let state = std::mem::replace(&mut task.borrow_mut().state, VmTaskState::Running);
        match state {
            VmTaskState::Pending {
                closure,
                receiver,
                arguments,
                directory,
            } => match self.call_closure(closure, receiver, arguments, span, &directory) {
                Ok(value) => {
                    task.borrow_mut().state = VmTaskState::Completed(value.clone());
                    Ok(value)
                }
                Err(runtime_error) => {
                    task.borrow_mut().state = VmTaskState::Failed(runtime_error.clone());
                    Err(runtime_error)
                }
            },
            VmTaskState::Completed(value) => {
                task.borrow_mut().state = VmTaskState::Completed(value.clone());
                Ok(value)
            }
            VmTaskState::Failed(runtime_error) => {
                task.borrow_mut().state = VmTaskState::Failed(runtime_error.clone());
                Err(runtime_error)
            }
            VmTaskState::Cancelled => {
                task.borrow_mut().state = VmTaskState::Cancelled;
                Err(error(span, "任务已取消，不可等候"))
            }
            VmTaskState::Running => {
                task.borrow_mut().state = VmTaskState::Running;
                Err(error(span, "任务正在运行，不可自相等候"))
            }
        }
    }

    fn suspend_fiber(
        &mut self,
        suspension: FiberSuspension,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        self.pending_suspension = Some(suspension);
        Err(error(span, "__FIBER_YIELD__"))
    }

    #[cfg(not(target_family = "wasm"))]
    fn spawn_fiber_background<F>(&mut self, span: &Span, work: F) -> Result<VmValue, VmError>
    where
        F: FnOnce() -> BackgroundOpResult + Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = self.fiber_wake.clone();
        std::thread::spawn(move || {
            let outcome = work();
            let _ = tx.send(outcome);
            if let Some(wake) = wake {
                let (lock, cvar) = &*wake;
                let mut seq = lock.lock().expect("fiber wake mutex");
                *seq = seq.wrapping_add(1);
                cvar.notify_all();
            }
        });
        self.suspend_fiber(
            FiberSuspension::BackgroundOp {
                rx,
                span: span.clone(),
            },
            span,
        )
    }

    #[cfg(not(target_family = "wasm"))]
    fn decode_background_result(
        &mut self,
        result: BackgroundOpResult,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let value = match result {
            BackgroundOpResult::Process(res) => {
                let output = res.map_err(|message| error(span, message))?;
                vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(output.status))),
                    ("成功", VmValue::Bool(output.success)),
                    ("标准输出", VmValue::String(output.stdout)),
                    ("标准错误", VmValue::String(output.stderr)),
                ])
            }
            BackgroundOpResult::HttpText(res) => {
                let response = res.map_err(|source| network_error(span, source))?;
                let headers = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    response
                        .headers
                        .into_iter()
                        .map(|(name, value)| (VmValue::String(name), VmValue::String(value)))
                        .collect(),
                ))));
                VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(vec![
                    (
                        VmValue::String("状态".into()),
                        VmValue::Number(f64::from(response.status)),
                    ),
                    (
                        VmValue::String("地址".into()),
                        VmValue::String(response.url),
                    ),
                    (VmValue::String("首部".into()), headers),
                    (
                        VmValue::String("正文".into()),
                        VmValue::String(response.body),
                    ),
                ]))))
            }
            BackgroundOpResult::HttpBytes(res) => {
                let response = res.map_err(|source| network_error(span, source))?;
                let headers = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    response
                        .headers
                        .into_iter()
                        .map(|(name, value)| (VmValue::String(name), VmValue::String(value)))
                        .collect(),
                ))));
                vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(response.status))),
                    ("地址", VmValue::String(response.url)),
                    ("首部", headers),
                    ("正文", VmValue::Bytes(Rc::new(response.body))),
                ])
            }
            BackgroundOpResult::HttpDownload(res) => {
                let downloaded = res.map_err(|source| network_error(span, source))?;
                let headers = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    downloaded
                        .headers
                        .into_iter()
                        .map(|(name, value)| (VmValue::String(name), VmValue::String(value)))
                        .collect(),
                ))));
                vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(downloaded.status))),
                    ("地址", VmValue::String(downloaded.url)),
                    ("字节数", VmValue::Number(downloaded.bytes as f64)),
                    ("首部", headers),
                ])
            }
            BackgroundOpResult::TcpConnect(res) => {
                let socket = res.map_err(|source| socket_error(span, source))?;
                VmValue::Socket(Rc::new(RefCell::new(socket)))
            }
        };
        self.track_value_tree(&value);
        Ok(value)
    }

    fn resume_fiber_with_error(&mut self, runtime_error: VmError) -> Result<VmValue, VmError> {
        let mut exec = self.frames.last().expect("active frame").exec_chunk.clone();
        let mut ip = self.frames.last().expect("active frame").ip;
        let mut local_base = self.frames.last().expect("active frame").local_base;
        let mut current_env = self
            .frames
            .last()
            .expect("active frame")
            .current_env
            .clone();
        let mut last = std::mem::replace(
            &mut self.frames.last_mut().expect("active frame").last,
            VmValue::Nil,
        );
        let mut pending_error = self
            .frames
            .last_mut()
            .expect("active frame")
            .pending_error
            .take();
        let mut directory = self.frames.last().expect("active frame").directory.clone();
        self.handle_or_unwind(
            runtime_error,
            0,
            &mut exec,
            &mut ip,
            &mut local_base,
            &mut current_env,
            &mut last,
            &mut pending_error,
            &mut directory,
        )?;
        let active = self.frames.last_mut().expect("active frame");
        active.ip = ip;
        active.current_env = current_env;
        active.last = last;
        active.pending_error = pending_error;
        self.run_frames_until(0)
    }

    fn extract_task_list(
        value: &VmValue,
        op_name: &str,
        span: &Span,
    ) -> Result<Vec<Rc<RefCell<VmTask>>>, VmError> {
        let values = match value {
            VmValue::List(values) => values.borrow().clone(),
            VmValue::Tuple(values) => values.as_ref().clone(),
            value => {
                return Err(error(
                    span,
                    format!("“{op_name}”须收任务列，不可收{}", value.type_name()),
                ));
            }
        };
        values
            .iter()
            .enumerate()
            .map(|(index, value)| match value {
                VmValue::Task(task) => Ok(task.clone()),
                value => Err(error(
                    span,
                    format!(
                        "“{op_name}”第 {} 项须为任务，不可为{}",
                        index + 1,
                        value.type_name()
                    ),
                )),
            })
            .collect()
    }

    fn run_concurrent_tasks(
        &mut self,
        tasks: &[Rc<RefCell<VmTask>>],
        span: &Span,
        race: bool,
    ) -> Result<VmValue, VmError> {
        enum FiberState {
            Ready,
            #[cfg_attr(target_family = "wasm", allow(dead_code))]
            ReadyError(VmError),
            Suspended(FiberSuspension),
            Done(Result<VmValue, VmError>),
        }

        struct Fiber {
            task: Rc<RefCell<VmTask>>,
            stack: Vec<VmValue>,
            locals: Vec<VmValue>,
            handlers: Vec<Handler>,
            finally_completions: Vec<FinallyCompletion>,
            frames: Vec<CallFrame>,
            state: FiberState,
        }

        let saved_stack = std::mem::take(&mut self.stack);
        let saved_locals = std::mem::take(&mut self.locals);
        let saved_handlers = std::mem::take(&mut self.handlers);
        let saved_finallies = std::mem::take(&mut self.finally_completions);
        let saved_frames = std::mem::take(&mut self.frames);
        let saved_utf8 = std::mem::take(&mut self.utf8_slot_cache);
        let prev_in_scheduler = self.in_fiber_scheduler;
        #[cfg(not(target_family = "wasm"))]
        let prev_wake = self.fiber_wake.take();

        self.in_fiber_scheduler = true;
        #[cfg(not(target_family = "wasm"))]
        let wake = std::sync::Arc::new((std::sync::Mutex::new(0u64), std::sync::Condvar::new()));
        #[cfg(not(target_family = "wasm"))]
        {
            self.fiber_wake = Some(wake.clone());
        }

        let mut fibers = Vec::with_capacity(tasks.len());
        let mut init_error: Option<(usize, VmError)> = None;

        for (index, task) in tasks.iter().enumerate() {
            let state = std::mem::replace(&mut task.borrow_mut().state, VmTaskState::Running);
            match state {
                VmTaskState::Pending {
                    closure,
                    receiver,
                    arguments,
                    ..
                } => {
                    self.stack.clear();
                    self.locals.clear();
                    self.handlers.clear();
                    self.finally_completions.clear();
                    self.frames.clear();
                    match self.push_closure_frame(closure, receiver, arguments, span) {
                        Ok(()) => {
                            fibers.push(Fiber {
                                task: task.clone(),
                                stack: std::mem::take(&mut self.stack),
                                locals: std::mem::take(&mut self.locals),
                                handlers: std::mem::take(&mut self.handlers),
                                finally_completions: std::mem::take(&mut self.finally_completions),
                                frames: std::mem::take(&mut self.frames),
                                state: FiberState::Ready,
                            });
                        }
                        Err(err) => {
                            task.borrow_mut().state = VmTaskState::Failed(err.clone());
                            if init_error.is_none() {
                                init_error = Some((index, err.clone()));
                            }
                            fibers.push(Fiber {
                                task: task.clone(),
                                stack: Vec::new(),
                                locals: Vec::new(),
                                handlers: Vec::new(),
                                finally_completions: Vec::new(),
                                frames: Vec::new(),
                                state: FiberState::Done(Err(err)),
                            });
                        }
                    }
                }
                VmTaskState::Completed(value) => {
                    task.borrow_mut().state = VmTaskState::Completed(value.clone());
                    fibers.push(Fiber {
                        task: task.clone(),
                        stack: Vec::new(),
                        locals: Vec::new(),
                        handlers: Vec::new(),
                        finally_completions: Vec::new(),
                        frames: Vec::new(),
                        state: FiberState::Done(Ok(value)),
                    });
                }
                VmTaskState::Failed(err) => {
                    task.borrow_mut().state = VmTaskState::Failed(err.clone());
                    if init_error.is_none() {
                        init_error = Some((index, err.clone()));
                    }
                    fibers.push(Fiber {
                        task: task.clone(),
                        stack: Vec::new(),
                        locals: Vec::new(),
                        handlers: Vec::new(),
                        finally_completions: Vec::new(),
                        frames: Vec::new(),
                        state: FiberState::Done(Err(err)),
                    });
                }
                VmTaskState::Cancelled => {
                    task.borrow_mut().state = VmTaskState::Cancelled;
                    let err = error(span, "任务已取消，不可等候");
                    if init_error.is_none() {
                        init_error = Some((index, err.clone()));
                    }
                    fibers.push(Fiber {
                        task: task.clone(),
                        stack: Vec::new(),
                        locals: Vec::new(),
                        handlers: Vec::new(),
                        finally_completions: Vec::new(),
                        frames: Vec::new(),
                        state: FiberState::Done(Err(err)),
                    });
                }
                VmTaskState::Running => {
                    task.borrow_mut().state = VmTaskState::Running;
                    let err = error(span, "任务正在运行，不可自相等候");
                    if init_error.is_none() {
                        init_error = Some((index, err.clone()));
                    }
                    fibers.push(Fiber {
                        task: task.clone(),
                        stack: Vec::new(),
                        locals: Vec::new(),
                        handlers: Vec::new(),
                        finally_completions: Vec::new(),
                        frames: Vec::new(),
                        state: FiberState::Done(Err(err)),
                    });
                }
            }
        }

        let outcome: Result<VmValue, VmError> = 'scheduler: {
            if race {
                for (i, fiber) in fibers.iter().enumerate() {
                    if let FiberState::Done(Ok(val)) = &fiber.state {
                        let winner = val.clone();
                        for (j, other) in fibers.iter_mut().enumerate() {
                            if j != i {
                                for frame in other.frames.drain(..) {
                                    if frame.charged_call_depth {
                                        self.resources.leave_call();
                                    }
                                }
                                let mut t = other.task.borrow_mut();
                                if matches!(
                                    t.state,
                                    VmTaskState::Pending { .. } | VmTaskState::Running
                                ) {
                                    t.state = VmTaskState::Cancelled;
                                }
                            }
                        }
                        break 'scheduler Ok(winner);
                    }
                }
            } else if let Some((failed_idx, mut err)) = init_error {
                for (j, other) in fibers.iter_mut().enumerate() {
                    for frame in other.frames.drain(..) {
                        if frame.charged_call_depth {
                            self.resources.leave_call();
                        }
                    }
                    if j != failed_idx {
                        let mut t = other.task.borrow_mut();
                        if matches!(t.state, VmTaskState::Pending { .. } | VmTaskState::Running) {
                            t.state = VmTaskState::Cancelled;
                        }
                    }
                }
                err.frames.push("结构化并候".into());
                break 'scheduler Err(err);
            }

            loop {
                #[cfg(not(target_family = "wasm"))]
                let seq_before_poll = *wake.0.lock().expect("fiber wake mutex");

                // 1. Poll suspended fibers for readiness.
                let now = std::time::Instant::now();
                let mut earliest_deadline: Option<std::time::Instant> = None;
                let mut any_suspended = false;
                let mut any_ready = false;

                for fiber in &mut fibers {
                    let next_state = match std::mem::replace(&mut fiber.state, FiberState::Ready) {
                        FiberState::Suspended(FiberSuspension::YieldOnce) => {
                            fiber.stack.push(VmValue::Nil);
                            any_ready = true;
                            FiberState::Ready
                        }
                        FiberState::Suspended(FiberSuspension::SleepUntil { deadline }) => {
                            if now >= deadline {
                                fiber.stack.push(VmValue::Nil);
                                any_ready = true;
                                FiberState::Ready
                            } else {
                                any_suspended = true;
                                earliest_deadline = Some(match earliest_deadline {
                                    Some(prev) => prev.min(deadline),
                                    None => deadline,
                                });
                                FiberState::Suspended(FiberSuspension::SleepUntil { deadline })
                            }
                        }
                        #[cfg(not(target_family = "wasm"))]
                        FiberState::Suspended(FiberSuspension::BackgroundOp { rx, span }) => {
                            match rx.try_recv() {
                                Ok(bg_result) => {
                                    any_ready = true;
                                    match self.decode_background_result(bg_result, &span) {
                                        Ok(val) => {
                                            fiber.stack.push(val);
                                            FiberState::Ready
                                        }
                                        Err(err) => FiberState::ReadyError(err),
                                    }
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => {
                                    any_suspended = true;
                                    FiberState::Suspended(FiberSuspension::BackgroundOp {
                                        rx,
                                        span,
                                    })
                                }
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    any_ready = true;
                                    FiberState::ReadyError(error(&span, "并发工作线程意外中断"))
                                }
                            }
                        }
                        other => {
                            if matches!(other, FiberState::Ready | FiberState::ReadyError(_)) {
                                any_ready = true;
                            }
                            other
                        }
                    };
                    fiber.state = next_state;
                }

                // 2. Run every ready fiber in round-robin order until it yields or finishes.
                let mut made_progress = false;
                for idx in 0..fibers.len() {
                    let run_mode =
                        match std::mem::replace(&mut fibers[idx].state, FiberState::Ready) {
                            FiberState::Ready => Some(None),
                            FiberState::ReadyError(err) => Some(Some(err)),
                            other => {
                                fibers[idx].state = other;
                                None
                            }
                        };
                    let Some(resume_err) = run_mode else {
                        continue;
                    };
                    made_progress = true;
                    std::mem::swap(&mut self.stack, &mut fibers[idx].stack);
                    std::mem::swap(&mut self.locals, &mut fibers[idx].locals);
                    std::mem::swap(&mut self.handlers, &mut fibers[idx].handlers);
                    std::mem::swap(
                        &mut self.finally_completions,
                        &mut fibers[idx].finally_completions,
                    );
                    std::mem::swap(&mut self.frames, &mut fibers[idx].frames);
                    self.utf8_slot_cache.clear();

                    let step_outcome = match resume_err {
                        Some(err) => self.resume_fiber_with_error(err),
                        None => self.run_frames_until(0),
                    };

                    std::mem::swap(&mut self.stack, &mut fibers[idx].stack);
                    std::mem::swap(&mut self.locals, &mut fibers[idx].locals);
                    std::mem::swap(&mut self.handlers, &mut fibers[idx].handlers);
                    std::mem::swap(
                        &mut self.finally_completions,
                        &mut fibers[idx].finally_completions,
                    );
                    std::mem::swap(&mut self.frames, &mut fibers[idx].frames);

                    if let Some(suspension) = self.pending_suspension.take() {
                        fibers[idx].state = FiberState::Suspended(suspension);
                        continue;
                    }

                    match step_outcome {
                        Ok(value) => {
                            fibers[idx].task.borrow_mut().state =
                                VmTaskState::Completed(value.clone());
                            fibers[idx].state = FiberState::Done(Ok(value.clone()));
                            if race {
                                for (j, other) in fibers.iter_mut().enumerate() {
                                    if j != idx {
                                        for frame in other.frames.drain(..) {
                                            if frame.charged_call_depth {
                                                self.resources.leave_call();
                                            }
                                        }
                                        let mut t = other.task.borrow_mut();
                                        if matches!(
                                            t.state,
                                            VmTaskState::Pending { .. } | VmTaskState::Running
                                        ) {
                                            t.state = VmTaskState::Cancelled;
                                        }
                                    }
                                }
                                break 'scheduler Ok(value);
                            }
                        }
                        Err(mut err) => {
                            fibers[idx].task.borrow_mut().state = VmTaskState::Failed(err.clone());
                            fibers[idx].state = FiberState::Done(Err(err.clone()));
                            if !race {
                                for (j, other) in fibers.iter_mut().enumerate() {
                                    if j != idx {
                                        for frame in other.frames.drain(..) {
                                            if frame.charged_call_depth {
                                                self.resources.leave_call();
                                            }
                                        }
                                        let mut t = other.task.borrow_mut();
                                        if matches!(
                                            t.state,
                                            VmTaskState::Pending { .. } | VmTaskState::Running
                                        ) {
                                            t.state = VmTaskState::Cancelled;
                                        }
                                    }
                                }
                                err.frames.push("结构化并候".into());
                                break 'scheduler Err(err);
                            }
                        }
                    }
                }

                // 3. Check termination.
                if fibers
                    .iter()
                    .all(|f| matches!(f.state, FiberState::Done(_)))
                {
                    if race {
                        let first_err = fibers.into_iter().find_map(|f| match f.state {
                            FiberState::Done(Err(e)) => Some(e),
                            _ => None,
                        });
                        let mut err =
                            first_err.unwrap_or_else(|| error(span, "“任务.竞候”所有任务均失败"));
                        err.frames.push("结构化竞候".into());
                        break 'scheduler Err(err);
                    }
                    let mut results = Vec::with_capacity(fibers.len());
                    for f in fibers {
                        if let FiberState::Done(Ok(v)) = f.state {
                            results.push(v);
                        }
                    }
                    break 'scheduler Ok(self.alloc_list(results));
                }

                // 4. If nothing ran and fibers are suspended, block without busy-polling until wakeup/timer.
                if !made_progress && !any_ready && any_suspended {
                    #[cfg(not(target_family = "wasm"))]
                    {
                        let (lock, cvar) = &*wake;
                        let guard = lock.lock().expect("fiber wake mutex");
                        if *guard == seq_before_poll {
                            if let Some(deadline) = earliest_deadline {
                                let wait_for =
                                    deadline.saturating_duration_since(std::time::Instant::now());
                                if !wait_for.is_zero() {
                                    drop(cvar.wait_timeout(guard, wait_for));
                                }
                            } else {
                                drop(cvar.wait(guard));
                            }
                        }
                    }
                    #[cfg(target_family = "wasm")]
                    if let Some(deadline) = earliest_deadline {
                        let wait_for =
                            deadline.saturating_duration_since(std::time::Instant::now());
                        if !wait_for.is_zero() {
                            std::thread::sleep(wait_for);
                        }
                    }
                }
            }
        };

        self.stack = saved_stack;
        self.locals = saved_locals;
        self.handlers = saved_handlers;
        self.finally_completions = saved_finallies;
        self.frames = saved_frames;
        self.utf8_slot_cache = saved_utf8;
        self.in_fiber_scheduler = prev_in_scheduler;
        #[cfg(not(target_family = "wasm"))]
        {
            self.fiber_wake = prev_wake;
        }
        self.pending_suspension = None;
        outcome
    }

    fn join_tasks(&mut self, value: &VmValue, span: &Span) -> Result<VmValue, VmError> {
        let tasks = Self::extract_task_list(value, "并候", span)?;
        if tasks.is_empty() {
            return Ok(self.alloc_list(Vec::new()));
        }
        if tasks.len() == 1 {
            return match self.await_task(&tasks[0], span) {
                Ok(value) => Ok(self.alloc_list(vec![value])),
                Err(mut runtime_error) => {
                    runtime_error.frames.push("结构化并候".into());
                    Err(runtime_error)
                }
            };
        }
        self.run_concurrent_tasks(&tasks, span, false)
    }

    fn race_tasks(&mut self, value: &VmValue, span: &Span) -> Result<VmValue, VmError> {
        let tasks = Self::extract_task_list(value, "任务.竞候", span)?;
        if tasks.is_empty() {
            return Err(error(span, "“任务.竞候”不可接收空任务列"));
        }
        self.run_concurrent_tasks(&tasks, span, true)
    }

    fn call_standard_native(
        &mut self,
        function: StandardNative,
        arguments: &[VmValue],
        span: &Span,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        let value = self.call_standard_native_inner(function, arguments, span, directory)?;
        self.track_value_tree(&value);
        Ok(value)
    }

    fn call_standard_native_inner(
        &mut self,
        function: StandardNative,
        arguments: &[VmValue],
        span: &Span,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        use StandardNative as Std;
        match function {
            Std::Floor => Ok(VmValue::Number(number(&arguments[0], span)?.floor())),
            Std::Ceil => Ok(VmValue::Number(number(&arguments[0], span)?.ceil())),
            Std::Round => Ok(VmValue::Number(number(&arguments[0], span)?.round())),
            Std::Sin => Ok(VmValue::Number(number(&arguments[0], span)?.sin())),
            Std::Cos => Ok(VmValue::Number(number(&arguments[0], span)?.cos())),
            Std::Min => Ok(VmValue::Number(
                number(&arguments[0], span)?.min(number(&arguments[1], span)?),
            )),
            Std::Max => Ok(VmValue::Number(
                number(&arguments[0], span)?.max(number(&arguments[1], span)?),
            )),
            Std::Trim => Ok(VmValue::String(
                vm_string(&arguments[0], "修剪", span)?.trim().into(),
            )),
            Std::Split => {
                let text = vm_string(&arguments[0], "分割", span)?;
                let separator = vm_string(&arguments[1], "分割", span)?;
                let items = if separator.is_empty() {
                    text.chars()
                        .map(|character| VmValue::String(character.to_string()))
                        .collect()
                } else {
                    text.split(separator)
                        .map(|part| VmValue::String(part.into()))
                        .collect()
                };
                Ok(VmValue::List(Rc::new(RefCell::new(items))))
            }
            Std::Replace => Ok(VmValue::String(
                vm_string(&arguments[0], "替换", span)?.replace(
                    vm_string(&arguments[1], "替换", span)?,
                    vm_string(&arguments[2], "替换", span)?,
                ),
            )),
            Std::StartsWith => Ok(VmValue::Bool(
                vm_string(&arguments[0], "始于", span)?.starts_with(vm_string(
                    &arguments[1],
                    "始于",
                    span,
                )?),
            )),
            Std::EndsWith => Ok(VmValue::Bool(
                vm_string(&arguments[0], "终于", span)?.ends_with(vm_string(
                    &arguments[1],
                    "终于",
                    span,
                )?),
            )),
            Std::TextContains => Ok(VmValue::Bool(
                vm_string(&arguments[0], "文字.包含", span)?.contains(vm_string(
                    &arguments[1],
                    "文字.包含",
                    span,
                )?),
            )),
            Std::TextFind => {
                let haystack = vm_string(&arguments[0], "文字.查找", span)?;
                let needle = vm_string(&arguments[1], "文字.查找", span)?;
                Ok(match haystack.find(needle) {
                    Some(byte_index) => {
                        VmValue::Number(haystack[..byte_index].chars().count() as f64)
                    }
                    None => VmValue::Nil,
                })
            }
            Std::TextCompare => {
                let left = vm_string(&arguments[0], "文字.比较", span)?;
                let right = vm_string(&arguments[1], "文字.比较", span)?;
                let order = match left.cmp(right) {
                    Ordering::Less => -1.0,
                    Ordering::Equal => 0.0,
                    Ordering::Greater => 1.0,
                };
                Ok(VmValue::Number(order))
            }
            Std::Uppercase => Ok(VmValue::String(
                vm_string(&arguments[0], "大写", span)?.to_uppercase(),
            )),
            Std::Lowercase => Ok(VmValue::String(
                vm_string(&arguments[0], "小写", span)?.to_lowercase(),
            )),
            Std::Characters => Ok(VmValue::List(Rc::new(RefCell::new(
                vm_string(&arguments[0], "字符列", span)?
                    .chars()
                    .map(|character| VmValue::String(character.to_string()))
                    .collect(),
            )))),
            Std::Join => {
                let separator = vm_string(&arguments[1], "联结", span)?;
                let items = vm_string_sequence(&arguments[0], "联结", span)?;
                Ok(VmValue::String(items.join(separator)))
            }
            Std::TextToNumber => {
                let text = vm_string(&arguments[0], "文字.转数", span)?;
                let trimmed = text.trim();
                if !trimmed.contains('.')
                    && !trimmed.contains('e')
                    && !trimmed.contains('E')
                    && let Ok(int_value) = trimmed.parse::<i64>()
                {
                    Ok(VmValue::Int(int_value))
                } else {
                    crate::stdlib::text_to_number(text)
                        .map(VmValue::Number)
                        .map_err(|message| error(span, message))
                }
            }
            Std::TextFromNumber => match &arguments[0] {
                VmValue::Int(value) => Ok(VmValue::String(value.to_string())),
                other => Ok(VmValue::String(crate::stdlib::text_from_number(number(
                    other, span,
                )?))),
            },
            Std::BytesFromText => {
                let text = vm_string(&arguments[0], "字节.从文字", span)?;
                if text.len() > crate::stdlib::BYTES_MAX_VALUE_BYTES {
                    return Err(bytes_error(
                        span,
                        "BYTES_LIMIT",
                        format!(
                            "字节串不得超过 {} 字节",
                            crate::stdlib::BYTES_MAX_VALUE_BYTES
                        ),
                    ));
                }
                Ok(VmValue::Bytes(Rc::new(text.as_bytes().to_vec())))
            }
            Std::BytesToText => String::from_utf8(
                vm_bytes(&arguments[0], "字节.转文字", span)?
                    .as_ref()
                    .clone(),
            )
            .map(VmValue::String)
            .map_err(|_| bytes_error(span, "BYTES_UTF8", "字节串不是有效的 UTF-8 文字")),
            Std::BytesLength => Ok(VmValue::Number(
                vm_bytes(&arguments[0], "字节.长度", span)?.len() as f64,
            )),
            Std::BytesSlice => {
                let bytes = vm_bytes(&arguments[0], "字节.切片", span)?;
                let start = vm_nonnegative_usize(&arguments[1], "字节.切片", bytes.len(), span)?;
                let end = vm_nonnegative_usize(&arguments[2], "字节.切片", bytes.len(), span)?;
                crate::stdlib::bytes_slice(&bytes, start, end)
                    .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                    .map_err(|message| bytes_error(span, "BYTES_RANGE", message))
            }
            Std::BytesConcat => {
                let left = vm_bytes(&arguments[0], "字节.拼接", span)?;
                let right = vm_bytes(&arguments[1], "字节.拼接", span)?;
                crate::stdlib::bytes_concat(&left, &right)
                    .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                    .map_err(|message| bytes_error(span, "BYTES_LIMIT", message))
            }
            Std::BytesFind => {
                let source = vm_bytes(&arguments[0], "字节.查找", span)?;
                let needle = vm_bytes(&arguments[1], "字节.查找", span)?;
                Ok(crate::stdlib::bytes_find(&source, &needle)
                    .map_or(VmValue::Nil, |index| VmValue::Number(index as f64)))
            }
            Std::BytesFromNumbers => crate::stdlib::bytes_from_numbers(&vm_number_sequence(
                &arguments[0],
                "字节.从数列",
                span,
            )?)
            .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
            .map_err(|message| bytes_error(span, "BYTES_VALUE", message)),
            Std::BytesToNumbers => {
                let bytes = vm_bytes(&arguments[0], "字节.转数列", span)?;
                Ok(VmValue::List(Rc::new(RefCell::new(
                    bytes
                        .iter()
                        .map(|byte| VmValue::Number(f64::from(*byte)))
                        .collect(),
                ))))
            }
            Std::BytesGzipCompress => {
                let bytes = vm_bytes(&arguments[0], "字节.Gzip压缩", span)?;
                crate::stdlib::gzip_compress(&bytes)
                    .map(|out| VmValue::Bytes(Rc::new(out)))
                    .map_err(|message| {
                        let code = if message.starts_with("BYTES_LIMIT") {
                            "BYTES_LIMIT"
                        } else {
                            "BYTES_COMPRESS"
                        };
                        bytes_error(span, code, message)
                    })
            }
            Std::BytesGzipDecompress => {
                let bytes = vm_bytes(&arguments[0], "字节.Gzip解压", span)?;
                crate::stdlib::gzip_decompress(&bytes)
                    .map(|out| VmValue::Bytes(Rc::new(out)))
                    .map_err(|message| {
                        let code = if message.starts_with("BYTES_LIMIT") {
                            "BYTES_LIMIT"
                        } else {
                            "BYTES_COMPRESS"
                        };
                        bytes_error(span, code, message)
                    })
            }
            Std::BytesTarPack => {
                let VmValue::Map(map) = &arguments[0] else {
                    return Err(error(
                        span,
                        format!("“字节.Tar打包”须收典，不可收{}", arguments[0].type_name()),
                    ));
                };
                let mut entries = std::collections::BTreeMap::new();
                for (key, value) in &map.borrow().entries {
                    let VmValue::String(name) = key else {
                        return Err(error(
                            span,
                            format!("“字节.Tar打包”键须为文，不可为{}", key.type_name()),
                        ));
                    };
                    let VmValue::Bytes(data) = value else {
                        return Err(error(
                            span,
                            format!("“字节.Tar打包”值须为字节串，不可为{}", value.type_name()),
                        ));
                    };
                    entries.insert(name.clone(), data.as_ref().clone());
                }
                crate::stdlib::tar_pack(&entries)
                    .map(|out| VmValue::Bytes(Rc::new(out)))
                    .map_err(|message| {
                        let code = if message.starts_with("BYTES_LIMIT") {
                            "BYTES_LIMIT"
                        } else {
                            "BYTES_ARCHIVE"
                        };
                        bytes_error(span, code, message)
                    })
            }
            Std::BytesTarUnpack => {
                let bytes = vm_bytes(&arguments[0], "字节.Tar解包", span)?;
                let entries = crate::stdlib::tar_unpack(&bytes).map_err(|message| {
                    let code = if message.starts_with("BYTES_LIMIT") {
                        "BYTES_LIMIT"
                    } else {
                        "BYTES_ARCHIVE"
                    };
                    bytes_error(span, code, message)
                })?;
                Ok(VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    entries
                        .into_iter()
                        .map(|(name, data)| (VmValue::String(name), VmValue::Bytes(Rc::new(data))))
                        .collect(),
                )))))
            }
            Std::Millis => Ok(VmValue::Number(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| error(span, "无法取得时刻"))?
                    .as_millis() as f64,
            )),
            Std::Sleep => {
                let seconds = number(&arguments[0], span)?;
                if !(0.0..=60.0).contains(&seconds) {
                    return Err(error(span, "“等待”秒数须在 0 至 60 之间"));
                }
                if self.fiber_yield_allowed && seconds > 0.0 {
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
                    return self.suspend_fiber(FiberSuspension::SleepUntil { deadline }, span);
                }
                std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
                Ok(VmValue::Nil)
            }
            Std::ReadFile => {
                let path = vm_string(&arguments[0], "读取", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                fs::read_to_string(path)
                    .map(VmValue::String)
                    .map_err(|runtime_error| {
                        error(span, format!("不能读取“{path}”：{runtime_error}"))
                    })
            }
            Std::ReadBytes => {
                let path = vm_string(&arguments[0], "文件.读取字节", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                crate::stdlib::read_file_bytes(Path::new(path))
                    .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                    .map_err(|source| match source {
                        crate::stdlib::FileBytesError::Io(message) => {
                            error(span, format!("“{path}”：{message}"))
                        }
                        crate::stdlib::FileBytesError::Limit(message) => {
                            bytes_error(span, "BYTES_LIMIT", format!("“{path}”：{message}"))
                        }
                    })
            }
            Std::WriteFile => {
                let path = vm_string(&arguments[0], "写入", span)?;
                let text = vm_string(&arguments[1], "写入", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                fs::write(path, text)
                    .map(|()| VmValue::Number(text.len() as f64))
                    .map_err(|runtime_error| {
                        error(span, format!("不能写入“{path}”：{runtime_error}"))
                    })
            }
            Std::WriteBytes => {
                let path = vm_string(&arguments[0], "文件.写入字节", span)?;
                let bytes = vm_bytes(&arguments[1], "文件.写入字节", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                fs::write(path, bytes.as_ref())
                    .map(|()| VmValue::Number(bytes.len() as f64))
                    .map_err(|runtime_error| {
                        error(span, format!("不能写入“{path}”：{runtime_error}"))
                    })
            }
            Std::AppendFile => {
                use std::io::Write;
                let path = vm_string(&arguments[0], "追加", span)?;
                let text = vm_string(&arguments[1], "追加", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|runtime_error| {
                        error(span, format!("不能打开“{path}”：{runtime_error}"))
                    })?;
                file.write_all(text.as_bytes()).map_err(|runtime_error| {
                    error(span, format!("不能追加“{path}”：{runtime_error}"))
                })?;
                Ok(VmValue::Number(text.len() as f64))
            }
            Std::AppendBytes => {
                use std::io::Write;
                let path = vm_string(&arguments[0], "文件.追加字节", span)?;
                let bytes = vm_bytes(&arguments[1], "文件.追加字节", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|runtime_error| {
                        error(span, format!("不能打开“{path}”：{runtime_error}"))
                    })?;
                file.write_all(&bytes).map_err(|runtime_error| {
                    error(span, format!("不能追加“{path}”：{runtime_error}"))
                })?;
                Ok(VmValue::Number(bytes.len() as f64))
            }
            Std::FileStatus => {
                let path = vm_string(&arguments[0], "文件.状态", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                let status = crate::stdlib::file_status(Path::new(path))
                    .map_err(|message| error(span, message))?;
                Ok(vm_string_key_map(vec![
                    ("种类", VmValue::String(status.kind.into())),
                    ("字节数", VmValue::Number(status.bytes as f64)),
                    ("只读", VmValue::Bool(status.readonly)),
                    (
                        "修改毫秒",
                        status
                            .modified_millis
                            .map_or(VmValue::Nil, |millis| VmValue::Number(millis as f64)),
                    ),
                ]))
            }
            Std::PathExists => {
                let path = vm_string(&arguments[0], "存在", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                Ok(VmValue::Bool(Path::new(path).exists()))
            }
            Std::ReadDirectory => {
                let path = vm_string(&arguments[0], "目录", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                let mut entries = fs::read_dir(path)
                    .map_err(|runtime_error| {
                        error(span, format!("不能读取目录“{path}”：{runtime_error}"))
                    })?
                    .map(|entry| {
                        entry
                            .map(|entry| {
                                VmValue::String(entry.file_name().to_string_lossy().into_owned())
                            })
                            .map_err(|runtime_error| {
                                error(span, format!("不能读取目录项：{runtime_error}"))
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                entries.sort_by(compare_values_for_sort);
                Ok(VmValue::List(Rc::new(RefCell::new(entries))))
            }
            Std::CreateDirectory => {
                let path = vm_string(&arguments[0], "文件.创建目录", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                crate::stdlib::create_directory(Path::new(path))
                    .map(|()| VmValue::Nil)
                    .map_err(|message| error(span, message))
            }
            Std::RemovePath => {
                let path = vm_string(&arguments[0], "文件.删除", span)?;
                let recursive = vm_bool(&arguments[1], "文件.删除", span)?;
                self.permissions
                    .check_file(path)
                    .map_err(|permission| error(span, permission.to_string()))?;
                crate::stdlib::remove_path(Path::new(path), recursive)
                    .map(|()| VmValue::Nil)
                    .map_err(|message| error(span, message))
            }
            Std::FileSnapshot => {
                let roots: Vec<PathBuf> = vm_string_sequence(&arguments[0], "文件.快照", span)?
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
                let snapshot = crate::stdlib::file_snapshot(&roots, &self.permissions)
                    .map_err(|message| error(span, message))?;
                let entries = snapshot
                    .into_iter()
                    .map(|(key, value)| (VmValue::String(key), VmValue::String(value)))
                    .collect();
                Ok(VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    entries,
                )))))
            }
            Std::FileDetectChanges => {
                let roots: Vec<PathBuf> = vm_string_sequence(&arguments[0], "文件.检测变更", span)?
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
                let previous: std::collections::BTreeMap<String, String> =
                    vm_string_map(&arguments[1], "文件.检测变更", span)?
                        .into_iter()
                        .collect();
                let diff = crate::stdlib::file_detect_changes(&roots, &previous, &self.permissions)
                    .map_err(|message| error(span, message))?;
                let snapshot_map = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    diff.snapshot
                        .into_iter()
                        .map(|(key, value)| (VmValue::String(key), VmValue::String(value)))
                        .collect(),
                ))));
                let to_list = |items: Vec<String>| {
                    VmValue::List(Rc::new(RefCell::new(
                        items.into_iter().map(VmValue::String).collect(),
                    )))
                };
                Ok(vm_string_key_map(vec![
                    ("变化", VmValue::Bool(diff.changed)),
                    ("快照", snapshot_map),
                    ("新增", to_list(diff.added)),
                    ("修改", to_list(diff.modified)),
                    ("删除", to_list(diff.removed)),
                ]))
            }
            Std::FileRename => {
                let source = vm_string(&arguments[0], "文件.重命名", span)?;
                let target = vm_string(&arguments[1], "文件.重命名", span)?;
                self.permissions
                    .check_file(Path::new(source))
                    .map_err(|permission| error(span, permission.to_string()))?;
                self.permissions
                    .check_file(Path::new(target))
                    .map_err(|permission| error(span, permission.to_string()))?;
                crate::stdlib::rename_path(Path::new(source), Path::new(target))
                    .map_err(|message| error(span, message))?;
                Ok(VmValue::Nil)
            }
            Std::FileCopy => {
                let source = vm_string(&arguments[0], "文件.复制", span)?;
                let target = vm_string(&arguments[1], "文件.复制", span)?;
                self.permissions
                    .check_file(Path::new(source))
                    .map_err(|permission| error(span, permission.to_string()))?;
                self.permissions
                    .check_file(Path::new(target))
                    .map_err(|permission| error(span, permission.to_string()))?;
                let copied = crate::stdlib::copy_file(Path::new(source), Path::new(target))
                    .map_err(|message| error(span, message))?;
                Ok(VmValue::Number(copied as f64))
            }
            Std::FileTempDir => Ok(VmValue::String(crate::stdlib::temp_dir_path())),
            Std::FileSetMode => {
                let path = vm_string(&arguments[0], "文件.设权限", span)?;
                let mode = number(&arguments[1], span)?;
                self.permissions
                    .check_file(Path::new(path))
                    .map_err(|permission| error(span, permission.to_string()))?;
                crate::stdlib::set_file_mode(Path::new(path), mode)
                    .map_err(|message| error(span, message))?;
                Ok(VmValue::Nil)
            }
            Std::JsonParse => {
                let json = serde_json::from_str(vm_string(&arguments[0], "JSON.解析", span)?)
                    .map_err(|runtime_error| {
                        error(span, format!("JSON 解析失败：{runtime_error}"))
                    })?;
                vm_json_to_value(json, span)
            }
            Std::JsonStringify => serde_json::to_string(&vm_value_to_json(&arguments[0], span)?)
                .map(VmValue::String)
                .map_err(|runtime_error| error(span, format!("JSON 序列化失败：{runtime_error}"))),
            Std::HttpGet => crate::stdlib::http_request_with_options_and_limits_guarded(
                "GET",
                vm_string(&arguments[0], "网络.获取", span)?,
                None,
                &self.permissions,
                crate::stdlib::HttpRequestBudget::new(
                    crate::stdlib::HTTP_DEFAULT_TIMEOUT_MILLIS,
                    crate::stdlib::HTTP_DEFAULT_MAX_BYTES,
                    self.resources.host_limits(),
                ),
            )
            .map(|response| VmValue::String(response.body))
            .map_err(|source| network_error(span, source)),
            Std::HttpPost => crate::stdlib::http_request_with_options_and_limits_guarded(
                "POST",
                vm_string(&arguments[0], "网络.发文", span)?,
                Some(vm_string(&arguments[1], "网络.发文", span)?),
                &self.permissions,
                crate::stdlib::HttpRequestBudget::new(
                    crate::stdlib::HTTP_DEFAULT_TIMEOUT_MILLIS,
                    crate::stdlib::HTTP_DEFAULT_MAX_BYTES,
                    self.resources.host_limits(),
                ),
            )
            .map(|response| VmValue::String(response.body))
            .map_err(|source| network_error(span, source)),
            Std::HttpRequest => {
                let method = vm_string(&arguments[0], "网络.请求", span)?;
                let url = vm_string(&arguments[1], "网络.请求", span)?;
                let body = vm_string(&arguments[2], "网络.请求", span)?;
                let timeout = vm_positive_u64(&arguments[3], "网络.请求", "超时毫秒", span)?;
                let max_bytes = vm_positive_u64(&arguments[4], "网络.请求", "最大字节", span)?;
                let budget = crate::stdlib::HttpRequestBudget::new(
                    timeout,
                    max_bytes,
                    self.resources.host_limits(),
                );
                #[cfg(not(target_family = "wasm"))]
                if self.fiber_yield_allowed {
                    let method = method.to_owned();
                    let url = url.to_owned();
                    let body = body.to_owned();
                    let permissions = self.permissions.clone();
                    return self.spawn_fiber_background(span, move || {
                        BackgroundOpResult::HttpText(
                            crate::stdlib::http_request_with_options_and_limits_guarded(
                                &method,
                                &url,
                                Some(&body),
                                &permissions,
                                budget,
                            ),
                        )
                    });
                }
                let response = crate::stdlib::http_request_with_options_and_limits_guarded(
                    method,
                    url,
                    Some(body),
                    &self.permissions,
                    budget,
                )
                .map_err(|source| network_error(span, source))?;
                let headers = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    response
                        .headers
                        .into_iter()
                        .map(|(name, value)| (VmValue::String(name), VmValue::String(value)))
                        .collect(),
                ))));
                Ok(VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    vec![
                        (
                            VmValue::String("状态".into()),
                            VmValue::Number(f64::from(response.status)),
                        ),
                        (
                            VmValue::String("地址".into()),
                            VmValue::String(response.url),
                        ),
                        (VmValue::String("首部".into()), headers),
                        (
                            VmValue::String("正文".into()),
                            VmValue::String(response.body),
                        ),
                    ],
                )))))
            }
            Std::HttpBytesRequest => {
                let method = vm_string(&arguments[0], "网络.请求字节", span)?;
                let url = vm_string(&arguments[1], "网络.请求字节", span)?;
                let headers = vm_string_map(&arguments[2], "网络.请求字节", span)?;
                let body = match &arguments[3] {
                    VmValue::Nil => None,
                    VmValue::Bytes(bytes) => Some(bytes.clone()),
                    value => {
                        return Err(bytes_error(
                            span,
                            "BYTES_TYPE",
                            format!(
                                "“网络.请求字节”第 4 参数须为字节串或空，不可为{}",
                                value.type_name()
                            ),
                        ));
                    }
                };
                let timeout = vm_positive_u64(&arguments[4], "网络.请求字节", "超时毫秒", span)?;
                let max_bytes = vm_positive_u64(&arguments[5], "网络.请求字节", "最大字节", span)?;
                let budget = crate::stdlib::HttpRequestBudget::new(
                    timeout,
                    max_bytes,
                    self.resources.host_limits(),
                );
                #[cfg(not(target_family = "wasm"))]
                if self.fiber_yield_allowed {
                    let method = method.to_owned();
                    let url = url.to_owned();
                    let body = body.map(|b| b.as_ref().clone());
                    let permissions = self.permissions.clone();
                    return self.spawn_fiber_background(span, move || {
                        BackgroundOpResult::HttpBytes(
                            crate::stdlib::http_request_bytes_with_options_and_limits_guarded(
                                &method,
                                &url,
                                &headers,
                                body.as_deref(),
                                &permissions,
                                budget,
                            ),
                        )
                    });
                }
                let response = crate::stdlib::http_request_bytes_with_options_and_limits_guarded(
                    method,
                    url,
                    &headers,
                    body.as_deref().map(Vec::as_slice),
                    &self.permissions,
                    budget,
                )
                .map_err(|source| network_error(span, source))?;
                let headers = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    response
                        .headers
                        .into_iter()
                        .map(|(name, value)| (VmValue::String(name), VmValue::String(value)))
                        .collect(),
                ))));
                Ok(vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(response.status))),
                    ("地址", VmValue::String(response.url)),
                    ("首部", headers),
                    ("正文", VmValue::Bytes(Rc::new(response.body))),
                ]))
            }
            Std::SocketTcpConnect => {
                let address = vm_string(&arguments[0], "套接字.TCP连接", span)?;
                let timeout = vm_socket_timeout(&arguments[1], "套接字.TCP连接", span)?;
                #[cfg(not(target_family = "wasm"))]
                if self.fiber_yield_allowed {
                    let address = address.to_owned();
                    let permissions = self.permissions.clone();
                    let quota = self.socket_quota.clone();
                    return self.spawn_fiber_background(span, move || {
                        BackgroundOpResult::TcpConnect(crate::stdlib::socket_tcp_connect_guarded(
                            &address,
                            timeout,
                            &permissions,
                            &quota,
                        ))
                    });
                }
                crate::stdlib::socket_tcp_connect_guarded(
                    address,
                    timeout,
                    &self.permissions,
                    &self.socket_quota,
                )
                .map(|socket| VmValue::Socket(Rc::new(RefCell::new(socket))))
                .map_err(|source| socket_error(span, source))
            }
            Std::SocketTcpListen => {
                let address = vm_string(&arguments[0], "套接字.TCP监听", span)?;
                crate::stdlib::socket_tcp_listen_guarded(
                    address,
                    &self.permissions,
                    &self.socket_quota,
                )
                .map(|socket| VmValue::Socket(Rc::new(RefCell::new(socket))))
                .map_err(|source| socket_error(span, source))
            }
            Std::SocketAccept => {
                let socket = vm_socket(&arguments[0], "套接字.接受", span)?;
                let timeout = vm_socket_timeout(&arguments[1], "套接字.接受", span)?;
                let (accepted, peer) =
                    crate::stdlib::socket_accept(&mut socket.borrow_mut(), timeout)
                        .map_err(|source| socket_error(span, source))?;
                Ok(vm_string_key_map(vec![
                    ("套接字", VmValue::Socket(Rc::new(RefCell::new(accepted)))),
                    ("对端", VmValue::String(peer)),
                ]))
            }
            Std::SocketSend => {
                let socket = vm_socket(&arguments[0], "套接字.发送", span)?;
                let text = vm_string(&arguments[1], "套接字.发送", span)?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.发送", span)?;
                crate::stdlib::socket_send(&mut socket.borrow_mut(), text, timeout)
                    .map(|written| VmValue::Number(written as f64))
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketReceive => {
                let socket = vm_socket(&arguments[0], "套接字.接收", span)?;
                let max_bytes = vm_socket_max_bytes(
                    &arguments[1],
                    "套接字.接收",
                    self.resources.host_limits().max_socket_read_bytes(),
                    span,
                )?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.接收", span)?;
                crate::stdlib::socket_receive(&mut socket.borrow_mut(), max_bytes, timeout)
                    .map(VmValue::String)
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketSendBytes => {
                let socket = vm_socket(&arguments[0], "套接字.发送字节", span)?;
                let bytes = vm_bytes(&arguments[1], "套接字.发送字节", span)?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.发送字节", span)?;
                crate::stdlib::socket_send_bytes(&mut socket.borrow_mut(), &bytes, timeout)
                    .map(|written| VmValue::Number(written as f64))
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketReceiveBytes => {
                let socket = vm_socket(&arguments[0], "套接字.接收字节", span)?;
                let max_bytes = vm_socket_max_bytes(
                    &arguments[1],
                    "套接字.接收字节",
                    self.resources.host_limits().max_socket_read_bytes(),
                    span,
                )?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.接收字节", span)?;
                let received = crate::stdlib::socket_receive_bytes(
                    &mut socket.borrow_mut(),
                    max_bytes,
                    timeout,
                )
                .map_err(|source| socket_error(span, source))?;
                Ok(vm_string_key_map(vec![
                    ("数据", VmValue::Bytes(Rc::new(received.bytes))),
                    ("已结束", VmValue::Bool(received.eof)),
                ]))
            }
            Std::SocketReadExact => {
                let socket = vm_socket(&arguments[0], "套接字.精确读取", span)?;
                let byte_count = vm_socket_max_bytes(
                    &arguments[1],
                    "套接字.精确读取",
                    self.resources.host_limits().max_socket_read_bytes(),
                    span,
                )?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.精确读取", span)?;
                crate::stdlib::socket_read_exact_bytes(
                    &mut socket.borrow_mut(),
                    byte_count,
                    timeout,
                )
                .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                .map_err(|source| socket_error(span, source))
            }
            Std::SocketUdpBind => {
                let address = vm_string(&arguments[0], "套接字.UDP绑定", span)?;
                crate::stdlib::socket_udp_bind_guarded(
                    address,
                    &self.permissions,
                    &self.socket_quota,
                )
                .map(|socket| VmValue::Socket(Rc::new(RefCell::new(socket))))
                .map_err(|source| socket_error(span, source))
            }
            Std::SocketUdpSendTo => {
                let socket = vm_socket(&arguments[0], "套接字.UDP发送至", span)?;
                let text = vm_string(&arguments[1], "套接字.UDP发送至", span)?;
                let address = vm_string(&arguments[2], "套接字.UDP发送至", span)?;
                let timeout = vm_socket_timeout(&arguments[3], "套接字.UDP发送至", span)?;
                crate::stdlib::socket_udp_send_to_guarded(
                    &mut socket.borrow_mut(),
                    text,
                    address,
                    timeout,
                    &self.permissions,
                )
                .map(|written| VmValue::Number(written as f64))
                .map_err(|source| socket_error(span, source))
            }
            Std::SocketUdpReceiveFrom => {
                let socket = vm_socket(&arguments[0], "套接字.UDP接收自", span)?;
                let max_bytes = vm_socket_max_bytes(
                    &arguments[1],
                    "套接字.UDP接收自",
                    self.resources.host_limits().max_socket_read_bytes(),
                    span,
                )?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.UDP接收自", span)?;
                let (text, peer) = crate::stdlib::socket_udp_receive_from(
                    &mut socket.borrow_mut(),
                    max_bytes,
                    timeout,
                )
                .map_err(|source| socket_error(span, source))?;
                Ok(vm_string_key_map(vec![
                    ("正文", VmValue::String(text)),
                    ("对端", VmValue::String(peer)),
                ]))
            }
            Std::SocketUdpSendBytesTo => {
                let socket = vm_socket(&arguments[0], "套接字.UDP发送字节至", span)?;
                let bytes = vm_bytes(&arguments[1], "套接字.UDP发送字节至", span)?;
                let address = vm_string(&arguments[2], "套接字.UDP发送字节至", span)?;
                let timeout = vm_socket_timeout(&arguments[3], "套接字.UDP发送字节至", span)?;
                crate::stdlib::socket_udp_send_bytes_to_guarded(
                    &mut socket.borrow_mut(),
                    &bytes,
                    address,
                    timeout,
                    &self.permissions,
                )
                .map(|written| VmValue::Number(written as f64))
                .map_err(|source| socket_error(span, source))
            }
            Std::SocketUdpReceiveBytesFrom => {
                let socket = vm_socket(&arguments[0], "套接字.UDP接收字节自", span)?;
                let max_bytes = vm_socket_max_bytes(
                    &arguments[1],
                    "套接字.UDP接收字节自",
                    self.resources.host_limits().max_socket_read_bytes(),
                    span,
                )?;
                let timeout = vm_socket_timeout(&arguments[2], "套接字.UDP接收字节自", span)?;
                let (bytes, peer) = crate::stdlib::socket_udp_receive_bytes_from(
                    &mut socket.borrow_mut(),
                    max_bytes,
                    timeout,
                )
                .map_err(|source| socket_error(span, source))?;
                Ok(vm_string_key_map(vec![
                    ("数据", VmValue::Bytes(Rc::new(bytes))),
                    ("对端", VmValue::String(peer)),
                ]))
            }
            Std::SocketLocalAddress => {
                let socket = vm_socket(&arguments[0], "套接字.本地地址", span)?;
                crate::stdlib::socket_local_address(&socket.borrow())
                    .map(VmValue::String)
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketPeerAddress => {
                let socket = vm_socket(&arguments[0], "套接字.对端地址", span)?;
                crate::stdlib::socket_peer_address(&socket.borrow())
                    .map(vm_optional_string)
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketClose => {
                let socket = vm_socket(&arguments[0], "套接字.关闭", span)?;
                crate::stdlib::socket_close(&mut socket.borrow_mut())
                    .map(|()| VmValue::Nil)
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketShutdownWrite => {
                let socket = vm_socket(&arguments[0], "套接字.关闭写端", span)?;
                crate::stdlib::socket_shutdown_write(&mut socket.borrow_mut())
                    .map(|()| VmValue::Nil)
                    .map_err(|source| socket_error(span, source))
            }
            Std::SocketSetNodelay => {
                let socket = vm_socket(&arguments[0], "套接字.TCP无延迟", span)?;
                let enabled = vm_bool(&arguments[1], "套接字.TCP无延迟", span)?;
                crate::stdlib::socket_set_nodelay(&mut socket.borrow_mut(), enabled)
                    .map(|()| VmValue::Nil)
                    .map_err(|source| socket_error(span, source))
            }
            Std::Assert => {
                if arguments[0].truthy() {
                    Ok(VmValue::Nil)
                } else {
                    Err(error(span, format!("断言失败：{}", arguments[1])))
                }
            }
            Std::AssertEqual => {
                if values_equal(&arguments[0], &arguments[1]) {
                    Ok(VmValue::Nil)
                } else {
                    Err(error(
                        span,
                        format!("相等断言失败：左为 {}，右为 {}", arguments[0], arguments[1]),
                    ))
                }
            }
            Std::AssertNotNil => {
                if matches!(arguments[0], VmValue::Nil) {
                    Err(error(span, format!("非空断言失败：{}", arguments[1])))
                } else {
                    Ok(VmValue::Nil)
                }
            }
            Std::AssertThrows => {
                ensure_callable(&arguments[0], span)?;
                let expected = vm_string(&arguments[1], "断言抛错", span)?.to_owned();
                match self.call_value(arguments[0].clone(), Vec::new(), span, directory) {
                    Ok(_) => Err(error(span, "断言抛错失败：调用未抛出错误")),
                    Err(err) => {
                        let actual = err.message;
                        if expected.is_empty() || actual.contains(&expected) {
                            Ok(VmValue::String(actual))
                        } else {
                            Err(error(
                                span,
                                format!("断言抛错失败：期望错误包含“{expected}”，实得：{actual}"),
                            ))
                        }
                    }
                }
            }
            Std::PathJoin => Ok(VmValue::String(crate::stdlib::path_join(
                vm_string(&arguments[0], "合并", span)?,
                vm_string(&arguments[1], "合并", span)?,
            ))),
            Std::PathParent => Ok(vm_optional_string(crate::stdlib::path_parent(vm_string(
                &arguments[0],
                "父级",
                span,
            )?))),
            Std::PathFileName => Ok(vm_optional_string(crate::stdlib::path_file_name(
                vm_string(&arguments[0], "文件名", span)?,
            ))),
            Std::PathExtension => Ok(vm_optional_string(crate::stdlib::path_extension(
                vm_string(&arguments[0], "扩展名", span)?,
            ))),
            Std::PathIsAbsolute => Ok(VmValue::Bool(crate::stdlib::path_is_absolute(vm_string(
                &arguments[0],
                "是否绝对",
                span,
            )?))),
            Std::PathNormalize => Ok(VmValue::String(crate::stdlib::path_normalize(vm_string(
                &arguments[0],
                "规范化",
                span,
            )?))),
            Std::EnvRead => {
                let name = vm_string(&arguments[0], "环境.读取", span)?;
                self.permissions
                    .check_environment(name)
                    .map_err(|permission| error(span, permission.to_string()))?;
                match std::env::var(name) {
                    Ok(value) => Ok(VmValue::String(value)),
                    Err(std::env::VarError::NotPresent) => Ok(VmValue::Nil),
                    Err(std::env::VarError::NotUnicode(_)) => {
                        Err(error(span, format!("环境变量“{name}”不是 UTF-8 文字")))
                    }
                }
            }
            Std::EnvExists => {
                let name = vm_string(&arguments[0], "环境.存在", span)?;
                self.permissions
                    .check_environment(name)
                    .map_err(|permission| error(span, permission.to_string()))?;
                Ok(VmValue::Bool(std::env::var_os(name).is_some()))
            }
            Std::CurrentDir => std::env::current_dir()
                .map(|path| VmValue::String(path.to_string_lossy().into_owned()))
                .map_err(|runtime_error| error(span, format!("不能取得当前目录：{runtime_error}"))),
            Std::Os => Ok(VmValue::String(std::env::consts::OS.into())),
            Std::Arch => Ok(VmValue::String(std::env::consts::ARCH.into())),
            Std::Arguments => Ok(VmValue::List(Rc::new(RefCell::new(
                self.arguments
                    .iter()
                    .cloned()
                    .map(VmValue::String)
                    .collect(),
            )))),
            Std::ProcessRun => {
                self.permissions
                    .check_process()
                    .map_err(|permission| error(span, permission.to_string()))?;
                let program = vm_string(&arguments[0], "进程.执行", span)?;
                let process_arguments = vm_string_sequence(&arguments[1], "进程.执行", span)?;
                let directory = match &arguments[2] {
                    VmValue::Nil => None,
                    VmValue::String(directory) => Some(directory.as_str()),
                    value => {
                        return Err(error(
                            span,
                            format!("“进程.执行”第三参数须为文或空，不可为{}", value.type_name()),
                        ));
                    }
                };
                let timeout = vm_nonnegative_safe_u64(&arguments[3], "进程.执行", span)?;
                #[cfg(not(target_family = "wasm"))]
                if self.fiber_yield_allowed {
                    let program = program.to_owned();
                    let directory = directory.map(str::to_owned);
                    return self.spawn_fiber_background(span, move || {
                        BackgroundOpResult::Process(crate::stdlib::process_run(
                            &program,
                            &process_arguments,
                            directory.as_deref(),
                            timeout,
                        ))
                    });
                }
                let output =
                    crate::stdlib::process_run(program, &process_arguments, directory, timeout)
                        .map_err(|message| error(span, message))?;
                Ok(vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(output.status))),
                    ("成功", VmValue::Bool(output.success)),
                    ("标准输出", VmValue::String(output.stdout)),
                    ("标准错误", VmValue::String(output.stderr)),
                ]))
            }
            Std::ProcessRunWithStdin => {
                self.permissions
                    .check_process()
                    .map_err(|permission| error(span, permission.to_string()))?;
                let program = vm_string(&arguments[0], "进程.执行带输入", span)?;
                let process_arguments = vm_string_sequence(&arguments[1], "进程.执行带输入", span)?;
                let directory = match &arguments[2] {
                    VmValue::Nil => None,
                    VmValue::String(directory) => Some(directory.as_str()),
                    value => {
                        return Err(error(
                            span,
                            format!(
                                "“进程.执行带输入”第三参数须为文或空，不可为{}",
                                value.type_name()
                            ),
                        ));
                    }
                };
                let stdin_input = vm_string(&arguments[3], "进程.执行带输入", span)?;
                let timeout = vm_nonnegative_safe_u64(&arguments[4], "进程.执行带输入", span)?;
                #[cfg(not(target_family = "wasm"))]
                if self.fiber_yield_allowed {
                    let program = program.to_owned();
                    let directory = directory.map(str::to_owned);
                    let stdin_input = stdin_input.to_owned();
                    return self.spawn_fiber_background(span, move || {
                        BackgroundOpResult::Process(crate::stdlib::process_run_with_stdin(
                            &program,
                            &process_arguments,
                            directory.as_deref(),
                            &stdin_input,
                            timeout,
                        ))
                    });
                }
                let output = crate::stdlib::process_run_with_stdin(
                    program,
                    &process_arguments,
                    directory,
                    stdin_input,
                    timeout,
                )
                .map_err(|message| error(span, message))?;
                Ok(vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(output.status))),
                    ("成功", VmValue::Bool(output.success)),
                    ("标准输出", VmValue::String(output.stdout)),
                    ("标准错误", VmValue::String(output.stderr)),
                ]))
            }
            Std::ProcessExit => {
                let raw = number(&arguments[0], span)?;
                if !raw.is_finite() || raw.fract() != 0.0 || !(0.0..=255.0).contains(&raw) {
                    return Err(error(span, "“进程.退出”状态码须为 0..=255 之间的整数"));
                }
                Err(VmError {
                    code: "PROCESS_EXIT",
                    message: (raw as i32).to_string(),
                    span: span.clone(),
                    frames: Vec::new(),
                })
            }
            Std::ProcessStdoutWrite => {
                use std::io::Write as _;
                let text = vm_string(&arguments[0], "进程.标准输出写", span)?.to_owned();
                if self.echo {
                    let mut stdout = std::io::stdout().lock();
                    let _ = stdout.write_all(text.as_bytes());
                    let _ = stdout.flush();
                }
                self.output.push(text);
                Ok(VmValue::Nil)
            }
            Std::ProcessStderrWrite => {
                use std::io::Write as _;
                let text = vm_string(&arguments[0], "进程.标准错误写", span)?;
                if self.echo {
                    let mut stderr = std::io::stderr().lock();
                    let _ = stderr.write_all(text.as_bytes());
                    let _ = stderr.flush();
                }
                Ok(VmValue::Nil)
            }
            Std::ProcessReadStdin => crate::stdlib::process_read_stdin()
                .map(VmValue::String)
                .map_err(|message| error(span, message)),
            Std::ProcessReadLine => crate::stdlib::process_read_stdin_line()
                .map(vm_optional_string)
                .map_err(|message| error(span, message)),
            Std::ProcessIsTty => Ok(VmValue::Bool(crate::stdlib::process_is_tty())),
            Std::ProcessWatchInterrupt => {
                crate::stdlib::process_install_interrupt_handler();
                Ok(VmValue::Nil)
            }
            Std::ProcessInterruptReceived => {
                Ok(VmValue::Bool(crate::stdlib::process_interrupt_received()))
            }
            Std::ResourceReadBytes | Std::ResourceReadText => {
                let requested = vm_string(&arguments[0], "资源.读取", span)?;
                let bytes = if let Some(resources) = &self.application_resources {
                    let key = crate::application::normalize_resource_key(requested)
                        .map_err(|runtime_error| application_error(span, runtime_error))?;
                    resources
                        .get(&key)
                        .cloned()
                        .ok_or_else(|| error(span, format!("YXB 中没有资源“{requested}”")))?
                } else {
                    crate::application::read_declared_resource_snapshot(
                        self.package_root.as_deref(),
                        &self.package_module_roots,
                        requested,
                        crate::stdlib::BYTES_MAX_VALUE_BYTES as u64,
                    )
                    .map_err(|runtime_error| application_error(span, runtime_error))?
                };
                if matches!(function, Std::ResourceReadBytes) {
                    Ok(VmValue::Bytes(Rc::new(bytes)))
                } else {
                    String::from_utf8(bytes)
                        .map(VmValue::String)
                        .map_err(|_| error(span, "资源不是 UTF-8 文字"))
                }
            }
            Std::ResourceList => {
                let requested = vm_string(&arguments[0], "资源.目录", span)?;
                let mut names: Vec<String> = if let Some(resources) = &self.application_resources {
                    let key = crate::application::normalize_resource_directory_key(requested)
                        .map_err(|runtime_error| application_error(span, runtime_error))?;
                    let prefix = if key.is_empty() {
                        String::new()
                    } else {
                        format!("{}/", key.trim_end_matches('/'))
                    };
                    resources
                        .keys()
                        .filter_map(|path| {
                            path.strip_prefix(&prefix)
                                .and_then(|rest| rest.split('/').next())
                                .map(str::to_owned)
                        })
                        .collect()
                } else {
                    crate::application::list_declared_resource_directory(
                        self.package_root.as_deref(),
                        &self.package_module_roots,
                        requested,
                    )
                    .map_err(|runtime_error| application_error(span, runtime_error))?
                };
                names.sort();
                names.dedup();
                Ok(VmValue::List(Rc::new(RefCell::new(
                    names.into_iter().map(VmValue::String).collect(),
                ))))
            }
            Std::NativeLoad => {
                let package = vm_string(&arguments[0], "原生.加载", span)?;
                self.load_native_v2(package, directory, span)
                    .map(VmValue::NativeModuleV2)
            }
            Std::NativeCall => {
                let VmValue::NativeModuleV2(extension) = &arguments[0] else {
                    return Err(error(span, "“原生.调用”第一参数须为 ABI v2 原生模块"));
                };
                let function = vm_string(&arguments[1], "原生.调用", span)?;
                let call_arguments = match &arguments[2] {
                    VmValue::List(values) => values.borrow().clone(),
                    VmValue::Tuple(values) => values.as_ref().clone(),
                    value => {
                        return Err(error(
                            span,
                            format!("“原生.调用”第三参数须为列或元，不可为{}", value.type_name()),
                        ));
                    }
                };
                self.call_native_v2(
                    extension.clone(),
                    function,
                    &call_arguments,
                    span,
                    directory,
                )
            }
            Std::NativeCloseResource => {
                let VmValue::NativeResource(handle) = arguments[0] else {
                    return Err(error(span, "“原生.关闭资源”须收原生资源"));
                };
                self.host_state
                    .resources
                    .borrow_mut()
                    .close(handle)
                    .map_err(|runtime_error| host_event_error(span, runtime_error))?;
                Ok(VmValue::Nil)
            }
            Std::NativeResourceType => {
                let VmValue::NativeResource(handle) = arguments[0] else {
                    return Err(error(span, "“原生.资源类型”须收原生资源"));
                };
                let type_name = self
                    .host_state
                    .resources
                    .borrow()
                    .info(handle)
                    .map_err(|runtime_error| host_event_error(span, runtime_error))?
                    .type_name;
                Ok(VmValue::String(type_name))
            }
            Std::NativeLeakStatistics => {
                let statistics = self.host_state.resources.borrow().leak_statistics();
                Ok(VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    statistics
                        .into_iter()
                        .map(|(name, count)| (VmValue::String(name), VmValue::Number(count as f64)))
                        .collect(),
                )))))
            }
            Std::Sha256 => Ok(VmValue::String(crate::stdlib::sha256(vm_string(
                &arguments[0],
                "SHA256",
                span,
            )?))),
            Std::Sha256Bytes => {
                let bytes = vm_bytes(&arguments[0], "哈希.SHA256字节", span)?;
                Ok(VmValue::String(crate::stdlib::sha256_bytes(&bytes)))
            }
            Std::HmacSha256 => {
                let key = vm_bytes(&arguments[0], "哈希.HMACSHA256", span)?;
                let body = vm_bytes(&arguments[1], "哈希.HMACSHA256", span)?;
                crate::stdlib::hmac_sha256(&key, &body)
                    .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                    .map_err(|message| bytes_error(span, "BYTES_CRYPTO", message))
            }
            Std::ConstantTimeEqual => {
                let left = vm_bytes(&arguments[0], "哈希.恒时相等", span)?;
                let right = vm_bytes(&arguments[1], "哈希.恒时相等", span)?;
                Ok(VmValue::Bool(crate::stdlib::constant_time_equal(
                    &left, &right,
                )))
            }
            Std::HexEncode => Ok(VmValue::String(crate::stdlib::hex_encode(vm_string(
                &arguments[0],
                "十六进制",
                span,
            )?))),
            Std::HexDecode => {
                crate::stdlib::hex_decode(vm_string(&arguments[0], "解十六进制", span)?)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message))
            }
            Std::HexEncodeBytes => {
                let bytes = vm_bytes(&arguments[0], "编码.十六进制字节", span)?;
                Ok(VmValue::String(crate::stdlib::hex_encode_bytes(&bytes)))
            }
            Std::HexDecodeBytes => crate::stdlib::hex_decode_bytes(vm_string(
                &arguments[0],
                "编码.解十六进制字节",
                span,
            )?)
            .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
            .map_err(|message| {
                if message.starts_with("BYTES_LIMIT") {
                    bytes_error(span, "BYTES_LIMIT", message)
                } else {
                    error(span, message)
                }
            }),
            Std::PercentEncode => Ok(VmValue::String(crate::stdlib::percent_encode(vm_string(
                &arguments[0],
                "百分号",
                span,
            )?))),
            Std::PercentDecode => {
                crate::stdlib::percent_decode(vm_string(&arguments[0], "解百分号", span)?)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message))
            }
            Std::StatsSum => vm_statistic(arguments, "总和", crate::stdlib::stats_sum, span),
            Std::StatsMean => vm_statistic(arguments, "平均", crate::stdlib::stats_mean, span),
            Std::StatsMedian => {
                vm_statistic(arguments, "中位数", crate::stdlib::stats_median, span)
            }
            Std::StatsVariance => {
                vm_statistic(arguments, "方差", crate::stdlib::stats_variance, span)
            }
            Std::StatsStddev => {
                vm_statistic(arguments, "标准差", crate::stdlib::stats_stddev, span)
            }
            Std::CsvParse => {
                let rows = crate::stdlib::csv_parse(vm_string(&arguments[0], "CSV.解析", span)?)
                    .map_err(|message| error(span, message))?;
                Ok(VmValue::List(Rc::new(RefCell::new(
                    rows.into_iter()
                        .map(|row| {
                            VmValue::List(Rc::new(RefCell::new(
                                row.into_iter().map(VmValue::String).collect(),
                            )))
                        })
                        .collect(),
                ))))
            }
            Std::CsvStringify => Ok(VmValue::String(crate::stdlib::csv_stringify(
                &vm_string_table(&arguments[0], "CSV.序列化", span)?,
            ))),
            Std::RandomUnit => crate::stdlib::seeded_random_unit(number(&arguments[0], span)?)
                .map(VmValue::Number)
                .map_err(|message| error(span, message)),
            Std::RandomInteger => crate::stdlib::seeded_random_integer(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
                number(&arguments[2], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::RandomBool => crate::stdlib::seeded_random_bool(number(&arguments[0], span)?)
                .map(VmValue::Bool)
                .map_err(|message| error(span, message)),
            Std::SecureRandomBytes => {
                let length = vm_nonnegative_usize(
                    &arguments[0],
                    "随机.安全字节",
                    crate::stdlib::SECURE_RANDOM_MAX_BYTES,
                    span,
                )?;
                crate::stdlib::secure_random_bytes(length)
                    .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                    .map_err(|message| bytes_error(span, "BYTES_RANDOM", message))
            }
            Std::StableUuid => Ok(VmValue::String(crate::stdlib::stable_uuid(vm_string(
                &arguments[0],
                "标识.稳定UUID",
                span,
            )?))),
            Std::IsUuid => Ok(VmValue::Bool(crate::stdlib::is_uuid(vm_string(
                &arguments[0],
                "标识.是否UUID",
                span,
            )?))),
            Std::StableShortId => crate::stdlib::stable_short_id(
                vm_string(&arguments[0], "标识.稳定短码", span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::TemplateInterpolate => crate::stdlib::template_interpolate(
                vm_string(&arguments[0], "模板.插值", span)?,
                vm_string(&arguments[1], "模板.插值", span)?,
                vm_string(&arguments[2], "模板.插值", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::HtmlEscape => Ok(VmValue::String(crate::stdlib::html_escape(vm_string(
                &arguments[0],
                "模板.转义HTML",
                span,
            )?))),
            Std::HtmlUnescape => Ok(VmValue::String(crate::stdlib::html_unescape(vm_string(
                &arguments[0],
                "模板.反转义HTML",
                span,
            )?))),
            Std::IsEmail => Ok(VmValue::Bool(crate::stdlib::is_email(vm_string(
                &arguments[0],
                "校验.电子邮件",
                span,
            )?))),
            Std::IsIpv4 => Ok(VmValue::Bool(crate::stdlib::is_ipv4(vm_string(
                &arguments[0],
                "校验.IPv4",
                span,
            )?))),
            Std::IsHexColor => Ok(VmValue::Bool(crate::stdlib::is_hex_color(vm_string(
                &arguments[0],
                "校验.十六进制色",
                span,
            )?))),
            Std::IsIdentifier => Ok(VmValue::Bool(crate::stdlib::is_identifier(vm_string(
                &arguments[0],
                "校验.标识符",
                span,
            )?))),
            Std::Base64Encode => Ok(VmValue::String(crate::stdlib::base64_encode(vm_string(
                &arguments[0],
                "Base64.编码",
                span,
            )?))),
            Std::Base64Decode => {
                crate::stdlib::base64_decode(vm_string(&arguments[0], "Base64.解码", span)?)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message))
            }
            Std::Base64UrlEncode => Ok(VmValue::String(crate::stdlib::base64_url_encode(
                vm_string(&arguments[0], "Base64.网址编码", span)?,
            ))),
            Std::Base64UrlDecode => crate::stdlib::base64_url_decode(vm_string(
                &arguments[0],
                "Base64.解网址编码",
                span,
            )?)
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Base64EncodeBytes => {
                let bytes = vm_bytes(&arguments[0], "Base64.编码字节", span)?;
                Ok(VmValue::String(crate::stdlib::base64_encode_bytes(&bytes)))
            }
            Std::Base64DecodeBytes => crate::stdlib::base64_decode_bytes(vm_string(
                &arguments[0],
                "Base64.解码字节",
                span,
            )?)
            .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
            .map_err(|message| {
                if message.starts_with("BYTES_LIMIT") {
                    bytes_error(span, "BYTES_LIMIT", message)
                } else {
                    error(span, message)
                }
            }),
            Std::Base64UrlEncodeBytes => {
                let bytes = vm_bytes(&arguments[0], "Base64.网址编码字节", span)?;
                Ok(VmValue::String(crate::stdlib::base64_url_encode_bytes(
                    &bytes,
                )))
            }
            Std::Base64UrlDecodeBytes => crate::stdlib::base64_url_decode_bytes(vm_string(
                &arguments[0],
                "Base64.解网址编码字节",
                span,
            )?)
            .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
            .map_err(|message| {
                if message.starts_with("BYTES_LIMIT") {
                    bytes_error(span, "BYTES_LIMIT", message)
                } else {
                    error(span, message)
                }
            }),
            Std::RegexIsMatch => crate::stdlib::regex_is_match(
                vm_string(&arguments[0], "正则.匹配", span)?,
                vm_string(&arguments[1], "正则.匹配", span)?,
            )
            .map(VmValue::Bool)
            .map_err(|message| error(span, message)),
            Std::RegexFirst => crate::stdlib::regex_first(
                vm_string(&arguments[0], "正则.首项", span)?,
                vm_string(&arguments[1], "正则.首项", span)?,
            )
            .map(vm_optional_string)
            .map_err(|message| error(span, message)),
            Std::RegexFindAll => crate::stdlib::regex_find_all(
                vm_string(&arguments[0], "正则.查找全部", span)?,
                vm_string(&arguments[1], "正则.查找全部", span)?,
            )
            .map(|items| {
                VmValue::List(Rc::new(RefCell::new(
                    items.into_iter().map(VmValue::String).collect(),
                )))
            })
            .map_err(|message| error(span, message)),
            Std::RegexCaptures => crate::stdlib::regex_captures(
                vm_string(&arguments[0], "正则.捕获", span)?,
                vm_string(&arguments[1], "正则.捕获", span)?,
            )
            .map(|captures| match captures {
                Some(groups) => VmValue::List(Rc::new(RefCell::new(
                    groups.into_iter().map(vm_optional_string).collect(),
                ))),
                None => VmValue::Nil,
            })
            .map_err(|message| error(span, message)),
            Std::RegexReplaceAll => crate::stdlib::regex_replace_all(
                vm_string(&arguments[0], "正则.替换全部", span)?,
                vm_string(&arguments[1], "正则.替换全部", span)?,
                vm_string(&arguments[2], "正则.替换全部", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::RegexSplit => crate::stdlib::regex_split(
                vm_string(&arguments[0], "正则.分割", span)?,
                vm_string(&arguments[1], "正则.分割", span)?,
            )
            .map(|parts| {
                VmValue::List(Rc::new(RefCell::new(
                    parts.into_iter().map(VmValue::String).collect(),
                )))
            })
            .map_err(|message| error(span, message)),
            Std::UrlIsValid => Ok(VmValue::Bool(crate::stdlib::url_is_valid(vm_string(
                &arguments[0],
                "URL.是否合法",
                span,
            )?))),
            Std::UrlScheme => {
                crate::stdlib::url_scheme(vm_string(&arguments[0], "URL.协议", span)?)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message))
            }
            Std::UrlHost => crate::stdlib::url_host(vm_string(&arguments[0], "URL.主机", span)?)
                .map(vm_optional_string)
                .map_err(|message| error(span, message)),
            Std::UrlPort => crate::stdlib::url_port(vm_string(&arguments[0], "URL.端口", span)?)
                .map(|port| port.map_or(VmValue::Nil, VmValue::Number))
                .map_err(|message| error(span, message)),
            Std::UrlPath => crate::stdlib::url_path(vm_string(&arguments[0], "URL.路径", span)?)
                .map(VmValue::String)
                .map_err(|message| error(span, message)),
            Std::UrlQueryValue => crate::stdlib::url_query_value(
                vm_string(&arguments[0], "URL.查询值", span)?,
                vm_string(&arguments[1], "URL.查询值", span)?,
            )
            .map(vm_optional_string)
            .map_err(|message| error(span, message)),
            Std::UrlJoin => crate::stdlib::url_join(
                vm_string(&arguments[0], "URL.合并", span)?,
                vm_string(&arguments[1], "URL.合并", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::DateIsValid => Ok(VmValue::Bool(crate::stdlib::date_is_valid(vm_string(
                &arguments[0],
                "日期.是否合法",
                span,
            )?))),
            Std::DateIsLeapYear => crate::stdlib::date_is_leap_year(number(&arguments[0], span)?)
                .map(VmValue::Bool)
                .map_err(|message| error(span, message)),
            Std::DateAddDays => crate::stdlib::date_add_days(
                vm_string(&arguments[0], "日期.加天", span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::DateDaysBetween => crate::stdlib::date_days_between(
                vm_string(&arguments[0], "日期.相差天数", span)?,
                vm_string(&arguments[1], "日期.相差天数", span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::HttpDate => {
                let millis = vm_nonnegative_safe_u64(&arguments[0], "日期.HTTP日期", span)?;
                crate::stdlib::format_http_date(millis)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message))
            }
            Std::ParseHttpDate => Ok(crate::stdlib::parse_http_date(vm_string(
                &arguments[0],
                "日期.解析HTTP日期",
                span,
            )?)
            .map_or(VmValue::Nil, |millis| VmValue::Number(millis as f64))),
            Std::MathRem => {
                let left = number(&arguments[0], span)?;
                let right = number(&arguments[1], span)?;
                if right == 0.0 {
                    return Err(error(span, "“数学.取模”除数不可为零"));
                }
                Ok(VmValue::Number(left % right))
            }
            Std::FileCreateDirExclusive => {
                let path = vm_string(&arguments[0], "文件.创建单目录", span)?;
                crate::stdlib_v15::file_create_dir_exclusive(path, &self.permissions)
                    .map(|()| VmValue::Nil)
                    .map_err(|message| error(span, message))
            }
            Std::FileStreamOpen => {
                let path = vm_string(&arguments[0], "文件.打开", span)?;
                let mode = vm_string(&arguments[1], "文件.打开", span)?;
                self.file_streams
                    .open(path, mode, &self.permissions)
                    .map(|id| VmValue::Number(id as f64))
                    .map_err(|message| error(span, message))
            }
            Std::FileStreamRead => {
                let handle = vm_nonnegative_safe_u64(&arguments[0], "文件.流读", span)?;
                let max_bytes = vm_nonnegative_usize(
                    &arguments[1],
                    "文件.流读",
                    crate::stdlib::BYTES_MAX_VALUE_BYTES,
                    span,
                )?;
                self.file_streams
                    .read(handle, max_bytes)
                    .map(|bytes| VmValue::Bytes(Rc::new(bytes)))
                    .map_err(|message| error(span, message))
            }
            Std::FileStreamWrite => {
                let handle = vm_nonnegative_safe_u64(&arguments[0], "文件.流写", span)?;
                let written = match &arguments[1] {
                    VmValue::Bytes(bytes) => self.file_streams.write(handle, bytes.as_ref()),
                    VmValue::String(text) => self.file_streams.write(handle, text.as_bytes()),
                    value => {
                        return Err(error(
                            span,
                            format!(
                                "“文件.流写”第二参数须为字节串或文，不可为{}",
                                value.type_name()
                            ),
                        ));
                    }
                };
                written
                    .map(|count| VmValue::Number(count as f64))
                    .map_err(|message| error(span, message))
            }
            Std::FileStreamSeek => {
                let handle = vm_nonnegative_safe_u64(&arguments[0], "文件.流定位", span)?;
                let offset_num = number(&arguments[1], span)?;
                if !offset_num.is_finite() || offset_num.fract() != 0.0 {
                    return Err(error(span, "“文件.流定位”偏移须为整数"));
                }
                let whence = vm_string(&arguments[2], "文件.流定位", span)?;
                self.file_streams
                    .seek(handle, offset_num as i64, whence)
                    .map(|pos| VmValue::Number(pos as f64))
                    .map_err(|message| error(span, message))
            }
            Std::FileStreamFlush => {
                let handle = vm_nonnegative_safe_u64(&arguments[0], "文件.流刷新", span)?;
                self.file_streams
                    .flush(handle)
                    .map(|()| VmValue::Nil)
                    .map_err(|message| error(span, message))
            }
            Std::FileStreamClose => {
                let handle = vm_nonnegative_safe_u64(&arguments[0], "文件.流关闭", span)?;
                self.file_streams
                    .close(handle)
                    .map(|()| VmValue::Nil)
                    .map_err(|message| error(span, message))
            }
            Std::HttpDownloadToFile => {
                let method = vm_string(&arguments[0], "网络.下载到文件", span)?;
                let url = vm_string(&arguments[1], "网络.下载到文件", span)?;
                let headers = vm_string_map(&arguments[2], "网络.下载到文件", span)?;
                let body = match &arguments[3] {
                    VmValue::Nil => None,
                    VmValue::Bytes(bytes) => Some(bytes.clone()),
                    value => {
                        return Err(bytes_error(
                            span,
                            "BYTES_TYPE",
                            format!(
                                "“网络.下载到文件”第 4 参数须为字节串或空，不可为{}",
                                value.type_name()
                            ),
                        ));
                    }
                };
                let dest = vm_string(&arguments[4], "网络.下载到文件", span)?;
                let timeout = vm_positive_u64(&arguments[5], "网络.下载到文件", "超时毫秒", span)?;
                #[cfg(not(target_family = "wasm"))]
                if self.fiber_yield_allowed {
                    let method = method.to_owned();
                    let url = url.to_owned();
                    let body = body.map(|b| b.as_ref().clone());
                    let dest = dest.to_owned();
                    let permissions = self.permissions.clone();
                    return self.spawn_fiber_background(span, move || {
                        BackgroundOpResult::HttpDownload(
                            crate::stdlib::http_download_to_file_guarded(
                                &method,
                                &url,
                                &headers,
                                body.as_deref(),
                                &dest,
                                timeout,
                                &permissions,
                            ),
                        )
                    });
                }
                let downloaded = crate::stdlib::http_download_to_file_guarded(
                    method,
                    url,
                    &headers,
                    body.as_deref().map(Vec::as_slice),
                    dest,
                    timeout,
                    &self.permissions,
                )
                .map_err(|source| network_error(span, source))?;
                let resp_headers = VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    downloaded
                        .headers
                        .into_iter()
                        .map(|(name, value)| (VmValue::String(name), VmValue::String(value)))
                        .collect(),
                ))));
                Ok(vm_string_key_map(vec![
                    ("状态", VmValue::Number(f64::from(downloaded.status))),
                    ("地址", VmValue::String(downloaded.url)),
                    ("字节数", VmValue::Number(downloaded.bytes as f64)),
                    ("首部", resp_headers),
                ]))
            }
            Std::SocketTlsListen => {
                let address = vm_string(&arguments[0], "套接字.TLS监听", span)?;
                let cert_path = vm_string(&arguments[1], "套接字.TLS监听", span)?;
                let key_path = vm_string(&arguments[2], "套接字.TLS监听", span)?;
                crate::stdlib::socket_tls_listen_guarded(
                    address,
                    cert_path,
                    key_path,
                    &self.permissions,
                    &self.socket_quota,
                )
                .map(|socket| VmValue::Socket(Rc::new(RefCell::new(socket))))
                .map_err(|source| socket_error(span, source))
            }
            Std::BitAnd => crate::stdlib_v15::bit_and(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitOr => crate::stdlib_v15::bit_or(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitXor => crate::stdlib_v15::bit_xor(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitNot => crate::stdlib_v15::bit_not(number(&arguments[0], span)?)
                .map(VmValue::Number)
                .map_err(|message| error(span, message)),
            Std::BitShl => crate::stdlib_v15::bit_shl(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitShr => crate::stdlib_v15::bit_shr(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitUshr => crate::stdlib_v15::bit_ushr(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitRotl => crate::stdlib_v15::bit_rotl(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::BitRotr => crate::stdlib_v15::bit_rotr(
                number(&arguments[0], span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::Int64Parse => {
                crate::stdlib_v15::int64_parse(vm_string(&arguments[0], "整64.解析", span)?)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message))
            }
            Std::Int64FromNumber => match &arguments[0] {
                VmValue::Int(value) => Ok(VmValue::String(value.to_string())),
                other => crate::stdlib_v15::int64_from_number(number(other, span)?)
                    .map(VmValue::String)
                    .map_err(|message| error(span, message)),
            },
            Std::Int64Add => crate::stdlib_v15::int64_add(
                vm_string(&arguments[0], "整64.加", span)?,
                vm_string(&arguments[1], "整64.加", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Sub => crate::stdlib_v15::int64_sub(
                vm_string(&arguments[0], "整64.减", span)?,
                vm_string(&arguments[1], "整64.减", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Mul => crate::stdlib_v15::int64_mul(
                vm_string(&arguments[0], "整64.乘", span)?,
                vm_string(&arguments[1], "整64.乘", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Div => crate::stdlib_v15::int64_div(
                vm_string(&arguments[0], "整64.除", span)?,
                vm_string(&arguments[1], "整64.除", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Rem => crate::stdlib_v15::int64_rem(
                vm_string(&arguments[0], "整64.取模", span)?,
                vm_string(&arguments[1], "整64.取模", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Cmp => crate::stdlib_v15::int64_cmp(
                vm_string(&arguments[0], "整64.比较", span)?,
                vm_string(&arguments[1], "整64.比较", span)?,
            )
            .map(VmValue::Number)
            .map_err(|message| error(span, message)),
            Std::Int64And => crate::stdlib_v15::int64_and(
                vm_string(&arguments[0], "整64.与", span)?,
                vm_string(&arguments[1], "整64.与", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Or => crate::stdlib_v15::int64_or(
                vm_string(&arguments[0], "整64.或", span)?,
                vm_string(&arguments[1], "整64.或", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Xor => crate::stdlib_v15::int64_xor(
                vm_string(&arguments[0], "整64.异或", span)?,
                vm_string(&arguments[1], "整64.异或", span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Shl => crate::stdlib_v15::int64_shl(
                vm_string(&arguments[0], "整64.左移", span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::Int64Shr => crate::stdlib_v15::int64_shr(
                vm_string(&arguments[0], "整64.右移", span)?,
                number(&arguments[1], span)?,
            )
            .map(VmValue::String)
            .map_err(|message| error(span, message)),
            Std::TaskSleep => {
                let millis = number(&arguments[0], span)?;
                if !millis.is_finite() || !(0.0..=60_000.0).contains(&millis) {
                    return Err(error(span, "“任务.休眠”毫秒数须在 0 至 60000 之间"));
                }
                if self.fiber_yield_allowed && millis > 0.0 {
                    let deadline = std::time::Instant::now()
                        + std::time::Duration::from_secs_f64(millis / 1000.0);
                    return self.suspend_fiber(FiberSuspension::SleepUntil { deadline }, span);
                }
                if millis > 0.0 {
                    std::thread::sleep(std::time::Duration::from_secs_f64(millis / 1000.0));
                }
                Ok(VmValue::Nil)
            }
            Std::TaskYield => {
                if self.fiber_yield_allowed {
                    return self.suspend_fiber(FiberSuspension::YieldOnce, span);
                }
                Ok(VmValue::Nil)
            }
            Std::TaskState => match &arguments[0] {
                VmValue::Task(task) => {
                    let label = match &task.borrow().state {
                        VmTaskState::Pending { .. } => "待行",
                        VmTaskState::Running => "运行中",
                        VmTaskState::Completed(_) => "已成",
                        VmTaskState::Failed(_) => "已败",
                        VmTaskState::Cancelled => "已取消",
                    };
                    Ok(VmValue::String(label.into()))
                }
                value => Err(error(
                    span,
                    format!("“任务.状态”须收任务，不可收{}", value.type_name()),
                )),
            },
            Std::TaskCancel => match &arguments[0] {
                VmValue::Task(task) => {
                    let mut state = task.borrow_mut();
                    if matches!(state.state, VmTaskState::Pending { .. }) {
                        state.state = VmTaskState::Cancelled;
                        Ok(VmValue::Bool(true))
                    } else {
                        Ok(VmValue::Bool(false))
                    }
                }
                value => Err(error(
                    span,
                    format!("“任务.取消”须收任务，不可收{}", value.type_name()),
                )),
            },
            Std::TaskIsDone => match &arguments[0] {
                VmValue::Task(task) => Ok(VmValue::Bool(matches!(
                    task.borrow().state,
                    VmTaskState::Completed(_) | VmTaskState::Failed(_) | VmTaskState::Cancelled
                ))),
                value => Err(error(
                    span,
                    format!("“任务.是否完成”须收任务，不可收{}", value.type_name()),
                )),
            },
            Std::TaskIsCancelled => match &arguments[0] {
                VmValue::Task(task) => Ok(VmValue::Bool(matches!(
                    task.borrow().state,
                    VmTaskState::Cancelled
                ))),
                value => Err(error(
                    span,
                    format!("“任务.是否取消”须收任务，不可收{}", value.type_name()),
                )),
            },
            Std::TaskRace => self.race_tasks(&arguments[0], span),
        }
    }

    fn load_native_v2(
        &mut self,
        package_name: &str,
        directory: &Path,
        span: &Span,
    ) -> Result<Rc<native_abi_v2::NativeExtensionV2>, VmError> {
        if let Some(native_modules) = &self.application_native_modules {
            let module = native_modules.get(package_name).ok_or_else(|| {
                error(span, format!("YXB 没有名为“{package_name}”的锁定原生模块"))
            })?;
            if module.metadata.abi != native_abi_v2::NATIVE_ABI_VERSION_V2 {
                return Err(error(
                    span,
                    format!(
                        "YXB 原生模块“{package_name}”使用 ABI {}，标准:原生只支持 ABI v2",
                        module.metadata.abi
                    ),
                ));
            }
            let artifact = crate::package::NativeArtifact {
                abi: module.metadata.abi,
                target: module.metadata.target.clone(),
                path: module.metadata.file.clone(),
                checksum: module.metadata.checksum.clone(),
                size: module.metadata.size,
            };
            let cache_key = format!("yxb:{package_name}:{}", artifact.checksum);
            if let Some(extension) = self.native_extensions_v2.get(&cache_key) {
                self.permissions
                    .check_native_extension(&artifact.path)
                    .map_err(|permission_error| {
                        native_v2_error(
                            span,
                            crate::native_abi_v2::native_error(
                                "NATIVE_PERMISSION",
                                permission_error.to_string(),
                            ),
                        )
                    })?;
                return Ok(extension.clone());
            }
            let extension = native_abi_v2::NativeExtensionV2::load_verified_bytes(
                &module.bytes,
                &artifact,
                &self.permissions,
                package_name,
                native_abi_v2::NativeLoadAuthority::NativeExtension,
            )
            .map_err(|runtime_error| native_v2_error(span, runtime_error))?;
            let extension = Rc::new(extension);
            self.native_extensions_v2
                .insert(cache_key, extension.clone());
            return Ok(extension);
        }
        let (dependency, capabilities) =
            crate::package::resolve_native_dependency_scoped_with_opened_capabilities(
                &self.package_module_roots,
                self.package_root.as_deref(),
                directory,
                package_name,
            )
            .map_err(|runtime_error| package_error(span, runtime_error))?;
        capabilities
            .extend(&mut self.package_module_roots)
            .map_err(|runtime_error| package_path_error(span, runtime_error))?;
        let artifact = dependency.locked.native.as_ref().ok_or_else(|| {
            error(
                span,
                format!("所选锁定包“{package_name}”没有当前目标的原生制品"),
            )
        })?;
        let artifact_path = dependency.root.join(&artifact.path);
        let cache_key = format!("disk:{}:{}", dependency.locked.id, artifact.checksum);
        if let Some(extension) = self.native_extensions_v2.get(&cache_key) {
            self.permissions
                .check_native_extension(&artifact_path)
                .map_err(|permission_error| {
                    native_v2_error(
                        span,
                        crate::native_abi_v2::native_error(
                            "NATIVE_PERMISSION",
                            permission_error.to_string(),
                        ),
                    )
                })?;
            return Ok(extension.clone());
        }
        let source = capabilities
            .roots()
            .resolve_existing_file(
                &artifact_path,
                crate::package::PackagePathPurpose::ManifestReference,
            )
            .map_err(|runtime_error| package_path_error(span, runtime_error))?
            .ok_or_else(|| error(span, "锁定原生制品不属于解析阶段打开的依赖根"))?;
        let extension = native_abi_v2::NativeExtensionV2::load_verified_file(
            source,
            artifact,
            &self.permissions,
            package_name,
            native_abi_v2::NativeLoadAuthority::NativeExtension,
        )
        .map_err(|runtime_error| native_v2_error(span, runtime_error))?;
        let extension = Rc::new(extension);
        self.native_extensions_v2
            .insert(cache_key, extension.clone());
        Ok(extension)
    }

    fn call_native_v2(
        &mut self,
        extension: Rc<native_abi_v2::NativeExtensionV2>,
        function: &str,
        arguments: &[VmValue],
        span: &Span,
        directory: &Path,
    ) -> Result<VmValue, VmError> {
        let mut temporary_callbacks = Vec::new();
        let host_arguments = arguments
            .iter()
            .map(|argument| self.vm_to_host_value(argument, span, &mut temporary_callbacks))
            .collect::<Result<Vec<_>, _>>()?;
        let run_guard = if matches!(function, "run" | "运行" | "应用运行") {
            Some(
                self.host_state
                    .shared
                    .event_loop
                    .begin_run()
                    .map_err(|runtime_error| host_event_error(span, runtime_error))?,
            )
        } else {
            None
        };
        let vm_pointer: *mut Vm = self;
        let previous_vm = self.host_state.vm.replace(vm_pointer);
        let previous_directory = std::mem::replace(
            &mut *self.host_state.current_directory.borrow_mut(),
            directory.to_path_buf(),
        );
        let previous_extension = self
            .host_state
            .active_extension
            .borrow_mut()
            .replace(extension.name().to_owned());
        let previous_pump_error = self.host_state.last_pump_error.borrow_mut().take();
        let native_result = extension.call(function, &host_arguments, Some(&self.host_state.host));
        let call_pump_error = self.host_state.last_pump_error.borrow_mut().take();
        self.host_state.vm.set(previous_vm);
        *self.host_state.current_directory.borrow_mut() = previous_directory;
        *self.host_state.active_extension.borrow_mut() = previous_extension;
        *self.host_state.last_pump_error.borrow_mut() = previous_pump_error;
        drop(run_guard);
        let callback_release_error = {
            let mut callbacks = self.host_state.callbacks.borrow_mut();
            temporary_callbacks
                .into_iter()
                .find_map(|callback| callbacks.release(callback).err())
        };
        if let Some(runtime_error) = call_pump_error {
            return Err(runtime_error);
        }
        if let Some(runtime_error) = callback_release_error {
            return Err(host_event_error(span, runtime_error));
        }
        match native_result.map_err(|runtime_error| native_v2_error(span, runtime_error))? {
            native_abi_v2::NativeV2CallResult::Value(value) => {
                let value = Self::host_to_vm_value(value, span)?;
                self.track_value_tree(&value);
                Ok(value)
            }
            native_abi_v2::NativeV2CallResult::Resource(resource) => {
                let type_name = resource.type_name().to_owned();
                let parent = resource.parent();
                let raw_pointer = resource.as_raw() as usize;
                let extension_name = extension.name().to_owned();
                let handle = self
                    .host_state
                    .resources
                    .borrow_mut()
                    .create_native(type_name, extension_name, parent, raw_pointer, move || {
                        drop(resource)
                    })
                    .map_err(|runtime_error| host_event_error(span, runtime_error))?;
                Ok(VmValue::NativeResource(handle))
            }
        }
    }

    fn vm_to_host_value(
        &self,
        value: &VmValue,
        span: &Span,
        temporary_callbacks: &mut Vec<u64>,
    ) -> Result<host_events::HostValue, VmError> {
        Ok(match value {
            VmValue::Nil => host_events::HostValue::Nil,
            VmValue::Bool(value) => host_events::HostValue::Bool(*value),
            VmValue::Int(value) => host_events::HostValue::Integer(*value),
            VmValue::Number(value) if !value.is_finite() => {
                return Err(error(span, "非有限数不可传给 ABI v2"));
            }
            VmValue::Number(value) => host_events::HostValue::Number(*value),
            VmValue::String(value) => host_events::HostValue::String(value.clone()),
            VmValue::Bytes(value) => host_events::HostValue::Bytes(value.as_ref().clone()),
            VmValue::List(values) => host_events::HostValue::Array(
                values
                    .borrow()
                    .iter()
                    .map(|value| self.vm_to_host_value(value, span, temporary_callbacks))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            VmValue::Tuple(values) => host_events::HostValue::Array(
                values
                    .iter()
                    .map(|value| self.vm_to_host_value(value, span, temporary_callbacks))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            VmValue::Map(map) => host_events::HostValue::Map(
                map.borrow()
                    .entries
                    .iter()
                    .map(|(key, value)| {
                        Ok((
                            self.vm_to_host_value(key, span, temporary_callbacks)?,
                            self.vm_to_host_value(value, span, temporary_callbacks)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, VmError>>()?,
            ),
            VmValue::Closure(_)
            | VmValue::BoundMethod(_, _)
            | VmValue::BoundEnumMethod(_, _)
            | VmValue::EnumVariantCtor(_, _)
            | VmValue::Native(_) => {
                let callback = self
                    .host_state
                    .callbacks
                    .borrow_mut()
                    .create(value.clone())
                    .map_err(|runtime_error| host_event_error(span, runtime_error))?;
                temporary_callbacks.push(callback);
                host_events::HostValue::Callback(callback)
            }
            VmValue::NativeResource(handle) => host_events::HostValue::Resource(*handle),
            value => {
                return Err(error(span, format!("{}不可传给 ABI v2", value.type_name())));
            }
        })
    }

    fn host_to_vm_value(value: host_events::HostValue, span: &Span) -> Result<VmValue, VmError> {
        Ok(match value {
            host_events::HostValue::Nil => VmValue::Nil,
            host_events::HostValue::Bool(value) => VmValue::Bool(value),
            host_events::HostValue::Integer(value) => VmValue::Int(value),
            host_events::HostValue::Number(value) => VmValue::Number(value),
            host_events::HostValue::String(value) => VmValue::String(value),
            host_events::HostValue::Bytes(value) => VmValue::Bytes(Rc::new(value)),
            host_events::HostValue::Array(values) => VmValue::List(Rc::new(RefCell::new(
                values
                    .into_iter()
                    .map(|value| Self::host_to_vm_value(value, span))
                    .collect::<Result<Vec<_>, _>>()?,
            ))),
            host_events::HostValue::Map(entries) => {
                VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                    entries
                        .into_iter()
                        .map(|(key, value)| {
                            Ok((
                                Self::host_to_vm_value(key, span)?,
                                Self::host_to_vm_value(value, span)?,
                            ))
                        })
                        .collect::<Result<Vec<_>, VmError>>()?,
                ))))
            }
            host_events::HostValue::Resource(handle) => VmValue::NativeResource(handle),
            host_events::HostValue::Callback(_) => {
                return Err(error(span, "原生扩展不可向言序返回外部回调句柄"));
            }
            host_events::HostValue::Error {
                code,
                message,
                details,
            } => VmValue::Error(Rc::new(VmErrorValue {
                code: "NATIVE_ERROR",
                category: "原生".into(),
                message: if let Some(details) = details {
                    format!("[{code}] {message}（详情：{details:?}）")
                } else {
                    format!("[{code}] {message}")
                },
                frames: Vec::new(),
                span: span.clone(),
            })),
        })
    }

    fn pump_host_events(&mut self, maximum_events: usize) -> Result<usize, VmError> {
        let mut processed = 0;
        while processed < maximum_events {
            let event = match self.host_state.shared.event_loop.try_next() {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(runtime_error) => {
                    return Err(host_event_error(&Span::synthetic(), runtime_error));
                }
            };
            processed += 1;
            match event {
                host_events::HostEvent::Callback {
                    callback,
                    arguments,
                } => {
                    let callable = self.host_state.callbacks.borrow().get(callback).map_err(
                        |runtime_error| host_event_error(&Span::synthetic(), runtime_error),
                    )?;
                    let arguments = arguments
                        .into_iter()
                        .map(|argument| Self::host_to_vm_value(argument, &Span::synthetic()))
                        .collect::<Result<Vec<_>, _>>()?;
                    let directory = self.host_state.current_directory.borrow().clone();
                    // 常驻程序（GUI、服务）的每个宿主回调独立计量步数预算，
                    // 防死循环检查仍对单次回调生效，但预算不再跨事件累计。
                    let saved_steps = self.resources.open_step_window();
                    let result =
                        self.call_value(callable, arguments, &Span::synthetic(), &directory);
                    self.resources.close_step_window(saved_steps);
                    result?;
                }
                host_events::HostEvent::Timer { timer, callback } => {
                    if let Some(callback) = callback {
                        let callable = self.host_state.callbacks.borrow().get(callback).map_err(
                            |runtime_error| host_event_error(&Span::synthetic(), runtime_error),
                        )?;
                        let directory = self.host_state.current_directory.borrow().clone();
                        let saved_steps = self.resources.open_step_window();
                        let result = self.call_value(
                            callable,
                            vec![VmValue::Number(timer as f64)],
                            &Span::synthetic(),
                            &directory,
                        );
                        self.resources.close_step_window(saved_steps);
                        result?;
                    }
                }
                host_events::HostEvent::Quit => {
                    host_events::HostEventLoop::quit(&self.host_state.shared.event_loop);
                    break;
                }
                host_events::HostEvent::MouseMove { .. }
                | host_events::HostEvent::WindowResize { .. }
                | host_events::HostEvent::Custom { .. }
                | host_events::HostEvent::Wake => {}
            }
        }
        Ok(processed)
    }

    fn load_module(
        &mut self,
        requested: &str,
        directory: &Path,
        span: &Span,
    ) -> Result<Rc<VmModule>, VmError> {
        crate::package::validate_portable_path_text(requested)
            .map_err(|runtime_error| package_path_error(span, runtime_error))?;
        if let Some(name) = requested.strip_prefix("标准:") {
            return self.standard_module(name, span);
        }
        if let Some(id) = requested.strip_prefix("归档:") {
            return self.load_application_module(id, directory, span);
        }
        let Some(loader) = self.source_module_loader else {
            return Err(error(span, "当前运行时仅支持导入归档模块或标准库"));
        };
        loader(self, requested, directory, span)
    }

    fn load_source_module(
        &mut self,
        requested: &str,
        directory: &Path,
        span: &Span,
    ) -> Result<Rc<VmModule>, VmError> {
        let (joined, package_import) = if let Some(name) = requested.strip_prefix("包:") {
            let (dependency, capabilities) = if self.opened_module_roots_only {
                crate::package::resolve_dependency_scoped_with_opened_capabilities(
                    &self.package_module_roots,
                    self.package_root.as_deref(),
                    directory,
                    name,
                )
            } else {
                crate::package::resolve_dependency_scoped_with_capabilities(
                    self.package_root.as_deref(),
                    directory,
                    name,
                )
            }
            .map_err(|runtime_error| package_error(span, runtime_error))?;
            capabilities
                .extend(&mut self.package_module_roots)
                .map_err(|runtime_error| package_path_error(span, runtime_error))?;
            (dependency.entry, true)
        } else {
            let path = Path::new(requested);
            if path.is_absolute() {
                (path.into(), false)
            } else {
                (directory.join(path), false)
            }
        };
        if !package_import && self.package_module_roots.matching_root(&joined).is_none() {
            self.permissions
                .check_file(&joined)
                .map_err(|permission| error(span, permission.to_string()))?;
        }
        let (resolved, authority) = if self.opened_module_roots_only {
            self.package_module_roots
                .resolve_import_file_from_opened_roots(directory, &joined, package_import)
        } else {
            self.package_module_roots
                .resolve_import_file(directory, &joined, package_import)
        }
        .map_err(|runtime_error| package_error(span, runtime_error))?;
        let canonical = resolved.path().to_path_buf();
        if let Err(permission) = self.permissions.check_file(&canonical)
            && !authority.is_verified()
        {
            return Err(error(span, permission.to_string()));
        }
        if let Some(module) = self.module_cache.get(&canonical) {
            self.cache_stats.module_hits += 1;
            return Ok(module.clone());
        }
        if let Some(start) = self
            .loading_modules
            .iter()
            .position(|path| path == &canonical)
        {
            let mut chain = self.loading_modules[start..]
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            chain.push(canonical.display().to_string());
            return Err(error(span, format!("模块循环相引：{}", chain.join(" → "))));
        }

        let resolved = resolved
            .open()
            .map_err(|runtime_error| package_error(span, runtime_error))?;
        self.loading_modules.push(canonical.clone());
        self.cache_stats.module_misses += 1;
        let result = (|| {
            let metadata = resolved
                .metadata()
                .map_err(|runtime_error| error(span, runtime_error.to_string()))?;
            let modified = metadata.modified().ok();
            let length = metadata.len();
            let cached = self
                .bytecode_cache
                .get(&canonical)
                .filter(|cache| cache.length == length && cache.modified == modified)
                .map(|cache| cache.exec_chunk.clone());
            let exec_chunk = if let Some(exec_chunk) = cached {
                self.cache_stats.module_hits += 1;
                exec_chunk
            } else {
                let source = crate::package::read_resolved_module_source_snapshot(resolved)
                    .map_err(|runtime_error| package_error(span, runtime_error))?;
                let statements = crate::parse_named(&source, canonical.display().to_string())
                    .map_err(|runtime_error| error(span, runtime_error.to_string()))?;
                let chunk = crate::bytecode::compile(&statements)
                    .map_err(|runtime_error| error(span, runtime_error.to_string()))?;
                let exec_chunk = ExecChunk::compile_top_level(&chunk);
                self.bytecode_cache.insert(
                    canonical.clone(),
                    CachedChunk {
                        length,
                        modified,
                        exec_chunk: exec_chunk.clone(),
                    },
                );
                exec_chunk
            };
            let environment = self.child_env(self.globals.clone());
            let module_directory = canonical.parent().unwrap_or_else(|| Path::new("."));
            self.run_exec_chunk(
                exec_chunk.clone(),
                environment.clone(),
                Rc::from(format!("模块“{}”", canonical.display())),
                span.clone(),
                Rc::new(module_directory.to_path_buf()),
                None,
            )?;
            Ok((exec_chunk, environment))
        })();
        self.loading_modules.pop();
        let (chunk, environment) = result?;
        let module = Rc::new(VmModule {
            name: canonical
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("无名")
                .into(),
            module_id: chunk.module_id.clone(),
            environment,
            exports: chunk.exports.iter().cloned().collect(),
        });
        self.module_cache.insert(canonical, module.clone());
        Ok(module)
    }

    fn load_application_module(
        &mut self,
        id: &str,
        directory: &Path,
        span: &Span,
    ) -> Result<Rc<VmModule>, VmError> {
        if let Some(module) = self.application_module_cache.get(id) {
            self.cache_stats.module_hits += 1;
            return Ok(module.clone());
        }
        if let Some(start) = self
            .loading_application_modules
            .iter()
            .position(|loading| loading == id)
        {
            let mut chain = self.loading_application_modules[start..].to_vec();
            chain.push(id.to_owned());
            return Err(error(
                span,
                format!("归档模块循环相引：{}", chain.join(" → ")),
            ));
        }
        let application_module = self
            .application_modules
            .get(id)
            .cloned()
            .ok_or_else(|| error(span, format!("YXB 未包含归档模块“{id}”")))?;
        self.loading_application_modules.push(id.to_owned());
        self.cache_stats.module_misses += 1;
        let environment = self.child_env(self.globals.clone());
        let exec_chunk = ExecChunk::compile_top_level(&application_module.chunk);
        let execution = self.run_exec_chunk(
            exec_chunk,
            environment.clone(),
            Rc::from(format!("归档模块“{}”", application_module.display_path)),
            span.clone(),
            Rc::new(directory.to_path_buf()),
            None,
        );
        self.loading_application_modules.pop();
        execution?;
        let name = application_module
            .display_path
            .rsplit('/')
            .next()
            .and_then(|name| name.strip_suffix(".yx"))
            .unwrap_or("无名")
            .to_owned();
        let module = Rc::new(VmModule {
            name,
            module_id: application_module.chunk.module_id.clone(),
            environment,
            exports: application_module.chunk.exports.iter().cloned().collect(),
        });
        self.application_module_cache
            .insert(id.to_owned(), module.clone());
        Ok(module)
    }

    fn standard_module(&mut self, name: &str, span: &Span) -> Result<Rc<VmModule>, VmError> {
        let environment = self.child_env(self.globals.clone());
        let definitions: &[(&str, usize, NativeKind)] = match name {
            "数学" => &[
                ("绝对值", 1, NativeKind::Abs),
                ("平方根", 1, NativeKind::Sqrt),
                ("幂", 2, NativeKind::Pow),
                ("下取整", 1, NativeKind::Standard(StandardNative::Floor)),
                ("上取整", 1, NativeKind::Standard(StandardNative::Ceil)),
                ("四舍五入", 1, NativeKind::Standard(StandardNative::Round)),
                ("正弦", 1, NativeKind::Standard(StandardNative::Sin)),
                ("余弦", 1, NativeKind::Standard(StandardNative::Cos)),
                ("最小", 2, NativeKind::Standard(StandardNative::Min)),
                ("最大", 2, NativeKind::Standard(StandardNative::Max)),
                ("取模", 2, NativeKind::Standard(StandardNative::MathRem)),
            ],
            "文字" => &[
                ("修剪", 1, NativeKind::Standard(StandardNative::Trim)),
                ("分割", 2, NativeKind::Standard(StandardNative::Split)),
                ("替换", 3, NativeKind::Standard(StandardNative::Replace)),
                ("始于", 2, NativeKind::Standard(StandardNative::StartsWith)),
                ("终于", 2, NativeKind::Standard(StandardNative::EndsWith)),
                (
                    "包含",
                    2,
                    NativeKind::Standard(StandardNative::TextContains),
                ),
                ("查找", 2, NativeKind::Standard(StandardNative::TextFind)),
                ("比较", 2, NativeKind::Standard(StandardNative::TextCompare)),
                ("大写", 1, NativeKind::Standard(StandardNative::Uppercase)),
                ("小写", 1, NativeKind::Standard(StandardNative::Lowercase)),
                (
                    "字符列",
                    1,
                    NativeKind::Standard(StandardNative::Characters),
                ),
                ("联结", 2, NativeKind::Standard(StandardNative::Join)),
                (
                    "转数",
                    1,
                    NativeKind::Standard(StandardNative::TextToNumber),
                ),
                (
                    "从数",
                    1,
                    NativeKind::Standard(StandardNative::TextFromNumber),
                ),
            ],
            "字节" => &[
                (
                    "从文字",
                    1,
                    NativeKind::Standard(StandardNative::BytesFromText),
                ),
                (
                    "转文字",
                    1,
                    NativeKind::Standard(StandardNative::BytesToText),
                ),
                ("长度", 1, NativeKind::Standard(StandardNative::BytesLength)),
                ("切片", 3, NativeKind::Standard(StandardNative::BytesSlice)),
                ("拼接", 2, NativeKind::Standard(StandardNative::BytesConcat)),
                ("查找", 2, NativeKind::Standard(StandardNative::BytesFind)),
                (
                    "从数列",
                    1,
                    NativeKind::Standard(StandardNative::BytesFromNumbers),
                ),
                (
                    "转数列",
                    1,
                    NativeKind::Standard(StandardNative::BytesToNumbers),
                ),
                (
                    "Gzip压缩",
                    1,
                    NativeKind::Standard(StandardNative::BytesGzipCompress),
                ),
                (
                    "Gzip解压",
                    1,
                    NativeKind::Standard(StandardNative::BytesGzipDecompress),
                ),
                (
                    "Tar打包",
                    1,
                    NativeKind::Standard(StandardNative::BytesTarPack),
                ),
                (
                    "Tar解包",
                    1,
                    NativeKind::Standard(StandardNative::BytesTarUnpack),
                ),
            ],
            "时间" => &[
                ("今", 0, NativeKind::Clock),
                ("毫秒", 0, NativeKind::Standard(StandardNative::Millis)),
                ("等待", 1, NativeKind::Standard(StandardNative::Sleep)),
            ],
            "文件" => &[
                ("读取", 1, NativeKind::Standard(StandardNative::ReadFile)),
                (
                    "读取字节",
                    1,
                    NativeKind::Standard(StandardNative::ReadBytes),
                ),
                ("写入", 2, NativeKind::Standard(StandardNative::WriteFile)),
                (
                    "写入字节",
                    2,
                    NativeKind::Standard(StandardNative::WriteBytes),
                ),
                ("追加", 2, NativeKind::Standard(StandardNative::AppendFile)),
                (
                    "追加字节",
                    2,
                    NativeKind::Standard(StandardNative::AppendBytes),
                ),
                ("状态", 1, NativeKind::Standard(StandardNative::FileStatus)),
                ("存在", 1, NativeKind::Standard(StandardNative::PathExists)),
                (
                    "目录",
                    1,
                    NativeKind::Standard(StandardNative::ReadDirectory),
                ),
                (
                    "创建目录",
                    1,
                    NativeKind::Standard(StandardNative::CreateDirectory),
                ),
                (
                    "创建单目录",
                    1,
                    NativeKind::Standard(StandardNative::FileCreateDirExclusive),
                ),
                (
                    "打开",
                    2,
                    NativeKind::Standard(StandardNative::FileStreamOpen),
                ),
                (
                    "流读",
                    2,
                    NativeKind::Standard(StandardNative::FileStreamRead),
                ),
                (
                    "流写",
                    2,
                    NativeKind::Standard(StandardNative::FileStreamWrite),
                ),
                (
                    "流定位",
                    3,
                    NativeKind::Standard(StandardNative::FileStreamSeek),
                ),
                (
                    "流刷新",
                    1,
                    NativeKind::Standard(StandardNative::FileStreamFlush),
                ),
                (
                    "流关闭",
                    1,
                    NativeKind::Standard(StandardNative::FileStreamClose),
                ),
                ("删除", 2, NativeKind::Standard(StandardNative::RemovePath)),
                (
                    "快照",
                    1,
                    NativeKind::Standard(StandardNative::FileSnapshot),
                ),
                (
                    "检测变更",
                    2,
                    NativeKind::Standard(StandardNative::FileDetectChanges),
                ),
                (
                    "重命名",
                    2,
                    NativeKind::Standard(StandardNative::FileRename),
                ),
                ("复制", 2, NativeKind::Standard(StandardNative::FileCopy)),
                (
                    "临时目录",
                    0,
                    NativeKind::Standard(StandardNative::FileTempDir),
                ),
                (
                    "设权限",
                    2,
                    NativeKind::Standard(StandardNative::FileSetMode),
                ),
            ],
            "JSON" | "json" => &[
                ("解析", 1, NativeKind::Standard(StandardNative::JsonParse)),
                (
                    "序列化",
                    1,
                    NativeKind::Standard(StandardNative::JsonStringify),
                ),
            ],
            "网络" => &[
                ("获取", 1, NativeKind::Standard(StandardNative::HttpGet)),
                ("发文", 2, NativeKind::Standard(StandardNative::HttpPost)),
                ("请求", 5, NativeKind::Standard(StandardNative::HttpRequest)),
                (
                    "请求字节",
                    6,
                    NativeKind::Standard(StandardNative::HttpBytesRequest),
                ),
                (
                    "下载到文件",
                    6,
                    NativeKind::Standard(StandardNative::HttpDownloadToFile),
                ),
            ],
            "套接字" => &[
                (
                    "TCP连接",
                    2,
                    NativeKind::Standard(StandardNative::SocketTcpConnect),
                ),
                (
                    "TCP监听",
                    1,
                    NativeKind::Standard(StandardNative::SocketTcpListen),
                ),
                (
                    "TLS监听",
                    3,
                    NativeKind::Standard(StandardNative::SocketTlsListen),
                ),
                (
                    "接受",
                    2,
                    NativeKind::Standard(StandardNative::SocketAccept),
                ),
                ("发送", 3, NativeKind::Standard(StandardNative::SocketSend)),
                (
                    "发送字节",
                    3,
                    NativeKind::Standard(StandardNative::SocketSendBytes),
                ),
                (
                    "接收",
                    3,
                    NativeKind::Standard(StandardNative::SocketReceive),
                ),
                (
                    "接收字节",
                    3,
                    NativeKind::Standard(StandardNative::SocketReceiveBytes),
                ),
                (
                    "精确读取",
                    3,
                    NativeKind::Standard(StandardNative::SocketReadExact),
                ),
                (
                    "UDP绑定",
                    1,
                    NativeKind::Standard(StandardNative::SocketUdpBind),
                ),
                (
                    "UDP发送至",
                    4,
                    NativeKind::Standard(StandardNative::SocketUdpSendTo),
                ),
                (
                    "UDP接收自",
                    3,
                    NativeKind::Standard(StandardNative::SocketUdpReceiveFrom),
                ),
                (
                    "UDP发送字节至",
                    4,
                    NativeKind::Standard(StandardNative::SocketUdpSendBytesTo),
                ),
                (
                    "UDP接收字节自",
                    3,
                    NativeKind::Standard(StandardNative::SocketUdpReceiveBytesFrom),
                ),
                (
                    "本地地址",
                    1,
                    NativeKind::Standard(StandardNative::SocketLocalAddress),
                ),
                (
                    "对端地址",
                    1,
                    NativeKind::Standard(StandardNative::SocketPeerAddress),
                ),
                ("关闭", 1, NativeKind::Standard(StandardNative::SocketClose)),
                (
                    "关闭写端",
                    1,
                    NativeKind::Standard(StandardNative::SocketShutdownWrite),
                ),
                (
                    "TCP无延迟",
                    2,
                    NativeKind::Standard(StandardNative::SocketSetNodelay),
                ),
            ],
            "测试" => &[
                ("断言", 2, NativeKind::Standard(StandardNative::Assert)),
                ("相等", 2, NativeKind::Standard(StandardNative::AssertEqual)),
                (
                    "非空",
                    2,
                    NativeKind::Standard(StandardNative::AssertNotNil),
                ),
                (
                    "断言抛错",
                    2,
                    NativeKind::Standard(StandardNative::AssertThrows),
                ),
            ],
            "路径" => &[
                ("合并", 2, NativeKind::Standard(StandardNative::PathJoin)),
                ("父级", 1, NativeKind::Standard(StandardNative::PathParent)),
                (
                    "文件名",
                    1,
                    NativeKind::Standard(StandardNative::PathFileName),
                ),
                (
                    "扩展名",
                    1,
                    NativeKind::Standard(StandardNative::PathExtension),
                ),
                (
                    "是否绝对",
                    1,
                    NativeKind::Standard(StandardNative::PathIsAbsolute),
                ),
                (
                    "规范化",
                    1,
                    NativeKind::Standard(StandardNative::PathNormalize),
                ),
            ],
            "环境" => &[
                ("读取", 1, NativeKind::Standard(StandardNative::EnvRead)),
                ("存在", 1, NativeKind::Standard(StandardNative::EnvExists)),
                (
                    "当前目录",
                    0,
                    NativeKind::Standard(StandardNative::CurrentDir),
                ),
                ("系统", 0, NativeKind::Standard(StandardNative::Os)),
                ("架构", 0, NativeKind::Standard(StandardNative::Arch)),
                ("参数", 0, NativeKind::Standard(StandardNative::Arguments)),
            ],
            "进程" => &[
                ("执行", 4, NativeKind::Standard(StandardNative::ProcessRun)),
                (
                    "执行带输入",
                    5,
                    NativeKind::Standard(StandardNative::ProcessRunWithStdin),
                ),
                ("退出", 1, NativeKind::Standard(StandardNative::ProcessExit)),
                (
                    "标准输出写",
                    1,
                    NativeKind::Standard(StandardNative::ProcessStdoutWrite),
                ),
                (
                    "标准错误写",
                    1,
                    NativeKind::Standard(StandardNative::ProcessStderrWrite),
                ),
                (
                    "读取标准输入",
                    0,
                    NativeKind::Standard(StandardNative::ProcessReadStdin),
                ),
                (
                    "读取一行",
                    0,
                    NativeKind::Standard(StandardNative::ProcessReadLine),
                ),
                (
                    "是否终端",
                    0,
                    NativeKind::Standard(StandardNative::ProcessIsTty),
                ),
                (
                    "监听中断",
                    0,
                    NativeKind::Standard(StandardNative::ProcessWatchInterrupt),
                ),
                (
                    "已收中断",
                    0,
                    NativeKind::Standard(StandardNative::ProcessInterruptReceived),
                ),
            ],
            "资源" => &[
                (
                    "读取字节",
                    1,
                    NativeKind::Standard(StandardNative::ResourceReadBytes),
                ),
                (
                    "读取文字",
                    1,
                    NativeKind::Standard(StandardNative::ResourceReadText),
                ),
                (
                    "目录",
                    1,
                    NativeKind::Standard(StandardNative::ResourceList),
                ),
            ],
            "原生" => &[
                ("加载", 1, NativeKind::Standard(StandardNative::NativeLoad)),
                ("调用", 3, NativeKind::Standard(StandardNative::NativeCall)),
                (
                    "关闭资源",
                    1,
                    NativeKind::Standard(StandardNative::NativeCloseResource),
                ),
                (
                    "资源类型",
                    1,
                    NativeKind::Standard(StandardNative::NativeResourceType),
                ),
                (
                    "泄漏统计",
                    0,
                    NativeKind::Standard(StandardNative::NativeLeakStatistics),
                ),
            ],
            "哈希" => &[
                ("SHA256", 1, NativeKind::Standard(StandardNative::Sha256)),
                (
                    "SHA256字节",
                    1,
                    NativeKind::Standard(StandardNative::Sha256Bytes),
                ),
                (
                    "HMACSHA256",
                    2,
                    NativeKind::Standard(StandardNative::HmacSha256),
                ),
                (
                    "恒时相等",
                    2,
                    NativeKind::Standard(StandardNative::ConstantTimeEqual),
                ),
            ],
            "编码" => &[
                (
                    "十六进制",
                    1,
                    NativeKind::Standard(StandardNative::HexEncode),
                ),
                (
                    "解十六进制",
                    1,
                    NativeKind::Standard(StandardNative::HexDecode),
                ),
                (
                    "十六进制字节",
                    1,
                    NativeKind::Standard(StandardNative::HexEncodeBytes),
                ),
                (
                    "解十六进制字节",
                    1,
                    NativeKind::Standard(StandardNative::HexDecodeBytes),
                ),
                (
                    "百分号",
                    1,
                    NativeKind::Standard(StandardNative::PercentEncode),
                ),
                (
                    "解百分号",
                    1,
                    NativeKind::Standard(StandardNative::PercentDecode),
                ),
            ],
            "统计" => &[
                ("总和", 1, NativeKind::Standard(StandardNative::StatsSum)),
                ("平均", 1, NativeKind::Standard(StandardNative::StatsMean)),
                (
                    "中位数",
                    1,
                    NativeKind::Standard(StandardNative::StatsMedian),
                ),
                (
                    "方差",
                    1,
                    NativeKind::Standard(StandardNative::StatsVariance),
                ),
                (
                    "标准差",
                    1,
                    NativeKind::Standard(StandardNative::StatsStddev),
                ),
            ],
            "CSV" | "csv" => &[
                ("解析", 1, NativeKind::Standard(StandardNative::CsvParse)),
                (
                    "序列化",
                    1,
                    NativeKind::Standard(StandardNative::CsvStringify),
                ),
            ],
            "随机" => &[
                ("小数", 1, NativeKind::Standard(StandardNative::RandomUnit)),
                (
                    "整数",
                    3,
                    NativeKind::Standard(StandardNative::RandomInteger),
                ),
                ("布尔", 1, NativeKind::Standard(StandardNative::RandomBool)),
                (
                    "安全字节",
                    1,
                    NativeKind::Standard(StandardNative::SecureRandomBytes),
                ),
            ],
            "标识" => &[
                (
                    "稳定UUID",
                    1,
                    NativeKind::Standard(StandardNative::StableUuid),
                ),
                ("是否UUID", 1, NativeKind::Standard(StandardNative::IsUuid)),
                (
                    "稳定短码",
                    2,
                    NativeKind::Standard(StandardNative::StableShortId),
                ),
            ],
            "模板" => &[
                (
                    "插值",
                    3,
                    NativeKind::Standard(StandardNative::TemplateInterpolate),
                ),
                (
                    "转义HTML",
                    1,
                    NativeKind::Standard(StandardNative::HtmlEscape),
                ),
                (
                    "反转义HTML",
                    1,
                    NativeKind::Standard(StandardNative::HtmlUnescape),
                ),
            ],
            "校验" => &[
                ("电子邮件", 1, NativeKind::Standard(StandardNative::IsEmail)),
                ("IPv4", 1, NativeKind::Standard(StandardNative::IsIpv4)),
                (
                    "十六进制色",
                    1,
                    NativeKind::Standard(StandardNative::IsHexColor),
                ),
                (
                    "标识符",
                    1,
                    NativeKind::Standard(StandardNative::IsIdentifier),
                ),
            ],
            "Base64" => &[
                (
                    "编码",
                    1,
                    NativeKind::Standard(StandardNative::Base64Encode),
                ),
                (
                    "解码",
                    1,
                    NativeKind::Standard(StandardNative::Base64Decode),
                ),
                (
                    "网址编码",
                    1,
                    NativeKind::Standard(StandardNative::Base64UrlEncode),
                ),
                (
                    "解网址编码",
                    1,
                    NativeKind::Standard(StandardNative::Base64UrlDecode),
                ),
                (
                    "编码字节",
                    1,
                    NativeKind::Standard(StandardNative::Base64EncodeBytes),
                ),
                (
                    "解码字节",
                    1,
                    NativeKind::Standard(StandardNative::Base64DecodeBytes),
                ),
                (
                    "网址编码字节",
                    1,
                    NativeKind::Standard(StandardNative::Base64UrlEncodeBytes),
                ),
                (
                    "解网址编码字节",
                    1,
                    NativeKind::Standard(StandardNative::Base64UrlDecodeBytes),
                ),
            ],
            "正则" => &[
                (
                    "匹配",
                    2,
                    NativeKind::Standard(StandardNative::RegexIsMatch),
                ),
                ("首项", 2, NativeKind::Standard(StandardNative::RegexFirst)),
                (
                    "查找全部",
                    2,
                    NativeKind::Standard(StandardNative::RegexFindAll),
                ),
                (
                    "捕获",
                    2,
                    NativeKind::Standard(StandardNative::RegexCaptures),
                ),
                (
                    "替换全部",
                    3,
                    NativeKind::Standard(StandardNative::RegexReplaceAll),
                ),
                ("分割", 2, NativeKind::Standard(StandardNative::RegexSplit)),
            ],
            "URL" => &[
                (
                    "是否合法",
                    1,
                    NativeKind::Standard(StandardNative::UrlIsValid),
                ),
                ("协议", 1, NativeKind::Standard(StandardNative::UrlScheme)),
                ("主机", 1, NativeKind::Standard(StandardNative::UrlHost)),
                ("端口", 1, NativeKind::Standard(StandardNative::UrlPort)),
                ("路径", 1, NativeKind::Standard(StandardNative::UrlPath)),
                (
                    "查询值",
                    2,
                    NativeKind::Standard(StandardNative::UrlQueryValue),
                ),
                ("合并", 2, NativeKind::Standard(StandardNative::UrlJoin)),
            ],
            "日期" => &[
                (
                    "是否合法",
                    1,
                    NativeKind::Standard(StandardNative::DateIsValid),
                ),
                (
                    "是否闰年",
                    1,
                    NativeKind::Standard(StandardNative::DateIsLeapYear),
                ),
                ("加天", 2, NativeKind::Standard(StandardNative::DateAddDays)),
                (
                    "相差天数",
                    2,
                    NativeKind::Standard(StandardNative::DateDaysBetween),
                ),
                (
                    "HTTP日期",
                    1,
                    NativeKind::Standard(StandardNative::HttpDate),
                ),
                (
                    "解析HTTP日期",
                    1,
                    NativeKind::Standard(StandardNative::ParseHttpDate),
                ),
            ],
            "位运算" => &[
                ("按位与", 2, NativeKind::Standard(StandardNative::BitAnd)),
                ("按位或", 2, NativeKind::Standard(StandardNative::BitOr)),
                ("按位异或", 2, NativeKind::Standard(StandardNative::BitXor)),
                ("按位非", 1, NativeKind::Standard(StandardNative::BitNot)),
                ("左移", 2, NativeKind::Standard(StandardNative::BitShl)),
                ("右移", 2, NativeKind::Standard(StandardNative::BitShr)),
                (
                    "无符号右移",
                    2,
                    NativeKind::Standard(StandardNative::BitUshr),
                ),
                ("循环左移", 2, NativeKind::Standard(StandardNative::BitRotl)),
                ("循环右移", 2, NativeKind::Standard(StandardNative::BitRotr)),
            ],
            "整64" => &[
                ("解析", 1, NativeKind::Standard(StandardNative::Int64Parse)),
                (
                    "从数",
                    1,
                    NativeKind::Standard(StandardNative::Int64FromNumber),
                ),
                ("相加", 2, NativeKind::Standard(StandardNative::Int64Add)),
                ("相减", 2, NativeKind::Standard(StandardNative::Int64Sub)),
                ("相乘", 2, NativeKind::Standard(StandardNative::Int64Mul)),
                ("相除", 2, NativeKind::Standard(StandardNative::Int64Div)),
                ("取模", 2, NativeKind::Standard(StandardNative::Int64Rem)),
                ("比较", 2, NativeKind::Standard(StandardNative::Int64Cmp)),
                ("按位与", 2, NativeKind::Standard(StandardNative::Int64And)),
                ("按位或", 2, NativeKind::Standard(StandardNative::Int64Or)),
                (
                    "按位异或",
                    2,
                    NativeKind::Standard(StandardNative::Int64Xor),
                ),
                ("左移", 2, NativeKind::Standard(StandardNative::Int64Shl)),
                ("右移", 2, NativeKind::Standard(StandardNative::Int64Shr)),
            ],
            "任务" => &[
                ("休眠", 1, NativeKind::Standard(StandardNative::TaskSleep)),
                ("让出", 0, NativeKind::Standard(StandardNative::TaskYield)),
                ("状态", 1, NativeKind::Standard(StandardNative::TaskState)),
                ("取消", 1, NativeKind::Standard(StandardNative::TaskCancel)),
                (
                    "是否完成",
                    1,
                    NativeKind::Standard(StandardNative::TaskIsDone),
                ),
                (
                    "是否取消",
                    1,
                    NativeKind::Standard(StandardNative::TaskIsCancelled),
                ),
                ("竞候", 1, NativeKind::Standard(StandardNative::TaskRace)),
            ],
            _ => return Err(error(span, format!("VM 未有标准模块“{name}”"))),
        };
        let mut exports = HashSet::new();
        if name == "数学" {
            environment.borrow_mut().insert(
                "圆周率".into(),
                Binding {
                    value: VmValue::Number(std::f64::consts::PI),
                    mutable: false,
                    fast_type: Some(FastType::Number),
                    type_environment: Some(Rc::downgrade(&environment)),
                },
            );
            exports.insert("圆周率".into());
        }
        for (function, arity, kind) in definitions {
            self.define_native(&environment, function, *arity, *kind);
            exports.insert((*function).into());
        }
        Ok(Rc::new(VmModule {
            name: format!("标准:{name}"),
            module_id: ModuleId::standard(name),
            environment,
            exports,
        }))
    }

    fn define_native(
        &self,
        environment: &EnvRef,
        name: &'static str,
        arity: usize,
        kind: NativeKind,
    ) {
        environment.borrow_mut().insert(
            name.into(),
            Binding {
                value: VmValue::Native(Rc::new(VmNative { name, arity, kind })),
                mutable: false,
                fast_type: Some(FastType::NamedFunction),
                type_environment: Some(Rc::downgrade(environment)),
            },
        );
    }

    fn child_env(&mut self, parent: EnvRef) -> EnvRef {
        let environment = Rc::new(RefCell::new(Environment::new(Some(parent))));
        self.heap_environments.push(Rc::downgrade(&environment));
        self.gc_allocations_since_sweep += 1;
        self.gc_stats.allocated_environments += 1;
        self.gc_stats.live_environments += 1;
        environment
    }

    fn alloc_list(&mut self, values: Vec<VmValue>) -> VmValue {
        let list = Rc::new(RefCell::new(values));
        self.heap_lists.push(Rc::downgrade(&list));
        self.gc_allocations_since_sweep += 1;
        VmValue::List(list)
    }

    fn alloc_map(&mut self, map: VmMap) -> VmValue {
        let map = Rc::new(RefCell::new(map));
        self.heap_maps.push(Rc::downgrade(&map));
        self.gc_allocations_since_sweep += 1;
        VmValue::Map(map)
    }

    fn alloc_instance(&mut self, instance: VmInstance) -> Rc<RefCell<VmInstance>> {
        let instance = Rc::new(RefCell::new(instance));
        self.heap_instances.push(Rc::downgrade(&instance));
        self.gc_allocations_since_sweep += 1;
        instance
    }

    fn alloc_class(&mut self, class: VmClass) -> Rc<VmClass> {
        let class = Rc::new(class);
        self.heap_classes.push(Rc::downgrade(&class));
        self.gc_allocations_since_sweep += 1;
        class
    }

    fn alloc_task(&mut self, task: VmTask) -> VmValue {
        let task = Rc::new(RefCell::new(task));
        self.heap_tasks.push(Rc::downgrade(&task));
        self.gc_allocations_since_sweep += 1;
        VmValue::Task(task)
    }

    fn alloc_iterator(&mut self, iterator: VmIterator) -> Rc<RefCell<VmIterator>> {
        let iterator = Rc::new(RefCell::new(iterator));
        self.heap_iterators.push(Rc::downgrade(&iterator));
        self.gc_allocations_since_sweep += 1;
        iterator
    }

    fn track_value_tree(&mut self, value: &VmValue) {
        let mut visited = HashSet::new();
        self.track_value_tree_inner(value, &mut visited);
    }

    fn track_value_tree_inner(&mut self, value: &VmValue, visited: &mut HashSet<usize>) {
        match value {
            VmValue::List(items) => {
                let id = Rc::as_ptr(items) as usize;
                if !visited.insert(id) {
                    return;
                }
                self.heap_lists.push(Rc::downgrade(items));
                self.gc_allocations_since_sweep += 1;
                let children = items.borrow().clone();
                for child in &children {
                    self.track_value_tree_inner(child, visited);
                }
            }
            VmValue::Map(map) => {
                let id = Rc::as_ptr(map) as usize;
                if !visited.insert(id) {
                    return;
                }
                self.heap_maps.push(Rc::downgrade(map));
                self.gc_allocations_since_sweep += 1;
                let entries = map.borrow().entries.clone();
                for (key, val) in &entries {
                    self.track_value_tree_inner(key, visited);
                    self.track_value_tree_inner(val, visited);
                }
            }
            VmValue::Tuple(items) => {
                for item in items.iter() {
                    self.track_value_tree_inner(item, visited);
                }
            }
            VmValue::EnumVariant(variant) => {
                for field in &variant.fields {
                    self.track_value_tree_inner(field, visited);
                }
            }
            _ => {}
        }
    }

    fn take(&mut self, count: usize, span: &Span) -> Result<Vec<VmValue>, VmError> {
        if self.stack.len() < count {
            return Err(error(span, "值栈不足"));
        }
        Ok(self.stack.split_off(self.stack.len() - count))
    }

    pub fn collect_garbage(&mut self) -> GcStats {
        self.collect_garbage_with_active(None)
    }

    fn collect_garbage_with_active(
        &mut self,
        active_frame: Option<(&EnvRef, &VmValue, Option<&VmValue>)>,
    ) -> GcStats {
        let mut marked = HashSet::new();
        mark_environment(&self.globals, &mut marked);
        if let Some((active_env, active_last, active_pending)) = active_frame {
            mark_environment(active_env, &mut marked);
            mark_value(active_last, &mut marked);
            if let Some(pending) = active_pending {
                mark_value(pending, &mut marked);
            }
        }
        for frame in &self.frames {
            mark_environment(&frame.current_env, &mut marked);
            if let Some(env) = &frame.return_env {
                mark_environment(env, &mut marked);
            }
            mark_value(&frame.last, &mut marked);
            if let Some(pending) = &frame.pending_error {
                mark_value(pending, &mut marked);
            }
            if let Some(instance) = &frame.initializer_instance {
                mark_instance(instance, &mut marked);
            }
        }
        for value in &self.stack {
            mark_value(value, &mut marked);
        }
        for value in &self.locals {
            mark_value(value, &mut marked);
        }
        for handler in &self.handlers {
            mark_environment(&handler.environment, &mut marked);
        }
        for completion in &self.finally_completions {
            if let FinallyCompletion::Return(value) = completion {
                mark_value(value, &mut marked);
            }
        }
        for module in self.module_cache.values() {
            mark_environment(&module.environment, &mut marked);
        }
        for module in self.application_module_cache.values() {
            mark_environment(&module.environment, &mut marked);
        }
        self.host_state
            .callbacks
            .borrow()
            .for_each_live(|callback| mark_value(callback, &mut marked));

        let mut collected = 0;
        let dead_envs = self
            .heap_environments
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|environment| !marked.contains(&(Rc::as_ptr(environment) as usize)))
            .collect::<Vec<_>>();
        for environment in dead_envs {
            if let Ok(mut guard) = environment.try_borrow_mut() {
                guard.clear();
                collected += 1;
            }
        }

        let dead_lists = self
            .heap_lists
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|list| !marked.contains(&(Rc::as_ptr(list) as usize)))
            .collect::<Vec<_>>();
        for list in dead_lists {
            if let Ok(mut guard) = list.try_borrow_mut() {
                guard.clear();
            }
        }

        let dead_maps = self
            .heap_maps
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|map| !marked.contains(&(Rc::as_ptr(map) as usize)))
            .collect::<Vec<_>>();
        for map in dead_maps {
            if let Ok(mut guard) = map.try_borrow_mut() {
                guard.clear();
            }
        }

        let dead_instances = self
            .heap_instances
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|instance| !marked.contains(&(Rc::as_ptr(instance) as usize)))
            .collect::<Vec<_>>();
        for instance in dead_instances {
            if let Ok(mut guard) = instance.try_borrow_mut() {
                guard.field_slots.clear();
                guard.extra_fields.clear();
            }
        }

        let dead_classes = self
            .heap_classes
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|class| !marked.contains(&(Rc::as_ptr(class) as usize)))
            .collect::<Vec<_>>();
        for class in dead_classes {
            if let Ok(mut guard) = class.static_values.try_borrow_mut() {
                guard.clear();
            }
        }

        let dead_tasks = self
            .heap_tasks
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|task| !marked.contains(&(Rc::as_ptr(task) as usize)))
            .collect::<Vec<_>>();
        for task in dead_tasks {
            if let Ok(mut guard) = task.try_borrow_mut() {
                guard.state = VmTaskState::Cancelled;
            }
        }

        let dead_iterators = self
            .heap_iterators
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|iterator| !marked.contains(&(Rc::as_ptr(iterator) as usize)))
            .collect::<Vec<_>>();
        for iterator in dead_iterators {
            if let Ok(mut guard) = iterator.try_borrow_mut() {
                *guard = VmIterator::Values {
                    values: Vec::new(),
                    index: 0,
                };
            }
        }

        self.heap_environments
            .retain(|weak| weak.strong_count() > 0);
        self.heap_lists.retain(|weak| weak.strong_count() > 0);
        self.heap_maps.retain(|weak| weak.strong_count() > 0);
        self.heap_instances.retain(|weak| weak.strong_count() > 0);
        self.heap_classes.retain(|weak| weak.strong_count() > 0);
        self.heap_tasks.retain(|weak| weak.strong_count() > 0);
        self.heap_iterators.retain(|weak| weak.strong_count() > 0);

        self.gc_allocations_since_sweep = 0;
        let live_total = self.heap_environments.len()
            + self.heap_lists.len()
            + self.heap_maps.len()
            + self.heap_instances.len()
            + self.heap_classes.len()
            + self.heap_tasks.len()
            + self.heap_iterators.len();
        self.gc_threshold = live_total.saturating_mul(2).max(DEFAULT_GC_THRESHOLD);

        self.gc_stats.collected_environments += collected;
        self.gc_stats.live_environments = self.heap_environments.len();
        self.gc_stats
    }

    #[inline]
    fn invalidate_utf8_slot(&mut self, abs_slot: usize) {
        if !self.utf8_slot_cache.is_empty() {
            self.utf8_slot_cache
                .retain(|entry| entry.abs_slot != abs_slot);
        }
    }

    #[inline]
    fn invalidate_utf8_slots_from(&mut self, local_base: usize) {
        if !self.utf8_slot_cache.is_empty() {
            self.utf8_slot_cache
                .retain(|entry| entry.abs_slot < local_base);
        }
    }

    fn index_local_with_slot(
        &mut self,
        obj_slot: usize,
        idx_slot: usize,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let object = &self.locals[obj_slot];
        let index = &self.locals[idx_slot];
        index_slot_ref(obj_slot, object, index, &mut self.utf8_slot_cache, span)
    }

    fn index_local_with_value(
        &mut self,
        obj_slot: usize,
        index: &VmValue,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let object = &self.locals[obj_slot];
        index_slot_ref(obj_slot, object, index, &mut self.utf8_slot_cache, span)
    }

    fn slice_local_slots(
        &mut self,
        obj_slot: usize,
        start_slot: usize,
        end_slot: usize,
        span: &Span,
    ) -> Result<VmValue, VmError> {
        let object = &self.locals[obj_slot];
        let start = &self.locals[start_slot];
        let end = &self.locals[end_slot];
        slice_slot_ref(
            obj_slot,
            object,
            start,
            end,
            &mut self.utf8_slot_cache,
            span,
        )
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        self.stack.clear();
        self.locals.clear();
        self.handlers.clear();
        self.finally_completions.clear();
        self.frames.clear();
        self.module_cache.clear();
        self.application_module_cache.clear();
        let _ = self.host_state.callbacks.borrow_mut().close();
        for environment in self
            .heap_environments
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = environment.try_borrow_mut() {
                guard.clear();
            }
        }
        for list in self
            .heap_lists
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = list.try_borrow_mut() {
                guard.clear();
            }
        }
        for map in self
            .heap_maps
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = map.try_borrow_mut() {
                guard.clear();
            }
        }
        for instance in self
            .heap_instances
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = instance.try_borrow_mut() {
                guard.field_slots.clear();
                guard.extra_fields.clear();
            }
        }
        for class in self
            .heap_classes
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = class.static_values.try_borrow_mut() {
                guard.clear();
            }
        }
        for task in self
            .heap_tasks
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = task.try_borrow_mut() {
                guard.state = VmTaskState::Cancelled;
            }
        }
        for iterator in self
            .heap_iterators
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
        {
            if let Ok(mut guard) = iterator.try_borrow_mut() {
                *guard = VmIterator::Values {
                    values: Vec::new(),
                    index: 0,
                };
            }
        }
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn as_f64_numeric(value: &VmValue) -> Option<f64> {
    match value {
        VmValue::Int(number) => Some(*number as f64),
        VmValue::Number(number) => Some(*number),
        _ => None,
    }
}

#[inline]
fn i64_shift_amount(value: i64, span: &Span) -> Result<u32, VmError> {
    if !(0..=63).contains(&value) {
        return Err(coded_error(span, "BIT_SHIFT", "位移位数须为 0..=63 的整数"));
    }
    Ok(value as u32)
}

#[inline]
fn cmp_int_float(i: i64, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f < i64::MIN as f64 {
        return Some(Ordering::Greater);
    }
    if f >= 9_223_372_036_854_775_808.0 {
        return Some(Ordering::Less);
    }
    let trunc = f.trunc() as i64;
    match i.cmp(&trunc) {
        Ordering::Equal => {
            let frac = f.fract();
            if frac > 0.0 {
                Some(Ordering::Less)
            } else if frac < 0.0 {
                Some(Ordering::Greater)
            } else {
                Some(Ordering::Equal)
            }
        }
        other => Some(other),
    }
}

#[inline]
fn compare_numeric(left: &VmValue, right: &VmValue) -> Option<Ordering> {
    match (left, right) {
        (VmValue::Int(left), VmValue::Int(right)) => Some(left.cmp(right)),
        (VmValue::Int(left), VmValue::Number(right)) => cmp_int_float(*left, *right),
        (VmValue::Number(left), VmValue::Int(right)) => {
            cmp_int_float(*right, *left).map(Ordering::reverse)
        }
        (VmValue::Number(left), VmValue::Number(right)) => left.partial_cmp(right),
        _ => None,
    }
}

fn convert_to_int(value: &VmValue, span: &Span) -> Result<i64, VmError> {
    match value {
        VmValue::Int(number) => Ok(*number),
        VmValue::Number(number) => {
            if !number.is_finite() {
                return Err(coded_error(span, "INT_CONVERT", "非有限浮点数不可转为整"));
            }
            let trunc = number.trunc();
            if trunc < i64::MIN as f64 || trunc >= 9_223_372_036_854_775_808.0 {
                return Err(coded_error(
                    span,
                    "INT_OVERFLOW",
                    "浮点数超出 64 位有符号整数范围",
                ));
            }
            Ok(trunc as i64)
        }
        VmValue::Bool(flag) => Ok(i64::from(*flag)),
        VmValue::String(text) => {
            let trimmed = text.trim();
            let (neg, body) = if let Some(rest) = trimmed.strip_prefix('-') {
                (true, rest)
            } else if let Some(rest) = trimmed.strip_prefix('+') {
                (false, rest)
            } else {
                (false, trimmed)
            };
            let clean = body.replace('_', "");
            let parsed = if let Some(hex) = clean
                .strip_prefix("0x")
                .or_else(|| clean.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16).ok()
            } else if let Some(bin) = clean
                .strip_prefix("0b")
                .or_else(|| clean.strip_prefix("0B"))
            {
                u64::from_str_radix(bin, 2).ok()
            } else if let Some(oct) = clean
                .strip_prefix("0o")
                .or_else(|| clean.strip_prefix("0O"))
            {
                u64::from_str_radix(oct, 8).ok()
            } else {
                clean.parse::<u64>().ok()
            };
            let Some(magnitude) = parsed else {
                return Err(coded_error(
                    span,
                    "INT_PARSE",
                    format!("无法将“{text}”解析为 64 位整数"),
                ));
            };
            if neg {
                if magnitude == i64::MIN.unsigned_abs() {
                    Ok(i64::MIN)
                } else if magnitude <= i64::MAX as u64 {
                    Ok(-(magnitude as i64))
                } else {
                    Err(coded_error(
                        span,
                        "INT_OVERFLOW",
                        format!("“{text}”超出 64 位有符号整数范围"),
                    ))
                }
            } else if magnitude <= i64::MAX as u64 {
                Ok(magnitude as i64)
            } else {
                Err(coded_error(
                    span,
                    "INT_OVERFLOW",
                    format!("“{text}”超出 64 位有符号整数范围"),
                ))
            }
        }
        other => Err(error(span, format!("{}不可转为整", other.type_name()))),
    }
}

fn convert_to_float(value: &VmValue, span: &Span) -> Result<f64, VmError> {
    match value {
        VmValue::Int(number) => Ok(*number as f64),
        VmValue::Number(number) if number.is_finite() => Ok(*number),
        VmValue::Number(_) => Err(error(span, "非有限浮点数不可转为浮")),
        VmValue::String(text) => {
            crate::stdlib::text_to_number(text).map_err(|message| error(span, message))
        }
        other => Err(error(span, format!("{}不可转为浮", other.type_name()))),
    }
}

fn values_equal(left: &VmValue, right: &VmValue) -> bool {
    match (left, right) {
        (VmValue::Nil, VmValue::Nil) => true,
        (VmValue::Bool(left), VmValue::Bool(right)) => left == right,
        (VmValue::Int(left), VmValue::Int(right)) => left == right,
        (VmValue::Int(left), VmValue::Number(right)) => {
            cmp_int_float(*left, *right) == Some(Ordering::Equal)
        }
        (VmValue::Number(left), VmValue::Int(right)) => {
            cmp_int_float(*right, *left) == Some(Ordering::Equal)
        }
        (VmValue::Number(left), VmValue::Number(right)) => left == right,
        (VmValue::String(left), VmValue::String(right)) => left == right,
        (VmValue::Bytes(left), VmValue::Bytes(right)) => left == right,
        (VmValue::Tuple(left), VmValue::Tuple(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| values_equal(left, right))
        }
        (VmValue::List(left), VmValue::List(right)) => Rc::ptr_eq(left, right),
        (VmValue::Map(left), VmValue::Map(right)) => Rc::ptr_eq(left, right),
        (VmValue::Closure(left), VmValue::Closure(right)) => Rc::ptr_eq(left, right),
        (VmValue::BoundMethod(lf, li), VmValue::BoundMethod(rf, ri)) => {
            Rc::ptr_eq(lf, rf) && Rc::ptr_eq(li, ri)
        }
        (VmValue::BoundEnumMethod(lf, lv), VmValue::BoundEnumMethod(rf, rv)) => {
            Rc::ptr_eq(lf, rf) && Rc::ptr_eq(lv, rv)
        }
        (VmValue::Native(left), VmValue::Native(right)) => Rc::ptr_eq(left, right),
        (VmValue::Class(left), VmValue::Class(right)) => Rc::ptr_eq(left, right),
        (VmValue::Protocol(left), VmValue::Protocol(right)) => Rc::ptr_eq(left, right),
        (VmValue::Enum(left), VmValue::Enum(right)) => Rc::ptr_eq(left, right),
        (VmValue::EnumVariantCtor(le, li), VmValue::EnumVariantCtor(re, ri)) => {
            Rc::ptr_eq(le, re) && li == ri
        }
        (VmValue::EnumVariant(left), VmValue::EnumVariant(right)) => {
            left.enum_def.type_id == right.enum_def.type_id
                && left.variant_index == right.variant_index
                && left.fields.len() == right.fields.len()
                && left
                    .fields
                    .iter()
                    .zip(right.fields.iter())
                    .all(|(l, r)| values_equal(l, r))
        }
        (VmValue::Instance(left), VmValue::Instance(right)) => Rc::ptr_eq(left, right),
        (VmValue::Module(left), VmValue::Module(right)) => Rc::ptr_eq(left, right),
        (VmValue::Iterator(left), VmValue::Iterator(right)) => Rc::ptr_eq(left, right),
        (VmValue::Error(left), VmValue::Error(right)) => Rc::ptr_eq(left, right),
        (VmValue::Task(left), VmValue::Task(right)) => Rc::ptr_eq(left, right),
        (VmValue::Socket(left), VmValue::Socket(right)) => Rc::ptr_eq(left, right),
        (VmValue::NativeModuleV2(left), VmValue::NativeModuleV2(right)) => Rc::ptr_eq(left, right),
        (VmValue::NativeResource(left), VmValue::NativeResource(right)) => left == right,
        _ => false,
    }
}

fn compare_values_for_sort(left: &VmValue, right: &VmValue) -> Ordering {
    match (left, right) {
        (VmValue::Int(left), VmValue::Int(right)) => left.cmp(right),
        (VmValue::Int(left), VmValue::Number(right)) => {
            cmp_int_float(*left, *right).unwrap_or(Ordering::Less)
        }
        (VmValue::Number(left), VmValue::Int(right)) => cmp_int_float(*right, *left)
            .map(Ordering::reverse)
            .unwrap_or(Ordering::Greater),
        (VmValue::Number(left), VmValue::Number(right)) => left.total_cmp(right),
        (VmValue::String(left), VmValue::String(right)) => left.cmp(right),
        (VmValue::Bool(left), VmValue::Bool(right)) => left.cmp(right),
        (VmValue::Tuple(left), VmValue::Tuple(right)) => {
            for (l, r) in left.iter().zip(right.iter()) {
                let order = compare_values_for_sort(l, r);
                if order != Ordering::Equal {
                    return order;
                }
            }
            left.len().cmp(&right.len())
        }
        (left, right) => left
            .type_name()
            .cmp(&right.type_name())
            .then_with(|| left.to_string().cmp(&right.to_string())),
    }
}

fn list_index(value: &VmValue, span: &Span) -> Result<usize, VmError> {
    match value {
        VmValue::Int(number) if *number >= 0 => {
            usize::try_from(*number).map_err(|_| error(span, "下标超出平台索引范围"))
        }
        VmValue::Number(number)
            if number.is_finite() && *number >= 0.0 && number.fract() == 0.0 =>
        {
            Ok(*number as usize)
        }
        _ => Err(error(span, "下标须为非负整数")),
    }
}

#[inline]
fn string_char_len(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

fn get_or_build_utf8_slot<'a>(
    cache: &'a mut Vec<Utf8SlotEntry>,
    abs_slot: usize,
    text: &str,
) -> &'a Utf8SlotEntry {
    let ptr = text.as_ptr() as usize;
    let byte_len = text.len();
    if let Some(pos) = cache
        .iter()
        .position(|e| e.abs_slot == abs_slot && e.ptr == ptr && e.byte_len == byte_len)
    {
        return &cache[pos];
    }
    if cache.len() >= UTF8_SLOT_CACHE_CAPACITY {
        cache.remove(0);
    }
    cache.push(Utf8SlotEntry::build(abs_slot, text));
    cache.last().expect("pushed utf8 slot entry")
}

fn index_slot_ref(
    obj_slot: usize,
    object: &VmValue,
    index: &VmValue,
    cache: &mut Vec<Utf8SlotEntry>,
    span: &Span,
) -> Result<VmValue, VmError> {
    if let VmValue::String(text) = object {
        let index = list_index(index, span)?;
        if text.is_ascii() {
            return text
                .as_bytes()
                .get(index)
                .map(|&byte| VmValue::String(String::from(byte as char)))
                .ok_or_else(|| error(span, format!("文字下标 {index} 超出范围")));
        }
        if text.len() >= 128 {
            let entry = get_or_build_utf8_slot(cache, obj_slot, text);
            if index >= entry.char_len {
                return Err(error(span, format!("文字下标 {index} 超出范围")));
            }
            let byte_offset = entry
                .byte_offset_for_char(text, index)
                .ok_or_else(|| error(span, format!("文字下标 {index} 超出范围")))?;
            let character = text[byte_offset..]
                .chars()
                .next()
                .ok_or_else(|| error(span, format!("文字下标 {index} 超出范围")))?;
            return Ok(VmValue::String(character.to_string()));
        }
        return text
            .chars()
            .nth(index)
            .map(|character| VmValue::String(character.to_string()))
            .ok_or_else(|| error(span, format!("文字下标 {index} 超出范围")));
    }
    index_value(object, index, span)
}

fn slice_slot_ref(
    obj_slot: usize,
    object: &VmValue,
    start: &VmValue,
    end: &VmValue,
    cache: &mut Vec<Utf8SlotEntry>,
    span: &Span,
) -> Result<VmValue, VmError> {
    if let VmValue::String(text) = object {
        if text.is_ascii() {
            let (start, end) = bounds(start, end, text.len(), span)?;
            return Ok(VmValue::String(text[start..end].to_owned()));
        }
        if text.len() >= 128 {
            let entry = get_or_build_utf8_slot(cache, obj_slot, text);
            let (start_idx, end_idx) = bounds(start, end, entry.char_len, span)?;
            let start_byte = entry
                .byte_offset_for_char(text, start_idx)
                .ok_or_else(|| error(span, "切片范围无效"))?;
            let end_byte = entry
                .byte_offset_for_char(text, end_idx)
                .ok_or_else(|| error(span, "切片范围无效"))?;
            return Ok(VmValue::String(text[start_byte..end_byte].to_owned()));
        }
        return slice_utf8_no_alloc(text, start, end, span).map(VmValue::String);
    }
    slice_value(object, start, end, span)
}

fn slice_utf8_no_alloc(
    text: &str,
    start: &VmValue,
    end: &VmValue,
    span: &Span,
) -> Result<String, VmError> {
    if text.is_ascii() {
        let (start, end) = bounds(start, end, text.len(), span)?;
        return Ok(text[start..end].to_owned());
    }
    let start_idx = if matches!(start, VmValue::Nil) {
        0
    } else {
        list_index(start, span)?
    };
    let end_opt = if matches!(end, VmValue::Nil) {
        None
    } else {
        Some(list_index(end, span)?)
    };
    if let Some(end_idx) = end_opt
        && start_idx > end_idx
    {
        return Err(error(span, "切片范围无效"));
    }
    let mut start_byte = (start_idx == 0).then_some(0_usize);
    let mut end_byte = (end_opt == Some(0)).then_some(0_usize);
    let mut char_pos = 0_usize;
    if end_byte.is_none() {
        for (byte_idx, _) in text.char_indices() {
            if char_pos == start_idx {
                start_byte = Some(byte_idx);
            }
            if end_opt == Some(char_pos) {
                end_byte = Some(byte_idx);
                break;
            }
            char_pos += 1;
        }
    }
    if start_byte.is_none() && start_idx == char_pos {
        start_byte = Some(text.len());
    }
    if end_byte.is_none() {
        match end_opt {
            None => end_byte = Some(text.len()),
            Some(end_idx) if end_idx == char_pos => end_byte = Some(text.len()),
            Some(_) => return Err(error(span, "切片范围无效")),
        }
    }
    let (Some(start_byte), Some(end_byte)) = (start_byte, end_byte) else {
        return Err(error(span, "切片范围无效"));
    };
    if start_byte > end_byte {
        return Err(error(span, "切片范围无效"));
    }
    Ok(text[start_byte..end_byte].to_owned())
}

fn index_value(object: &VmValue, index: &VmValue, span: &Span) -> Result<VmValue, VmError> {
    match object {
        VmValue::List(items) => {
            let index = list_index(index, span)?;
            items
                .borrow()
                .get(index)
                .cloned()
                .ok_or_else(|| error(span, format!("列下标 {index} 超出范围")))
        }
        VmValue::Tuple(items) => {
            let index = list_index(index, span)?;
            items
                .get(index)
                .cloned()
                .ok_or_else(|| error(span, format!("元组下标 {index} 超出范围")))
        }
        VmValue::String(text) => {
            let index = list_index(index, span)?;
            if text.is_ascii() {
                text.as_bytes()
                    .get(index)
                    .map(|&byte| VmValue::String(String::from(byte as char)))
                    .ok_or_else(|| error(span, format!("文字下标 {index} 超出范围")))
            } else {
                text.chars()
                    .nth(index)
                    .map(|character| VmValue::String(character.to_string()))
                    .ok_or_else(|| error(span, format!("文字下标 {index} 超出范围")))
            }
        }
        VmValue::Map(map) => map
            .borrow()
            .get(index)
            .cloned()
            .ok_or_else(|| error(span, format!("典中未有键“{index}”"))),
        value => Err(error(span, format!("{}不可用下标读取", value.type_name()))),
    }
}

fn slice_value(
    object: &VmValue,
    start: &VmValue,
    end: &VmValue,
    span: &Span,
) -> Result<VmValue, VmError> {
    match object {
        VmValue::List(items) => {
            let items = items.borrow();
            let (start, end) = bounds(start, end, items.len(), span)?;
            Ok(VmValue::List(Rc::new(RefCell::new(
                items[start..end].to_vec(),
            ))))
        }
        VmValue::Tuple(items) => {
            let (start, end) = bounds(start, end, items.len(), span)?;
            Ok(VmValue::Tuple(Rc::new(items[start..end].to_vec())))
        }
        VmValue::String(text) => slice_utf8_no_alloc(text, start, end, span).map(VmValue::String),
        value => Err(error(span, format!("{}不可切片", value.type_name()))),
    }
}

fn bounds(
    start: &VmValue,
    end: &VmValue,
    length: usize,
    span: &Span,
) -> Result<(usize, usize), VmError> {
    let start = if matches!(start, VmValue::Nil) {
        0
    } else {
        list_index(start, span)?
    };
    let end = if matches!(end, VmValue::Nil) {
        length
    } else {
        list_index(end, span)?
    };
    if start > end || end > length {
        return Err(error(span, "切片范围无效"));
    }
    Ok((start, end))
}

fn is_valid_map_key(value: &VmValue) -> bool {
    match value {
        VmValue::Int(_)
        | VmValue::Number(_)
        | VmValue::String(_)
        | VmValue::Bool(_)
        | VmValue::Nil => true,
        VmValue::EnumVariant(variant) => variant.fields.iter().all(is_valid_map_key),
        _ => false,
    }
}

fn map_insert(map: &mut VmMap, key: VmValue, value: VmValue, span: &Span) -> Result<(), VmError> {
    if !is_valid_map_key(&key) {
        return Err(error(span, "典键须为数、文、理、空或可哈希枚举值"));
    }
    map.insert_checked(key, value);
    Ok(())
}

fn deep_clone(value: &VmValue) -> VmValue {
    match value {
        VmValue::List(items) => VmValue::List(Rc::new(RefCell::new(
            items.borrow().iter().map(deep_clone).collect(),
        ))),
        VmValue::Tuple(items) => VmValue::Tuple(Rc::new(items.iter().map(deep_clone).collect())),
        VmValue::EnumVariant(variant) => VmValue::EnumVariant(Rc::new(VmEnumVariant {
            enum_def: variant.enum_def.clone(),
            variant_index: variant.variant_index,
            fields: variant.fields.iter().map(deep_clone).collect(),
        })),
        VmValue::Map(map) => VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
            map.borrow()
                .entries
                .iter()
                .map(|(key, value)| (deep_clone(key), deep_clone(value)))
                .collect(),
        )))),
        value => value.clone(),
    }
}

fn iterator_result(value: Option<VmValue>) -> VmValue {
    let (available, value) = value.map_or((false, VmValue::Nil), |value| (true, value));
    VmValue::Tuple(Rc::new(vec![VmValue::Bool(available), value]))
}

fn parse_iterator_result(value: VmValue, span: &Span) -> Result<Option<VmValue>, VmError> {
    let VmValue::Tuple(items) = value else {
        return Err(error(span, "“遍次”须归还二元组"));
    };
    match items.as_slice() {
        [VmValue::Bool(true), value] => Ok(Some(value.clone())),
        [VmValue::Bool(false), _] => Ok(None),
        _ => Err(error(span, "“遍次”须归还（是否尚有，值）")),
    }
}

fn number(value: &VmValue, span: &Span) -> Result<f64, VmError> {
    match value {
        VmValue::Int(value) => Ok(*value as f64),
        VmValue::Number(value) if value.is_finite() => Ok(*value),
        value => Err(error(
            span,
            format!("须为有限数，不可为{}", value.type_name()),
        )),
    }
}

fn vm_positive_u64(
    value: &VmValue,
    function: &str,
    name: &str,
    span: &Span,
) -> Result<u64, VmError> {
    if let VmValue::Int(n) = value {
        if *n <= 0 {
            return Err(error(span, format!("“{function}”之{name}须为安全正整数")));
        }
        return Ok(*n as u64);
    }
    let number = number(value, span)?;
    if number <= 0.0 || number.fract() != 0.0 || number > 9_007_199_254_740_991.0 {
        return Err(error(span, format!("“{function}”之{name}须为安全正整数")));
    }
    Ok(number as u64)
}

fn vm_nonnegative_safe_u64(value: &VmValue, function: &str, span: &Span) -> Result<u64, VmError> {
    if let VmValue::Int(n) = value {
        if *n < 0 {
            return Err(error(span, format!("“{function}”参数须为安全非负整数")));
        }
        return Ok(*n as u64);
    }
    let number = number(value, span)?;
    if number < 0.0 || number.fract() != 0.0 || number > 9_007_199_254_740_991.0 {
        return Err(error(span, format!("“{function}”参数须为安全非负整数")));
    }
    Ok(number as u64)
}

fn vm_nonnegative_usize(
    value: &VmValue,
    function: &str,
    maximum: usize,
    span: &Span,
) -> Result<usize, VmError> {
    if let VmValue::Int(n) = value {
        if *n >= 0
            && let Ok(val) = usize::try_from(*n)
            && val <= maximum
        {
            return Ok(val);
        }
        return Err(bytes_error(
            span,
            "BYTES_RANGE",
            format!("“{function}”参数须为 0..={maximum} 的整数"),
        ));
    }
    let number = number(value, span)?;
    if number < 0.0 || number.fract() != 0.0 || number > maximum as f64 {
        return Err(bytes_error(
            span,
            "BYTES_RANGE",
            format!("“{function}”参数须为 0..={maximum} 的整数"),
        ));
    }
    Ok(number as usize)
}

fn vm_socket_timeout(value: &VmValue, _function: &str, span: &Span) -> Result<u64, VmError> {
    let number = number(value, span)?;
    if number <= 0.0
        || number.fract() != 0.0
        || number > crate::stdlib::SOCKET_MAX_TIMEOUT_MILLIS as f64
    {
        return Err(socket_error(
            span,
            crate::stdlib::SocketError::new(
                "SOCKET_TIMEOUT",
                format!(
                    "套接字超时须在 1..={} 毫秒之间",
                    crate::stdlib::SOCKET_MAX_TIMEOUT_MILLIS
                ),
            ),
        ));
    }
    Ok(number as u64)
}

fn vm_socket_max_bytes(
    value: &VmValue,
    _function: &str,
    host_max_bytes: u64,
    span: &Span,
) -> Result<u64, VmError> {
    let number = number(value, span)?;
    if number <= 0.0 || number.fract() != 0.0 || number > host_max_bytes as f64 {
        return Err(socket_error(
            span,
            crate::stdlib::SocketError::new(
                "SOCKET_LIMIT",
                format!("套接字单次接收上限须在 1..={} 字节之间", host_max_bytes),
            ),
        ));
    }
    Ok(number as u64)
}

fn vm_string<'a>(value: &'a VmValue, function: &str, span: &Span) -> Result<&'a str, VmError> {
    match value {
        VmValue::String(text) => Ok(text),
        value => Err(error(
            span,
            format!("“{function}”参数须为文，不可为{}", value.type_name()),
        )),
    }
}

fn vm_bool(value: &VmValue, function: &str, span: &Span) -> Result<bool, VmError> {
    match value {
        VmValue::Bool(value) => Ok(*value),
        value => Err(error(
            span,
            format!("“{function}”参数须为理，不可为{}", value.type_name()),
        )),
    }
}

fn vm_bytes(value: &VmValue, function: &str, span: &Span) -> Result<Rc<Vec<u8>>, VmError> {
    match value {
        VmValue::Bytes(bytes) => Ok(bytes.clone()),
        value => Err(bytes_error(
            span,
            "BYTES_TYPE",
            format!("“{function}”参数须为字节串，不可为{}", value.type_name()),
        )),
    }
}

fn vm_string_map(
    value: &VmValue,
    function: &str,
    span: &Span,
) -> Result<Vec<(String, String)>, VmError> {
    let VmValue::Map(map) = value else {
        return Err(error(
            span,
            format!(
                "“{function}”参数须为文至文之典，不可为{}",
                value.type_name()
            ),
        ));
    };
    map.borrow()
        .entries
        .iter()
        .enumerate()
        .map(|(index, (key, value))| match (key, value) {
            (VmValue::String(key), VmValue::String(value)) => Ok((key.clone(), value.clone())),
            _ => Err(error(
                span,
                format!("“{function}”首部第 {} 项之键和值皆须为文", index + 1),
            )),
        })
        .collect()
}

fn vm_socket(
    value: &VmValue,
    function: &str,
    span: &Span,
) -> Result<Rc<RefCell<crate::stdlib::SocketHandle>>, VmError> {
    match value {
        VmValue::Socket(socket) => Ok(socket.clone()),
        value => Err(error(
            span,
            format!("“{function}”参数须为套接字，不可为{}", value.type_name()),
        )),
    }
}

fn vm_string_key_map(entries: Vec<(&'static str, VmValue)>) -> VmValue {
    VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
        entries
            .into_iter()
            .map(|(key, value)| (VmValue::String(key.into()), value))
            .collect(),
    ))))
}

fn vm_optional_string(value: Option<String>) -> VmValue {
    value.map_or(VmValue::Nil, VmValue::String)
}

fn vm_string_sequence(
    value: &VmValue,
    function: &str,
    span: &Span,
) -> Result<Vec<String>, VmError> {
    let values: Vec<VmValue> = match value {
        VmValue::List(values) => values.borrow().clone(),
        VmValue::Tuple(values) => values.as_ref().clone(),
        value => {
            return Err(error(
                span,
                format!("“{function}”须收列或元，不可收{}", value.type_name()),
            ));
        }
    };
    values
        .iter()
        .enumerate()
        .map(|(index, value)| match value {
            VmValue::String(text) => Ok(text.clone()),
            value => Err(error(
                span,
                format!(
                    "“{function}”第 {} 项须为文，不可为{}",
                    index + 1,
                    value.type_name()
                ),
            )),
        })
        .collect()
}

fn vm_json_to_value(json: serde_json::Value, span: &Span) -> Result<VmValue, VmError> {
    Ok(match json {
        serde_json::Value::Null => VmValue::Nil,
        serde_json::Value::Bool(value) => VmValue::Bool(value),
        serde_json::Value::Number(value) => {
            if let Some(int_value) = value.as_i64() {
                VmValue::Int(int_value)
            } else {
                VmValue::Number(
                    value
                        .as_f64()
                        .ok_or_else(|| error(span, "JSON 数超出言序数值范围"))?,
                )
            }
        }
        serde_json::Value::String(value) => VmValue::String(value),
        serde_json::Value::Array(items) => VmValue::List(Rc::new(RefCell::new(
            items
                .into_iter()
                .map(|item| vm_json_to_value(item, span))
                .collect::<Result<Vec<_>, _>>()?,
        ))),
        serde_json::Value::Object(entries) => {
            VmValue::Map(Rc::new(RefCell::new(VmMap::from_entries(
                entries
                    .into_iter()
                    .map(|(key, value)| Ok((VmValue::String(key), vm_json_to_value(value, span)?)))
                    .collect::<Result<Vec<_>, VmError>>()?,
            ))))
        }
    })
}

fn vm_value_to_json(value: &VmValue, span: &Span) -> Result<serde_json::Value, VmError> {
    Ok(match value {
        VmValue::Nil => serde_json::Value::Null,
        VmValue::Bool(value) => serde_json::Value::Bool(*value),
        VmValue::Int(value) => serde_json::Value::Number(serde_json::Number::from(*value)),
        VmValue::Number(value) => serde_json::Value::Number(
            serde_json::Number::from_f64(*value)
                .ok_or_else(|| error(span, "非有限数不可序列化为 JSON"))?,
        ),
        VmValue::String(value) => serde_json::Value::String(value.clone()),
        VmValue::List(items) => serde_json::Value::Array(
            items
                .borrow()
                .iter()
                .map(|item| vm_value_to_json(item, span))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        VmValue::Tuple(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| vm_value_to_json(item, span))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        VmValue::Map(map) => {
            let mut object = serde_json::Map::new();
            for (key, value) in &map.borrow().entries {
                let VmValue::String(key) = key else {
                    return Err(error(span, "JSON 对象之典键必须为文"));
                };
                object.insert(key.clone(), vm_value_to_json(value, span)?);
            }
            serde_json::Value::Object(object)
        }
        value => {
            return Err(error(
                span,
                format!("{}不可序列化为 JSON", value.type_name()),
            ));
        }
    })
}

fn vm_number_sequence(value: &VmValue, function: &str, span: &Span) -> Result<Vec<f64>, VmError> {
    let values: Vec<VmValue> = match value {
        VmValue::List(values) => values.borrow().clone(),
        VmValue::Tuple(values) => values.as_ref().clone(),
        value => {
            return Err(error(
                span,
                format!("“{function}”参数须为数列，不可为{}", value.type_name()),
            ));
        }
    };
    values
        .iter()
        .enumerate()
        .map(|(index, value)| match value {
            VmValue::Int(number) => Ok(*number as f64),
            VmValue::Number(number) if number.is_finite() => Ok(*number),
            value => Err(error(
                span,
                format!(
                    "“{function}”数据第 {} 项须为有限数，不可为{}",
                    index + 1,
                    value.type_name()
                ),
            )),
        })
        .collect()
}

fn vm_statistic(
    arguments: &[VmValue],
    function: &str,
    statistic: fn(&[f64]) -> Result<f64, String>,
    span: &Span,
) -> Result<VmValue, VmError> {
    statistic(&vm_number_sequence(&arguments[0], function, span)?)
        .map(VmValue::Number)
        .map_err(|message| error(span, message))
}

fn vm_string_table(
    value: &VmValue,
    function: &str,
    span: &Span,
) -> Result<Vec<Vec<String>>, VmError> {
    let rows: Vec<VmValue> = match value {
        VmValue::List(rows) => rows.borrow().clone(),
        VmValue::Tuple(rows) => rows.as_ref().clone(),
        value => {
            return Err(error(
                span,
                format!("“{function}”参数须为二维文列，不可为{}", value.type_name()),
            ));
        }
    };
    rows.iter()
        .enumerate()
        .map(|(row_index, row)| {
            let fields: Vec<VmValue> = match row {
                VmValue::List(fields) => fields.borrow().clone(),
                VmValue::Tuple(fields) => fields.as_ref().clone(),
                value => {
                    return Err(error(
                        span,
                        format!(
                            "“{function}”第 {} 行须为文列，不可为{}",
                            row_index + 1,
                            value.type_name()
                        ),
                    ));
                }
            };
            fields
                .iter()
                .enumerate()
                .map(|(field_index, field)| match field {
                    VmValue::String(text) => Ok(text.clone()),
                    value => Err(error(
                        span,
                        format!(
                            "“{function}”第 {} 行第 {} 项须为文，不可为{}",
                            row_index + 1,
                            field_index + 1,
                            value.type_name()
                        ),
                    )),
                })
                .collect()
        })
        .collect()
}

fn ensure_callable(value: &VmValue, span: &Span) -> Result<(), VmError> {
    if matches!(
        value,
        VmValue::Closure(_)
            | VmValue::BoundMethod(_, _)
            | VmValue::BoundEnumMethod(_, _)
            | VmValue::EnumVariantCtor(_, _)
            | VmValue::Native(_)
            | VmValue::Class(_)
    ) {
        Ok(())
    } else {
        Err(error(span, "值不可调用"))
    }
}

fn thrown(value: VmValue, span: &Span) -> VmError {
    match value {
        VmValue::Error(value) => VmError {
            code: value.code,
            message: value.message.clone(),
            span: value.span.clone(),
            frames: value.frames.clone(),
        },
        value => error(span, value.to_string()),
    }
}

fn error(span: &Span, message: impl Into<String>) -> VmError {
    coded_error(span, "RUN000", message)
}

fn coded_error(span: &Span, code: &'static str, message: impl Into<String>) -> VmError {
    VmError {
        code,
        message: message.into(),
        span: span.clone(),
        frames: Vec::new(),
    }
}

fn package_path_error(span: &Span, source: crate::package::PackagePathError) -> VmError {
    coded_error(span, source.code, source.diagnostic_message())
}

fn package_error(span: &Span, source: crate::package::ManifestError) -> VmError {
    if source.code() == "PACKAGE000" {
        error(span, source.to_string())
    } else {
        coded_error(
            span,
            source.code(),
            format!("{}：{}", source.path.display(), source.diagnostic_message()),
        )
    }
}

fn application_error(span: &Span, source: crate::application::ApplicationError) -> VmError {
    if source.code().starts_with("PACKAGE_") {
        coded_error(span, source.code(), source.diagnostic_message())
    } else {
        error(span, source.to_string())
    }
}

fn network_error(span: &Span, source: crate::stdlib::NetworkError) -> VmError {
    VmError {
        code: source.code,
        message: source.message,
        span: span.clone(),
        frames: Vec::new(),
    }
}

fn socket_error(span: &Span, source: crate::stdlib::SocketError) -> VmError {
    VmError {
        code: source.code,
        message: source.message,
        span: span.clone(),
        frames: Vec::new(),
    }
}

fn bytes_error(span: &Span, code: &'static str, message: impl Into<String>) -> VmError {
    VmError {
        code,
        message: message.into(),
        span: span.clone(),
        frames: Vec::new(),
    }
}

fn host_event_error(span: &Span, source: host_events::HostEventError) -> VmError {
    VmError {
        code: source.code,
        message: source.message,
        span: span.clone(),
        frames: Vec::new(),
    }
}

fn native_v2_error(span: &Span, source: crate::native_abi_v2::NativeError) -> VmError {
    VmError {
        code: "NATIVE_V2",
        message: format!("[{}] {}", source.code, source.message),
        span: span.clone(),
        frames: Vec::new(),
    }
}

fn render_items(
    formatter: &mut fmt::Formatter<'_>,
    items: &[VmValue],
    open: char,
    close: char,
    active: &mut Vec<usize>,
) -> fmt::Result {
    write!(formatter, "{open}")?;
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            formatter.write_str("，")?;
        }
        item.fmt_with_visited(formatter, active)?;
    }
    write!(formatter, "{close}")
}

fn mark_environment(environment: &EnvRef, marked: &mut HashSet<usize>) {
    let id = Rc::as_ptr(environment) as usize;
    if !marked.insert(id) {
        return;
    }
    let Ok(environment) = environment.try_borrow() else {
        return;
    };
    if let Some(parent) = &environment.parent {
        mark_environment(parent, marked);
    }
    for binding in &environment.slots {
        mark_value(&binding.value, marked);
    }
}

fn mark_class(class: &Rc<VmClass>, marked: &mut HashSet<usize>) {
    let id = Rc::as_ptr(class) as usize;
    if !marked.insert(id) {
        return;
    }
    if let Some(superclass) = &class.superclass {
        mark_class(superclass, marked);
    }
    for method in class.methods.values() {
        mark_environment(&method.closure.closure, marked);
    }
    for meta in &class.instance_field_metas {
        if let Some(initial) = &meta.initial {
            mark_value(initial, marked);
        }
    }
    if let Ok(statics) = class.static_values.try_borrow() {
        for value in statics.values() {
            mark_value(value, marked);
        }
    }
}

fn mark_instance(instance: &Rc<RefCell<VmInstance>>, marked: &mut HashSet<usize>) {
    let id = Rc::as_ptr(instance) as usize;
    if !marked.insert(id) {
        return;
    }
    let Ok(instance) = instance.try_borrow() else {
        return;
    };
    mark_class(&instance.class, marked);
    for value in instance.field_slots.iter().flatten() {
        mark_value(value, marked);
    }
    for value in instance.extra_fields.values() {
        mark_value(value, marked);
    }
}

fn mark_enum(enum_def: &Rc<VmEnum>, marked: &mut HashSet<usize>) {
    let id = Rc::as_ptr(enum_def) as usize;
    if !marked.insert(id) {
        return;
    }
    mark_environment(&enum_def.type_environment, marked);
    for method in enum_def.methods.values() {
        mark_environment(&method.closure.closure, marked);
    }
}

fn mark_enum_variant(variant: &Rc<VmEnumVariant>, marked: &mut HashSet<usize>) {
    let id = Rc::as_ptr(variant) as usize;
    if !marked.insert(id) {
        return;
    }
    mark_enum(&variant.enum_def, marked);
    for field in &variant.fields {
        mark_value(field, marked);
    }
}

fn mark_value(value: &VmValue, marked: &mut HashSet<usize>) {
    match value {
        VmValue::Closure(closure) => {
            mark_environment(&closure.closure, marked);
        }
        VmValue::BoundMethod(closure, instance) => {
            mark_environment(&closure.closure, marked);
            mark_instance(instance, marked);
        }
        VmValue::BoundEnumMethod(closure, variant) => {
            mark_environment(&closure.closure, marked);
            mark_enum_variant(variant, marked);
        }
        VmValue::List(items) => {
            let id = Rc::as_ptr(items) as usize;
            if !marked.insert(id) {
                return;
            }
            if let Ok(items) = items.try_borrow() {
                for value in items.iter() {
                    mark_value(value, marked);
                }
            }
        }
        VmValue::Tuple(items) => {
            for value in items.iter() {
                mark_value(value, marked);
            }
        }
        VmValue::Map(map) => {
            let id = Rc::as_ptr(map) as usize;
            if !marked.insert(id) {
                return;
            }
            if let Ok(map) = map.try_borrow() {
                for (key, value) in &map.entries {
                    mark_value(key, marked);
                    mark_value(value, marked);
                }
            }
        }
        VmValue::Class(class) => mark_class(class, marked),
        VmValue::Instance(instance) => mark_instance(instance, marked),
        VmValue::Enum(enum_def) | VmValue::EnumVariantCtor(enum_def, _) => {
            mark_enum(enum_def, marked);
        }
        VmValue::EnumVariant(variant) => mark_enum_variant(variant, marked),
        VmValue::Module(module) => mark_environment(&module.environment, marked),
        VmValue::Iterator(iterator) => {
            let id = Rc::as_ptr(iterator) as usize;
            if !marked.insert(id) {
                return;
            }
            if let Ok(guard) = iterator.try_borrow() {
                match &*guard {
                    VmIterator::Values { values, .. } => {
                        for value in values {
                            mark_value(value, marked);
                        }
                    }
                    VmIterator::Mapped { source, mapper } => {
                        mark_value(&VmValue::Iterator(source.clone()), marked);
                        mark_value(mapper, marked);
                    }
                    VmIterator::Filtered { source, predicate } => {
                        mark_value(&VmValue::Iterator(source.clone()), marked);
                        mark_value(predicate, marked);
                    }
                    VmIterator::Object(instance) => mark_instance(instance, marked),
                    VmIterator::Range { .. } | VmIterator::IntRange { .. } => {}
                }
            }
        }
        VmValue::Task(task) => {
            let id = Rc::as_ptr(task) as usize;
            if !marked.insert(id) {
                return;
            }
            if let Ok(guard) = task.try_borrow() {
                match &guard.state {
                    VmTaskState::Pending {
                        closure,
                        receiver,
                        arguments,
                        ..
                    } => {
                        mark_environment(&closure.closure, marked);
                        if let Some(receiver) = receiver {
                            mark_value(receiver, marked);
                        }
                        for value in arguments {
                            mark_value(value, marked);
                        }
                    }
                    VmTaskState::Completed(value) => mark_value(value, marked),
                    VmTaskState::Running | VmTaskState::Failed(_) | VmTaskState::Cancelled => {}
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_vm_releases_the_global_environment() {
        let globals = {
            let statements = crate::parse("法 恒（）：数 则 归 1；终 定 值：法 为 恒；").unwrap();
            let chunk = crate::bytecode::compile(&statements).unwrap();
            let mut vm = Vm::silent();
            let globals = Rc::downgrade(&vm.globals);
            vm.execute(&chunk).unwrap();
            globals
        };
        assert!(globals.upgrade().is_none());
    }

    fn run(source: &str) -> Vm {
        let statements = crate::parse(source).unwrap();
        let chunk = crate::bytecode::compile(&statements).unwrap();
        let mut vm = Vm::silent();
        vm.execute(&chunk).unwrap();
        vm
    }

    #[test]
    fn nested_host_pump_is_a_successful_noop() {
        let state = VmHostState::new(crate::permissions::PermissionSet::sandboxed());
        state.pumping.set(true);
        let mut error = std::mem::MaybeUninit::<native_abi_v2::YanxuNativeErrorV2>::zeroed();
        let status = unsafe { native_host_pump(state.host.context, 1, error.as_mut_ptr()) };
        assert_eq!(status, native_abi_v2::NATIVE_V2_OK);
        assert!(state.pumping.get());
    }

    #[test]
    fn executes_functions_closures_recursion_maps_slices_and_for() {
        let source = r#"
            法 阶乘（值：数）：数 则
                若 值 不大于 1 则 归 1；终
                归 值 乘 阶乘（值 减 1）；
            终
            法 外（甲：数）：法（数）：数 则
                法 内（乙：数）：数 则 归 甲 加 乙；终
                归 内；
            终
            定 加十：法（数）：数 为 外（10）；
            令 合计：数 为 0；
            逐 值：数 于【1，2，3】则 置 合计 为 合计 加 值；终
            定 对照：典<文,数> 为{「甲」：1}；
            置 对照【「乙」】为 2；
            言 阶乘（5）；
            言 加十（5）；
            言 合计；
            言 对照【「乙」】；
            言「天地玄黄」【1：3】；
        "#;
        let vm = run(source);
        assert_eq!(vm.output(), &["120", "15", "6", "2", "地玄"]);
    }

    #[test]
    fn rejects_unknown_bytecode_format_versions() {
        let statements = crate::parse("言 1；").unwrap();
        let mut chunk = crate::bytecode::compile(&statements).unwrap();
        chunk.format_version = crate::bytecode::BYTECODE_FORMAT_VERSION + 1;
        let error = Vm::silent().execute(&chunk).unwrap_err();
        assert!(error.message.contains("不支持字节码格式版本"));
    }

    #[test]
    fn executes_classes_protocols_errors_and_native_iterators() {
        let source = r#"
            协 可名 则 域 名：文；法 显示（）：文；终
            类 人 纳 可名 则
                公 只 域 名：文；
                法 初始化（名：文）则 置 此.名 为 名；终
                法 显示（）：文 则 归 此.名；终
            终
            定 子：可名 为 人（「子路」）；
            言 子.显示（）；
            试 则 抛「坏」；救 错 则 言 错.消息；终
            法 求和（合：数，值：数）：数 则 归 合 加 值；终
            言 折叠（范围（1，4），0，求和）；
        "#;
        let vm = run(source);
        assert_eq!(vm.output(), &["子路", "坏", "6"]);
    }

    #[test]
    fn gc_breaks_unreachable_closure_cycles_and_property_cache_hits() {
        let source = r#"
            法 制造（）：空 则
                法 自环（）：法 则 归 自环；终
                归 空；
            终
            类 盒 则
                域 值：数 为 1；
                法 取（）：数 则 归 此.值；终
            终
            定 盒子：盒 为 盒（）；
            言 盒子.取（）；
            言 盒子.取（）；
            制造（）；
        "#;
        let mut vm = run(source);
        let before = vm.gc_stats();
        let after = vm.collect_garbage();
        assert!(after.collected_environments > before.collected_environments);
        assert!(vm.cache_stats().property_hits > 0);
    }

    #[test]
    fn module_bytecode_cache_reuses_and_invalidates_by_metadata() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("yanxu-vm-cache-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let module_path = root.join("模块.yx");
        fs::write(&module_path, "公 定 值：数 为 1；").unwrap();
        let canonical = fs::canonicalize(&module_path).unwrap();
        let statements = crate::parse("引「模块.yx」为 模；言 模.值；").unwrap();
        let chunk = crate::bytecode::compile(&statements).unwrap();
        let mut vm = Vm::silent();

        vm.execute_in_directory(&chunk, &root).unwrap();
        vm.module_cache.remove(&canonical);
        let before_reuse = vm.cache_stats();
        vm.execute_in_directory(&chunk, &root).unwrap();
        assert!(vm.cache_stats().module_hits > before_reuse.module_hits);

        fs::write(&module_path, "公 定 值：数 为 222；").unwrap();
        vm.module_cache.remove(&canonical);
        vm.execute_in_directory(&chunk, &root).unwrap();
        assert_eq!(vm.output(), &["1", "1", "222"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn socket_module_runs_tcp_in_the_independent_vm() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 16];
            let length = stream.read(&mut request).unwrap();
            assert_eq!(&request[..length], "问安".as_bytes());
            stream.write_all("安好".as_bytes()).unwrap();
        });
        let source = format!(
            r#"
                引「标准:套接字」为 套接字；
                定 流 为 套接字.TCP连接（「{address}」，1000）；
                言 类型（流）；
                言 流 是 套接字；
                言 套接字.发送（流，「问安」，1000）；
                言 套接字.接收（流，16，1000）；
                言 套接字.对端地址（流）等于「{address}」；
                套接字.关闭（流）；
                试 则 套接字.发送（流，「晚安」，1000）；
                救 错 则 言 错.代码；言 错.类别；终
            "#
        );
        let vm = run(&source);
        server.join().unwrap();
        assert_eq!(
            vm.output(),
            &["套接字", "真", "6", "安好", "真", "SOCKET_STATE", "套接字"]
        );
    }

    #[test]
    fn fast_slots_preserve_lexical_shadowing_and_loop_redefinition() {
        let source = r#"
            法 试遮蔽（值：数）：数 则
                令 总：数 为 值；
                若 真 则
                    定 值：数 为 值 加 10；
                    置 总 为 总 加 值；
                终
                置 总 为 总 加 值；
                令 次：数 为 0；
                当 次 小于 3 则
                    定 暂：数 为 次 加 1；
                    置 总 为 总 加 暂；
                    置 次 为 次 加 1；
                终
                归 总；
            终
            言 试遮蔽（5）；
        "#;
        let vm = run(source);
        assert_eq!(vm.output(), &["31"]);
    }

    #[test]
    fn polymorphic_property_ic_handles_multiple_classes_and_dynamic_fields() {
        let source = r#"
            类 甲 则
                公 域 先：文 为「甲」；
                公 域 值：数 为 10；
                法 读（）：数 则 归 此.值；终
            终
            类 乙 则
                公 域 值：数 为 20；
                公 域 后：文 为「乙」；
                法 读（）：数 则 归 此.值 乘 2；终
            终
            法 取值（物：对象）：数 则 归 物.值；终
            法 调读（物：对象）：数 则 归 物.读（）；终
            定 一：甲 为 甲（）；
            定 二：乙 为 乙（）；
            言 取值（一）；
            言 取值（二）；
            言 取值（一）；
            言 调读（一）；
            言 调读（二）；
            置 一.值 为 11；
            置 二.值 为 22；
            言 调读（一）；
            言 调读（二）；
        "#;
        let vm = run(source);
        assert_eq!(vm.output(), &["10", "20", "10", "10", "40", "11", "44"]);
    }

    #[test]
    fn large_indexed_map_preserves_insertion_and_negative_zero_keys() {
        let source = r#"
            定 表：典<数,数> 为 {}；
            令 次：数 为 0；
            当 次 小于 40 则
                置 表【次】为 次 乘 3；
                置 次 为 次 加 1；
            终
            置 表【0】为 999；
            置 表【-0】为 777；
            置 表【39】为 888；
            言 表【0】；
            言 表【20】；
            言 表【39】；
            言 有键（表，25）；
            言 有键（表，99）；
            言 长度（表）；
        "#;
        let vm = run(source);
        assert_eq!(vm.output(), &["777", "60", "888", "真", "假", "40"]);
    }

    #[test]
    fn flat_frame_unwind_and_return_type_error_preserve_diagnostics() {
        let source = r#"
            法 里（）：数 则
                抛「深处之误」；
            终
            法 中（）：数 则
                归 里（）；
            终
            法 错归（）：数 则
                归「非数」；
            终
            法 坏折（合：数，项：数）：数 则
                归「非数」；
            终
            法 外（）：空 则
                试 则
                    中（）；
                救 错 则
                    言 错.消息；
                    言 长度（错.踪迹）；
                终
                试 则
                    错归（）；
                救 错 则
                    言 错.消息；
                终
                试 则
                    折叠（【1】，0，坏折）；
                救 错 则
                    言 错.消息；
                终
            终
            外（）；
        "#;
        let vm = run(source);
        assert_eq!(
            vm.output(),
            &[
                "深处之误",
                "2",
                "法“错归”之归值注为数，不可纳入文",
                "法“坏折”之归值注为数，不可纳入文",
            ]
        );
    }

    #[test]
    fn gc_breaks_container_cycles_and_drop_leaks_nothing() {
        let (list_weak, map_weak, inst_weak) = {
            let mut vm = run(r#"
                类 节点 则
                    公 域 邻：任意 为 空；
                终
                法 造环（）：空 则
                    令 表：列 为 【】；
                    追加（表，表）；
                    令 典值：典 为 {}；
                    置 典值【「自」】 为 典值；
                    令 甲：节点 为 节点（）；
                    置 甲.邻 为 甲；
                终
                造环（）；
            "#);
            assert!(!vm.heap_lists.is_empty());
            assert!(!vm.heap_maps.is_empty());
            assert!(!vm.heap_instances.is_empty());
            let list_w = vm.heap_lists.last().unwrap().clone();
            let map_w = vm.heap_maps.last().unwrap().clone();
            let inst_w = vm.heap_instances.last().unwrap().clone();
            // All three are still alive due to self-cycles before GC
            assert!(list_w.upgrade().is_some());
            assert!(map_w.upgrade().is_some());
            assert!(inst_w.upgrade().is_some());

            vm.collect_garbage();
            assert!(list_w.upgrade().is_none(), "cyclic list must be collected");
            assert!(map_w.upgrade().is_none(), "cyclic map must be collected");
            assert!(
                inst_w.upgrade().is_none(),
                "cyclic instance must be collected"
            );

            // Also verify rooted cycles are freed when Vm is dropped
            let statements = crate::parse(
                r#"
                令 根表：列 为 【】；
                追加（根表，根表）；
                令 根典：典 为 {}；
                置 根典【「自」】 为 根典；
                令 根节：节点 为 节点（）；
                置 根节.邻 为 根节；
                "#,
            )
            .unwrap();
            let chunk = crate::bytecode::compile(&statements).unwrap();
            vm.execute(&chunk).unwrap();
            (
                vm.heap_lists.last().unwrap().clone(),
                vm.heap_maps.last().unwrap().clone(),
                vm.heap_instances.last().unwrap().clone(),
            )
        };
        assert!(
            list_weak.upgrade().is_none(),
            "rooted cyclic list must not leak on Vm::drop"
        );
        assert!(
            map_weak.upgrade().is_none(),
            "rooted cyclic map must not leak on Vm::drop"
        );
        assert!(
            inst_weak.upgrade().is_none(),
            "rooted cyclic instance must not leak on Vm::drop"
        );
    }

    #[test]
    fn gc_preserves_host_callbacks_and_application_module_cache() {
        let mut vm = run(r#"
            法 造回调（）：法（）：数 则
                定 秘值：数 为 42；
                法 读（）：数 则
                    归 秘值；
                终
                归 读；
            终
            令 暂存：任意 为 造回调（）；
        "#);
        let callback = vm.globals.borrow().get("暂存").expect("callback binding");
        let handle = vm
            .host_state
            .callbacks
            .borrow_mut()
            .create(callback.clone())
            .expect("register callback");

        // Also place a module with a captured environment into application_module_cache
        let mod_env = vm.child_env(vm.globals.clone());
        mod_env.borrow_mut().insert(
            "模块秘值".into(),
            Binding {
                value: VmValue::Number(99.0),
                mutable: false,
                fast_type: Some(FastType::Number),
                type_environment: None,
            },
        );
        vm.application_module_cache.insert(
            "app/mod.yx".into(),
            Rc::new(VmModule {
                name: "app/mod.yx".into(),
                module_id: ModuleId::archive("app/mod.yx"),
                environment: mod_env.clone(),
                exports: HashSet::from(["模块秘值".into()]),
            }),
        );

        // Remove the global reference so only host_state.callbacks keeps the closure alive
        let drop_global = crate::parse("置 暂存 为 空；").unwrap();
        let drop_chunk = crate::bytecode::compile(&drop_global).unwrap();
        vm.execute(&drop_chunk).unwrap();

        // Trigger GC — neither the host callback's closure env nor app module env may be cleared
        vm.collect_garbage();

        let preserved = vm
            .host_state
            .callbacks
            .borrow()
            .get(handle)
            .expect("live host callback");
        let result = vm
            .call_value(preserved, Vec::new(), &Span::synthetic(), Path::new("."))
            .expect("host callback must still read captured 秘值");
        assert_eq!(result.to_string(), "42");
        assert_eq!(
            mod_env
                .borrow()
                .get("模块秘值")
                .map(|value| value.to_string())
                .as_deref(),
            Some("99")
        );
    }

    #[test]
    fn abi_v2_host_value_preserves_full_64bit_integers_losslessly() {
        let vm = Vm::silent();
        let span = Span::synthetic();
        let mut callbacks = Vec::new();
        for sample in [
            i64::MIN,
            i64::MIN + 7,
            -9_007_199_254_740_993,
            0,
            42,
            9_007_199_254_740_993,
            i64::MAX - 7,
            i64::MAX,
        ] {
            let host = vm
                .vm_to_host_value(&VmValue::Int(sample), &span, &mut callbacks)
                .expect("int64 to HostValue");
            assert_eq!(host, host_events::HostValue::Integer(sample));
            let roundtrip = Vm::host_to_vm_value(host, &span).expect("HostValue to VmValue");
            assert!(
                matches!(roundtrip, VmValue::Int(actual) if actual == sample),
                "expected VmValue::Int({sample}), got {roundtrip:?}"
            );
        }
        let float_host = vm
            .vm_to_host_value(&VmValue::Number(1.5), &span, &mut callbacks)
            .expect("float to HostValue");
        assert_eq!(float_host, host_events::HostValue::Number(1.5));
        let float_back = Vm::host_to_vm_value(float_host, &span).expect("float HostValue back");
        assert!(matches!(float_back, VmValue::Number(v) if v == 1.5));
    }
}
