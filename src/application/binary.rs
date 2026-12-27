//! Compact deterministic binary codec for YXB application archives (`YANXU-YXB-1B\n`).
//!
//! Eliminates JSON/Base64 bloat, quadratic per-span source duplication, and multi-pass JSON
//! parsing on cold startup while enforcing strict bounds against forged lengths and recursion.

use super::{
    ApplicationArchive, ApplicationError, ApplicationMetadata, ApplicationModule,
    ApplicationNativeModule, ApplicationPackage, ApplicationResource, ApplicationWindowMetadata,
    PermissionSummary, YXB_FORMAT_VERSION, YXB_MAX_CLASSES, YXB_MAX_FUNCTIONS,
    YXB_MAX_INSTRUCTIONS, YXB_MAX_MODULES, application_error, unsupported_yxb_bytecode,
    unsupported_yxb_format,
};
use crate::ast::Visibility;
use crate::bytecode::{
    self, BYTECODE_FORMAT_VERSION, Chunk, ClassPrototype, Constant, EnumPrototype,
    EnumVariantPrototype, FieldPrototype, FunctionPrototype, Instruction, ParameterSpec,
    ProtocolPrototype,
};
use crate::source::{SourceFile, Span};
use crate::type_model::{
    ModuleId, RuntimeType, RuntimeTypePath, TypeDeclarationKind, TypeId, TypeLink,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;

const MAX_BINARY_RECURSION_DEPTH: usize = 64;
const MAX_SOURCE_FILES: usize = 65_536;
const MAX_CONSTANTS_PER_CHUNK: usize = 262_144;
const MAX_STRING_BYTES: usize = 32 * 1024 * 1024;
const MAX_ITEMS_PER_VEC: usize = 1_000_000;

struct SourceTableBuilder {
    index: HashMap<(String, String), u32>,
    entries: Vec<(String, String)>,
}

impl SourceTableBuilder {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            entries: Vec::new(),
        }
    }

    fn intern(&mut self, source: &SourceFile) -> u32 {
        let key = (source.name.clone(), source.text.clone());
        if let Some(&idx) = self.index.get(&key) {
            return idx;
        }
        let idx = self.entries.len() as u32;
        self.entries.push(key.clone());
        self.index.insert(key, idx);
        idx
    }

    fn collect_chunk(&mut self, chunk: &Chunk) {
        for span in &chunk.spans {
            self.intern(&span.source);
        }
        for function in &chunk.functions {
            self.intern(&function.span.source);
            self.collect_chunk(&function.chunk);
        }
        for class in &chunk.classes {
            for method in &class.methods {
                self.intern(&method.span.source);
                self.collect_chunk(&method.chunk);
            }
        }
    }

    fn lookup(&self, source: &SourceFile) -> u32 {
        self.index
            .get(&(source.name.clone(), source.text.clone()))
            .copied()
            .expect("source file must be pre-interned")
    }
}

struct BinWriter<W: Write> {
    out: W,
}

impl<W: Write> BinWriter<W> {
    fn new(out: W) -> Self {
        Self { out }
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), ApplicationError> {
        self.out
            .write_all(bytes)
            .map_err(|error| application_error(format!("二进制归档写入失败：{error}")))
    }

    fn write_u8(&mut self, value: u8) -> Result<(), ApplicationError> {
        self.write_all(&[value])
    }

    fn write_bool(&mut self, value: bool) -> Result<(), ApplicationError> {
        self.write_u8(u8::from(value))
    }

    fn write_u32_le(&mut self, value: u32) -> Result<(), ApplicationError> {
        self.write_all(&value.to_le_bytes())
    }

    fn write_u64_varint(&mut self, mut value: u64) -> Result<(), ApplicationError> {
        let mut buf = [0_u8; 10];
        let mut len = 0;
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            buf[len] = byte;
            len += 1;
            if value == 0 {
                break;
            }
        }
        self.write_all(&buf[..len])
    }

    fn write_usize(&mut self, value: usize) -> Result<(), ApplicationError> {
        self.write_u64_varint(value as u64)
    }

    fn write_f64(&mut self, value: f64) -> Result<(), ApplicationError> {
        let canonical = if value == 0.0 { 0.0_f64 } else { value };
        self.write_all(&canonical.to_le_bytes())
    }

    fn write_i64(&mut self, value: i64) -> Result<(), ApplicationError> {
        self.write_all(&value.to_le_bytes())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ApplicationError> {
        self.write_usize(bytes.len())?;
        self.write_all(bytes)
    }

    fn write_str(&mut self, text: &str) -> Result<(), ApplicationError> {
        self.write_bytes(text.as_bytes())
    }

    fn write_opt_str(&mut self, value: Option<&str>) -> Result<(), ApplicationError> {
        match value {
            Some(text) => {
                self.write_u8(1)?;
                self.write_str(text)
            }
            None => self.write_u8(0),
        }
    }

    fn write_str_vec(&mut self, items: &[String]) -> Result<(), ApplicationError> {
        self.write_usize(items.len())?;
        for item in items {
            self.write_str(item)?;
        }
        Ok(())
    }

    fn write_opt_u32(&mut self, value: Option<u32>) -> Result<(), ApplicationError> {
        match value {
            Some(v) => {
                self.write_u8(1)?;
                self.write_u64_varint(u64::from(v))
            }
            None => self.write_u8(0),
        }
    }

    fn write_opt_u64(&mut self, value: Option<u64>) -> Result<(), ApplicationError> {
        match value {
            Some(v) => {
                self.write_u8(1)?;
                self.write_u64_varint(v)
            }
            None => self.write_u8(0),
        }
    }

    fn write_base64_or_raw(&mut self, encoded: &str) -> Result<(), ApplicationError> {
        // Store valid canonical Base64 as raw bytes to eliminate 33% wire inflation.
        if let Ok(raw) = BASE64.decode(encoded.as_bytes())
            && BASE64.encode(&raw) == encoded
        {
            self.write_u8(0)?;
            self.write_bytes(&raw)
        } else {
            self.write_u8(1)?;
            self.write_str(encoded)
        }
    }

    fn write_visibility(&mut self, visibility: Visibility) -> Result<(), ApplicationError> {
        self.write_u8(match visibility {
            Visibility::Public => 0,
            Visibility::Private => 1,
        })
    }

    fn write_module_id(&mut self, id: &ModuleId) -> Result<(), ApplicationError> {
        match id {
            ModuleId::Standard { name } => {
                self.write_u8(0)?;
                self.write_str(name)
            }
            ModuleId::Package { package, module } => {
                self.write_u8(1)?;
                self.write_str(package)?;
                self.write_str(module)
            }
            ModuleId::Archive { module } => {
                self.write_u8(2)?;
                self.write_str(module)
            }
            ModuleId::File { canonical_path } => {
                self.write_u8(3)?;
                self.write_str(canonical_path)
            }
            ModuleId::Memory { name } => {
                self.write_u8(4)?;
                self.write_str(name)
            }
        }
    }

    fn write_type_id(&mut self, id: &TypeId) -> Result<(), ApplicationError> {
        self.write_module_id(&id.module)?;
        self.write_str(&id.name)?;
        self.write_u8(match id.kind {
            TypeDeclarationKind::Class => 0,
            TypeDeclarationKind::Protocol => 1,
            TypeDeclarationKind::Enum => 2,
        })
    }

    fn write_type_link(&mut self, link: &TypeLink) -> Result<(), ApplicationError> {
        self.write_str_vec(&link.source.segments)?;
        match &link.target {
            Some(target) => {
                self.write_u8(1)?;
                self.write_type_id(target)
            }
            None => self.write_u8(0),
        }
    }

    fn write_runtime_type(&mut self, ty: &RuntimeType) -> Result<(), ApplicationError> {
        match ty {
            RuntimeType::Named { link } => {
                self.write_u8(0)?;
                self.write_type_link(link)
            }
            RuntimeType::Union { variants } => {
                self.write_u8(1)?;
                self.write_usize(variants.len())?;
                for variant in variants {
                    self.write_runtime_type(variant)?;
                }
                Ok(())
            }
            RuntimeType::Nullable { inner } => {
                self.write_u8(2)?;
                self.write_runtime_type(inner)
            }
            RuntimeType::Generic { base, arguments } => {
                self.write_u8(3)?;
                self.write_type_link(base)?;
                self.write_usize(arguments.len())?;
                for arg in arguments {
                    self.write_runtime_type(arg)?;
                }
                Ok(())
            }
            RuntimeType::Function { parameters, result } => {
                self.write_u8(4)?;
                self.write_usize(parameters.len())?;
                for param in parameters {
                    self.write_runtime_type(param)?;
                }
                self.write_runtime_type(result)
            }
        }
    }

    fn write_opt_runtime_type(&mut self, ty: Option<&RuntimeType>) -> Result<(), ApplicationError> {
        match ty {
            Some(ty) => {
                self.write_u8(1)?;
                self.write_runtime_type(ty)
            }
            None => self.write_u8(0),
        }
    }

    fn write_span(
        &mut self,
        span: &Span,
        sources: &SourceTableBuilder,
    ) -> Result<(), ApplicationError> {
        let source_idx = sources.lookup(&span.source);
        self.write_u64_varint(u64::from(source_idx))?;
        self.write_usize(span.line)?;
        self.write_usize(span.column)?;
        self.write_usize(span.end_line)?;
        self.write_usize(span.end_column)
    }

    fn write_param_spec(&mut self, spec: &ParameterSpec) -> Result<(), ApplicationError> {
        self.write_str(&spec.name)?;
        let tag = u8::from(spec.type_ref.is_some())
            | (u8::from(spec.has_default) << 1)
            | (u8::from(spec.variadic) << 2);
        self.write_u8(tag)?;
        if let Some(ty) = &spec.type_ref {
            self.write_runtime_type(ty)?;
        }
        Ok(())
    }

    fn write_constant(&mut self, constant: &Constant) -> Result<(), ApplicationError> {
        match constant {
            Constant::Number(n) => {
                self.write_u8(0)?;
                self.write_f64(*n)
            }
            Constant::String(s) => {
                self.write_u8(1)?;
                self.write_str(s)
            }
            Constant::Bool(b) => {
                self.write_u8(2)?;
                self.write_bool(*b)
            }
            Constant::Nil => self.write_u8(3),
            Constant::Int(n) => {
                self.write_u8(4)?;
                self.write_i64(*n)
            }
        }
    }

    fn write_instruction(&mut self, inst: &Instruction) -> Result<(), ApplicationError> {
        match inst {
            Instruction::Constant(idx) => {
                self.write_u8(0)?;
                self.write_usize(*idx)
            }
            Instruction::Load(name) => {
                self.write_u8(1)?;
                self.write_str(name)
            }
            Instruction::Define {
                name,
                mutable,
                type_ref,
            } => {
                self.write_u8(2)?;
                self.write_str(name)?;
                self.write_bool(*mutable)?;
                self.write_opt_runtime_type(type_ref.as_ref())
            }
            Instruction::Store(name) => {
                self.write_u8(3)?;
                self.write_str(name)
            }
            Instruction::EnterScope => self.write_u8(4),
            Instruction::ExitScope => self.write_u8(5),
            Instruction::Pop => self.write_u8(6),
            Instruction::Print => self.write_u8(7),
            Instruction::Negate => self.write_u8(8),
            Instruction::Not => self.write_u8(9),
            Instruction::Add => self.write_u8(10),
            Instruction::Subtract => self.write_u8(11),
            Instruction::Multiply => self.write_u8(12),
            Instruction::Divide => self.write_u8(13),
            Instruction::Equal => self.write_u8(14),
            Instruction::NotEqual => self.write_u8(15),
            Instruction::Greater => self.write_u8(16),
            Instruction::GreaterEqual => self.write_u8(17),
            Instruction::Less => self.write_u8(18),
            Instruction::LessEqual => self.write_u8(19),
            Instruction::BuildList(n) => {
                self.write_u8(20)?;
                self.write_usize(*n)
            }
            Instruction::BuildTuple(n) => {
                self.write_u8(21)?;
                self.write_usize(*n)
            }
            Instruction::BuildMap(n) => {
                self.write_u8(22)?;
                self.write_usize(*n)
            }
            Instruction::Index => self.write_u8(23),
            Instruction::Slice => self.write_u8(24),
            Instruction::SetIndex => self.write_u8(25),
            Instruction::GetProperty(name) => {
                self.write_u8(26)?;
                self.write_str(name)
            }
            Instruction::GetSuper(name) => {
                self.write_u8(27)?;
                self.write_str(name)
            }
            Instruction::SetProperty(name) => {
                self.write_u8(28)?;
                self.write_str(name)
            }
            Instruction::IsType(rt) => {
                self.write_u8(29)?;
                self.write_runtime_type(rt)
            }
            Instruction::JumpIfFalse(target) => {
                self.write_u8(30)?;
                self.write_usize(*target)
            }
            Instruction::JumpIfTrue(target) => {
                self.write_u8(31)?;
                self.write_usize(*target)
            }
            Instruction::Jump(target) => {
                self.write_u8(32)?;
                self.write_usize(*target)
            }
            Instruction::MakeClosure(idx) => {
                self.write_u8(33)?;
                self.write_usize(*idx)
            }
            Instruction::Call(n) => {
                self.write_u8(34)?;
                self.write_usize(*n)
            }
            Instruction::Await => self.write_u8(35),
            Instruction::Return => self.write_u8(36),
            Instruction::GetIterator => self.write_u8(37),
            Instruction::IteratorNext(target) => {
                self.write_u8(38)?;
                self.write_usize(*target)
            }
            Instruction::DefineClass(idx) => {
                self.write_u8(39)?;
                self.write_usize(*idx)
            }
            Instruction::DefineProtocol(idx) => {
                self.write_u8(40)?;
                self.write_usize(*idx)
            }
            Instruction::Import { path, alias } => {
                self.write_u8(41)?;
                self.write_str(path)?;
                self.write_str(alias)
            }
            Instruction::TryBegin(target) => {
                self.write_u8(42)?;
                self.write_usize(*target)
            }
            Instruction::TryEnd => self.write_u8(43),
            Instruction::BindError(name) => {
                self.write_u8(44)?;
                self.write_str(name)
            }
            Instruction::Throw => self.write_u8(45),
            Instruction::Halt => self.write_u8(46),
            Instruction::Dup => self.write_u8(47),
            Instruction::Dup2 => self.write_u8(48),
            Instruction::Modulo => self.write_u8(49),
            Instruction::BitNot => self.write_u8(50),
            Instruction::BitAnd => self.write_u8(51),
            Instruction::BitOr => self.write_u8(52),
            Instruction::BitXor => self.write_u8(53),
            Instruction::ShiftLeft => self.write_u8(54),
            Instruction::ShiftRight => self.write_u8(55),
            Instruction::UnsignedShiftRight => self.write_u8(56),
            Instruction::FinallyBegin(target) => {
                self.write_u8(57)?;
                self.write_usize(*target)
            }
            Instruction::FinallyNormal => self.write_u8(58),
            Instruction::FinallyEnd => self.write_u8(59),
            Instruction::LoopExit {
                target,
                target_env_depth,
                target_handler_depth,
                target_finally_depth,
                pop_stack,
            } => {
                self.write_u8(60)?;
                self.write_usize(*target)?;
                self.write_usize(*target_env_depth)?;
                self.write_usize(*target_handler_depth)?;
                self.write_usize(*target_finally_depth)?;
                self.write_usize(*pop_stack)
            }
            Instruction::FloorDiv => self.write_u8(61),
            Instruction::FormatString(count) => {
                self.write_u8(62)?;
                self.write_usize(*count)
            }
            Instruction::CheckLen {
                is_tuple,
                min,
                exact,
            } => {
                self.write_u8(63)?;
                let flags = u8::from(*is_tuple) | (u8::from(*exact) << 1);
                self.write_u8(flags)?;
                self.write_usize(*min)
            }
            Instruction::SliceRest { prefix, suffix } => {
                self.write_u8(64)?;
                self.write_usize(*prefix)?;
                self.write_usize(*suffix)
            }
            Instruction::IndexFromEnd(offset) => {
                self.write_u8(65)?;
                self.write_usize(*offset)
            }
            Instruction::JumpIfArgPresent(target) => {
                self.write_u8(66)?;
                self.write_usize(*target)
            }
            Instruction::DeclareEnum(proto) => {
                self.write_u8(67)?;
                self.write_type_id(&proto.type_id)?;
                self.write_usize(proto.variants.len())?;
                for variant in &proto.variants {
                    self.write_str(&variant.name)?;
                    self.write_usize(variant.field_names.len())?;
                    for name in &variant.field_names {
                        self.write_opt_str(name.as_deref())?;
                    }
                    self.write_usize(variant.field_types.len())?;
                    for ty in &variant.field_types {
                        self.write_runtime_type(ty)?;
                    }
                }
                self.write_usize(proto.method_indices.len())?;
                for &idx in &proto.method_indices {
                    self.write_usize(idx)?;
                }
                Ok(())
            }
            Instruction::TestEnumVariant {
                enum_link,
                variant,
                arity,
            } => {
                self.write_u8(68)?;
                match enum_link {
                    Some(link) => {
                        self.write_u8(1)?;
                        self.write_type_link(link)?;
                    }
                    None => self.write_u8(0)?,
                }
                self.write_str(variant)?;
                self.write_usize(*arity)
            }
            Instruction::ExtractEnumField(index) => {
                self.write_u8(69)?;
                self.write_usize(*index)
            }
            Instruction::TestLen {
                is_tuple,
                min,
                exact,
            } => {
                self.write_u8(70)?;
                let flags = u8::from(*is_tuple) | (u8::from(*exact) << 1);
                self.write_u8(flags)?;
                self.write_usize(*min)
            }
        }
    }

    fn write_function_prototype(
        &mut self,
        func: &FunctionPrototype,
        sources: &SourceTableBuilder,
    ) -> Result<(), ApplicationError> {
        self.write_str(&func.name)?;
        self.write_usize(func.parameters.len())?;
        for param in &func.parameters {
            self.write_param_spec(param)?;
        }
        self.write_opt_runtime_type(func.return_type.as_ref())?;
        self.write_chunk(&func.chunk, sources)?;
        self.write_span(&func.span, sources)?;
        match &func.owner_class {
            Some(owner) => {
                self.write_u8(1)?;
                self.write_type_id(owner)?;
            }
            None => self.write_u8(0)?,
        }
        self.write_bool(func.is_static)?;
        self.write_bool(func.is_async)?;
        self.write_visibility(func.visibility)
    }

    fn write_field_prototype(&mut self, field: &FieldPrototype) -> Result<(), ApplicationError> {
        self.write_str(&field.name)?;
        self.write_runtime_type(&field.type_ref)?;
        self.write_visibility(field.visibility)?;
        self.write_bool(field.readonly)?;
        self.write_bool(field.is_static)?;
        match field.initial_slot {
            Some(slot) => {
                self.write_u8(1)?;
                self.write_usize(slot)
            }
            None => self.write_u8(0),
        }
    }

    fn write_class_prototype(
        &mut self,
        class: &ClassPrototype,
        sources: &SourceTableBuilder,
    ) -> Result<(), ApplicationError> {
        self.write_type_id(&class.type_id)?;
        match &class.superclass {
            Some(sup) => {
                self.write_u8(1)?;
                self.write_type_link(sup)?;
            }
            None => self.write_u8(0)?,
        }
        self.write_usize(class.protocols.len())?;
        for proto in &class.protocols {
            self.write_type_link(proto)?;
        }
        self.write_usize(class.fields.len())?;
        for field in &class.fields {
            self.write_field_prototype(field)?;
        }
        self.write_usize(class.methods.len())?;
        for method in &class.methods {
            self.write_function_prototype(method, sources)?;
        }
        Ok(())
    }

    fn write_protocol_prototype(
        &mut self,
        proto: &ProtocolPrototype,
    ) -> Result<(), ApplicationError> {
        self.write_type_id(&proto.type_id)?;
        self.write_usize(proto.fields.len())?;
        for (name, ty) in &proto.fields {
            self.write_str(name)?;
            self.write_runtime_type(ty)?;
        }
        self.write_usize(proto.methods.len())?;
        for (name, params, ret) in &proto.methods {
            self.write_str(name)?;
            self.write_usize(params.len())?;
            for param in params {
                self.write_param_spec(param)?;
            }
            self.write_opt_runtime_type(ret.as_ref())?;
        }
        Ok(())
    }

    fn write_chunk(
        &mut self,
        chunk: &Chunk,
        sources: &SourceTableBuilder,
    ) -> Result<(), ApplicationError> {
        self.write_u64_varint(u64::from(chunk.format_version))?;
        self.write_module_id(&chunk.module_id)?;
        self.write_usize(chunk.constants.len())?;
        for constant in &chunk.constants {
            self.write_constant(constant)?;
        }
        self.write_usize(chunk.code.len())?;
        for inst in &chunk.code {
            self.write_instruction(inst)?;
        }
        self.write_usize(chunk.spans.len())?;
        for span in &chunk.spans {
            self.write_span(span, sources)?;
        }
        self.write_usize(chunk.functions.len())?;
        for func in &chunk.functions {
            self.write_function_prototype(func, sources)?;
        }
        self.write_usize(chunk.classes.len())?;
        for class in &chunk.classes {
            self.write_class_prototype(class, sources)?;
        }
        self.write_usize(chunk.protocols.len())?;
        for proto in &chunk.protocols {
            self.write_protocol_prototype(proto)?;
        }
        self.write_str_vec(&chunk.exports)
    }

    fn write_permissions(&mut self, perms: &PermissionSummary) -> Result<(), ApplicationError> {
        let mut flags = 0_u16;
        if perms.unrestricted {
            flags |= 1 << 0;
        }
        if perms.local_network {
            flags |= 1 << 1;
        }
        if perms.process {
            flags |= 1 << 2;
        }
        if perms.native_extensions {
            flags |= 1 << 3;
        }
        if perms.graphical_interface {
            flags |= 1 << 4;
        }
        if perms.clipboard {
            flags |= 1 << 5;
        }
        if perms.file_dialog {
            flags |= 1 << 6;
        }
        if perms.system_notifications {
            flags |= 1 << 7;
        }
        if perms.tray {
            flags |= 1 << 8;
        }
        if perms.open_external_url {
            flags |= 1 << 9;
        }
        if perms.global_shortcuts {
            flags |= 1 << 10;
        }
        self.write_u64_varint(u64::from(flags))?;
        self.write_str_vec(&perms.files)?;
        self.write_str_vec(&perms.network)?;
        self.write_str_vec(&perms.tcp_listen)?;
        self.write_str_vec(&perms.udp_bind)?;
        self.write_str_vec(&perms.environment)
    }

    fn write_application_metadata(
        &mut self,
        meta: Option<&ApplicationMetadata>,
    ) -> Result<(), ApplicationError> {
        let Some(meta) = meta else {
            return self.write_u8(0);
        };
        self.write_u8(1)?;
        self.write_str(&meta.kind)?;
        self.write_str(&meta.name)?;
        self.write_str(&meta.identifier)?;
        self.write_str(&meta.version)?;
        self.write_opt_str(meta.icon.as_deref())?;
        self.write_opt_str(meta.company.as_deref())?;
        self.write_opt_str(meta.minimum_system_version.as_deref())?;
        self.write_u64_varint(u64::from(meta.window.width))?;
        self.write_u64_varint(u64::from(meta.window.height))?;
        self.write_u64_varint(u64::from(meta.window.minimum_width))?;
        self.write_u64_varint(u64::from(meta.window.minimum_height))?;
        self.write_opt_u32(meta.window.maximum_width)?;
        self.write_opt_u32(meta.window.maximum_height)?;
        self.write_bool(meta.window.resizable)?;
        self.write_bool(meta.window.high_dpi)
    }

    fn write_archive_body(&mut self, archive: &ApplicationArchive) -> Result<(), ApplicationError> {
        let mut sources = SourceTableBuilder::new();
        for module in archive.modules.values() {
            sources.collect_chunk(&module.chunk);
        }
        self.write_u64_varint(u64::from(archive.format_version))?;
        self.write_u64_varint(u64::from(archive.bytecode_format))?;
        self.write_str(&archive.package.name)?;
        self.write_str(&archive.package.version)?;
        self.write_str(&archive.target)?;
        self.write_str(&archive.profile)?;
        self.write_str(&archive.runtime_version)?;
        self.write_str(&archive.build_commit)?;
        self.write_str(&archive.entry_module)?;

        self.write_usize(sources.entries.len())?;
        for (name, text) in &sources.entries {
            self.write_str(name)?;
            self.write_str(text)?;
        }

        self.write_usize(archive.modules.len())?;
        for (key, module) in &archive.modules {
            self.write_str(key)?;
            self.write_str(&module.id)?;
            self.write_str(&module.display_path)?;
            self.write_chunk(&module.chunk, &sources)?;
        }

        self.write_usize(archive.resources.len())?;
        for (key, resource) in &archive.resources {
            self.write_str(key)?;
            self.write_str(&resource.path)?;
            self.write_str(&resource.checksum)?;
            self.write_base64_or_raw(&resource.bytes_base64)?;
        }

        self.write_usize(archive.native_modules.len())?;
        for (key, native) in &archive.native_modules {
            self.write_str(key)?;
            self.write_str(&native.name)?;
            self.write_u64_varint(u64::from(native.abi))?;
            self.write_str(&native.target)?;
            self.write_str(&native.file)?;
            self.write_str(&native.checksum)?;
            self.write_u64_varint(native.size)?;
            self.write_str(&native.package)?;
            self.write_str(&native.package_version)?;
            self.write_base64_or_raw(&native.bytes_base64)?;
        }

        self.write_application_metadata(archive.application.as_ref())?;

        self.write_usize(archive.licenses.len())?;
        for (pkg, lic) in &archive.licenses {
            self.write_str(pkg)?;
            self.write_str(lic)?;
        }

        self.write_permissions(&archive.permissions)?;
        self.write_opt_u64(archive.max_steps())?;
        self.write_opt_str(archive.lock_checksum.as_deref())
    }
}

struct BinReader<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.input.len().saturating_sub(self.pos)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], ApplicationError> {
        if len > self.remaining() {
            return Err(application_error("二进制归档意外截断"));
        }
        let slice = &self.input[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, ApplicationError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(application_error("二进制归档布尔值非法")),
        }
    }

    fn read_u32_le(&mut self) -> Result<u32, ApplicationError> {
        let bytes = self.read_exact(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64_varint(&mut self) -> Result<u64, ApplicationError> {
        let mut result = 0_u64;
        let mut shift = 0_u32;
        for _ in 0..10 {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(application_error("二进制归档整数溢出"));
            }
            result |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(application_error("二进制归档变长整数非法"))
    }

    fn read_usize(&mut self, max: usize) -> Result<usize, ApplicationError> {
        let raw = self.read_u64_varint()?;
        let val = usize::try_from(raw).map_err(|_| application_error("二进制归档长度溢出"))?;
        if val > max {
            return Err(application_error("二进制归档元素数量超过限制"));
        }
        Ok(val)
    }

    fn read_u32_varint(&mut self) -> Result<u32, ApplicationError> {
        let raw = self.read_u64_varint()?;
        u32::try_from(raw).map_err(|_| application_error("二进制归档 u32 溢出"))
    }

    fn read_f64(&mut self) -> Result<f64, ApplicationError> {
        let bytes = self.read_exact(8)?;
        let value = f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        if !value.is_finite() {
            return Err(application_error("二进制归档包含非有限浮点数"));
        }
        Ok(value)
    }

    fn read_i64(&mut self) -> Result<i64, ApplicationError> {
        let bytes = self.read_exact(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_bytes(&mut self, max: usize) -> Result<&'a [u8], ApplicationError> {
        let len = self.read_usize(max.min(self.remaining()))?;
        self.read_exact(len)
    }

    fn read_str(&mut self) -> Result<String, ApplicationError> {
        let bytes = self.read_bytes(MAX_STRING_BYTES)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| application_error("二进制归档 UTF-8 字符串非法"))
    }

    fn read_opt_str(&mut self) -> Result<Option<String>, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_str()?)),
            _ => Err(application_error("二进制归档可选标记非法")),
        }
    }

    fn read_str_vec(&mut self, max: usize) -> Result<Vec<String>, ApplicationError> {
        let len = self.read_usize(max.min(self.remaining()))?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.read_str()?);
        }
        Ok(out)
    }

    fn read_opt_u32(&mut self) -> Result<Option<u32>, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_u32_varint()?)),
            _ => Err(application_error("二进制归档可选标记非法")),
        }
    }

    fn read_opt_u64(&mut self) -> Result<Option<u64>, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_u64_varint()?)),
            _ => Err(application_error("二进制归档可选标记非法")),
        }
    }

    fn read_base64_or_raw(&mut self) -> Result<String, ApplicationError> {
        match self.read_u8()? {
            0 => {
                let raw = self.read_bytes(MAX_STRING_BYTES)?;
                Ok(BASE64.encode(raw))
            }
            1 => self.read_str(),
            _ => Err(application_error("二进制归档字节编码标记非法")),
        }
    }

    fn read_visibility(&mut self) -> Result<Visibility, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(Visibility::Public),
            1 => Ok(Visibility::Private),
            _ => Err(application_error("二进制归档可见性标记非法")),
        }
    }

    fn read_module_id(&mut self) -> Result<ModuleId, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(ModuleId::Standard {
                name: self.read_str()?,
            }),
            1 => Ok(ModuleId::Package {
                package: self.read_str()?,
                module: self.read_str()?,
            }),
            2 => Ok(ModuleId::Archive {
                module: self.read_str()?,
            }),
            3 => Ok(ModuleId::File {
                canonical_path: self.read_str()?,
            }),
            4 => Ok(ModuleId::Memory {
                name: self.read_str()?,
            }),
            _ => Err(application_error("二进制归档模块身份标记非法")),
        }
    }

    fn read_type_id(&mut self) -> Result<TypeId, ApplicationError> {
        let module = self.read_module_id()?;
        let name = self.read_str()?;
        let kind = match self.read_u8()? {
            0 => TypeDeclarationKind::Class,
            1 => TypeDeclarationKind::Protocol,
            2 => TypeDeclarationKind::Enum,
            _ => return Err(application_error("二进制归档类型种类标记非法")),
        };
        Ok(TypeId { module, name, kind })
    }

    fn read_type_link(&mut self) -> Result<TypeLink, ApplicationError> {
        let segments = self.read_str_vec(64)?;
        let target = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_type_id()?),
            _ => return Err(application_error("二进制归档可选标记非法")),
        };
        Ok(TypeLink {
            source: RuntimeTypePath { segments },
            target,
        })
    }

    fn read_runtime_type(&mut self, depth: usize) -> Result<RuntimeType, ApplicationError> {
        if depth > MAX_BINARY_RECURSION_DEPTH {
            return Err(application_error("二进制归档类型嵌套过深"));
        }
        match self.read_u8()? {
            0 => Ok(RuntimeType::Named {
                link: self.read_type_link()?,
            }),
            1 => {
                let len = self.read_usize(1024.min(self.remaining()))?;
                let mut variants = Vec::with_capacity(len);
                for _ in 0..len {
                    variants.push(self.read_runtime_type(depth + 1)?);
                }
                Ok(RuntimeType::Union { variants })
            }
            2 => Ok(RuntimeType::Nullable {
                inner: Box::new(self.read_runtime_type(depth + 1)?),
            }),
            3 => {
                let base = self.read_type_link()?;
                let len = self.read_usize(64.min(self.remaining()))?;
                let mut arguments = Vec::with_capacity(len);
                for _ in 0..len {
                    arguments.push(self.read_runtime_type(depth + 1)?);
                }
                Ok(RuntimeType::Generic { base, arguments })
            }
            4 => {
                let len = self.read_usize(256.min(self.remaining()))?;
                let mut parameters = Vec::with_capacity(len);
                for _ in 0..len {
                    parameters.push(self.read_runtime_type(depth + 1)?);
                }
                let result = Box::new(self.read_runtime_type(depth + 1)?);
                Ok(RuntimeType::Function { parameters, result })
            }
            _ => Err(application_error("二进制归档运行时类型标记非法")),
        }
    }

    fn read_opt_runtime_type(
        &mut self,
        depth: usize,
    ) -> Result<Option<RuntimeType>, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_runtime_type(depth)?)),
            _ => Err(application_error("二进制归档可选标记非法")),
        }
    }

    fn read_span(&mut self, sources: &[Rc<SourceFile>]) -> Result<Span, ApplicationError> {
        let source_idx = self.read_usize(sources.len().saturating_sub(1))?;
        let source = sources
            .get(source_idx)
            .ok_or_else(|| application_error("二进制归档源码索引越界"))?
            .clone();
        let line = self.read_usize(usize::MAX)?;
        let column = self.read_usize(usize::MAX)?;
        let end_line = self.read_usize(usize::MAX)?;
        let end_column = self.read_usize(usize::MAX)?;
        Ok(Span::new(source, line, column, end_line, end_column))
    }

    fn read_param_spec(&mut self) -> Result<ParameterSpec, ApplicationError> {
        let name = self.read_str()?;
        let tag = self.read_u8()?;
        if tag > 7 {
            return Err(application_error("二进制归档参数标记非法"));
        }
        let type_ref = if (tag & 1) != 0 {
            Some(self.read_runtime_type(0)?)
        } else {
            None
        };
        Ok(ParameterSpec {
            name,
            type_ref,
            has_default: (tag & 2) != 0,
            variadic: (tag & 4) != 0,
        })
    }

    fn read_constant(&mut self) -> Result<Constant, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(Constant::Number(self.read_f64()?)),
            1 => Ok(Constant::String(self.read_str()?)),
            2 => Ok(Constant::Bool(self.read_bool()?)),
            3 => Ok(Constant::Nil),
            4 => Ok(Constant::Int(self.read_i64()?)),
            _ => Err(application_error("二进制归档常量标记非法")),
        }
    }

    fn read_instruction(&mut self) -> Result<Instruction, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(Instruction::Constant(self.read_usize(usize::MAX)?)),
            1 => Ok(Instruction::Load(self.read_str()?)),
            2 => Ok(Instruction::Define {
                name: self.read_str()?,
                mutable: self.read_bool()?,
                type_ref: self.read_opt_runtime_type(0)?,
            }),
            3 => Ok(Instruction::Store(self.read_str()?)),
            4 => Ok(Instruction::EnterScope),
            5 => Ok(Instruction::ExitScope),
            6 => Ok(Instruction::Pop),
            7 => Ok(Instruction::Print),
            8 => Ok(Instruction::Negate),
            9 => Ok(Instruction::Not),
            10 => Ok(Instruction::Add),
            11 => Ok(Instruction::Subtract),
            12 => Ok(Instruction::Multiply),
            13 => Ok(Instruction::Divide),
            14 => Ok(Instruction::Equal),
            15 => Ok(Instruction::NotEqual),
            16 => Ok(Instruction::Greater),
            17 => Ok(Instruction::GreaterEqual),
            18 => Ok(Instruction::Less),
            19 => Ok(Instruction::LessEqual),
            20 => Ok(Instruction::BuildList(self.read_usize(usize::MAX)?)),
            21 => Ok(Instruction::BuildTuple(self.read_usize(usize::MAX)?)),
            22 => Ok(Instruction::BuildMap(self.read_usize(usize::MAX)?)),
            23 => Ok(Instruction::Index),
            24 => Ok(Instruction::Slice),
            25 => Ok(Instruction::SetIndex),
            26 => Ok(Instruction::GetProperty(self.read_str()?)),
            27 => Ok(Instruction::GetSuper(self.read_str()?)),
            28 => Ok(Instruction::SetProperty(self.read_str()?)),
            29 => Ok(Instruction::IsType(self.read_runtime_type(0)?)),
            30 => Ok(Instruction::JumpIfFalse(self.read_usize(usize::MAX)?)),
            31 => Ok(Instruction::JumpIfTrue(self.read_usize(usize::MAX)?)),
            32 => Ok(Instruction::Jump(self.read_usize(usize::MAX)?)),
            33 => Ok(Instruction::MakeClosure(self.read_usize(usize::MAX)?)),
            34 => Ok(Instruction::Call(self.read_usize(usize::MAX)?)),
            35 => Ok(Instruction::Await),
            36 => Ok(Instruction::Return),
            37 => Ok(Instruction::GetIterator),
            38 => Ok(Instruction::IteratorNext(self.read_usize(usize::MAX)?)),
            39 => Ok(Instruction::DefineClass(self.read_usize(usize::MAX)?)),
            40 => Ok(Instruction::DefineProtocol(self.read_usize(usize::MAX)?)),
            41 => Ok(Instruction::Import {
                path: self.read_str()?,
                alias: self.read_str()?,
            }),
            42 => Ok(Instruction::TryBegin(self.read_usize(usize::MAX)?)),
            43 => Ok(Instruction::TryEnd),
            44 => Ok(Instruction::BindError(self.read_str()?)),
            45 => Ok(Instruction::Throw),
            46 => Ok(Instruction::Halt),
            47 => Ok(Instruction::Dup),
            48 => Ok(Instruction::Dup2),
            49 => Ok(Instruction::Modulo),
            50 => Ok(Instruction::BitNot),
            51 => Ok(Instruction::BitAnd),
            52 => Ok(Instruction::BitOr),
            53 => Ok(Instruction::BitXor),
            54 => Ok(Instruction::ShiftLeft),
            55 => Ok(Instruction::ShiftRight),
            56 => Ok(Instruction::UnsignedShiftRight),
            57 => Ok(Instruction::FinallyBegin(self.read_usize(usize::MAX)?)),
            58 => Ok(Instruction::FinallyNormal),
            59 => Ok(Instruction::FinallyEnd),
            60 => Ok(Instruction::LoopExit {
                target: self.read_usize(usize::MAX)?,
                target_env_depth: self.read_usize(usize::MAX)?,
                target_handler_depth: self.read_usize(usize::MAX)?,
                target_finally_depth: self.read_usize(usize::MAX)?,
                pop_stack: self.read_usize(usize::MAX)?,
            }),
            61 => Ok(Instruction::FloorDiv),
            62 => Ok(Instruction::FormatString(
                self.read_usize(MAX_ITEMS_PER_VEC)?,
            )),
            63 => {
                let flags = self.read_u8()?;
                if flags > 3 {
                    return Err(application_error("二进制归档解构长度检查标记非法"));
                }
                let min = self.read_usize(MAX_ITEMS_PER_VEC)?;
                Ok(Instruction::CheckLen {
                    is_tuple: (flags & 1) != 0,
                    min,
                    exact: (flags & 2) != 0,
                })
            }
            64 => Ok(Instruction::SliceRest {
                prefix: self.read_usize(MAX_ITEMS_PER_VEC)?,
                suffix: self.read_usize(MAX_ITEMS_PER_VEC)?,
            }),
            65 => Ok(Instruction::IndexFromEnd(
                self.read_usize(MAX_ITEMS_PER_VEC)?,
            )),
            66 => Ok(Instruction::JumpIfArgPresent(self.read_usize(usize::MAX)?)),
            67 => {
                let type_id = self.read_type_id()?;
                let variant_len = self.read_usize(4096.min(self.remaining()))?;
                let mut variants = Vec::with_capacity(variant_len);
                for _ in 0..variant_len {
                    let name = self.read_str()?;
                    let field_name_len = self.read_usize(256.min(self.remaining()))?;
                    let mut field_names = Vec::with_capacity(field_name_len);
                    for _ in 0..field_name_len {
                        field_names.push(self.read_opt_str()?);
                    }
                    let field_type_len = self.read_usize(256.min(self.remaining()))?;
                    let mut field_types = Vec::with_capacity(field_type_len);
                    for _ in 0..field_type_len {
                        field_types.push(self.read_runtime_type(0)?);
                    }
                    variants.push(EnumVariantPrototype {
                        name,
                        field_names,
                        field_types,
                    });
                }
                let method_len = self.read_usize(YXB_MAX_FUNCTIONS.min(self.remaining()))?;
                let mut method_indices = Vec::with_capacity(method_len);
                for _ in 0..method_len {
                    method_indices.push(self.read_usize(YXB_MAX_FUNCTIONS)?);
                }
                Ok(Instruction::DeclareEnum(Box::new(EnumPrototype {
                    type_id,
                    variants,
                    method_indices,
                })))
            }
            68 => {
                let enum_link = match self.read_u8()? {
                    0 => None,
                    1 => Some(self.read_type_link()?),
                    _ => return Err(application_error("二进制归档可选标记非法")),
                };
                let variant = self.read_str()?;
                let arity = self.read_usize(256)?;
                Ok(Instruction::TestEnumVariant {
                    enum_link,
                    variant,
                    arity,
                })
            }
            69 => Ok(Instruction::ExtractEnumField(self.read_usize(256)?)),
            70 => {
                let flags = self.read_u8()?;
                if flags > 3 {
                    return Err(application_error("二进制归档模式长度检查标记非法"));
                }
                let min = self.read_usize(MAX_ITEMS_PER_VEC)?;
                Ok(Instruction::TestLen {
                    is_tuple: (flags & 1) != 0,
                    min,
                    exact: (flags & 2) != 0,
                })
            }
            _ => Err(application_error("二进制归档字节码指令非法")),
        }
    }

    fn read_function_prototype(
        &mut self,
        sources: &[Rc<SourceFile>],
        depth: usize,
    ) -> Result<FunctionPrototype, ApplicationError> {
        let name = self.read_str()?;
        let param_len = self.read_usize(256.min(self.remaining()))?;
        let mut parameters = Vec::with_capacity(param_len);
        for _ in 0..param_len {
            parameters.push(self.read_param_spec()?);
        }
        let return_type = self.read_opt_runtime_type(0)?;
        let chunk = self.read_chunk(sources, depth + 1)?;
        let span = self.read_span(sources)?;
        let owner_class = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_type_id()?),
            _ => return Err(application_error("二进制归档可选标记非法")),
        };
        let is_static = self.read_bool()?;
        let is_async = self.read_bool()?;
        let visibility = self.read_visibility()?;
        Ok(FunctionPrototype {
            name,
            parameters,
            return_type,
            chunk,
            span,
            owner_class,
            is_static,
            is_async,
            visibility,
        })
    }

    fn read_field_prototype(&mut self) -> Result<FieldPrototype, ApplicationError> {
        let name = self.read_str()?;
        let type_ref = self.read_runtime_type(0)?;
        let visibility = self.read_visibility()?;
        let readonly = self.read_bool()?;
        let is_static = self.read_bool()?;
        let initial_slot = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_usize(usize::MAX)?),
            _ => return Err(application_error("二进制归档可选标记非法")),
        };
        Ok(FieldPrototype {
            name,
            type_ref,
            visibility,
            readonly,
            is_static,
            initial_slot,
        })
    }

    fn read_class_prototype(
        &mut self,
        sources: &[Rc<SourceFile>],
        depth: usize,
    ) -> Result<ClassPrototype, ApplicationError> {
        let type_id = self.read_type_id()?;
        let superclass = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_type_link()?),
            _ => return Err(application_error("二进制归档可选标记非法")),
        };
        let proto_len = self.read_usize(1024.min(self.remaining()))?;
        let mut protocols = Vec::with_capacity(proto_len);
        for _ in 0..proto_len {
            protocols.push(self.read_type_link()?);
        }
        let field_len = self.read_usize(4096.min(self.remaining()))?;
        let mut fields = Vec::with_capacity(field_len);
        for _ in 0..field_len {
            fields.push(self.read_field_prototype()?);
        }
        let method_len = self.read_usize(YXB_MAX_FUNCTIONS.min(self.remaining()))?;
        let mut methods = Vec::with_capacity(method_len);
        for _ in 0..method_len {
            methods.push(self.read_function_prototype(sources, depth + 1)?);
        }
        Ok(ClassPrototype {
            type_id,
            superclass,
            protocols,
            fields,
            methods,
        })
    }

    fn read_protocol_prototype(&mut self) -> Result<ProtocolPrototype, ApplicationError> {
        let type_id = self.read_type_id()?;
        let field_len = self.read_usize(4096.min(self.remaining()))?;
        let mut fields = Vec::with_capacity(field_len);
        for _ in 0..field_len {
            fields.push((self.read_str()?, self.read_runtime_type(0)?));
        }
        let method_len = self.read_usize(4096.min(self.remaining()))?;
        let mut methods = Vec::with_capacity(method_len);
        for _ in 0..method_len {
            let name = self.read_str()?;
            let param_len = self.read_usize(256.min(self.remaining()))?;
            let mut params = Vec::with_capacity(param_len);
            for _ in 0..param_len {
                params.push(self.read_param_spec()?);
            }
            let ret = self.read_opt_runtime_type(0)?;
            methods.push((name, params, ret));
        }
        Ok(ProtocolPrototype {
            type_id,
            fields,
            methods,
        })
    }

    fn read_chunk(
        &mut self,
        sources: &[Rc<SourceFile>],
        depth: usize,
    ) -> Result<Chunk, ApplicationError> {
        if depth > MAX_BINARY_RECURSION_DEPTH {
            return Err(application_error("二进制归档函数嵌套过深"));
        }
        let format_version = self.read_u32_varint()?;
        let module_id = self.read_module_id()?;
        let const_len = self.read_usize(MAX_CONSTANTS_PER_CHUNK.min(self.remaining()))?;
        let mut constants = Vec::with_capacity(const_len);
        for _ in 0..const_len {
            constants.push(self.read_constant()?);
        }
        let code_len = self.read_usize(YXB_MAX_INSTRUCTIONS.min(self.remaining()))?;
        let mut code = Vec::with_capacity(code_len);
        for _ in 0..code_len {
            code.push(self.read_instruction()?);
        }
        let span_len = self.read_usize(YXB_MAX_INSTRUCTIONS.min(self.remaining()))?;
        let mut spans = Vec::with_capacity(span_len);
        for _ in 0..span_len {
            spans.push(self.read_span(sources)?);
        }
        let fn_len = self.read_usize(YXB_MAX_FUNCTIONS.min(self.remaining()))?;
        let mut functions = Vec::with_capacity(fn_len);
        for _ in 0..fn_len {
            functions.push(self.read_function_prototype(sources, depth + 1)?);
        }
        let class_len = self.read_usize(YXB_MAX_CLASSES.min(self.remaining()))?;
        let mut classes = Vec::with_capacity(class_len);
        for _ in 0..class_len {
            classes.push(self.read_class_prototype(sources, depth + 1)?);
        }
        let proto_len = self.read_usize(YXB_MAX_CLASSES.min(self.remaining()))?;
        let mut protocols = Vec::with_capacity(proto_len);
        for _ in 0..proto_len {
            protocols.push(self.read_protocol_prototype()?);
        }
        let exports = self.read_str_vec(MAX_ITEMS_PER_VEC)?;
        Ok(Chunk {
            format_version,
            module_id,
            constants,
            code,
            spans,
            functions,
            classes,
            protocols,
            exports,
        })
    }

    fn read_permissions(&mut self) -> Result<PermissionSummary, ApplicationError> {
        let flags = self.read_u64_varint()?;
        if flags >> 11 != 0 {
            return Err(application_error("二进制归档权限标志位非法"));
        }
        Ok(PermissionSummary {
            unrestricted: (flags & (1 << 0)) != 0,
            local_network: (flags & (1 << 1)) != 0,
            process: (flags & (1 << 2)) != 0,
            native_extensions: (flags & (1 << 3)) != 0,
            graphical_interface: (flags & (1 << 4)) != 0,
            clipboard: (flags & (1 << 5)) != 0,
            file_dialog: (flags & (1 << 6)) != 0,
            system_notifications: (flags & (1 << 7)) != 0,
            tray: (flags & (1 << 8)) != 0,
            open_external_url: (flags & (1 << 9)) != 0,
            global_shortcuts: (flags & (1 << 10)) != 0,
            files: self.read_str_vec(4096)?,
            network: self.read_str_vec(4096)?,
            tcp_listen: self.read_str_vec(4096)?,
            udp_bind: self.read_str_vec(4096)?,
            environment: self.read_str_vec(4096)?,
        })
    }

    fn read_application_metadata(
        &mut self,
    ) -> Result<Option<ApplicationMetadata>, ApplicationError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(ApplicationMetadata {
                kind: self.read_str()?,
                name: self.read_str()?,
                identifier: self.read_str()?,
                version: self.read_str()?,
                icon: self.read_opt_str()?,
                company: self.read_opt_str()?,
                minimum_system_version: self.read_opt_str()?,
                window: ApplicationWindowMetadata {
                    width: self.read_u32_varint()?,
                    height: self.read_u32_varint()?,
                    minimum_width: self.read_u32_varint()?,
                    minimum_height: self.read_u32_varint()?,
                    maximum_width: self.read_opt_u32()?,
                    maximum_height: self.read_opt_u32()?,
                    resizable: self.read_bool()?,
                    high_dpi: self.read_bool()?,
                },
            })),
            _ => Err(application_error("二进制归档可选标记非法")),
        }
    }
}

/// Computes the deterministic SHA-256 content checksum over the canonical binary archive body
/// without cloning the archive or serializing to JSON.
pub(super) fn body_checksum(archive: &ApplicationArchive) -> Result<String, ApplicationError> {
    struct HashWriter(Sha256);
    impl Write for HashWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = BinWriter::new(HashWriter(Sha256::new()));
    writer.write_archive_body(archive)?;
    Ok(format!("{:x}", writer.out.0.finalize()))
}

/// Measures the canonical binary size of a single module without allocating or JSON encoding.
pub(super) fn module_encoded_size(module: &ApplicationModule) -> Result<u64, ApplicationError> {
    #[derive(Default)]
    struct Counter(u64);
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(buf.len() as u64)
                .ok_or_else(|| std::io::Error::other("module size overflow"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sources = SourceTableBuilder::new();
    sources.collect_chunk(&module.chunk);
    let mut writer = BinWriter::new(Counter::default());
    writer.write_str(&module.id)?;
    writer.write_str(&module.display_path)?;
    writer.write_usize(sources.entries.len())?;
    for (name, text) in &sources.entries {
        writer.write_str(name)?;
        writer.write_str(text)?;
    }
    writer.write_chunk(&module.chunk, &sources)?;
    Ok(writer.out.0)
}

/// Encodes an archive into the uncompressed inner frame of `YANXU-YXB-1B\n`.
pub(super) fn encode_frame<W: Write>(
    archive: &ApplicationArchive,
    out: W,
) -> Result<(), ApplicationError> {
    let mut writer = BinWriter::new(out);
    writer.write_u32_le(archive.format_version)?;
    writer.write_u32_le(archive.bytecode_format)?;
    writer.write_str(&archive.content_checksum)?;
    writer.write_archive_body(archive)
}

/// Decodes a `YANXU-YXB-1B\n` frame in a single pass, verifying the header versions and
/// cryptographic body checksum before parsing the body.
pub(super) fn decode_frame(payload: &[u8]) -> Result<ApplicationArchive, ApplicationError> {
    let mut reader = BinReader::new(payload);
    let header_format = reader.read_u32_le()?;
    if header_format != YXB_FORMAT_VERSION {
        return Err(unsupported_yxb_format(u64::from(header_format)));
    }
    let header_bytecode = reader.read_u32_le()?;
    if header_bytecode != BYTECODE_FORMAT_VERSION {
        return Err(unsupported_yxb_bytecode(
            u64::from(header_format),
            u64::from(header_bytecode),
        ));
    }
    let content_checksum = reader.read_str()?;
    let body_start = reader.pos;
    let actual_checksum = format!("{:x}", Sha256::digest(&payload[body_start..]));
    if content_checksum != actual_checksum {
        return Err(application_error(format!(
            "YXB 内容校验不符：记录 {content_checksum}，实际 {actual_checksum}"
        )));
    }

    let format_version = reader.read_u32_varint()?;
    let bytecode_format = reader.read_u32_varint()?;
    if format_version != header_format || bytecode_format != header_bytecode {
        return Err(application_error("二进制归档头与正文版本不一致"));
    }
    let package = ApplicationPackage {
        name: reader.read_str()?,
        version: reader.read_str()?,
    };
    let target = reader.read_str()?;
    let profile = reader.read_str()?;
    let runtime_version = reader.read_str()?;
    let build_commit = reader.read_str()?;
    let entry_module = reader.read_str()?;

    let source_len = reader.read_usize(MAX_SOURCE_FILES.min(reader.remaining()))?;
    let mut sources = Vec::with_capacity(source_len);
    for _ in 0..source_len {
        let name = reader.read_str()?;
        let text = reader.read_str()?;
        sources.push(SourceFile::new(name, text));
    }

    let module_len = reader.read_usize(YXB_MAX_MODULES.min(reader.remaining()))?;
    let mut modules = BTreeMap::new();
    for _ in 0..module_len {
        let key = reader.read_str()?;
        let id = reader.read_str()?;
        let display_path = reader.read_str()?;
        let chunk = reader.read_chunk(&sources, 0)?;
        if modules
            .insert(
                key,
                ApplicationModule {
                    id,
                    display_path,
                    chunk,
                },
            )
            .is_some()
        {
            return Err(application_error("二进制归档包含重复模块键"));
        }
    }

    let resource_len = reader.read_usize(super::RESOURCE_MAX_ENTRIES.min(reader.remaining()))?;
    let mut resources = BTreeMap::new();
    for _ in 0..resource_len {
        let key = reader.read_str()?;
        let path = reader.read_str()?;
        let checksum = reader.read_str()?;
        let bytes_base64 = reader.read_base64_or_raw()?;
        if resources
            .insert(
                key,
                ApplicationResource {
                    path,
                    bytes_base64,
                    checksum,
                },
            )
            .is_some()
        {
            return Err(application_error("二进制归档包含重复资源键"));
        }
    }

    let native_len =
        reader.read_usize(crate::package::NATIVE_ARTIFACT_MAX_COUNT.min(reader.remaining()))?;
    let mut native_modules = BTreeMap::new();
    for _ in 0..native_len {
        let key = reader.read_str()?;
        let name = reader.read_str()?;
        let abi = reader.read_u32_varint()?;
        let native_target = reader.read_str()?;
        let file = reader.read_str()?;
        let checksum = reader.read_str()?;
        let size = reader.read_u64_varint()?;
        let pkg = reader.read_str()?;
        let package_version = reader.read_str()?;
        let bytes_base64 = reader.read_base64_or_raw()?;
        if native_modules
            .insert(
                key,
                ApplicationNativeModule {
                    name,
                    abi,
                    target: native_target,
                    file,
                    checksum,
                    size,
                    package: pkg,
                    package_version,
                    bytes_base64,
                },
            )
            .is_some()
        {
            return Err(application_error("二进制归档包含重复原生模块键"));
        }
    }

    let application = reader.read_application_metadata()?;

    let license_len = reader.read_usize(YXB_MAX_MODULES.min(reader.remaining()))?;
    let mut licenses = BTreeMap::new();
    for _ in 0..license_len {
        let pkg = reader.read_str()?;
        let lic = reader.read_str()?;
        if licenses.insert(pkg, lic).is_some() {
            return Err(application_error("二进制归档包含重复许可证键"));
        }
    }

    let permissions = reader.read_permissions()?;
    let max_steps = reader.read_opt_u64()?;
    let lock_checksum = reader.read_opt_str()?;

    if reader.remaining() != 0 {
        return Err(application_error("二进制归档末尾存在未解析字节"));
    }

    let _ = bytecode::BYTECODE_FORMAT_VERSION;
    Ok(ApplicationArchive {
        format_version,
        bytecode_format,
        package,
        target,
        profile,
        runtime_version,
        build_commit,
        entry_module,
        modules,
        resources,
        native_modules,
        application,
        licenses,
        permissions,
        max_steps,
        lock_checksum,
        content_checksum,
    })
}
