//! 完整 YXB 应用归档与自包含 VM 制品。

use crate::bytecode::{self, Chunk, Instruction};
use crate::package::{self, Manifest, ResolutionGraph};
use crate::permissions::PermissionSet;
use crate::source::{SourceFile, Span};
use crate::type_model::ModuleId;
use base64::Engine as _;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

mod binary;

pub const YXB_FORMAT_VERSION: u32 = 1;
const YXB_FORMAT_UNSUPPORTED_CODE: &str = "YXB_FORMAT_UNSUPPORTED";
const YXB_BYTECODE_UNSUPPORTED_CODE: &str = "YXB_BYTECODE_UNSUPPORTED";
const YXB_MAGIC: &[u8] = b"YANXU-YXB-1\n";
const YXB_COMPRESSED_MAGIC: &[u8] = b"YANXU-YXB-1Z\n";
const YXB_BINARY_MAGIC: &[u8] = b"YANXU-YXB-1B\n";
const STANDALONE_MAGIC: &[u8; 16] = b"YANXU-APP-v1\0\0\0\0";
pub const YXB_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const YXB_MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;
pub const YXB_MAX_MODULES: usize = 4_096;
pub const YXB_MAX_MODULE_BYTES: u64 = 32 * 1024 * 1024;
pub const YXB_MAX_INSTRUCTIONS: usize = 1_000_000;
pub const YXB_MAX_FUNCTIONS: usize = 100_000;
pub const YXB_MAX_CLASSES: usize = 16_384;
pub const YXB_MAX_DEBUG_SPANS: usize = 1_000_000;
pub const RESOURCE_MAX_BYTES: u64 = 128 * 1024 * 1024;
pub const RESOURCE_MAX_SINGLE_BYTES: u64 = 16 * 1024 * 1024;
pub const RESOURCE_MAX_ENTRIES: usize = 4_096;
const RESOURCE_MAX_SCANNED_ENTRIES: usize = 100_000;
const RESOURCE_MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplicationArchive {
    pub format_version: u32,
    pub bytecode_format: u32,
    pub package: ApplicationPackage,
    pub target: String,
    pub profile: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub runtime_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build_commit: String,
    pub entry_module: String,
    pub modules: BTreeMap<String, ApplicationModule>,
    pub resources: BTreeMap<String, ApplicationResource>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub native_modules: BTreeMap<String, ApplicationNativeModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application: Option<ApplicationMetadata>,
    /// SPDX expressions or package-declared license identifiers captured at
    /// compile time. Bundle creation never has to rediscover source packages.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub licenses: BTreeMap<String, String>,
    pub permissions: PermissionSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_steps: Option<u64>,
    pub lock_checksum: Option<String>,
    pub content_checksum: String,
}

impl ApplicationArchive {
    pub fn max_steps(&self) -> Option<u64> {
        self.max_steps
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationNativeModule {
    pub name: String,
    pub abi: u32,
    pub target: String,
    pub file: String,
    pub checksum: String,
    pub size: u64,
    pub package: String,
    pub package_version: String,
    pub bytes_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationMetadata {
    pub kind: String,
    pub name: String,
    pub identifier: String,
    pub version: String,
    pub icon: Option<String>,
    pub company: Option<String>,
    pub minimum_system_version: Option<String>,
    pub window: ApplicationWindowMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationWindowMetadata {
    pub width: u32,
    pub height: u32,
    pub minimum_width: u32,
    pub minimum_height: u32,
    pub maximum_width: Option<u32>,
    pub maximum_height: Option<u32>,
    pub resizable: bool,
    pub high_dpi: bool,
}

#[derive(Debug, Clone)]
pub struct DecodedNativeModule {
    pub metadata: ApplicationNativeModule,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationPackage {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplicationModule {
    pub id: String,
    pub display_path: String,
    pub chunk: Chunk,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationResource {
    pub path: String,
    pub bytes_base64: String,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSummary {
    pub unrestricted: bool,
    pub files: Vec<String>,
    pub network: Vec<String>,
    #[serde(default)]
    pub local_network: bool,
    pub tcp_listen: Vec<String>,
    pub udp_bind: Vec<String>,
    pub environment: Vec<String>,
    pub process: bool,
    pub native_extensions: bool,
    #[serde(default)]
    pub graphical_interface: bool,
    #[serde(default)]
    pub clipboard: bool,
    #[serde(default)]
    pub file_dialog: bool,
    #[serde(default)]
    pub system_notifications: bool,
    #[serde(default)]
    pub tray: bool,
    #[serde(default)]
    pub open_external_url: bool,
    #[serde(default)]
    pub global_shortcuts: bool,
}

impl PermissionSummary {
    fn from_permissions(permissions: &PermissionSet, root: &Path) -> Self {
        let mut files: Vec<String> = permissions
            .file_roots()
            .iter()
            .map(|path| {
                path.strip_prefix(root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        if !permissions.is_unrestricted() && permissions.all_files_allowed() {
            files.push("*".into());
        }
        Self {
            unrestricted: permissions.is_unrestricted(),
            files,
            network: permissions.network_hosts().map(str::to_owned).collect(),
            local_network: permissions.local_network_allowed(),
            tcp_listen: permissions.tcp_listen_hosts().map(str::to_owned).collect(),
            udp_bind: permissions.udp_bind_hosts().map(str::to_owned).collect(),
            environment: permissions
                .environment_variables()
                .map(str::to_owned)
                .collect(),
            process: permissions.process_allowed(),
            native_extensions: permissions.native_extensions_allowed(),
            graphical_interface: permissions.graphical_interface_allowed(),
            clipboard: permissions.clipboard_allowed(),
            file_dialog: permissions.file_dialog_allowed(),
            system_notifications: permissions.system_notifications_allowed(),
            tray: permissions.tray_allowed(),
            open_external_url: permissions.open_external_url_allowed(),
            global_shortcuts: permissions.global_shortcuts_allowed(),
        }
    }

    pub fn to_permissions(&self, root: &Path) -> PermissionSet {
        if self.unrestricted {
            return PermissionSet::unrestricted();
        }
        let mut permissions = PermissionSet::sandboxed();
        for path in &self.files {
            if path == "*" {
                permissions = permissions.allow_all_files();
            } else {
                permissions = permissions.allow_file(root.join(path));
            }
        }
        for host in &self.network {
            permissions = permissions.allow_network(host);
        }
        if self.local_network {
            permissions = permissions.allow_local_network();
        }
        for host in &self.tcp_listen {
            permissions = permissions.allow_tcp_listen(host);
        }
        for host in &self.udp_bind {
            permissions = permissions.allow_udp_bind(host);
        }
        for variable in &self.environment {
            permissions = permissions.allow_environment(variable);
        }
        if self.process {
            permissions = permissions.allow_process();
        }
        if self.native_extensions {
            permissions = permissions.allow_native_extensions();
        }
        if self.graphical_interface {
            permissions = permissions.allow_graphical_interface();
        }
        if self.clipboard {
            permissions = permissions.allow_clipboard();
        }
        if self.file_dialog {
            permissions = permissions.allow_file_dialog();
        }
        if self.system_notifications {
            permissions = permissions.allow_system_notifications();
        }
        if self.tray {
            permissions = permissions.allow_tray();
        }
        if self.open_external_url {
            permissions = permissions.allow_open_external_url();
        }
        if self.global_shortcuts {
            permissions = permissions.allow_global_shortcuts();
        }
        permissions
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationError {
    pub message: String,
}

#[derive(Debug, Deserialize)]
struct ArchiveFormatHeader {
    format_version: u64,
    bytecode_format: u64,
}

impl fmt::Display for ApplicationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YXB 应用有误：{}", self.message)
    }
}

impl std::error::Error for ApplicationError {}

impl ApplicationError {
    #[doc(hidden)]
    pub fn code(&self) -> &'static str {
        match self.message.split_once(']').map(|(code, _)| code) {
            Some("[PACKAGE_MODULE_RESERVED_PATH") => package::PACKAGE_MODULE_RESERVED_PATH_CODE,
            Some("[PACKAGE_PATH_NON_PORTABLE") => package::PACKAGE_PATH_NON_PORTABLE_CODE,
            Some("[PACKAGE_PATH_INVALID") => package::PACKAGE_PATH_INVALID_CODE,
            Some("[PACKAGE_ROOT_INVALID") => package::PACKAGE_ROOT_INVALID_CODE,
            Some("[PACKAGE_MODULE_OUTSIDE_ROOT") => package::PACKAGE_MODULE_OUTSIDE_ROOT_CODE,
            Some("[PACKAGE_MODULE_SOURCE_LIMIT") => package::PACKAGE_MODULE_SOURCE_LIMIT_CODE,
            Some("[PACKAGE_PATH_RESERVED") => package::PACKAGE_PATH_RESERVED_CODE,
            Some("[PACKAGE_PATH_COLLISION") => package::PACKAGE_PATH_COLLISION_CODE,
            Some("[YXB_FORMAT_UNSUPPORTED") => YXB_FORMAT_UNSUPPORTED_CODE,
            Some("[YXB_BYTECODE_UNSUPPORTED") => YXB_BYTECODE_UNSUPPORTED_CODE,
            _ => "APP000",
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

impl From<package::ManifestError> for ApplicationError {
    fn from(error: package::ManifestError) -> Self {
        package_error(error)
    }
}

pub fn compile_application(
    input: impl AsRef<Path>,
    profile: &str,
) -> Result<ApplicationArchive, ApplicationError> {
    compile_application_for_target(input, profile, None)
}

pub fn compile_application_for_target(
    input: impl AsRef<Path>,
    profile: &str,
    target: Option<&str>,
) -> Result<ApplicationArchive, ApplicationError> {
    if !matches!(profile, "debug" | "release") {
        return Err(application_error("构建配置只可为 debug 或 release"));
    }
    let resolved_target = match target {
        Some(raw) => {
            let trimmed = raw.trim();
            validate_target_triple(trimmed)?;
            trimmed.to_owned()
        }
        None => package::current_target(),
    };
    let input = input.as_ref();
    let manifest = package::discover(input).map_err(package_error)?;
    if let Some(manifest) = manifest {
        validate_runtime_version(&manifest)?;
        return package::with_locked_resolution_capabilities(
            &manifest,
            false,
            |graph, capabilities| {
                package::package_path_decision(
                    &manifest.entry,
                    package::PackagePathPurpose::ManifestReference,
                )
                .map_err(application_path_error)?;
                let canonical_root = fs::canonicalize(&manifest.root).map_err(io_error)?;
                let requested_entry = canonical_root.join(&manifest.entry);
                let entry = package::resolve_existing_package_path(
                    &canonical_root,
                    &manifest.entry,
                    package::PackagePathPurpose::ManifestReference,
                )
                .map_err(application_path_error)?;
                let metadata = fs::symlink_metadata(&entry).map_err(|error| {
                    application_error(format!(
                        "不能检查入口 {}：{error}",
                        manifest.entry.display()
                    ))
                })?;
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(application_error(format!(
                        "入口 {} 必须是普通文件，不得为符号链接或特殊文件",
                        manifest.entry.display()
                    )));
                }
                let mut roots = package::TrustedPackageRoots::default();
                capabilities
                    .extend(&mut roots)
                    .map_err(application_path_error)?;
                roots.insert_discovered(&entry).map_err(package_error)?;
                roots
                    .authorize_import(&canonical_root, &requested_entry, &entry, false)
                    .map_err(application_path_error)?;
                let resources = collect_resources(&manifest, &roots, &canonical_root)?;
                let lock_checksum = checksum_file(&manifest.root.join(package::LOCK_NAME)).ok();
                let summary =
                    PermissionSummary::from_permissions(&manifest.permissions, &manifest.root);
                let native_modules =
                    collect_native_modules(&graph, &capabilities, &resolved_target)?;
                let application = manifest
                    .application
                    .as_ref()
                    .map(application_metadata)
                    .transpose()?;
                let licenses = collect_licenses(&manifest, &graph, &capabilities)?;
                compile_resolved_application(
                    entry,
                    canonical_root,
                    Some(manifest.root.clone()),
                    ApplicationPackage {
                        name: manifest.name.clone(),
                        version: manifest.version.to_string(),
                    },
                    summary,
                    manifest.build.max_steps(),
                    Some(graph),
                    Some(capabilities),
                    resources,
                    native_modules,
                    application,
                    licenses,
                    lock_checksum,
                    profile,
                    resolved_target.clone(),
                )
            },
        );
    }
    let entry = fs::canonicalize(input)
        .map_err(|error| application_error(format!("不能定位文卷 {}：{error}", input.display())))?;
    let root = entry
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let package_info = ApplicationPackage {
        name: entry
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("应用")
            .to_owned(),
        version: "0.0.0".into(),
    };
    compile_resolved_application(
        entry,
        root,
        None,
        package_info,
        PermissionSummary::from_permissions(&PermissionSet::unrestricted(), Path::new(".")),
        None,
        None,
        None,
        BTreeMap::new(),
        BTreeMap::new(),
        None,
        BTreeMap::new(),
        None,
        profile,
        resolved_target,
    )
}

fn validate_target_triple(target: &str) -> Result<(), ApplicationError> {
    if target.is_empty() || target.len() > 128 {
        return Err(application_error("目标三元组长度无效"));
    }
    let parts: Vec<&str> = target.split('-').collect();
    if parts.len() < 3
        || parts.iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        })
    {
        return Err(application_error(format!(
            "无效的目标三元组“{target}”；示例：x86_64-unknown-linux-gnu、aarch64-apple-darwin、x86_64-pc-windows-msvc"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn compile_resolved_application(
    entry: PathBuf,
    root: PathBuf,
    package_root: Option<PathBuf>,
    package_info: ApplicationPackage,
    permissions: PermissionSummary,
    max_steps: Option<u64>,
    graph: Option<ResolutionGraph>,
    resolution_capabilities: Option<package::ResolutionCapabilities>,
    resources: BTreeMap<String, ApplicationResource>,
    native_modules: BTreeMap<String, ApplicationNativeModule>,
    application: Option<ApplicationMetadata>,
    licenses: BTreeMap<String, String>,
    lock_checksum: Option<String>,
    profile: &str,
    target: String,
) -> Result<ApplicationArchive, ApplicationError> {
    let mut trusted_package_roots = package::TrustedPackageRoots::default();
    if let Some(capabilities) = &resolution_capabilities {
        capabilities
            .extend(&mut trusted_package_roots)
            .map_err(application_path_error)?;
    } else if package_root.is_some() {
        trusted_package_roots
            .insert(&root)
            .map_err(application_path_error)?;
    }
    if resolution_capabilities.is_none()
        && let Some(graph) = &graph
    {
        for dependency in graph.packages.values() {
            trusted_package_roots
                .insert(&dependency.root)
                .map_err(application_path_error)?;
        }
    }
    let mut compiler = ApplicationCompiler {
        root,
        package_root,
        graph,
        trusted_package_roots,
        modules: BTreeMap::new(),
        visiting: BTreeSet::new(),
    };
    let compiler_root = compiler.root.clone();
    let (entry, _) = compiler
        .trusted_package_roots
        .resolve_import_file(&compiler_root, &entry, false)
        .map_err(package_error)?;
    let entry_module = compiler.logical_id(entry.path())?;
    compiler.compile_module(entry, &entry_module)?;
    let mut archive = ApplicationArchive {
        format_version: YXB_FORMAT_VERSION,
        bytecode_format: bytecode::BYTECODE_FORMAT_VERSION,
        package: package_info,
        target,
        profile: profile.into(),
        runtime_version: env!("CARGO_PKG_VERSION").into(),
        build_commit: crate::build_info::COMMIT_SHA.into(),
        entry_module,
        modules: compiler.modules,
        resources,
        native_modules,
        application,
        licenses,
        permissions,
        max_steps,
        lock_checksum,
        content_checksum: String::new(),
    };
    archive.content_checksum = archive_checksum(&archive)?;
    validate_archive(&archive)?;
    Ok(archive)
}

fn validate_runtime_version(manifest: &Manifest) -> Result<(), ApplicationError> {
    if let Some(requirement) = &manifest.minimum_yanxu {
        let version = semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|error| application_error(error.to_string()))?;
        if !package::runtime_version_satisfies(requirement, &version) {
            return Err(application_error(format!(
                "包要求言序 {requirement}，当前为 {version}"
            )));
        }
    }
    Ok(())
}

struct ApplicationCompiler {
    root: PathBuf,
    package_root: Option<PathBuf>,
    graph: Option<ResolutionGraph>,
    trusted_package_roots: package::TrustedPackageRoots,
    modules: BTreeMap<String, ApplicationModule>,
    visiting: BTreeSet<String>,
}

impl ApplicationCompiler {
    fn compile_module(
        &mut self,
        resolved: package::ResolvedImportFile,
        id: &str,
    ) -> Result<(), ApplicationError> {
        let path = resolved.path().to_path_buf();
        self.trusted_package_roots
            .authorize_module(&path, &path)
            .map_err(application_path_error)?;
        if self.modules.contains_key(id) {
            return Ok(());
        }
        if !self.visiting.insert(id.to_owned()) {
            return Err(application_error(format!("模块循环相引：{id}")));
        }
        let resolved = resolved.open().map_err(package_error)?;
        let source =
            package::read_resolved_module_source_snapshot(resolved).map_err(package_error)?;
        let statements = crate::parse_named(&source, self.display_path(&path))
            .map_err(|error| application_error(error.to_string()))?;
        #[cfg(feature = "full-toolchain")]
        crate::type_checker::check_in_directory(&statements, path.parent().unwrap_or(&self.root))
            .map_err(|errors| {
            let code = errors
                .iter()
                .find(|error| error.code() != "TYPE000")
                .map_or("APP000", |error| error.code());
            application_coded_error(
                code,
                errors
                    .into_iter()
                    .map(|error| error.span.render("类型有误", error.diagnostic_message()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        })?;
        let mut chunk =
            bytecode::compile_with_module_id(&statements, ModuleId::archive(id.to_owned()))
                .map_err(|error| application_error(error.to_string()))?;
        self.rewrite_chunk_imports(&mut chunk, &path)?;
        compact_debug_sources(&mut chunk);
        self.visiting.remove(id);
        self.modules.insert(
            id.to_owned(),
            ApplicationModule {
                id: id.to_owned(),
                display_path: self.display_path(&path),
                chunk,
            },
        );
        Ok(())
    }

    fn rewrite_chunk_imports(
        &mut self,
        chunk: &mut Chunk,
        current_path: &Path,
    ) -> Result<(), ApplicationError> {
        let imports = chunk
            .code
            .iter()
            .enumerate()
            .filter_map(|(index, instruction)| match instruction {
                Instruction::Import { path, .. } if !path.starts_with("标准:") => {
                    Some((index, path.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for (index, requested) in imports {
            let resolved = self.resolve_import(current_path, &requested)?;
            let id = self.logical_id(resolved.path())?;
            self.compile_module(resolved, &id)?;
            if let Instruction::Import { path, .. } = &mut chunk.code[index] {
                *path = format!("归档:{id}");
            }
        }
        for function in &mut chunk.functions {
            self.rewrite_chunk_imports(&mut function.chunk, current_path)?;
        }
        for class in &mut chunk.classes {
            for method in &mut class.methods {
                self.rewrite_chunk_imports(&mut method.chunk, current_path)?;
            }
        }
        Ok(())
    }

    fn resolve_import(
        &mut self,
        current_path: &Path,
        requested: &str,
    ) -> Result<package::ResolvedImportFile, ApplicationError> {
        package::validate_portable_path_text(requested).map_err(application_path_error)?;
        let (joined, package_import) = if let Some(name) = requested.strip_prefix("包:") {
            let (dependency, capabilities) = package::resolve_dependency_scoped_with_capabilities(
                self.package_root.as_deref(),
                current_path.parent().unwrap_or_else(|| Path::new(".")),
                name,
            )
            .map_err(package_error)?;
            capabilities
                .extend(&mut self.trusted_package_roots)
                .map_err(application_path_error)?;
            (dependency.entry, true)
        } else {
            let path = Path::new(requested);
            let joined = if path.is_absolute() {
                path.to_path_buf()
            } else {
                current_path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(path)
            };
            (joined, false)
        };
        self.trusted_package_roots
            .resolve_import_file(
                current_path.parent().unwrap_or_else(|| Path::new(".")),
                &joined,
                package_import,
            )
            .map(|(resolved, _)| resolved)
            .map_err(package_error)
    }

    fn logical_id(&self, path: &Path) -> Result<String, ApplicationError> {
        if !path.is_absolute() {
            return Err(application_error("模块身份路径必须是绝对路径"));
        }
        let canonical = path;
        let application_relative = canonical.strip_prefix(&self.root).ok();
        let dependency_owner = self.graph.as_ref().and_then(|graph| {
            graph
                .packages
                .iter()
                .filter(|(_, dependency)| canonical.starts_with(&dependency.root))
                .max_by_key(|(_, dependency)| dependency.root.components().count())
        });
        if let Some((id, dependency)) = dependency_owner
            && application_relative.is_none_or(|_| {
                dependency.root.components().count() > self.root.components().count()
            })
        {
            let relative = canonical.strip_prefix(&dependency.root).expect("prefix");
            return Ok(format!("pkg:{id}:{}", relative_string(relative)?));
        }
        if let Some(relative) = application_relative {
            return Ok(format!("app:{}", relative_string(relative)?));
        }
        Err(application_error(format!(
            "模块 {} 不属于项目或锁定依赖图",
            canonical.display()
        )))
    }

    fn display_path(&self, path: &Path) -> String {
        self.logical_id(path).unwrap_or_else(|_| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
    }
}

fn compact_debug_sources(chunk: &mut Chunk) {
    let mut referenced: BTreeMap<String, BTreeMap<usize, String>> = BTreeMap::new();
    collect_referenced_lines(chunk, &mut referenced);
    let mut compacted: BTreeMap<String, Rc<SourceFile>> = BTreeMap::new();
    for (name, lines) in referenced {
        let max_line = lines.keys().next_back().copied().unwrap_or(0);
        let mut text = String::new();
        for line_no in 1..=max_line {
            if line_no > 1 {
                text.push('\n');
            }
            if let Some(content) = lines.get(&line_no) {
                text.push_str(content);
            }
        }
        compacted.insert(name.clone(), SourceFile::new(name, text));
    }
    rewrite_chunk_debug_sources(chunk, &compacted);
}

fn collect_referenced_lines(
    chunk: &Chunk,
    referenced: &mut BTreeMap<String, BTreeMap<usize, String>>,
) {
    for span in &chunk.spans {
        record_span_line(span, referenced);
    }
    for function in &chunk.functions {
        record_span_line(&function.span, referenced);
        collect_referenced_lines(&function.chunk, referenced);
    }
    for class in &chunk.classes {
        for method in &class.methods {
            record_span_line(&method.span, referenced);
            collect_referenced_lines(&method.chunk, referenced);
        }
    }
}

fn record_span_line(span: &Span, referenced: &mut BTreeMap<String, BTreeMap<usize, String>>) {
    let line = span.line;
    if line == 0 {
        return;
    }
    let entry = referenced.entry(span.source.name.clone()).or_default();
    entry
        .entry(line)
        .or_insert_with(|| span.source.line(line).unwrap_or("").to_owned());
}

fn rewrite_chunk_debug_sources(chunk: &mut Chunk, compacted: &BTreeMap<String, Rc<SourceFile>>) {
    for span in &mut chunk.spans {
        if let Some(source) = compacted.get(&span.source.name) {
            span.source = source.clone();
        }
    }
    for function in &mut chunk.functions {
        if let Some(source) = compacted.get(&function.span.source.name) {
            function.span.source = source.clone();
        }
        rewrite_chunk_debug_sources(&mut function.chunk, compacted);
    }
    for class in &mut chunk.classes {
        for method in &mut class.methods {
            if let Some(source) = compacted.get(&method.span.source.name) {
                method.span.source = source.clone();
            }
            rewrite_chunk_debug_sources(&mut method.chunk, compacted);
        }
    }
}

fn collect_resources(
    manifest: &Manifest,
    trusted_roots: &package::TrustedPackageRoots,
    canonical_root: &Path,
) -> Result<BTreeMap<String, ApplicationResource>, ApplicationError> {
    let mut files = BTreeMap::new();
    let mut portable_paths = package::PortablePackagePaths::default();
    let mut scanned_entries = 0_usize;
    for resource in &manifest.resources {
        let (path, is_directory) = if resource == Path::new(".") {
            (canonical_root.to_path_buf(), true)
        } else {
            package::package_path_decision(
                resource,
                package::PackagePathPurpose::ManifestReference,
            )
            .map_err(application_path_error)?;
            trusted_roots
                .resolve_existing_path(
                    &canonical_root.join(resource),
                    package::PackagePathPurpose::ManifestReference,
                )
                .map_err(application_path_error)?
                .ok_or_else(|| application_error("资源不属于解析阶段的已打开包根"))?
        };
        collect_resource_files(
            trusted_roots,
            canonical_root,
            &path,
            is_directory,
            &mut files,
            &mut portable_paths,
            &mut scanned_entries,
        )?;
    }
    if let Some(icon) = manifest
        .application
        .as_ref()
        .and_then(|application| application.icon.as_ref())
    {
        package::package_path_decision(icon, package::PackagePathPurpose::ManifestReference)
            .map_err(application_path_error)?;
        let (icon, is_directory) = trusted_roots
            .resolve_existing_path(
                &canonical_root.join(icon),
                package::PackagePathPurpose::ManifestReference,
            )
            .map_err(application_path_error)?
            .ok_or_else(|| application_error("应用图标不属于解析阶段的已打开包根"))?;
        if is_directory {
            return Err(application_error("应用图标必须是普通文件，不能是目录"));
        }
        collect_resource_files(
            trusted_roots,
            canonical_root,
            &icon,
            false,
            &mut files,
            &mut portable_paths,
            &mut scanned_entries,
        )?;
    }
    let mut total = 0_u64;
    let mut resources = BTreeMap::new();
    for (relative, resolved) in files {
        let bytes = package::read_resolved_regular_file_snapshot(
            resolved,
            RESOURCE_MAX_SINGLE_BYTES,
            "资源",
        )
        .map_err(package_error)?;
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| application_error("资源总大小溢出"))?;
        if total > RESOURCE_MAX_BYTES {
            return Err(application_error(format!(
                "资源总大小不得超过 {RESOURCE_MAX_BYTES} 字节"
            )));
        }
        resources.insert(
            relative.clone(),
            ApplicationResource {
                path: relative,
                checksum: format!("{:x}", Sha256::digest(&bytes)),
                bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        );
    }
    Ok(resources)
}

#[allow(clippy::too_many_arguments)]
fn collect_resource_files(
    trusted_roots: &package::TrustedPackageRoots,
    canonical_root: &Path,
    path: &Path,
    is_directory: bool,
    output: &mut BTreeMap<String, package::ResolvedPackageFile>,
    portable_paths: &mut package::PortablePackagePaths,
    scanned_entries: &mut usize,
) -> Result<(), ApplicationError> {
    if !is_directory {
        return insert_resource_file(trusted_roots, canonical_root, path, output, portable_paths);
    }

    let initial_depth = path
        .strip_prefix(canonical_root)
        .map_err(|_| application_error("资源目录越出包根目录"))?
        .components()
        .count();
    if initial_depth > RESOURCE_MAX_DEPTH {
        return Err(application_error(format!(
            "资源目录深度不得超过 {RESOURCE_MAX_DEPTH} 层"
        )));
    }
    let mut pending = vec![(path.to_path_buf(), initial_depth)];
    while let Some((directory, depth)) = pending.pop() {
        let entries = trusted_roots
            .list_existing_directory(&directory, package::PackagePathPurpose::TreeChecksum)
            .map_err(application_path_error)?
            .ok_or_else(|| application_error("资源目录不属于解析阶段的已打开包根"))?;
        *scanned_entries = scanned_entries
            .checked_add(entries.len())
            .filter(|count| *count <= RESOURCE_MAX_SCANNED_ENTRIES)
            .ok_or_else(|| {
                application_error(format!(
                    "资源目录扫描不得超过 {RESOURCE_MAX_SCANNED_ENTRIES} 项"
                ))
            })?;
        for entry in entries.into_iter().rev() {
            let child = directory.join(&entry.name);
            if entry.is_directory {
                let child_depth = depth.saturating_add(1);
                if child_depth > RESOURCE_MAX_DEPTH {
                    return Err(application_error(format!(
                        "资源目录深度不得超过 {RESOURCE_MAX_DEPTH} 层"
                    )));
                }
                pending.push((child, child_depth));
            } else {
                insert_resource_file(
                    trusted_roots,
                    canonical_root,
                    &child,
                    output,
                    portable_paths,
                )?;
            }
        }
    }
    Ok(())
}

fn insert_resource_file(
    trusted_roots: &package::TrustedPackageRoots,
    canonical_root: &Path,
    path: &Path,
    output: &mut BTreeMap<String, package::ResolvedPackageFile>,
    portable_paths: &mut package::PortablePackagePaths,
) -> Result<(), ApplicationError> {
    let resolved = trusted_roots
        .resolve_existing_file(path, package::PackagePathPurpose::TreeChecksum)
        .map_err(application_path_error)?
        .ok_or_else(|| application_error("资源文件不属于解析阶段的已打开包根"))?;
    let relative_path = resolved
        .path()
        .strip_prefix(canonical_root)
        .map_err(|_| application_error("资源文件越出包根目录"))?;
    let relative = package::portable_package_path(relative_path).map_err(application_path_error)?;
    if output.contains_key(&relative) {
        return Ok(());
    }
    if output.len() >= RESOURCE_MAX_ENTRIES {
        return Err(application_error(format!(
            "资源条目不得超过 {RESOURCE_MAX_ENTRIES}"
        )));
    }
    portable_paths
        .insert(relative_path)
        .map_err(application_path_error)?;
    output.insert(relative, resolved);
    Ok(())
}

fn collect_native_modules(
    graph: &ResolutionGraph,
    capabilities: &package::ResolutionCapabilities,
    target: &str,
) -> Result<BTreeMap<String, ApplicationNativeModule>, ApplicationError> {
    let has_native = graph
        .packages
        .values()
        .any(|dependency| dependency.locked.native.is_some());
    if !has_native {
        return Ok(BTreeMap::new());
    }
    if graph.target != target {
        return Err(application_error(format!(
            "锁定依赖目标 {} 与构建目标 {} 不符；含原生扩展的应用须在对应目标平台锁定依赖",
            graph.target, target
        )));
    }
    let mut roots = package::TrustedPackageRoots::new();
    capabilities
        .extend(&mut roots)
        .map_err(application_path_error)?;
    let mut modules = BTreeMap::new();
    let mut total = 0_u64;
    for dependency in graph.packages.values() {
        let Some(artifact) = dependency.locked.native.as_ref() else {
            continue;
        };
        if modules.len() >= package::NATIVE_ARTIFACT_MAX_COUNT {
            return Err(application_error(format!(
                "YXB 原生模块不得超过 {} 个",
                package::NATIVE_ARTIFACT_MAX_COUNT
            )));
        }
        if artifact.target != target || !matches!(artifact.abi, 1 | 2) {
            return Err(application_error(format!(
                "锁定原生制品 {} 的目标或 ABI 无效",
                dependency.locked.name
            )));
        }
        let source = dependency.root.join(&artifact.path);
        let resolved = roots
            .resolve_existing_file(&source, package::PackagePathPurpose::ManifestReference)
            .map_err(application_path_error)?
            .ok_or_else(|| application_error("原生制品不属于解析阶段的 generation"))?;
        let metadata = resolved.metadata().map_err(io_error)?;
        if !metadata.is_file() {
            return Err(application_error(format!(
                "原生制品 {} 必须是普通文件，不能是链接或特殊文件",
                source.display()
            )));
        }
        if metadata.len() != artifact.size || metadata.len() > package::NATIVE_ARTIFACT_MAX_BYTES {
            return Err(application_error(format!(
                "原生制品 {} 大小与锁文件不符或超过上限",
                source.display()
            )));
        }
        let bytes = package::read_resolved_regular_file_snapshot(
            resolved,
            package::NATIVE_ARTIFACT_MAX_BYTES,
            "原生制品",
        )
        .map_err(package_error)?;
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        if checksum != artifact.checksum.to_ascii_lowercase() {
            return Err(application_error(format!(
                "原生制品 {} 摘要与锁文件不符",
                source.display()
            )));
        }
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| application_error("YXB 原生制品总大小溢出"))?;
        if total > package::NATIVE_ARTIFACT_MAX_TOTAL_BYTES {
            return Err(application_error(format!(
                "YXB 原生制品总大小不得超过 {} 字节",
                package::NATIVE_ARTIFACT_MAX_TOTAL_BYTES
            )));
        }
        let file_name = source
            .file_name()
            .ok_or_else(|| application_error("原生制品缺少文件名"))?;
        let file_name =
            package::portable_package_path(Path::new(file_name)).map_err(application_path_error)?;
        let module = ApplicationNativeModule {
            name: dependency.locked.name.clone(),
            abi: artifact.abi,
            target: artifact.target.clone(),
            file: format!("native/{checksum}/{file_name}"),
            checksum,
            size: artifact.size,
            package: dependency.locked.name.clone(),
            package_version: dependency.locked.version.clone(),
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        };
        if modules
            .insert(dependency.locked.name.clone(), module)
            .is_some()
        {
            return Err(application_error(format!(
                "锁定依赖图含多个名为“{}”的原生模块，不能写入 YXB",
                dependency.locked.name
            )));
        }
    }
    Ok(modules)
}

fn collect_licenses(
    manifest: &Manifest,
    graph: &ResolutionGraph,
    capabilities: &package::ResolutionCapabilities,
) -> Result<BTreeMap<String, String>, ApplicationError> {
    let mut licenses = BTreeMap::new();
    if let Some(license) = manifest.license.as_ref() {
        licenses.insert(
            format!("{}@{}", manifest.name, manifest.version),
            license.clone(),
        );
    }
    let mut roots = package::TrustedPackageRoots::new();
    capabilities
        .extend(&mut roots)
        .map_err(application_path_error)?;
    for dependency in graph.packages.values() {
        let dependency_manifest =
            package::load_manifest_from_roots(&roots, &dependency.root).map_err(package_error)?;
        if let Some(license) = dependency_manifest.license {
            licenses.insert(
                format!(
                    "{}@{}",
                    dependency_manifest.name, dependency_manifest.version
                ),
                license,
            );
        }
    }
    Ok(licenses)
}

fn application_metadata(
    application: &package::ApplicationConfig,
) -> Result<ApplicationMetadata, ApplicationError> {
    Ok(ApplicationMetadata {
        kind: application.kind.as_str().into(),
        name: application.name.clone(),
        identifier: application.identifier.clone(),
        version: application.version.to_string(),
        icon: application
            .icon
            .as_ref()
            .map(|path| relative_string(path))
            .transpose()?,
        company: application.company.clone(),
        minimum_system_version: application.minimum_system_version.clone(),
        window: ApplicationWindowMetadata {
            width: application.window.width,
            height: application.window.height,
            minimum_width: application.window.minimum_width,
            minimum_height: application.window.minimum_height,
            maximum_width: application.window.maximum_width,
            maximum_height: application.window.maximum_height,
            resizable: application.window.resizable,
            high_dpi: application.window.high_dpi,
        },
    })
}

pub fn serialize(archive: &ApplicationArchive) -> Result<Vec<u8>, ApplicationError> {
    validate_archive(archive)?;
    let mut bytes = YXB_BINARY_MAGIC.to_vec();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    binary::encode_frame(archive, &mut encoder)?;
    bytes.extend(
        encoder
            .finish()
            .map_err(|error| application_error(format!("不能压缩归档：{error}")))?,
    );
    if bytes.len() as u64 > YXB_MAX_FILE_BYTES {
        return Err(application_error(format!(
            "YXB 压缩制品不得超过 {} MiB",
            YXB_MAX_FILE_BYTES / 1024 / 1024
        )));
    }
    Ok(bytes)
}

pub fn deserialize(bytes: &[u8]) -> Result<ApplicationArchive, ApplicationError> {
    deserialize_with_limits(bytes, YXB_MAX_FILE_BYTES, YXB_MAX_DECODED_BYTES)
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a = 1_u32;
    let mut b = 0_u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn decompress_limited(compressed: &[u8], decoded_limit: u64) -> Result<Vec<u8>, ApplicationError> {
    if compressed.len() < 6 {
        return Err(application_error("归档压缩载荷不完整"));
    }
    let mut decoder = ZlibDecoder::new(compressed);
    let mut payload = Vec::new();
    decoder
        .by_ref()
        .take(decoded_limit + 1)
        .read_to_end(&mut payload)
        .map_err(|error| application_error(format!("归档压缩载荷无效：{error}")))?;
    if payload.len() as u64 > decoded_limit {
        return Err(application_error("YXB 解压后超过大小限制"));
    }
    let expected_adler = u32::from_be_bytes([
        compressed[compressed.len() - 4],
        compressed[compressed.len() - 3],
        compressed[compressed.len() - 2],
        compressed[compressed.len() - 1],
    ]);
    if decoder.total_in() as usize != compressed.len() || adler32(&payload) != expected_adler {
        return Err(application_error("归档压缩载荷被截断或校验不符"));
    }
    Ok(payload)
}

fn deserialize_with_limits(
    bytes: &[u8],
    file_limit: u64,
    decoded_limit: u64,
) -> Result<ApplicationArchive, ApplicationError> {
    if bytes.len() as u64 > file_limit {
        return Err(application_error(format!(
            "YXB 文件不得超过 {} MiB",
            file_limit / 1024 / 1024
        )));
    }
    if let Some(compressed) = bytes.strip_prefix(YXB_BINARY_MAGIC) {
        let payload = decompress_limited(compressed, decoded_limit)?;
        let archive = binary::decode_frame(&payload)?;
        validate_archive_with_checksum(&archive, ChecksumMode::AlreadyVerified)?;
        return Ok(archive);
    }
    let payload = if let Some(compressed) = bytes.strip_prefix(YXB_COMPRESSED_MAGIC) {
        decompress_limited(compressed, decoded_limit)?
    } else if let Some(payload) = bytes.strip_prefix(YXB_MAGIC) {
        if payload.len() as u64 > decoded_limit {
            return Err(application_error("YXB JSON 超过大小限制"));
        }
        payload.to_vec()
    } else {
        return Err(application_error("缺少 YXB 文件头"));
    };
    reject_duplicate_json_keys(&payload)?;
    let header: ArchiveFormatHeader = serde_json::from_slice(&payload)
        .map_err(|error| application_error(format!("归档格式头无效：{error}")))?;
    if header.format_version != u64::from(YXB_FORMAT_VERSION) {
        return Err(unsupported_yxb_format(header.format_version));
    }
    if header.bytecode_format != u64::from(bytecode::BYTECODE_FORMAT_VERSION) {
        return Err(unsupported_yxb_bytecode(
            header.format_version,
            header.bytecode_format,
        ));
    }
    let archive: ApplicationArchive = serde_json::from_slice(&payload)
        .map_err(|error| application_error(format!("归档 JSON 无效：{error}")))?;
    validate_archive_with_checksum(&archive, ChecksumMode::BinaryOrLegacyJson)?;
    Ok(archive)
}

fn reject_duplicate_json_keys(payload: &[u8]) -> Result<(), ApplicationError> {
    use serde::de::{MapAccess, SeqAccess, Visitor};

    struct UniqueJson;
    struct UniqueVisitor;

    impl<'de> Deserialize<'de> for UniqueJson {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(UniqueVisitor)
        }
    }

    impl<'de> Visitor<'de> for UniqueVisitor {
        type Value = UniqueJson;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("无重复对象键的 JSON")
        }

        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_string<E>(self, _: String) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(UniqueJson)
        }

        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            while sequence.next_element::<UniqueJson>()?.is_some() {}
            Ok(UniqueJson)
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut keys = BTreeSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !keys.insert(key.clone()) {
                    return Err(serde::de::Error::custom(format!("JSON 对象键重复：{key}")));
                }
                map.next_value::<UniqueJson>()?;
            }
            Ok(UniqueJson)
        }
    }

    let mut deserializer = serde_json::Deserializer::from_slice(payload);
    UniqueJson::deserialize(&mut deserializer)
        .and_then(|_| deserializer.end())
        .map_err(|error| application_error(format!("归档 JSON 无效：{error}")))
}

#[derive(Clone, Copy)]
enum ChecksumMode {
    BinaryOnly,
    BinaryOrLegacyJson,
    AlreadyVerified,
}

pub fn validate_archive(archive: &ApplicationArchive) -> Result<(), ApplicationError> {
    validate_archive_with_checksum(archive, ChecksumMode::BinaryOnly)
}

fn validate_archive_with_checksum(
    archive: &ApplicationArchive,
    checksum_mode: ChecksumMode,
) -> Result<(), ApplicationError> {
    if archive.format_version != YXB_FORMAT_VERSION {
        return Err(unsupported_yxb_format(u64::from(archive.format_version)));
    }
    if archive.bytecode_format != bytecode::BYTECODE_FORMAT_VERSION {
        return Err(unsupported_yxb_bytecode(
            u64::from(archive.format_version),
            u64::from(archive.bytecode_format),
        ));
    }
    if archive.target.is_empty() || archive.target.len() > 256 {
        return Err(application_error("YXB 目标平台为空或过长"));
    }
    if !matches!(archive.profile.as_str(), "debug" | "release") {
        return Err(application_error("YXB 构建模式只可为 debug 或 release"));
    }
    if archive.runtime_version.len() > 64 || archive.build_commit.len() > 128 {
        return Err(application_error("YXB 构建身份字段过长"));
    }
    if archive.licenses.len() > YXB_MAX_MODULES
        || archive.licenses.iter().any(|(package, license)| {
            package.is_empty()
                || package.len() > 512
                || package.contains(['\0', '\r', '\n'])
                || license.is_empty()
                || license.len() > 512
                || license.contains(['\0', '\r', '\n'])
        })
    {
        return Err(application_error("YXB 许可证索引非法或超过限制"));
    }
    if archive.modules.len() > YXB_MAX_MODULES {
        return Err(application_error(format!(
            "YXB 模块不得超过 {YXB_MAX_MODULES} 个"
        )));
    }
    if !valid_module_id(&archive.entry_module) {
        return Err(application_error("YXB 入口模块 ID 非法"));
    }
    if !archive.modules.contains_key(&archive.entry_module) {
        return Err(application_error("YXB 缺少入口模块"));
    }
    let mut module_ids = BTreeSet::new();
    let mut stats = ArchiveStats::default();
    for (id, module) in &archive.modules {
        if id != &module.id || !valid_module_id(id) || !module_ids.insert(module.id.clone()) {
            return Err(application_error(format!(
                "YXB 模块 ID 非法、重复或与索引不一致：{id}"
            )));
        }
        let module_bytes = binary::module_encoded_size(module)?;
        if module_bytes > YXB_MAX_MODULE_BYTES {
            return Err(application_error(format!(
                "YXB 模块 {id} 超过 {} MiB",
                YXB_MAX_MODULE_BYTES / 1024 / 1024
            )));
        }
        if module.chunk.module_id != ModuleId::archive(id.clone()) {
            return Err(application_error(format!(
                "YXB 模块 {id} 的规范模块身份不一致"
            )));
        }
        bytecode::validate_format(&module.chunk)
            .map_err(|error| application_error(error.to_string()))?;
        validate_chunk(&module.chunk, archive, &mut stats)?;
    }
    if stats.instructions > YXB_MAX_INSTRUCTIONS {
        return Err(application_error(format!(
            "YXB 指令总量不得超过 {YXB_MAX_INSTRUCTIONS}"
        )));
    }
    if stats.functions > YXB_MAX_FUNCTIONS {
        return Err(application_error(format!(
            "YXB 函数总量不得超过 {YXB_MAX_FUNCTIONS}"
        )));
    }
    if stats.classes > YXB_MAX_CLASSES {
        return Err(application_error(format!(
            "YXB 类总量不得超过 {YXB_MAX_CLASSES}"
        )));
    }
    if stats.debug_spans > YXB_MAX_DEBUG_SPANS {
        return Err(application_error(format!(
            "YXB 调试位置总量不得超过 {YXB_MAX_DEBUG_SPANS}"
        )));
    }
    validate_resources(archive)?;
    validate_native_modules(archive)?;
    validate_application_metadata(archive)?;
    match checksum_mode {
        ChecksumMode::AlreadyVerified => {}
        ChecksumMode::BinaryOnly => {
            let actual = archive_checksum(archive)?;
            if archive.content_checksum != actual {
                return Err(application_error(format!(
                    "YXB 内容校验不符：记录 {}，实际 {actual}",
                    archive.content_checksum
                )));
            }
        }
        ChecksumMode::BinaryOrLegacyJson => {
            let actual = archive_checksum(archive)?;
            if archive.content_checksum != actual
                && archive.content_checksum != legacy_json_checksum(archive)?
            {
                return Err(application_error(format!(
                    "YXB 内容校验不符：记录 {}，实际 {actual}",
                    archive.content_checksum
                )));
            }
        }
    }
    Ok(())
}

pub fn decode_native_modules(
    archive: &ApplicationArchive,
) -> Result<Rc<BTreeMap<String, DecodedNativeModule>>, ApplicationError> {
    validate_native_modules(archive).map(Rc::new)
}

fn validate_native_modules(
    archive: &ApplicationArchive,
) -> Result<BTreeMap<String, DecodedNativeModule>, ApplicationError> {
    if archive.native_modules.len() > package::NATIVE_ARTIFACT_MAX_COUNT {
        return Err(application_error(format!(
            "YXB 原生模块不得超过 {} 个",
            package::NATIVE_ARTIFACT_MAX_COUNT
        )));
    }
    if !archive.native_modules.is_empty() && !archive.permissions.native_extensions {
        return Err(application_error(
            "YXB 包含原生模块；应用必须在顶层【权限】中显式申请 原生扩展 = true，图形界面权限不能代替原生加载授权",
        ));
    }
    let mut total = 0_u64;
    let mut decoded = BTreeMap::new();
    for (package_name, module) in &archive.native_modules {
        if package_name != &module.package
            || package_name != &module.name
            || package_name.is_empty()
            || module.package_version.parse::<semver::Version>().is_err()
            || !matches!(module.abi, 1 | 2)
            || module.target != archive.target
            || module.checksum.len() != 64
            || !module.checksum.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(application_error(format!(
                "YXB 原生模块“{package_name}”的锁定元数据无效"
            )));
        }
        let normalized_file = normalize_resource_key(&module.file)?;
        if normalized_file != module.file || !module.file.starts_with("native/") {
            return Err(application_error(format!(
                "YXB 原生模块“{package_name}”路径非法"
            )));
        }
        let max_encoded = package::NATIVE_ARTIFACT_MAX_BYTES.div_ceil(3) * 4 + 4;
        if module.bytes_base64.len() as u64 > max_encoded {
            return Err(application_error(format!(
                "YXB 原生模块“{package_name}”编码体积超过上限"
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&module.bytes_base64)
            .map_err(|error| {
                application_error(format!("YXB 原生模块“{package_name}”编码无效：{error}"))
            })?;
        if bytes.len() as u64 != module.size || module.size > package::NATIVE_ARTIFACT_MAX_BYTES {
            return Err(application_error(format!(
                "YXB 原生模块“{package_name}”大小不符或超过上限"
            )));
        }
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        if checksum != module.checksum.to_ascii_lowercase() {
            return Err(application_error(format!(
                "YXB 原生模块“{package_name}”摘要不符"
            )));
        }
        total = total
            .checked_add(module.size)
            .ok_or_else(|| application_error("YXB 原生模块总大小溢出"))?;
        if total > package::NATIVE_ARTIFACT_MAX_TOTAL_BYTES {
            return Err(application_error(format!(
                "YXB 原生模块总大小不得超过 {} 字节",
                package::NATIVE_ARTIFACT_MAX_TOTAL_BYTES
            )));
        }
        decoded.insert(
            package_name.clone(),
            DecodedNativeModule {
                metadata: module.clone(),
                bytes,
            },
        );
    }
    Ok(decoded)
}

fn validate_application_metadata(archive: &ApplicationArchive) -> Result<(), ApplicationError> {
    let Some(application) = &archive.application else {
        return Ok(());
    };
    if !matches!(application.kind.as_str(), "图形" | "命令行")
        || application.name.trim().is_empty()
        || application.name.chars().count() > 128
        || application.version.parse::<semver::Version>().is_err()
        || !valid_application_identifier(&application.identifier)
    {
        return Err(application_error(
            "YXB 应用元数据中的类型、名称、标识或版本无效",
        ));
    }
    let window = &application.window;
    if !valid_dimension(window.width)
        || !valid_dimension(window.height)
        || !valid_dimension(window.minimum_width)
        || !valid_dimension(window.minimum_height)
        || window
            .maximum_width
            .is_some_and(|value| !valid_dimension(value))
        || window
            .maximum_height
            .is_some_and(|value| !valid_dimension(value))
        || window.minimum_width > window.width
        || window.minimum_height > window.height
        || window
            .maximum_width
            .is_some_and(|value| value < window.width)
        || window
            .maximum_height
            .is_some_and(|value| value < window.height)
    {
        return Err(application_error("YXB 应用窗口尺寸无效"));
    }
    if application.kind == "图形" && !archive.permissions.graphical_interface {
        return Err(application_error("YXB 图形应用未申请图形界面权限"));
    }
    if let Some(icon) = &application.icon {
        let normalized = normalize_resource_key(icon)?;
        if normalized != *icon || !archive.resources.contains_key(icon) {
            return Err(application_error("YXB 应用图标未作为包内资源携带"));
        }
    }
    Ok(())
}

fn valid_dimension(value: u32) -> bool {
    (1..=16_384).contains(&value)
}

fn valid_application_identifier(identifier: &str) -> bool {
    if identifier.len() > 255 || !identifier.is_ascii() {
        return false;
    }
    let labels = identifier.split('.').collect::<Vec<_>>();
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .last()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[derive(Default)]
struct ArchiveStats {
    instructions: usize,
    functions: usize,
    classes: usize,
    debug_spans: usize,
}

fn validate_chunk(
    chunk: &Chunk,
    archive: &ApplicationArchive,
    stats: &mut ArchiveStats,
) -> Result<(), ApplicationError> {
    if chunk.format_version != bytecode::BYTECODE_FORMAT_VERSION {
        return Err(application_error(format!(
            "模块内字节码格式 {} 与运行时 {} 不兼容",
            chunk.format_version,
            bytecode::BYTECODE_FORMAT_VERSION
        )));
    }
    stats.instructions = stats
        .instructions
        .checked_add(chunk.code.len())
        .ok_or_else(|| application_error("YXB 指令总量溢出"))?;
    stats.debug_spans = stats
        .debug_spans
        .checked_add(chunk.spans.len())
        .ok_or_else(|| application_error("YXB 调试位置总量溢出"))?;
    if chunk.code.len() != chunk.spans.len() {
        return Err(application_error("YXB 指令与调试位置数量不一致"));
    }
    for instruction in &chunk.code {
        if let Instruction::Import { path, .. } = instruction {
            if let Some(id) = path.strip_prefix("归档:") {
                if !valid_module_id(id) || !archive.modules.contains_key(id) {
                    return Err(application_error(format!(
                        "YXB 归档导入指向不存在或非法模块：{id}"
                    )));
                }
            } else if !path.starts_with("标准:") {
                return Err(application_error(format!(
                    "YXB 归档只可导入内部模块或标准库：{path}"
                )));
            }
        }
    }
    stats.functions = stats
        .functions
        .checked_add(chunk.functions.len())
        .ok_or_else(|| application_error("YXB 函数总量溢出"))?;
    stats.classes = stats
        .classes
        .checked_add(chunk.classes.len())
        .ok_or_else(|| application_error("YXB 类总量溢出"))?;
    stats.debug_spans = stats
        .debug_spans
        .checked_add(chunk.functions.len())
        .and_then(|count| {
            count.checked_add(
                chunk
                    .classes
                    .iter()
                    .map(|class| class.methods.len())
                    .sum::<usize>(),
            )
        })
        .ok_or_else(|| application_error("YXB 调试位置总量溢出"))?;
    for function in &chunk.functions {
        validate_chunk(&function.chunk, archive, stats)?;
    }
    for class in &chunk.classes {
        stats.functions = stats
            .functions
            .checked_add(class.methods.len())
            .ok_or_else(|| application_error("YXB 函数总量溢出"))?;
        for method in &class.methods {
            validate_chunk(&method.chunk, archive, stats)?;
        }
    }
    Ok(())
}

fn valid_module_id(id: &str) -> bool {
    if id.is_empty()
        || id.len() > 1_024
        || id.contains(['\\', '\0'])
        || !(id.starts_with("app:") || id.starts_with("pkg:"))
    {
        return false;
    }
    let path = id.rsplit_once(':').map_or(id, |(_, path)| path);
    !path.is_empty()
        && !Path::new(path).is_absolute()
        && path
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
}

fn archive_checksum(archive: &ApplicationArchive) -> Result<String, ApplicationError> {
    binary::body_checksum(archive)
}

fn legacy_json_checksum(archive: &ApplicationArchive) -> Result<String, ApplicationError> {
    let mut unsigned = archive.clone();
    unsigned.content_checksum.clear();
    let mut writer = DigestWriter(Sha256::new());
    serde_json::to_writer(&mut writer, &unsigned)
        .map_err(|error| application_error(format!("不能计算归档校验：{error}")))?;
    Ok(format!("{:x}", writer.0.finalize()))
}

struct DigestWriter(Sha256);

impl Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn write_archive(
    archive: &ApplicationArchive,
    output: impl AsRef<Path>,
) -> Result<(), ApplicationError> {
    let bytes = serialize(archive)?;
    let output = output.as_ref();
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    fs::write(output, bytes).map_err(io_error)
}

pub fn read_archive(path: impl AsRef<Path>) -> Result<ApplicationArchive, ApplicationError> {
    let bytes = read_limited_file(path.as_ref(), YXB_MAX_FILE_BYTES, "YXB 文件")?;
    deserialize(&bytes)
}

pub fn validate_runtime_binary(
    runtime: impl AsRef<Path>,
    target: &str,
) -> Result<(), ApplicationError> {
    let runtime = runtime.as_ref();
    let metadata = fs::metadata(runtime).map_err(|error| {
        application_error(format!("不能检查运行时 {}：{error}", runtime.display()))
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(application_error(format!(
            "运行时 {} 必须是非空普通文件",
            runtime.display()
        )));
    }
    let bytes = fs::read(runtime).map_err(io_error)?;
    if bytes.ends_with(STANDALONE_MAGIC) {
        return Err(application_error(
            "运行时已包含嵌入的 YXB 载荷，不能再次作为基础运行时打包",
        ));
    }
    let Some(architecture) = target.split('-').next() else {
        return Err(application_error("目标三元组缺少架构"));
    };
    let valid = if target.contains("windows") {
        pe_machine(&bytes).is_some_and(|machine| {
            matches!(
                (architecture, machine),
                ("x86_64", 0x8664) | ("aarch64", 0xaa64)
            )
        })
    } else if target.contains("linux") {
        bytes.starts_with(b"\x7fELF")
            && bytes.get(4) == Some(&2)
            && bytes.get(5) == Some(&1)
            && bytes.get(18..20).is_some_and(|machine| {
                let machine = u16::from_le_bytes([machine[0], machine[1]]);
                matches!((architecture, machine), ("x86_64", 62) | ("aarch64", 183))
            })
    } else if target.contains("apple-darwin") {
        macho_has_architecture(&bytes, architecture)
    } else {
        true
    };
    if !valid {
        return Err(application_error(format!(
            "运行时 {} 的二进制格式或架构与目标 {target} 不符",
            runtime.display()
        )));
    }
    Ok(())
}

fn pe_machine(bytes: &[u8]) -> Option<u16> {
    if !bytes.starts_with(b"MZ") || bytes.len() < 0x40 {
        return None;
    }
    let offset = u32::from_le_bytes(bytes.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if bytes.get(offset..offset + 4)? != b"PE\0\0" {
        return None;
    }
    let machine = bytes.get(offset + 4..offset + 6)?;
    Some(u16::from_le_bytes([machine[0], machine[1]]))
}

fn macho_has_architecture(bytes: &[u8], architecture: &str) -> bool {
    let expected = match architecture {
        "x86_64" => 0x0100_0007_u32,
        "aarch64" => 0x0100_000c_u32,
        _ => return false,
    };
    if bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) {
        return bytes
            .get(4..8)
            .is_some_and(|value| u32::from_le_bytes(value.try_into().unwrap()) == expected);
    }
    if bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) || bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbf])
    {
        let is_64 = bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbf]);
        let count = bytes
            .get(4..8)
            .map(|value| u32::from_be_bytes(value.try_into().unwrap()) as usize)
            .unwrap_or(0);
        if count > 64 {
            return false;
        }
        let entry_size = if is_64 { 32 } else { 20 };
        return (0..count).any(|index| {
            let offset = 8 + index * entry_size;
            bytes
                .get(offset..offset + 4)
                .is_some_and(|value| u32::from_be_bytes(value.try_into().unwrap()) == expected)
        });
    }
    false
}

#[cfg(target_os = "macos")]
fn macho64_has_code_signature(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) || bytes.len() < 32 {
        return false;
    }
    let ncmds = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    let mut offset = 32usize;
    for _ in 0..ncmds {
        if offset + 8 > bytes.len() {
            break;
        }
        let cmd = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let cmdsize =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if cmd == 0x1d {
            return true;
        }
        if cmdsize < 8 || offset + cmdsize > bytes.len() {
            break;
        }
        offset += cmdsize;
    }
    false
}

#[cfg(target_os = "macos")]
fn ensure_macos_base_runtime_signed(
    bytes: Vec<u8>,
    temp_dir: &Path,
) -> Result<Vec<u8>, ApplicationError> {
    if !bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) || macho64_has_code_signature(&bytes) {
        return Ok(bytes);
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let sign_path = temp_dir.join(format!(".yanxu-sign-{}-{nonce}", std::process::id()));
    fs::write(&sign_path, &bytes).map_err(io_error)?;
    let status = std::process::Command::new("codesign")
        .args(["-s", "-", "--force"])
        .arg(&sign_path)
        .status();
    let result = match status {
        Ok(status) if status.success() => fs::read(&sign_path).map_err(io_error),
        _ => Ok(bytes),
    };
    let _ = fs::remove_file(&sign_path);
    result
}

pub fn write_standalone(
    runtime: impl AsRef<Path>,
    archive: &ApplicationArchive,
    output: impl AsRef<Path>,
) -> Result<(), ApplicationError> {
    let runtime = runtime.as_ref();
    let mut bytes = fs::read(runtime).map_err(io_error)?;
    if bytes.ends_with(STANDALONE_MAGIC) {
        return Err(application_error(
            "运行时已包含嵌入的 YXB 载荷，不能再次作为基础运行时打包",
        ));
    }
    let output = output.as_ref();
    let parent = output
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(io_error)?;
    #[cfg(target_os = "macos")]
    {
        bytes = ensure_macos_base_runtime_signed(bytes, parent)?;
    }
    let application = serialize(archive)?;
    bytes.extend_from_slice(&application);
    bytes.extend_from_slice(&(application.len() as u64).to_le_bytes());
    bytes.extend_from_slice(STANDALONE_MAGIC);

    // 写入同目录临时文件后原子重命名，确保 macOS Apple Silicon 每次重建都获得新 inode，
    // 避免覆盖旧文件触发 amfid vnode 签名缓存失效（SIGKILL）。
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let file_name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("yanxu-standalone");
    let temp_output = parent.join(format!(".{file_name}.tmp-{}-{nonce}", std::process::id()));
    fs::write(&temp_output, bytes).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut mode = fs::metadata(runtime)
            .map_err(io_error)?
            .permissions()
            .mode();
        if !archive.target.contains("windows") {
            mode |= 0o755;
        }
        if let Err(error) = fs::set_permissions(&temp_output, fs::Permissions::from_mode(mode)) {
            let _ = fs::remove_file(&temp_output);
            return Err(io_error(error));
        }
    }
    #[cfg(windows)]
    {
        if output.exists() {
            let _ = fs::remove_file(output);
        }
    }
    if let Err(error) = fs::rename(&temp_output, output) {
        let _ = fs::remove_file(&temp_output);
        return Err(io_error(error));
    }
    Ok(())
}

pub fn read_embedded(
    path: impl AsRef<Path>,
) -> Result<Option<ApplicationArchive>, ApplicationError> {
    let mut file = fs::File::open(path.as_ref()).map_err(io_error)?;
    let footer = STANDALONE_MAGIC.len() + std::mem::size_of::<u64>();
    let file_length = file.metadata().map_err(io_error)?.len();
    if file_length < footer as u64 {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-(footer as i64)))
        .map_err(io_error)?;
    let mut length_bytes = [0_u8; 8];
    file.read_exact(&mut length_bytes).map_err(io_error)?;
    let mut magic = [0_u8; STANDALONE_MAGIC.len()];
    file.read_exact(&mut magic).map_err(io_error)?;
    if &magic != STANDALONE_MAGIC {
        return Ok(None);
    }
    let length = u64::from_le_bytes(length_bytes);
    let payload_end = file_length - footer as u64;
    if length > payload_end || length > YXB_MAX_FILE_BYTES {
        return Err(application_error("独立制品中的 YXB 长度越界"));
    }
    file.seek(SeekFrom::Start(payload_end - length))
        .map_err(io_error)?;
    let mut bytes = vec![0_u8; length as usize];
    file.read_exact(&mut bytes).map_err(io_error)?;
    deserialize(&bytes).map(Some)
}

pub fn decode_resources(
    archive: &ApplicationArchive,
) -> Result<Rc<BTreeMap<String, Vec<u8>>>, ApplicationError> {
    validate_resources(archive).map(Rc::new)
}

fn validate_resources(
    archive: &ApplicationArchive,
) -> Result<BTreeMap<String, Vec<u8>>, ApplicationError> {
    if archive.resources.len() > RESOURCE_MAX_ENTRIES {
        return Err(application_error(format!(
            "YXB 资源不得超过 {RESOURCE_MAX_ENTRIES} 项"
        )));
    }
    let max_encoded = RESOURCE_MAX_SINGLE_BYTES.div_ceil(3) * 4 + 4;
    let mut total = 0_u64;
    let mut paths = package::PortablePackagePaths::default();
    let mut decoded = BTreeMap::new();
    for (path, resource) in &archive.resources {
        let normalized = normalize_resource_key(path)?;
        if normalized != *path || resource.path != *path {
            return Err(application_error(format!(
                "资源路径非法、重复或与索引不一致：{path}"
            )));
        }
        paths
            .insert(Path::new(&resource.path))
            .map_err(application_path_error)?;
        if resource.bytes_base64.len() as u64 > max_encoded {
            return Err(application_error(format!(
                "资源 {path} 的编码体积超过单项限制"
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&resource.bytes_base64)
            .map_err(|error| application_error(format!("资源 {path} 编码无效：{error}")))?;
        if bytes.len() as u64 > RESOURCE_MAX_SINGLE_BYTES {
            return Err(application_error(format!(
                "资源 {path} 解码后超过 {} MiB",
                RESOURCE_MAX_SINGLE_BYTES / 1024 / 1024
            )));
        }
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| application_error("资源总大小溢出"))?;
        if total > RESOURCE_MAX_BYTES {
            return Err(application_error(format!(
                "资源总大小不得超过 {} MiB",
                RESOURCE_MAX_BYTES / 1024 / 1024
            )));
        }
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        if resource.checksum.len() != 64
            || !resource
                .checksum
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || checksum != resource.checksum.to_ascii_lowercase()
        {
            return Err(application_error(format!("资源 {path} 校验不符")));
        }
        decoded.insert(path.clone(), bytes);
    }
    Ok(decoded)
}

fn read_limited_file(path: &Path, limit: u64, kind: &str) -> Result<Vec<u8>, ApplicationError> {
    let canonical = fs::canonicalize(path).map_err(io_error)?;
    package::read_stable_regular_file_snapshot(&canonical, limit).map_err(|error| {
        application_error(format!("不能读取{kind}“{}”：{error}", canonical.display()))
    })
}

pub fn resolve_declared_resource(
    package_root: Option<&Path>,
    requested: &str,
) -> Result<PathBuf, ApplicationError> {
    let root = package_root.ok_or_else(|| application_error("当前程序不属于包，不能读取包资源"))?;
    let manifest = package::discover(root)
        .map_err(package_error)?
        .ok_or_else(|| application_error("未找到包清单"))?;
    let (relative, package_root_request) = declared_resource_request(&manifest, requested)?;
    let root = fs::canonicalize(&manifest.root).map_err(io_error)?;
    let path = if package_root_request {
        root.clone()
    } else {
        package::resolve_existing_package_path(
            &root,
            &relative,
            package::PackagePathPurpose::ManifestReference,
        )
        .map_err(application_path_error)?
    };
    let requested_metadata = fs::symlink_metadata(&path).map_err(io_error)?;
    if requested_metadata.file_type().is_symlink() {
        return Err(application_error("资源路径不得为符号链接"));
    }
    if !requested_metadata.is_file() && !requested_metadata.is_dir() {
        return Err(application_error("资源路径必须是普通文件或真实目录"));
    }
    if !path.starts_with(&root) {
        return Err(application_error("资源路径越出包根"));
    }
    let canonical_relative = path
        .strip_prefix(&root)
        .map_err(|_| application_error("资源路径越出包根"))?;
    if !canonical_relative.as_os_str().is_empty() {
        package::package_path_decision(
            canonical_relative,
            package::PackagePathPurpose::ManifestReference,
        )
        .map_err(application_path_error)?;
    }
    let requested_key = if package_root_request {
        String::new()
    } else {
        package::portable_package_path(&relative).map_err(application_path_error)?
    };
    let canonical_key = if canonical_relative.as_os_str().is_empty() {
        String::new()
    } else {
        package::portable_package_path(canonical_relative).map_err(application_path_error)?
    };
    if requested_key != canonical_key {
        return Err(application_error(
            "资源路径经文件系统解析后改变了身份，拒绝符号链接或目录重定向",
        ));
    }
    Ok(path)
}

pub(crate) fn read_declared_resource_snapshot(
    package_root: Option<&Path>,
    trusted_roots: &package::TrustedPackageRoots,
    requested: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, ApplicationError> {
    let path = opened_declared_resource_path(package_root, trusted_roots, requested, "读取")?;
    let resolved = trusted_roots
        .resolve_existing_file(&path, package::PackagePathPurpose::ManifestReference)
        .map_err(application_path_error)?
        .ok_or_else(|| application_error("资源不属于已打开的包根"))?;
    package::read_resolved_regular_file_snapshot(resolved, max_bytes, "资源").map_err(package_error)
}

pub(crate) fn list_declared_resource_directory(
    package_root: Option<&Path>,
    trusted_roots: &package::TrustedPackageRoots,
    requested: &str,
) -> Result<Vec<String>, ApplicationError> {
    let directory = opened_declared_resource_path(package_root, trusted_roots, requested, "列出")?;
    let entries = trusted_roots
        .list_existing_directory(&directory, package::PackagePathPurpose::TreeChecksum)
        .map_err(application_path_error)?
        .ok_or_else(|| application_error("资源目录不属于已打开的包根"))?;
    Ok(entries.into_iter().map(|entry| entry.name).collect())
}

fn opened_declared_resource_path(
    package_root: Option<&Path>,
    trusted_roots: &package::TrustedPackageRoots,
    requested: &str,
    operation: &str,
) -> Result<PathBuf, ApplicationError> {
    let package_root = package_root
        .ok_or_else(|| application_error(format!("当前程序不属于包，不能{operation}包资源")))?;
    let root = trusted_roots
        .matching_root(package_root)
        .ok_or_else(|| application_error("当前包根不属于执行阶段的已打开根能力"))?
        .to_path_buf();
    let manifest =
        package::load_manifest_from_roots(trusted_roots, &root).map_err(package_error)?;
    let (relative, package_root_request) = declared_resource_request(&manifest, requested)?;
    Ok(if package_root_request {
        root
    } else {
        root.join(relative)
    })
}

fn declared_resource_request(
    manifest: &Manifest,
    requested: &str,
) -> Result<(PathBuf, bool), ApplicationError> {
    package::validate_portable_path_text(requested).map_err(application_path_error)?;
    let relative = PathBuf::from(requested);
    if relative.as_os_str().is_empty()
        || relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(application_error("资源路径须为包内非空相对路径"));
    }
    let package_root_request = relative
        .components()
        .all(|component| matches!(component, Component::CurDir));
    let requested_key = if package_root_request {
        String::new()
    } else {
        package::package_path_decision(&relative, package::PackagePathPurpose::ManifestReference)
            .map_err(application_path_error)?;
        package::portable_package_path(&relative).map_err(application_path_error)?
    };
    let mut declared = false;
    for resource in &manifest.resources {
        let resource_key = if resource == Path::new(".") {
            String::new()
        } else {
            package::package_path_decision(
                resource,
                package::PackagePathPurpose::ManifestReference,
            )
            .map_err(application_path_error)?;
            package::portable_package_path(resource).map_err(application_path_error)?
        };
        if resource_key.is_empty()
            || requested_key == resource_key
            || requested_key
                .strip_prefix(&resource_key)
                .is_some_and(|suffix| suffix.starts_with('/'))
        {
            declared = true;
            break;
        }
    }
    if !declared {
        return Err(application_error(format!(
            "资源“{requested}”未在【资源】中声明"
        )));
    }
    Ok((relative, package_root_request))
}

pub fn normalize_resource_key(requested: &str) -> Result<String, ApplicationError> {
    package::validate_portable_path_text(requested).map_err(application_path_error)?;
    if requested.contains('\0') {
        return Err(application_error("资源路径不得包含空字符"));
    }
    let path = Path::new(requested);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::CurDir
                    | Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_)
            )
        })
    {
        return Err(application_error("资源路径须为包内非空相对路径"));
    }
    package::package_path_decision(path, package::PackagePathPurpose::ManifestReference)
        .map_err(application_path_error)?;
    package::portable_package_path(path).map_err(application_path_error)
}

pub(crate) fn normalize_resource_directory_key(
    requested: &str,
) -> Result<String, ApplicationError> {
    package::validate_portable_path_text(requested).map_err(application_path_error)?;
    let path = Path::new(requested);
    if !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::CurDir))
    {
        Ok(String::new())
    } else {
        normalize_resource_key(requested)
    }
}

fn checksum_file(path: &Path) -> Result<String, ApplicationError> {
    fs::read(path)
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
        .map_err(io_error)
}

fn relative_string(path: &Path) -> Result<String, ApplicationError> {
    package::portable_package_path(path).map_err(application_path_error)
}

fn package_error(error: package::ManifestError) -> ApplicationError {
    if error.code() == "PACKAGE000" {
        application_error(error.to_string())
    } else {
        application_coded_error(
            error.code(),
            format!("{}：{}", error.path.display(), error.diagnostic_message()),
        )
    }
}

fn io_error(error: std::io::Error) -> ApplicationError {
    application_error(error.to_string())
}

fn application_error(message: impl Into<String>) -> ApplicationError {
    ApplicationError {
        message: message.into(),
    }
}

fn application_coded_error(code: &'static str, message: impl Into<String>) -> ApplicationError {
    if code == "APP000" {
        application_error(message)
    } else {
        ApplicationError {
            message: format!("[{code}] {}", message.into()),
        }
    }
}

fn application_path_error(error: package::PackagePathError) -> ApplicationError {
    application_coded_error(error.code, error.diagnostic_message())
}

fn unsupported_yxb_format(detected: u64) -> ApplicationError {
    application_coded_error(
        YXB_FORMAT_UNSUPPORTED_CODE,
        format!(
            "检测到 YXB 格式 {detected}；当前支持 YXB 格式 {YXB_FORMAT_VERSION}；安全自动迁移：否。请使用支持该制品的言序导出源码，再执行：yanxu compile <源码或项目> -o <新制品.yxb> --release"
        ),
    )
}

fn unsupported_yxb_bytecode(yxb_format: u64, bytecode_format: u64) -> ApplicationError {
    application_coded_error(
        YXB_BYTECODE_UNSUPPORTED_CODE,
        format!(
            "检测到 YXB 格式 {yxb_format}、字节码格式 {bytecode_format}；当前支持 YXB 格式 {YXB_FORMAT_VERSION}、字节码格式 {}；安全自动迁移：否。格式 {bytecode_format} 不含当前运行时要求的完整模块与类型身份，请从原源码或项目重新构建：yanxu compile <源码或项目> -o <新制品.yxb> --release",
            bytecode::BYTECODE_FORMAT_VERSION
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_root(label: &str) -> PathBuf {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "yanxu-{label}-{}-{sequence}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn compile_test_application(source: &str, permissions: &str) -> (PathBuf, ApplicationArchive) {
        let root = temporary_root("application-security");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            format!(
                "[包]\n格式=2\n名称='安全应用'\n版本='0.1.0'\n言序='>=1.1.5'\n入口='src/主.yx'\n[权限]\n{permissions}\n[导出]\n默认='src/主.yx'\n"
            ),
        )
        .unwrap();
        fs::write(root.join("src/主.yx"), source).unwrap();
        let archive = compile_application(&root, "release").unwrap();
        (root, archive)
    }

    #[test]
    fn yxb_is_deterministic_and_rejects_tampering() {
        let root = temporary_root("yxb");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='应用'\n版本='0.1.0'\n言序='>=1.1.5'\n入口='src/主.yx'\n[导出]\n默认='src/主.yx'\n[资源]\n目录=['assets']\n",
        )
        .unwrap();
        fs::write(
            root.join("src/模块.yx"),
            "公 定 答：数 为 42；\n公 定 最大安全整数：数 为 9007199254740991；\n公 类 项目 则 终\n",
        )
        .unwrap();
        fs::write(
            root.join("src/主.yx"),
            "引「模块.yx」为 模块；引「标准:资源」为 资源；\n言 模块.答；言 模块.最大安全整数；言 长度（资源.读取字节（「assets/图.bin」））；言 资源.目录（「assets」）；\n",
        )
        .unwrap();
        fs::write(root.join("assets/图.bin"), [0, 255, 128]).unwrap();
        let first = compile_application(&root, "release").unwrap();
        let second = compile_application(&root, "release").unwrap();
        let bytes = serialize(&first).unwrap();
        assert_eq!(bytes, serialize(&second).unwrap());
        assert!(bytes.starts_with(YXB_BINARY_MAGIC));
        assert!(bytes.len() < serde_json::to_vec(&first).unwrap().len());
        assert_eq!(first.modules.len(), 2);
        assert_eq!(first.resources.len(), 1);
        for (id, module) in &first.modules {
            assert_eq!(module.chunk.module_id, ModuleId::archive(id.clone()));
        }
        let module = &first.modules["app:src/模块.yx"];
        assert_eq!(
            module.chunk.classes[0].type_id.module,
            module.chunk.module_id
        );
        assert!(
            !serde_json::to_string(module)
                .unwrap()
                .contains(&root.display().to_string())
        );
        let decoded = deserialize(&bytes).unwrap();
        assert_eq!(decoded.content_checksum, first.content_checksum);
        let mut legacy = YXB_MAGIC.to_vec();
        legacy.extend(serde_json::to_vec(&first).unwrap());
        assert_eq!(
            deserialize(&legacy).unwrap().content_checksum,
            first.content_checksum
        );
        // Verify legacy v1.2/v1.3 JSON-checksummed YXB-1Z archives remain readable
        let mut legacy_json_archive = first.clone();
        legacy_json_archive.content_checksum = legacy_json_checksum(&legacy_json_archive).unwrap();
        let mut legacy_z = YXB_COMPRESSED_MAGIC.to_vec();
        let mut zenc = ZlibEncoder::new(Vec::new(), Compression::fast());
        serde_json::to_writer(&mut zenc, &legacy_json_archive).unwrap();
        legacy_z.extend(zenc.finish().unwrap());
        assert_eq!(
            deserialize(&legacy_z).unwrap().content_checksum,
            legacy_json_archive.content_checksum
        );
        fs::remove_dir_all(&root).unwrap();
        let mut vm = crate::vm::Vm::silent();
        vm.execute_application(&decoded).unwrap();
        assert_eq!(
            vm.take_output(),
            vec!["42", "9007199254740991", "3", "【图.bin】"]
        );
        let mut tampered = decoded;
        tampered.package.name = "篡改".into();
        assert!(serialize(&tampered).is_err());
    }

    #[test]
    fn compact_binary_yxb_eliminates_quadratic_spans_and_rejects_corrupt_frames() {
        let mut source = String::new();
        for i in 0..400 {
            source.push_str(&format!("// 注释行 {i}\n"));
            source.push_str(&format!("定 甲{i}：数 为 {i}；\n"));
        }
        source.push_str("言 甲399；\n");
        let (root, archive) = compile_test_application(&source, "");
        fs::remove_dir_all(&root).unwrap();

        let module = &archive.modules[&archive.entry_module];
        // All spans in the module must share ONE compacted SourceFile (O(L) total bytes, not O(L^2))
        let first_src = &module.chunk.spans[0].source;
        assert!(
            module
                .chunk
                .spans
                .iter()
                .all(|span| Rc::ptr_eq(&span.source, first_src)),
            "all spans in a module should share one compacted SourceFile"
        );
        // Comments must be stripped while line numbers remain exact
        assert!(!first_src.text.contains("注释行"));
        assert_eq!(first_src.line(801), Some("言 甲399；"));

        let binary_bytes = serialize(&archive).unwrap();
        let mut json_z = YXB_COMPRESSED_MAGIC.to_vec();
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        serde_json::to_writer(&mut enc, &archive).unwrap();
        json_z.extend(enc.finish().unwrap());
        assert!(
            binary_bytes.len() < json_z.len(),
            "compact binary YXB ({}) should be smaller than zlib JSON ({})",
            binary_bytes.len(),
            json_z.len()
        );

        let decoded = deserialize(&binary_bytes).unwrap();
        assert_eq!(decoded.content_checksum, archive.content_checksum);
        let decoded_mod = &decoded.modules[&decoded.entry_module];
        assert_eq!(
            decoded_mod.chunk.spans[0].source.line(801),
            Some("言 甲399；")
        );
        let mut vm = crate::vm::Vm::silent();
        vm.execute_application(&decoded).unwrap();
        assert_eq!(vm.take_output(), vec!["399"]);

        // Truncated binary frame must fail closed
        assert!(deserialize(&binary_bytes[..binary_bytes.len() - 4]).is_err());
        // Single flipped byte in compressed binary payload must fail closed
        let mut flipped = binary_bytes.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0xff;
        assert!(deserialize(&flipped).is_err());
    }

    #[test]
    fn source_resources_use_the_same_reserved_path_policy_as_yxb() {
        let root = temporary_root("resource-path-policy");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("assets/build")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='资源边界'\n版本='0.1.0'\n入口='src/主.yx'\n[资源]\n目录=['assets']\n",
        )
        .unwrap();
        fs::write(root.join("src/主.yx"), "言 1；\n").unwrap();
        fs::write(root.join("assets/可见.txt"), "visible\n").unwrap();
        fs::write(root.join("assets/build/隐藏.txt"), "hidden\n").unwrap();

        let archive = compile_application(&root, "release").unwrap();
        assert!(archive.resources.contains_key("assets/可见.txt"));
        assert!(!archive.resources.contains_key("assets/build/隐藏.txt"));
        let mut roots = package::TrustedPackageRoots::default();
        roots.insert(&root).unwrap();
        let listed = list_declared_resource_directory(Some(&root), &roots, "assets").unwrap();
        assert_eq!(listed, ["可见.txt"]);

        let error = resolve_declared_resource(Some(&root), "assets/build/隐藏.txt").unwrap_err();
        assert_eq!(error.code(), package::PACKAGE_PATH_RESERVED_CODE);
        let error = normalize_resource_key(r"assets\可见.txt").unwrap_err();
        assert_eq!(error.code(), package::PACKAGE_PATH_NON_PORTABLE_CODE);

        fs::remove_dir_all(root.join("assets/build")).unwrap();
        fs::create_dir_all(root.join("assets/Build")).unwrap();
        fs::write(root.join("assets/Build/别名.txt"), "alias\n").unwrap();
        let error = compile_application(&root, "release").unwrap_err();
        assert_eq!(error.code(), package::PACKAGE_PATH_NON_PORTABLE_CODE);
        let error = list_declared_resource_directory(Some(&root), &roots, "assets").unwrap_err();
        assert_eq!(error.code(), package::PACKAGE_PATH_NON_PORTABLE_CODE);
        drop(roots);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(all(unix, not(target_os = "wasi")))]
    #[test]
    fn source_resource_reads_and_listings_stay_bound_to_the_open_package_root() {
        let root = temporary_root("resource-open-root");
        let original = root.with_extension("original");
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='资源根句柄'\n版本='1.0.0'\n入口='主.yx'\n[资源]\n目录=['assets']\n",
        )
        .unwrap();
        fs::write(root.join("主.yx"), "言 1；\n").unwrap();
        fs::write(root.join("assets/data.txt"), "trusted\n").unwrap();
        let mut roots = package::TrustedPackageRoots::default();
        roots.insert(&root).unwrap();

        fs::rename(&root, &original).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='资源根句柄'\n版本='1.0.0'\n入口='主.yx'\n[资源]\n目录=['assets']\n",
        )
        .unwrap();
        fs::write(root.join("主.yx"), "言 2；\n").unwrap();
        fs::write(root.join("assets/data.txt"), "replacement\n").unwrap();
        fs::write(root.join("assets/extra.txt"), "extra\n").unwrap();

        let bytes =
            read_declared_resource_snapshot(Some(&root), &roots, "assets/data.txt", 1024).unwrap();
        assert_eq!(bytes, b"trusted\n");
        assert_eq!(
            list_declared_resource_directory(Some(&root), &roots, "assets").unwrap(),
            ["data.txt"]
        );

        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(original).unwrap();
    }

    #[test]
    fn unicode_equivalent_manifest_entry_and_resources_compile_to_portable_keys() {
        let root = temporary_root("unicode-equivalent-manifest-paths");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("assets/é")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='规范路径应用'\n版本='0.1.0'\n入口='src/e\u{301}.yx'\n[导出]\n默认='src/e\u{301}.yx'\n[资源]\n目录=['assets/e\u{301}']\n",
        )
        .unwrap();
        fs::write(root.join("src/é.yx"), "言 1；\n").unwrap();
        fs::write(root.join("assets/é/data.txt"), "resource\n").unwrap();

        let archive = compile_application(&root, "release").unwrap();
        assert_eq!(archive.entry_module, "app:src/é.yx");
        assert!(archive.resources.contains_key("assets/é/data.txt"));
        assert_eq!(
            resolve_declared_resource(Some(&root), "assets/e\u{301}/data.txt").unwrap(),
            fs::canonicalize(root.join("assets/é/data.txt")).unwrap()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn declared_resource_rejects_unix_socket_before_reading() {
        use std::os::unix::net::UnixListener;

        let root = PathBuf::from("/tmp").join(format!(
            "yx-resource-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='特殊资源'\n版本='0.1.0'\n入口='src/主.yx'\n[资源]\n目录=['assets']\n",
        )
        .unwrap();
        fs::write(root.join("src/主.yx"), "言 1；\n").unwrap();
        let socket_path = root.join("assets/服务.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();

        let error = resolve_declared_resource(Some(&root), "assets/服务.sock").unwrap_err();
        assert!(error.to_string().contains("普通文件或真实目录"), "{error}");

        drop(listener);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn application_imports_reject_raw_backslashes_before_path_parsing() {
        let root = temporary_root("raw-backslash-import");
        fs::create_dir_all(root.join("src/子")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='反斜杠导入'\n版本='0.1.0'\n入口='src/主.yx'\n",
        )
        .unwrap();
        fs::write(
            root.join("src/主.yx"),
            "引「子\\\\模块.yx」为 模块；言 模块.值；\n",
        )
        .unwrap();
        fs::write(root.join("src/子/模块.yx"), "公 定 值：数 为 1；\n").unwrap();
        let error = compile_application(&root, "release").unwrap_err();
        assert_eq!(error.code(), package::PACKAGE_PATH_NON_PORTABLE_CODE);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn package_root_resource_declaration_remains_accepted() {
        let root = temporary_root("root-resource-compatibility");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("build")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='根资源兼容'\n版本='0.1.0'\n入口='src/主.yx'\n[资源]\n目录=['.']\n",
        )
        .unwrap();
        fs::write(root.join("src/主.yx"), "言 1；\n").unwrap();
        fs::write(root.join("build/隐藏.txt"), "hidden\n").unwrap();
        let archive = compile_application(&root, "release").unwrap();
        assert!(archive.resources.contains_key("src/主.yx"));
        assert!(!archive.resources.contains_key("build/隐藏.txt"));
        assert!(!archive.resources.contains_key(package::LOCK_NAME));
        let mut roots = package::TrustedPackageRoots::default();
        roots.insert(&root).unwrap();
        let listed = list_declared_resource_directory(Some(&root), &roots, ".").unwrap();
        assert!(!listed.iter().any(|name| name == package::LOCK_NAME));
        assert!(!listed.iter().any(|name| name == "build"));
        drop(roots);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn application_entry_cannot_cross_into_an_undeclared_nested_package() {
        let root = temporary_root("nested-entry-boundary");
        let nested = root.join("packages/nested");
        fs::create_dir_all(nested.join("src")).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='外层应用'\n版本='0.1.0'\n入口='packages/nested/src/主.yx'\n",
        )
        .unwrap();
        fs::write(
            nested.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='内层包'\n版本='0.1.0'\n入口='src/主.yx'\n",
        )
        .unwrap();
        fs::write(nested.join("src/主.yx"), "言 42；\n").unwrap();

        let error = compile_application(&root, "release").unwrap_err();
        assert_eq!(error.code(), package::PACKAGE_MODULE_OUTSIDE_ROOT_CODE);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unicode_equivalent_nested_package_input_compiles_the_inner_application() {
        let root = temporary_root("unicode-nested-application");
        let nested = root.join("packages/é");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            root.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='外层应用'\n版本='0.1.0'\n入口='主.yx'\n",
        )
        .unwrap();
        fs::write(root.join("主.yx"), "言「外层」；\n").unwrap();
        fs::write(
            nested.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='内层应用'\n版本='0.1.0'\n入口='主.yx'\n",
        )
        .unwrap();
        fs::write(nested.join("主.yx"), "言「内层」；\n").unwrap();

        let archive = compile_application(root.join("packages/e\u{301}"), "release").unwrap();
        assert_eq!(archive.package.name, "内层应用");
        assert_eq!(archive.entry_module, "app:主.yx");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_module_archive_path_uses_the_resolved_portable_file_name() {
        let root = temporary_root("unicode-native-artifact");
        let application = root.join("application");
        let dependency = root.join("dependency");
        let artifact_path = dependency.join("native/é.bin");
        fs::create_dir_all(artifact_path.parent().unwrap()).unwrap();
        let bytes = b"native artifact";
        fs::write(&artifact_path, bytes).unwrap();
        fs::write(dependency.join("主.yx"), "公 定 值：数 为 1；\n").unwrap();
        let checksum = format!("{:x}", Sha256::digest(bytes));
        let os = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else {
            std::env::consts::OS
        };
        fs::write(
            dependency.join(package::MANIFEST_NAME),
            format!(
                "[包]\n格式=2\n名称='原生包'\n版本='1.0.0'\n入口='主.yx'\n\
                 [原生]\nABI=2\n[原生.{os}.{}]\n文件='native/é.bin'\n校验和='{checksum}'\n",
                std::env::consts::ARCH
            ),
        )
        .unwrap();
        fs::create_dir_all(&application).unwrap();
        fs::write(application.join("主.yx"), "言 1；\n").unwrap();
        fs::write(
            application.join(package::MANIFEST_NAME),
            "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n\
             [依赖]\n原生包='../dependency'\n[权限]\n原生扩展=true\n",
        )
        .unwrap();
        let manifest = package::load(application.join(package::MANIFEST_NAME)).unwrap();
        let (graph, capabilities) =
            package::resolve_graph_with_capabilities(&manifest, false).unwrap();

        let modules =
            collect_native_modules(&graph, &capabilities, &package::current_target()).unwrap();
        let module = modules.get("原生包").unwrap();
        assert_eq!(module.file, format!("native/{checksum}/é.bin"));
        assert_eq!(normalize_resource_key(&module.file).unwrap(), module.file);

        drop(capabilities);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yxb_native_modules_reject_tampering_target_paths_and_count_attacks() {
        let (root, mut archive) =
            compile_test_application("言 1；\n", "图形界面=true\n原生扩展=true");
        let bytes = b"locked native bytes";
        let checksum = format!("{:x}", Sha256::digest(bytes));
        let module = ApplicationNativeModule {
            name: "yanxu-gui".into(),
            abi: 2,
            target: archive.target.clone(),
            file: format!("native/{checksum}/backend.bin"),
            checksum,
            size: bytes.len() as u64,
            package: "yanxu-gui".into(),
            package_version: "0.1.0".into(),
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        };
        archive
            .native_modules
            .insert("yanxu-gui".into(), module.clone());
        archive.content_checksum = archive_checksum(&archive).unwrap();
        assert_eq!(decode_native_modules(&archive).unwrap().len(), 1);

        let mut gui_only = archive.clone();
        gui_only.permissions.native_extensions = false;
        gui_only.content_checksum = archive_checksum(&gui_only).unwrap();
        let error = validate_archive(&gui_only).unwrap_err();
        assert!(error.message.contains("原生扩展 = true"), "{error}");
        assert!(
            serialize(&gui_only)
                .unwrap_err()
                .message
                .contains("原生扩展")
        );

        let serialized = serialize(&archive).unwrap();
        let decoded = deserialize(&serialized).unwrap();
        assert_eq!(decoded.native_modules, archive.native_modules);

        let mut tampered = archive.clone();
        let mut altered_bytes = bytes.to_vec();
        altered_bytes[0] ^= 1;
        tampered
            .native_modules
            .get_mut("yanxu-gui")
            .unwrap()
            .bytes_base64 = base64::engine::general_purpose::STANDARD.encode(altered_bytes);
        tampered.content_checksum = archive_checksum(&tampered).unwrap();
        assert!(
            validate_archive(&tampered)
                .unwrap_err()
                .message
                .contains("摘要")
        );

        let mut wrong_target = archive.clone();
        let mismatched_target = if archive.target == "x86_64-pc-windows-msvc" {
            "aarch64-pc-windows-msvc"
        } else {
            "x86_64-pc-windows-msvc"
        };
        wrong_target
            .native_modules
            .get_mut("yanxu-gui")
            .unwrap()
            .target = mismatched_target.into();
        wrong_target.content_checksum = archive_checksum(&wrong_target).unwrap();
        assert!(
            validate_archive(&wrong_target)
                .unwrap_err()
                .message
                .contains("锁定元数据")
        );

        let mut traversal = archive.clone();
        traversal.native_modules.get_mut("yanxu-gui").unwrap().file = "native/../escape".into();
        traversal.content_checksum = archive_checksum(&traversal).unwrap();
        assert!(
            validate_archive(&traversal)
                .unwrap_err()
                .message
                .contains("路径")
        );

        let mut excessive = archive;
        excessive.native_modules.clear();
        for index in 0..=package::NATIVE_ARTIFACT_MAX_COUNT {
            let name = format!("module-{index}");
            let mut item = module.clone();
            item.name = name.clone();
            item.package = name.clone();
            excessive.native_modules.insert(name, item);
        }
        excessive.content_checksum = archive_checksum(&excessive).unwrap();
        assert!(
            validate_archive(&excessive)
                .unwrap_err()
                .message
                .contains("不得超过")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yxb_permissions_are_bounded_by_the_host_even_after_rechecksumming() {
        let (root, archive) = compile_test_application(
            "引「标准:环境」为 环境；言 环境.读取（「PATH」）；\n",
            "环境=['PATH']",
        );

        let mut denied = crate::vm::Vm::silent_with_permissions(PermissionSet::sandboxed());
        let error = denied.execute_application(&archive).unwrap_err();
        assert!(error.to_string().contains("未获环境权限"));

        let mut allowed = crate::vm::Vm::silent_with_permissions(
            PermissionSet::sandboxed().allow_environment("PATH"),
        );
        allowed.execute_application(&archive).unwrap();

        let mut tampered = archive;
        tampered.permissions.unrestricted = true;
        tampered.content_checksum = archive_checksum(&tampered).unwrap();
        let mut still_denied = crate::vm::Vm::silent_with_permissions(PermissionSet::sandboxed());
        let error = still_denied.execute_application(&tampered).unwrap_err();
        assert!(error.to_string().contains("未获环境权限"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yxb_execution_obeys_the_host_byte_value_limit() {
        let (root, archive) =
            compile_test_application("引「标准:字节」为 字节；字节.从文字（「123456」）；\n", "");
        let mut vm = crate::vm::Vm::silent();
        vm.set_host_resource_limits(crate::budget::HostResourceLimits::new(5, 5, 4).unwrap());
        let error = vm.execute_application(&archive).unwrap_err();
        assert!(error.to_string().contains("BYTES_LIMIT"), "{error}");
        assert!(error.to_string().contains("宿主 5 字节上限"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yxb_rejects_invalid_structure_resources_and_imports() {
        let (root, archive) =
            compile_test_application("引「标准:环境」为 环境；言 1；\n", "环境=[]");

        let mut missing_entry = archive.clone();
        missing_entry.entry_module = "app:缺失.yx".into();
        missing_entry.content_checksum = archive_checksum(&missing_entry).unwrap();
        assert!(
            validate_archive(&missing_entry)
                .unwrap_err()
                .message
                .contains("缺少入口模块")
        );

        let mut invalid_id = archive.clone();
        let module = invalid_id.modules.values().next().unwrap().clone();
        invalid_id.modules.insert("app:../越界.yx".into(), module);
        assert!(
            validate_archive(&invalid_id)
                .unwrap_err()
                .message
                .contains("模块 ID 非法")
        );

        let mut external_import = archive.clone();
        let import = external_import
            .modules
            .values_mut()
            .flat_map(|module| module.chunk.code.iter_mut())
            .find(|instruction| matches!(instruction, Instruction::Import { .. }))
            .unwrap();
        if let Instruction::Import { path, .. } = import {
            *path = "相对模块.yx".into();
        }
        external_import.content_checksum = archive_checksum(&external_import).unwrap();
        assert!(
            validate_archive(&external_import)
                .unwrap_err()
                .message
                .contains("只可导入内部模块或标准库")
        );

        let mut invalid_resource = archive;
        invalid_resource.resources.insert(
            "../越界.bin".into(),
            ApplicationResource {
                path: "../越界.bin".into(),
                bytes_base64: String::new(),
                checksum: format!("{:x}", Sha256::digest([])),
            },
        );
        invalid_resource.content_checksum = archive_checksum(&invalid_resource).unwrap();
        assert!(
            validate_archive(&invalid_resource)
                .unwrap_err()
                .message
                .contains("资源路径")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yxb_rejects_malformed_duplicate_truncated_and_oversized_inputs() {
        let mut malformed = YXB_MAGIC.to_vec();
        malformed.extend_from_slice(b"{");
        assert!(deserialize(&malformed).is_err());

        let mut duplicate = YXB_MAGIC.to_vec();
        duplicate.extend_from_slice(b"{\"format_version\":1,\"format_version\":1}");
        assert!(
            deserialize(&duplicate)
                .unwrap_err()
                .message
                .contains("重复")
        );

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&vec![b'x'; 4_096]).unwrap();
        let mut bomb = YXB_COMPRESSED_MAGIC.to_vec();
        bomb.extend(encoder.finish().unwrap());
        assert!(
            deserialize_with_limits(&bomb, 1024 * 1024, 1024)
                .unwrap_err()
                .message
                .contains("解压后超过")
        );

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(b"{}").unwrap();
        let mut truncated = YXB_COMPRESSED_MAGIC.to_vec();
        let mut compressed = encoder.finish().unwrap();
        compressed.truncate(compressed.len().saturating_sub(3));
        truncated.extend(compressed);
        assert!(deserialize(&truncated).is_err());

        let mut invalid_stream = YXB_COMPRESSED_MAGIC.to_vec();
        invalid_stream.extend_from_slice(b"not-a-zlib-stream");
        assert!(deserialize(&invalid_stream).is_err());

        let path = temporary_root("oversized.yxb");
        let file = fs::File::create(&path).unwrap();
        file.set_len(YXB_MAX_FILE_BYTES + 1).unwrap();
        assert!(
            read_archive(&path)
                .unwrap_err()
                .message
                .contains("不得超过")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn yxb_rejects_excessive_module_and_resource_counts() {
        let (root, archive) = compile_test_application("言 1；\n", "环境=[]");
        let template = archive.modules.values().next().unwrap().clone();
        let mut modules = archive.clone();
        for index in 0..=YXB_MAX_MODULES {
            let id = format!("app:generated/{index}.yx");
            let mut module = template.clone();
            module.id.clone_from(&id);
            modules.modules.insert(id, module);
        }
        assert!(
            validate_archive(&modules)
                .unwrap_err()
                .message
                .contains("模块不得超过")
        );

        let mut resources = archive;
        for index in 0..=RESOURCE_MAX_ENTRIES {
            let path = format!("generated/{index}.bin");
            resources.resources.insert(
                path.clone(),
                ApplicationResource {
                    path,
                    bytes_base64: String::new(),
                    checksum: format!("{:x}", Sha256::digest([])),
                },
            );
        }
        assert!(
            validate_archive(&resources)
                .unwrap_err()
                .message
                .contains("资源不得超过")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_uncompressed_yxb_without_build_identity_remains_compatible() {
        let (root, mut archive) = compile_test_application("言 1；\n", "环境=[]");
        archive.runtime_version.clear();
        archive.build_commit.clear();
        archive.content_checksum = archive_checksum(&archive).unwrap();
        let mut legacy = YXB_MAGIC.to_vec();
        legacy.extend(serde_json::to_vec(&archive).unwrap());
        let decoded = deserialize(&legacy).unwrap();
        assert!(decoded.runtime_version.is_empty());
        assert!(decoded.build_commit.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_bytecode_fixture_reports_exact_rebuild_guidance() {
        let legacy = include_bytes!("../tests/fixtures/yxb/legacy-v1-bytecode.yxb");
        let error = deserialize(legacy).unwrap_err();
        for expected in [
            YXB_BYTECODE_UNSUPPORTED_CODE,
            "检测到 YXB 格式 1、字节码格式 1",
            "当前支持 YXB 格式 1、字节码格式 2",
            "安全自动迁移：否",
            "yanxu compile <源码或项目> -o <新制品.yxb> --release",
        ] {
            assert!(error.message.contains(expected), "{error}");
        }

        let source = include_str!("../tests/fixtures/yxb/legacy-v1-source.yx");
        let (root, current) = compile_test_application(source, "");
        let current_bytes = serialize(&current).unwrap();
        let decoded = deserialize(&current_bytes).unwrap();
        let mut vm = crate::vm::Vm::silent();
        vm.execute_application(&decoded).unwrap();
        assert_eq!(vm.take_output(), ["格式一"]);

        let mut corrupt = current_bytes;
        let last = corrupt.last_mut().unwrap();
        *last ^= 0xff;
        assert!(deserialize(&corrupt).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
