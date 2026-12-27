//! 言序原生扩展 ABI v2 安全 Rust SDK。
//!
//! 封装所有 `#[repr(C)]` ABI v2 结构体、`free_value` 递归释放、panic 隔离、
//! 线程局部错误缓冲、资源托管与宿主回调接口，让原生扩展作者只需编写安全 Rust。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::slice;

pub const ABI_VERSION: u32 = 2;
pub const STATUS_OK: i32 = 0;
pub const STATUS_ERROR: i32 = 1;

pub const KIND_NULL: u32 = 0;
pub const KIND_BOOL: u32 = 1;
pub const KIND_INTEGER: u32 = 2;
pub const KIND_NUMBER: u32 = 3;
pub const KIND_STRING: u32 = 4;
pub const KIND_BYTES: u32 = 5;
pub const KIND_ARRAY: u32 = 6;
pub const KIND_MAP: u32 = 7;
pub const KIND_RESOURCE: u32 = 8;
pub const KIND_CALLBACK: u32 = 9;
pub const KIND_ERROR_VALUE: u32 = 10;

pub const FLAG_TRUE: u32 = 1;
pub const FLAG_RESOURCE_HANDLE: u32 = 1 << 1;

pub const CAP_RESOURCES: u64 = 1 << 0;
pub const CAP_CALLBACKS: u64 = 1 << 1;
pub const CAP_BYTES: u64 = 1 << 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub union RawValueData {
    pub integer: i64,
    pub number: f64,
    pub bytes: *const u8,
    pub items: *const RawValue,
    pub resource: *mut RawNativeResource,
    pub handle: u64,
}

impl Default for RawValueData {
    fn default() -> Self {
        Self { handle: 0 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RawValue {
    pub kind: u32,
    pub flags: u32,
    pub length: u64,
    pub data: RawValueData,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RawNativeError {
    pub code: *const u8,
    pub code_length: usize,
    pub message: *const u8,
    pub message_length: usize,
}

pub type DropResourceFn = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawNativeResource {
    pub struct_size: usize,
    pub resource: *mut c_void,
    pub type_name: *const u8,
    pub type_name_length: usize,
    pub parent: u64,
    pub drop_resource: Option<DropResourceFn>,
}

pub type CallbackRetainFn = unsafe extern "C" fn(*mut c_void, u64) -> i32;
pub type CallbackReleaseFn = unsafe extern "C" fn(*mut c_void, u64) -> i32;
pub type CallbackPostFn =
    unsafe extern "C" fn(*mut c_void, u64, *const RawValue, usize, *mut RawNativeError) -> i32;
pub type HostWakeFn = unsafe extern "C" fn(*mut c_void);
pub type HostPumpFn = unsafe extern "C" fn(*mut c_void, usize, *mut RawNativeError) -> i32;
pub type HostPermissionFn = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> i32;
pub type HostResourceGetFn = unsafe extern "C" fn(*mut c_void, u64, *mut *mut c_void) -> i32;

/// 宿主表前缀（用于完整读取 `RawNativeHost` 之前的 ABI 版本与结构体大小校验）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawNativeHostPrefix {
    pub abi_version: u32,
    pub struct_size: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawNativeHost {
    pub abi_version: u32,
    pub struct_size: usize,
    pub context: *mut c_void,
    pub callback_retain: Option<CallbackRetainFn>,
    pub callback_release: Option<CallbackReleaseFn>,
    pub callback_post: Option<CallbackPostFn>,
    pub wake: Option<HostWakeFn>,
    pub pump: Option<HostPumpFn>,
    pub has_permission: Option<HostPermissionFn>,
    pub resource_get: Option<HostResourceGetFn>,
    pub event_loop_id: u64,
    pub owner_thread_token: u64,
}

pub type RawNativeCall = unsafe extern "C" fn(
    *mut c_void,
    *const RawValue,
    usize,
    *const RawNativeHost,
    *mut RawValue,
    *mut RawNativeError,
) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawNativeFunction {
    pub name: *const u8,
    pub name_length: usize,
    pub context: *mut c_void,
    pub call: Option<RawNativeCall>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawNativeConstant {
    pub name: *const u8,
    pub name_length: usize,
    pub value: *const RawValue,
}

pub type FreeValueFn = unsafe extern "C" fn(*mut RawValue);

#[repr(C)]
pub struct RawNativeModule {
    pub abi_version: u32,
    pub struct_size: usize,
    pub name: *const u8,
    pub name_length: usize,
    pub functions: *const RawNativeFunction,
    pub function_count: usize,
    pub constants: *const RawNativeConstant,
    pub constant_count: usize,
    pub resource_types: *const *const u8,
    pub resource_type_lengths: *const usize,
    pub resource_type_count: usize,
    pub free_value: Option<FreeValueFn>,
    pub capabilities: u64,
}

/// 扩展返回的结构化错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkError {
    pub code: String,
    pub message: String,
}

impl SdkError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("NATIVE_ARGUMENT", message)
    }
}

pub type SdkResult<T> = Result<T, SdkError>;

/// 安全托管的原生资源句柄。
pub struct OwnedResource {
    raw: *mut c_void,
    type_name: &'static str,
    parent: u64,
    drop_resource: DropResourceFn,
}

impl OwnedResource {
    pub fn new<T: 'static>(type_name: &'static str, value: T) -> Self {
        Self::with_parent(type_name, 0, value)
    }

    pub fn with_parent<T: 'static>(type_name: &'static str, parent: u64, value: T) -> Self {
        Self::from_boxed(type_name, parent, Box::new(value))
    }

    pub fn from_boxed<T: 'static>(type_name: &'static str, parent: u64, value: Box<T>) -> Self {
        unsafe extern "C" fn drop_boxed<T>(pointer: *mut c_void) {
            if !pointer.is_null() {
                drop(unsafe { Box::from_raw(pointer.cast::<T>()) });
            }
        }
        Self {
            raw: Box::into_raw(value).cast(),
            type_name,
            parent,
            drop_resource: drop_boxed::<T>,
        }
    }

    fn into_raw_descriptor(self) -> *mut RawNativeResource {
        let descriptor = Box::new(RawNativeResource {
            struct_size: std::mem::size_of::<RawNativeResource>(),
            resource: self.raw,
            type_name: self.type_name.as_ptr(),
            type_name_length: self.type_name.len(),
            parent: self.parent,
            drop_resource: Some(self.drop_resource),
        });
        std::mem::forget(self);
        Box::into_raw(descriptor)
    }
}

impl Drop for OwnedResource {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { (self.drop_resource)(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

/// 跨 ABI v2 边界的安全值模型。
pub enum SdkValue {
    Null,
    Bool(bool),
    Integer(i64),
    Number(f64),
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<SdkValue>),
    Map(Vec<(SdkValue, SdkValue)>),
    Resource(OwnedResource),
    ResourceHandle(u64),
    Callback(u64),
    Error {
        code: String,
        message: String,
        details: Option<Box<SdkValue>>,
    },
}

impl SdkValue {
    pub fn as_bool(&self) -> SdkResult<bool> {
        match self {
            Self::Bool(v) => Ok(*v),
            _ => Err(SdkError::invalid_argument("期望布尔值")),
        }
    }

    pub fn as_i64(&self) -> SdkResult<i64> {
        match self {
            Self::Integer(v) => Ok(*v),
            Self::Number(v) if v.is_finite() && v.fract() == 0.0 => Ok(*v as i64),
            _ => Err(SdkError::invalid_argument("期望整数值")),
        }
    }

    pub fn as_f64(&self) -> SdkResult<f64> {
        match self {
            Self::Number(v) => Ok(*v),
            Self::Integer(v) => Ok(*v as f64),
            _ => Err(SdkError::invalid_argument("期望数值")),
        }
    }

    pub fn as_str(&self) -> SdkResult<&str> {
        match self {
            Self::String(v) => Ok(v.as_str()),
            _ => Err(SdkError::invalid_argument("期望文字值")),
        }
    }

    pub fn as_bytes(&self) -> SdkResult<&[u8]> {
        match self {
            Self::Bytes(v) => Ok(v.as_slice()),
            _ => Err(SdkError::invalid_argument("期望字节串")),
        }
    }

    pub fn as_array(&self) -> SdkResult<&[SdkValue]> {
        match self {
            Self::Array(v) => Ok(v.as_slice()),
            _ => Err(SdkError::invalid_argument("期望列表")),
        }
    }

    pub fn as_map(&self) -> SdkResult<&[(SdkValue, SdkValue)]> {
        match self {
            Self::Map(v) => Ok(v.as_slice()),
            _ => Err(SdkError::invalid_argument("期望字典")),
        }
    }

    pub fn as_resource_handle(&self) -> SdkResult<u64> {
        match self {
            Self::ResourceHandle(handle) => Ok(*handle),
            _ => Err(SdkError::invalid_argument("期望资源句柄")),
        }
    }

    pub fn as_callback(&self) -> SdkResult<u64> {
        match self {
            Self::Callback(handle) => Ok(*handle),
            _ => Err(SdkError::invalid_argument("期望回调句柄")),
        }
    }

    pub fn from_string_map(map: BTreeMap<String, SdkValue>) -> Self {
        Self::Map(map.into_iter().map(|(k, v)| (Self::String(k), v)).collect())
    }

    /// 转为 ABI v2 原始值（由 `free_raw_value` 释放）。
    pub fn into_raw(self) -> RawValue {
        match self {
            Self::Null => RawValue::default(),
            Self::Bool(v) => RawValue {
                kind: KIND_BOOL,
                flags: if v { FLAG_TRUE } else { 0 },
                ..RawValue::default()
            },
            Self::Integer(v) => RawValue {
                kind: KIND_INTEGER,
                data: RawValueData { integer: v },
                ..RawValue::default()
            },
            Self::Number(v) => RawValue {
                kind: KIND_NUMBER,
                data: RawValueData { number: v },
                ..RawValue::default()
            },
            Self::String(s) => {
                let bytes = s.into_bytes().into_boxed_slice();
                let length = bytes.len() as u64;
                let pointer = if length == 0 {
                    ptr::null()
                } else {
                    Box::into_raw(bytes).cast::<u8>()
                };
                RawValue {
                    kind: KIND_STRING,
                    length,
                    data: RawValueData { bytes: pointer },
                    ..RawValue::default()
                }
            }
            Self::Bytes(b) => {
                let bytes = b.into_boxed_slice();
                let length = bytes.len() as u64;
                let pointer = if length == 0 {
                    ptr::null()
                } else {
                    Box::into_raw(bytes).cast::<u8>()
                };
                RawValue {
                    kind: KIND_BYTES,
                    length,
                    data: RawValueData { bytes: pointer },
                    ..RawValue::default()
                }
            }
            Self::Array(items) => {
                let raw_items: Box<[RawValue]> = items
                    .into_iter()
                    .map(Self::into_raw)
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                let length = raw_items.len() as u64;
                let pointer = if length == 0 {
                    ptr::null()
                } else {
                    Box::into_raw(raw_items).cast::<RawValue>()
                };
                RawValue {
                    kind: KIND_ARRAY,
                    length,
                    data: RawValueData { items: pointer },
                    ..RawValue::default()
                }
            }
            Self::Map(entries) => {
                let pair_count = entries.len() as u64;
                let mut flat = Vec::with_capacity(entries.len() * 2);
                for (k, v) in entries {
                    flat.push(k.into_raw());
                    flat.push(v.into_raw());
                }
                let raw_items = flat.into_boxed_slice();
                let pointer = if pair_count == 0 {
                    ptr::null()
                } else {
                    Box::into_raw(raw_items).cast::<RawValue>()
                };
                RawValue {
                    kind: KIND_MAP,
                    length: pair_count,
                    data: RawValueData { items: pointer },
                    ..RawValue::default()
                }
            }
            Self::Resource(resource) => RawValue {
                kind: KIND_RESOURCE,
                data: RawValueData {
                    resource: resource.into_raw_descriptor(),
                },
                ..RawValue::default()
            },
            Self::ResourceHandle(handle) => RawValue {
                kind: KIND_RESOURCE,
                flags: FLAG_RESOURCE_HANDLE,
                data: RawValueData { handle },
                ..RawValue::default()
            },
            Self::Callback(handle) => RawValue {
                kind: KIND_CALLBACK,
                data: RawValueData { handle },
                ..RawValue::default()
            },
            Self::Error {
                code,
                message,
                details,
            } => {
                let raw_items = vec![
                    Self::String(code).into_raw(),
                    Self::String(message).into_raw(),
                    details.map_or(Self::Null, |d| *d).into_raw(),
                ]
                .into_boxed_slice();
                let pointer = Box::into_raw(raw_items).cast::<RawValue>();
                RawValue {
                    kind: KIND_ERROR_VALUE,
                    length: 3,
                    data: RawValueData { items: pointer },
                    ..RawValue::default()
                }
            }
        }
    }

    /// 从借用的 ABI v2 参数解码为安全值。
    ///
    /// # Safety
    /// 调用方须保证 `raw` 是宿主按 ABI v2 构造的有效值指针。
    pub unsafe fn from_raw(raw: &RawValue) -> SdkResult<Self> {
        unsafe { decode_raw(raw, 0) }
    }
}

const MAX_DECODE_DEPTH: usize = 64;

unsafe fn decode_raw(raw: &RawValue, depth: usize) -> SdkResult<SdkValue> {
    if depth > MAX_DECODE_DEPTH {
        return Err(SdkError::new("NATIVE_DEPTH", "参数嵌套层级过深"));
    }
    Ok(match raw.kind {
        KIND_NULL => SdkValue::Null,
        KIND_BOOL => SdkValue::Bool(raw.flags & FLAG_TRUE != 0),
        KIND_INTEGER => SdkValue::Integer(unsafe { raw.data.integer }),
        KIND_NUMBER => SdkValue::Number(unsafe { raw.data.number }),
        KIND_STRING => {
            let len = usize::try_from(raw.length)
                .map_err(|_| SdkError::invalid_argument("文字长度超出范围"))?;
            let bytes = if len == 0 {
                &[]
            } else {
                let ptr = unsafe { raw.data.bytes };
                if ptr.is_null() {
                    return Err(SdkError::invalid_argument("文字指针为空"));
                }
                unsafe { slice::from_raw_parts(ptr, len) }
            };
            let text = std::str::from_utf8(bytes)
                .map_err(|e| SdkError::new("NATIVE_UTF8", format!("非法 UTF-8：{e}")))?;
            SdkValue::String(text.to_owned())
        }
        KIND_BYTES => {
            let len = usize::try_from(raw.length)
                .map_err(|_| SdkError::invalid_argument("字节串长度超出范围"))?;
            let bytes = if len == 0 {
                &[]
            } else {
                let ptr = unsafe { raw.data.bytes };
                if ptr.is_null() {
                    return Err(SdkError::invalid_argument("字节串指针为空"));
                }
                unsafe { slice::from_raw_parts(ptr, len) }
            };
            SdkValue::Bytes(bytes.to_vec())
        }
        KIND_ARRAY => {
            let len = usize::try_from(raw.length)
                .map_err(|_| SdkError::invalid_argument("数组长度超出范围"))?;
            let items = if len == 0 {
                &[]
            } else {
                let ptr = unsafe { raw.data.items };
                if ptr.is_null() {
                    return Err(SdkError::invalid_argument("数组指针为空"));
                }
                unsafe { slice::from_raw_parts(ptr, len) }
            };
            let mut decoded = Vec::with_capacity(len);
            for item in items {
                decoded.push(unsafe { decode_raw(item, depth + 1) }?);
            }
            SdkValue::Array(decoded)
        }
        KIND_MAP => {
            let pairs = usize::try_from(raw.length)
                .map_err(|_| SdkError::invalid_argument("映射长度超出范围"))?;
            let total = pairs
                .checked_mul(2)
                .ok_or_else(|| SdkError::invalid_argument("映射长度溢出"))?;
            let items = if total == 0 {
                &[]
            } else {
                let ptr = unsafe { raw.data.items };
                if ptr.is_null() {
                    return Err(SdkError::invalid_argument("映射指针为空"));
                }
                unsafe { slice::from_raw_parts(ptr, total) }
            };
            let mut entries = Vec::with_capacity(pairs);
            for pair in items.as_chunks::<2>().0 {
                entries.push((unsafe { decode_raw(&pair[0], depth + 1) }?, unsafe {
                    decode_raw(&pair[1], depth + 1)
                }?));
            }
            SdkValue::Map(entries)
        }
        KIND_RESOURCE => {
            if raw.flags & FLAG_RESOURCE_HANDLE != 0 {
                SdkValue::ResourceHandle(unsafe { raw.data.handle })
            } else {
                return Err(SdkError::invalid_argument(
                    "非借用资源描述符不可作为参数传入",
                ));
            }
        }
        KIND_CALLBACK => SdkValue::Callback(unsafe { raw.data.handle }),
        KIND_ERROR_VALUE => {
            if raw.length != 3 {
                return Err(SdkError::invalid_argument("错误值必须为三元组"));
            }
            let ptr = unsafe { raw.data.items };
            if ptr.is_null() {
                return Err(SdkError::invalid_argument("错误值指针为空"));
            }
            let items = unsafe { slice::from_raw_parts(ptr, 3) };
            let code = match unsafe { decode_raw(&items[0], depth + 1) }? {
                SdkValue::String(s) => s,
                _ => return Err(SdkError::invalid_argument("错误代码须为文字")),
            };
            let message = match unsafe { decode_raw(&items[1], depth + 1) }? {
                SdkValue::String(s) => s,
                _ => return Err(SdkError::invalid_argument("错误消息须为文字")),
            };
            let details = match unsafe { decode_raw(&items[2], depth + 1) }? {
                SdkValue::Null => None,
                other => Some(Box::new(other)),
            };
            SdkValue::Error {
                code,
                message,
                details,
            }
        }
        kind => {
            return Err(SdkError::invalid_argument(format!(
                "未知 ABI v2 值类型：{kind}"
            )));
        }
    })
}

/// 递归释放由 `SdkValue::into_raw` 构造的 ABI v2 值。
///
/// # Safety
/// `value` 必须指向由本 SDK 分配并移交给宿主的 `RawValue`，或为空指针。
pub unsafe extern "C" fn free_raw_value(value: *mut RawValue) {
    if value.is_null() {
        return;
    }
    let raw = unsafe { &mut *value };
    match raw.kind {
        KIND_STRING | KIND_BYTES if raw.length > 0 => {
            let ptr = unsafe { raw.data.bytes as *mut u8 };
            if !ptr.is_null()
                && let Ok(len) = usize::try_from(raw.length)
            {
                drop(unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(ptr, len)) });
            }
        }
        KIND_ARRAY | KIND_ERROR_VALUE if raw.length > 0 => {
            let ptr = unsafe { raw.data.items as *mut RawValue };
            if !ptr.is_null()
                && let Ok(len) = usize::try_from(raw.length)
            {
                let mut boxed = unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(ptr, len)) };
                for item in boxed.iter_mut() {
                    unsafe { free_raw_value(item) };
                }
            }
        }
        KIND_MAP if raw.length > 0 => {
            let ptr = unsafe { raw.data.items as *mut RawValue };
            if !ptr.is_null()
                && let Ok(pairs) = usize::try_from(raw.length)
                && let Some(len) = pairs.checked_mul(2)
            {
                let mut boxed = unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(ptr, len)) };
                for item in boxed.iter_mut() {
                    unsafe { free_raw_value(item) };
                }
            }
        }
        KIND_RESOURCE if raw.flags & FLAG_RESOURCE_HANDLE == 0 => {
            let ptr = unsafe { raw.data.resource };
            if !ptr.is_null() {
                let descriptor = unsafe { Box::from_raw(ptr) };
                if !descriptor.resource.is_null()
                    && let Some(drop_fn) = descriptor.drop_resource
                {
                    unsafe { drop_fn(descriptor.resource) };
                }
            }
        }
        _ => {}
    }
    *raw = RawValue::default();
}

/// 在完整解引用 `RawNativeHost` 之前先校验 ABI 版本与结构体前缀大小，防止越界读取较旧宿主表。
///
/// # Safety
/// 若 `ptr` 非空，至少须指向合法的 `RawNativeHostPrefix`（并在大小达标时指向完整 `RawNativeHost`）。
pub unsafe fn validate_raw_host(ptr: *const RawNativeHost) -> SdkResult<RawNativeHost> {
    if ptr.is_null() || !ptr.is_aligned() {
        return Err(SdkError::new("NATIVE_HOST_ABI", "缺少宿主表指针"));
    }
    let prefix = unsafe { ptr.cast::<RawNativeHostPrefix>().as_ref() }
        .ok_or_else(|| SdkError::new("NATIVE_HOST_ABI", "缺少宿主表指针"))?;
    if prefix.abi_version != ABI_VERSION
        || prefix.struct_size < std::mem::size_of::<RawNativeHost>()
    {
        return Err(SdkError::new(
            "NATIVE_HOST_ABI",
            format!(
                "宿主 ABI 版本或结构体大小不匹配：abi={}, size={}",
                prefix.abi_version, prefix.struct_size
            ),
        ));
    }
    let host = unsafe { ptr.as_ref() }
        .ok_or_else(|| SdkError::new("NATIVE_HOST_ABI", "缺少宿主表指针"))?;
    Ok(*host)
}

/// 宿主能力与回调桥接的安全包装。
#[derive(Clone, Copy)]
pub struct Host<'a> {
    raw: Option<&'a RawNativeHost>,
}

impl<'a> Host<'a> {
    /// # Safety
    /// 若 `ptr` 非空，必须指向当前调用期内有效的 `RawNativeHost`。
    pub unsafe fn from_raw(ptr: *const RawNativeHost) -> Self {
        Self {
            raw: unsafe { ptr.as_ref() },
        }
    }

    /// 校验宿主表 ABI 版本与前缀大小后构造 `Host`。
    ///
    /// # Safety
    /// 若 `ptr` 非空，至少须指向合法的 `RawNativeHostPrefix`（并在大小达标时指向当前调用期内有效的 `RawNativeHost`）。
    pub unsafe fn validate_raw(ptr: *const RawNativeHost) -> SdkResult<Self> {
        let _ = unsafe { validate_raw_host(ptr) }?;
        Ok(Self {
            raw: unsafe { ptr.as_ref() },
        })
    }

    pub fn raw(&self) -> Option<&'a RawNativeHost> {
        self.raw
    }

    pub fn has_permission(&self, name: &str) -> bool {
        let Some(host) = self.raw else {
            return false;
        };
        let Some(check) = host.has_permission else {
            return false;
        };
        unsafe { check(host.context, name.as_ptr(), name.len()) != 0 }
    }

    pub fn retain_callback(&self, handle: u64) -> SdkResult<()> {
        let host = self
            .raw
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "缺少宿主上下文"))?;
        let retain = host
            .callback_retain
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "宿主不支持回调保留"))?;
        if unsafe { retain(host.context, handle) } == STATUS_OK {
            Ok(())
        } else {
            Err(SdkError::new("NATIVE_CALLBACK", "保留回调句柄失败"))
        }
    }

    pub fn release_callback(&self, handle: u64) -> SdkResult<()> {
        let host = self
            .raw
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "缺少宿主上下文"))?;
        let release = host
            .callback_release
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "宿主不支持回调释放"))?;
        if unsafe { release(host.context, handle) } == STATUS_OK {
            Ok(())
        } else {
            Err(SdkError::new("NATIVE_CALLBACK", "释放回调句柄失败"))
        }
    }

    pub fn post_callback(&self, handle: u64, args: Vec<SdkValue>) -> SdkResult<()> {
        let host = self
            .raw
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "缺少宿主上下文"))?;
        let post = host
            .callback_post
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "宿主不支持投递回调"))?;
        let mut raw_args: Vec<RawValue> = args.into_iter().map(SdkValue::into_raw).collect();
        let mut raw_error = RawNativeError::default();
        let status = unsafe {
            post(
                host.context,
                handle,
                raw_args.as_ptr(),
                raw_args.len(),
                &mut raw_error,
            )
        };
        for item in &mut raw_args {
            unsafe { free_raw_value(item) };
        }
        if status == STATUS_OK {
            Ok(())
        } else {
            Err(read_raw_error(
                &raw_error,
                "NATIVE_CALLBACK",
                "投递回调失败",
            ))
        }
    }

    pub fn pump(&self, max_events: usize) -> SdkResult<()> {
        let host = self
            .raw
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "缺少宿主上下文"))?;
        let Some(pump) = host.pump else {
            return Ok(());
        };
        let mut raw_error = RawNativeError::default();
        if unsafe { pump(host.context, max_events, &mut raw_error) } == STATUS_OK {
            Ok(())
        } else {
            Err(read_raw_error(&raw_error, "NATIVE_PUMP", "驱动事件泵失败"))
        }
    }

    pub fn wake(&self) {
        if let Some(host) = self.raw
            && let Some(wake) = host.wake
        {
            unsafe { wake(host.context) };
        }
    }

    /// 借用由本扩展通过 `OwnedResource::new::<T>` 创建的资源指针。
    ///
    /// # Safety
    /// 调用方须保证 `handle` 对应的底层资源确实以类型 `T` 创建，且遵守借用规则。
    pub unsafe fn resource_ref<T: 'static>(&self, handle: u64) -> SdkResult<&'a T> {
        let host = self
            .raw
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "缺少宿主上下文"))?;
        let getter = host
            .resource_get
            .ok_or_else(|| SdkError::new("NATIVE_HOST", "宿主不支持资源读取"))?;
        let mut ptr_out = std::mem::MaybeUninit::<*mut c_void>::uninit();
        if unsafe { getter(host.context, handle, ptr_out.as_mut_ptr()) } != STATUS_OK {
            return Err(SdkError::new("NATIVE_RESOURCE", "无效的资源句柄"));
        }
        let raw = unsafe { ptr_out.assume_init() };
        let Some(non_null) = ptr::NonNull::new(raw.cast::<T>()) else {
            return Err(SdkError::new("NATIVE_RESOURCE", "无效的资源句柄"));
        };
        if !non_null.as_ptr().is_aligned() {
            return Err(SdkError::new("NATIVE_RESOURCE", "资源指针未对齐"));
        }
        Ok(unsafe { non_null.as_ref() })
    }
}

fn read_raw_error(raw: &RawNativeError, default_code: &str, default_message: &str) -> SdkError {
    let code = if !raw.code.is_null() && raw.code_length > 0 {
        std::str::from_utf8(unsafe { slice::from_raw_parts(raw.code, raw.code_length) })
            .unwrap_or(default_code)
            .to_owned()
    } else {
        default_code.to_owned()
    };
    let message = if !raw.message.is_null() && raw.message_length > 0 {
        std::str::from_utf8(unsafe { slice::from_raw_parts(raw.message, raw.message_length) })
            .unwrap_or(default_message)
            .to_owned()
    } else {
        default_message.to_owned()
    };
    SdkError::new(code, message)
}

thread_local! {
    static LAST_ERROR: RefCell<(String, String)> = const { RefCell::new((String::new(), String::new())) };
}

fn write_error(error_out: *mut RawNativeError, err: SdkError) -> i32 {
    LAST_ERROR.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.0 = err.code;
        slot.1 = err.message;
        if let Some(target) = unsafe { error_out.as_mut() } {
            *target = RawNativeError {
                code: slot.0.as_ptr(),
                code_length: slot.0.len(),
                message: slot.1.as_ptr(),
                message_length: slot.1.len(),
            };
        }
    });
    STATUS_ERROR
}

/// 统一桥接器：在 C-ABI 边界自动完成参数解码、panic 隔离、返回值编码与错误缓冲。
///
/// # Safety
/// 由 `yanxu_native_module!` 生成的导出函数调用，调用方须遵守 ABI v2 约定。
pub unsafe fn invoke_safe<F>(
    arguments: *const RawValue,
    count: usize,
    host: *const RawNativeHost,
    output: *mut RawValue,
    error: *mut RawNativeError,
    handler: F,
) -> i32
where
    F: FnOnce(&[SdkValue], Host<'_>) -> SdkResult<SdkValue>,
{
    if output.is_null() || (count > 0 && arguments.is_null()) {
        return write_error(
            error,
            SdkError::invalid_argument("ABI v2 输出或参数指针为空"),
        );
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let raw_slice = if count == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(arguments, count) }
        };
        let mut decoded = Vec::with_capacity(count);
        for item in raw_slice {
            decoded.push(unsafe { SdkValue::from_raw(item) }?);
        }
        let host_ref = unsafe { Host::from_raw(host) };
        handler(&decoded, host_ref)
    }));
    match result {
        Ok(Ok(value)) => {
            unsafe { *output = value.into_raw() };
            STATUS_OK
        }
        Ok(Err(sdk_error)) => write_error(error, sdk_error),
        Err(payload) => {
            let message = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "原生扩展触发了未捕获的 panic".to_owned()
            };
            write_error(error, SdkError::new("NATIVE_PANIC", message))
        }
    }
}

/// 声明式构建静态 `RawNativeModule` 描述符。
pub struct ModuleBuilder {
    name: &'static str,
    functions: Vec<RawNativeFunction>,
    constants: Vec<RawNativeConstant>,
    resource_types: Vec<&'static str>,
    capabilities: u64,
}

impl ModuleBuilder {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            functions: Vec::new(),
            constants: Vec::new(),
            resource_types: Vec::new(),
            capabilities: CAP_RESOURCES | CAP_CALLBACKS | CAP_BYTES,
        }
    }

    pub fn capabilities(mut self, capabilities: u64) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn function(self, name: &'static str, call: RawNativeCall) -> Self {
        self.function_with_context(name, ptr::null_mut(), call)
    }

    pub fn function_with_context(
        mut self,
        name: &'static str,
        context: *mut c_void,
        call: RawNativeCall,
    ) -> Self {
        self.functions.push(RawNativeFunction {
            name: name.as_ptr(),
            name_length: name.len(),
            context,
            call: Some(call),
        });
        self
    }

    pub fn constant(mut self, name: &'static str, value: SdkValue) -> Self {
        let leaked = Box::leak(Box::new(value.into_raw()));
        self.constants.push(RawNativeConstant {
            name: name.as_ptr(),
            name_length: name.len(),
            value: leaked,
        });
        self
    }

    pub fn resource_type(mut self, type_name: &'static str) -> Self {
        self.resource_types.push(type_name);
        self
    }

    pub fn build_leaked(self) -> *const RawNativeModule {
        let functions = self.functions.into_boxed_slice();
        let function_count = functions.len();
        let functions_ptr = if function_count == 0 {
            ptr::null()
        } else {
            Box::leak(functions).as_ptr()
        };

        let constants = self.constants.into_boxed_slice();
        let constant_count = constants.len();
        let constants_ptr = if constant_count == 0 {
            ptr::null()
        } else {
            Box::leak(constants).as_ptr()
        };

        let resource_type_count = self.resource_types.len();
        let (resource_types_ptr, resource_type_lengths_ptr) = if resource_type_count == 0 {
            (ptr::null(), ptr::null())
        } else {
            let ptrs: Box<[*const u8]> = self
                .resource_types
                .iter()
                .map(|s| s.as_ptr())
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let lens: Box<[usize]> = self
                .resource_types
                .iter()
                .map(|s| s.len())
                .collect::<Vec<_>>()
                .into_boxed_slice();
            (Box::leak(ptrs).as_ptr(), Box::leak(lens).as_ptr())
        };

        Box::into_raw(Box::new(RawNativeModule {
            abi_version: ABI_VERSION,
            struct_size: std::mem::size_of::<RawNativeModule>(),
            name: self.name.as_ptr(),
            name_length: self.name.len(),
            functions: functions_ptr,
            function_count,
            constants: constants_ptr,
            constant_count,
            resource_types: resource_types_ptr,
            resource_type_lengths: resource_type_lengths_ptr,
            resource_type_count,
            free_value: Some(free_raw_value),
            capabilities: self.capabilities,
        }))
    }
}

/// 一行声明完整的言序 ABI v2 原生扩展入口符号 `yanxu_native_module_v2`。
///
/// ```ignore
/// yanxu_native_sdk::yanxu_native_module! {
///     name: "demo",
///     resource_types: ["demo.handle"],
///     constants: {
///         "version" => SdkValue::Integer(1),
///     },
///     functions: {
///         "add" => |args, _host| {
///             Ok(SdkValue::Integer(args[0].as_i64()? + args[1].as_i64()?))
///         },
///     },
/// }
/// ```
#[macro_export]
macro_rules! yanxu_native_module {
    (
        name: $name:expr,
        $(resource_types: [$($res_ty:expr),* $(,)?],)?
        $(constants: { $($const_name:expr => $const_val:expr),* $(,)? },)?
        functions: { $($fn_name:expr => $handler:expr),* $(,)? } $(,)?
    ) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn yanxu_native_module_v2() -> *const $crate::RawNativeModule {
            static MODULE_PTR: ::std::sync::OnceLock<usize> = ::std::sync::OnceLock::new();
            *MODULE_PTR.get_or_init(|| {
                let mut builder = $crate::ModuleBuilder::new($name);
                $($(builder = builder.resource_type($res_ty);)*)?
                $($(builder = builder.constant($const_name, $const_val);)*)?
                $(
                    builder = builder.function($fn_name, {
                        unsafe extern "C" fn trampoline(
                            _context: *mut ::std::ffi::c_void,
                            arguments: *const $crate::RawValue,
                            count: usize,
                            host: *const $crate::RawNativeHost,
                            output: *mut $crate::RawValue,
                            error: *mut $crate::RawNativeError,
                        ) -> i32 {
                            let handler: fn(&[$crate::SdkValue], $crate::Host<'_>) -> $crate::SdkResult<$crate::SdkValue> = $handler;
                            unsafe { $crate::invoke_safe(arguments, count, host, output, error, handler) }
                        }
                        trampoline
                    });
                )*
                builder.build_leaked() as usize
            }) as *const $crate::RawNativeModule
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_all_value_types_and_frees_without_leaks() {
        let value = SdkValue::Map(vec![
            (
                SdkValue::String("int".into()),
                SdkValue::Integer(9_007_199_254_740_993),
            ),
            (SdkValue::String("float".into()), SdkValue::Number(3.5)),
            (SdkValue::String("bool".into()), SdkValue::Bool(true)),
            (
                SdkValue::String("bytes".into()),
                SdkValue::Bytes(vec![0, 128, 255]),
            ),
            (
                SdkValue::String("list".into()),
                SdkValue::Array(vec![SdkValue::Null, SdkValue::String("言序".into())]),
            ),
            (
                SdkValue::String("err".into()),
                SdkValue::Error {
                    code: "E_TEST".into(),
                    message: "测试错误".into(),
                    details: Some(Box::new(SdkValue::Integer(42))),
                },
            ),
        ]);
        let mut raw = value.into_raw();
        let decoded = unsafe { SdkValue::from_raw(&raw) }.unwrap();
        let entries = decoded.as_map().unwrap();
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].1.as_i64().unwrap(), 9_007_199_254_740_993);
        assert_eq!(entries[3].1.as_bytes().unwrap(), &[0, 128, 255]);
        assert_eq!(
            entries[4].1.as_array().unwrap()[1].as_str().unwrap(),
            "言序"
        );
        unsafe { free_raw_value(&mut raw) };
        assert_eq!(raw.kind, KIND_NULL);
    }

    #[test]
    fn invoke_safe_isolates_panics_and_preserves_dynamic_errors() {
        let mut out = RawValue::default();
        let mut err = RawNativeError::default();
        let status = unsafe {
            invoke_safe(ptr::null(), 0, ptr::null(), &mut out, &mut err, |_, _| {
                panic!("boom inside extension")
            })
        };
        assert_eq!(status, STATUS_ERROR);
        let decoded = read_raw_error(&err, "", "");
        assert_eq!(decoded.code, "NATIVE_PANIC");
        assert_eq!(decoded.message, "boom inside extension");
    }

    #[test]
    fn module_builder_produces_valid_abi_v2_descriptor() {
        unsafe extern "C" fn echo(
            _ctx: *mut c_void,
            args: *const RawValue,
            count: usize,
            host: *const RawNativeHost,
            out: *mut RawValue,
            err: *mut RawNativeError,
        ) -> i32 {
            unsafe {
                invoke_safe(args, count, host, out, err, |args, _| {
                    Ok(SdkValue::String(args[0].as_str()?.to_owned()))
                })
            }
        }
        let module_ptr = ModuleBuilder::new("sdk-test")
            .resource_type("sdk.handle")
            .constant("answer", SdkValue::Integer(42))
            .function("echo", echo)
            .build_leaked();
        let module = unsafe { &*module_ptr };
        assert_eq!(module.abi_version, ABI_VERSION);
        assert_eq!(module.function_count, 1);
        assert_eq!(module.constant_count, 1);
        assert_eq!(module.resource_type_count, 1);
        assert!(module.free_value.is_some());
    }

    #[test]
    fn host_has_permission_treats_nonzero_as_granted_and_zero_as_denied() {
        unsafe extern "C" fn check_perm(_ctx: *mut c_void, name: *const u8, len: usize) -> i32 {
            let perm = unsafe { slice::from_raw_parts(name, len) };
            i32::from(perm == b"gui" || perm == b"clipboard")
        }
        let raw_host = RawNativeHost {
            abi_version: ABI_VERSION,
            struct_size: std::mem::size_of::<RawNativeHost>(),
            context: ptr::null_mut(),
            callback_retain: None,
            callback_release: None,
            callback_post: None,
            wake: None,
            pump: None,
            has_permission: Some(check_perm),
            resource_get: None,
            event_loop_id: 1,
            owner_thread_token: 2,
        };
        let host = unsafe { Host::validate_raw(&raw const raw_host) }.expect("valid host");
        assert!(host.has_permission("gui"));
        assert!(host.has_permission("clipboard"));
        assert!(!host.has_permission("filesystem"));
    }

    #[test]
    fn validate_raw_host_rejects_null_wrong_abi_and_undersized_prefix() {
        assert!(unsafe { validate_raw_host(ptr::null()) }.is_err());

        let undersized = RawNativeHostPrefix {
            abi_version: ABI_VERSION,
            struct_size: std::mem::size_of::<RawNativeHostPrefix>(),
        };
        let undersized_ptr = (&raw const undersized).cast::<RawNativeHost>();
        assert_eq!(
            unsafe { validate_raw_host(undersized_ptr) }
                .err()
                .unwrap()
                .code,
            "NATIVE_HOST_ABI"
        );

        let wrong_abi = RawNativeHostPrefix {
            abi_version: 1,
            struct_size: std::mem::size_of::<RawNativeHost>(),
        };
        let wrong_abi_ptr = (&raw const wrong_abi).cast::<RawNativeHost>();
        assert_eq!(
            unsafe { validate_raw_host(wrong_abi_ptr) }
                .err()
                .unwrap()
                .code,
            "NATIVE_HOST_ABI"
        );
    }

    #[test]
    fn module_builder_function_with_context_and_owned_resource_from_boxed() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let mut raw = SdkValue::Resource(OwnedResource::from_boxed(
            "sdk.guard",
            7,
            Box::new(Guard(Arc::clone(&dropped))),
        ))
        .into_raw();
        assert_eq!(raw.kind, KIND_RESOURCE);
        assert!(!dropped.load(Ordering::SeqCst));
        unsafe { free_raw_value(&mut raw) };
        assert!(dropped.load(Ordering::SeqCst));

        unsafe extern "C" fn noop(
            _ctx: *mut c_void,
            _args: *const RawValue,
            _count: usize,
            _host: *const RawNativeHost,
            _out: *mut RawValue,
            _err: *mut RawNativeError,
        ) -> i32 {
            STATUS_OK
        }
        let module_ptr = ModuleBuilder::new("ctx-test")
            .function_with_context("op", 0x1234usize as *mut c_void, noop)
            .build_leaked();
        let module = unsafe { &*module_ptr };
        let funcs = unsafe { slice::from_raw_parts(module.functions, module.function_count) };
        assert_eq!(funcs[0].context, 0x1234usize as *mut c_void);
    }
}
