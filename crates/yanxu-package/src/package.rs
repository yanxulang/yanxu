//! 言序包清单、锁文件与可复现依赖解析。
//!
//! `言序.toml` 可以声明路径、Git 和中央索引依赖；`言序.lock` 固定最终
//! 版本、Git 修订和内容 SHA-256。解析器在使用锁文件时仍会校验缓存内容，
//! 因而损坏或被悄悄改写的依赖不会进入模块执行。

mod archive;
mod discovery;
mod git;
mod github_release;
mod manifest;
mod model;
mod pack;
mod registry;
mod resolver;
mod security;
mod snapshot;
#[cfg(test)]
mod tests;
mod vendor;

use crate::subprocess;

use crate::path_policy::{
    ModuleAuthority, PACKAGE_PATH_NON_PORTABLE_CODE, PackagePathDecision, PackagePathError,
    PackagePathPurpose, PackagePathReason, PortablePackagePaths, ResolvedPackageFile,
    TrustedPackageRoots, package_path_decision, portable_case_fold, portable_package_path,
    resolve_existing_package_path, resolve_existing_portable_relative_path,
};
#[cfg(target_os = "wasi")]
use crate::path_policy::{WasiPackageDirectory, WasiPackageDirectoryEntry, WasiPackageEntry};
use archive::{
    ARCHIVE_LIMITS, ArchiveLimits, extract_archive_bytes_safely, extract_tar_bytes_with_limits,
    find_manifest_root, validate_archive_relative_path, validate_existing_package_archive,
};

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

#[cfg(not(target_os = "wasi"))]
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};

pub use discovery::{
    discover, load, load_manifest_from_resolved_file, load_manifest_from_roots, resolve_dependency,
    resolve_dependency_info, resolve_dependency_scoped,
    resolve_dependency_scoped_with_capabilities,
    resolve_dependency_scoped_with_opened_capabilities,
    resolve_native_dependency_scoped_with_opened_capabilities,
};
pub use manifest::{
    edit_application, edit_dependency, gui_manifest_template, manifest_template,
    normalize_manifest_toml, validate_entry, validate_package_name,
};
pub use model::{
    ARCHIVE_MAX_COMPRESSED_BYTES, ARCHIVE_MAX_ENTRIES, ARCHIVE_MAX_EXPANDED_BYTES,
    ARCHIVE_MAX_FILE_BYTES, ARCHIVE_MAX_PATH_BYTES, ApplicationConfig, ApplicationConfigEdit,
    ApplicationKind, BuildConfig, DEFAULT_REGISTRY, Dependency, LOCK_FORMAT_VERSION, LOCK_NAME,
    LockFile, LockedPackage, MANIFEST_FORMAT_VERSION, MANIFEST_NAME, MODULE_SOURCE_MAX_BYTES,
    Manifest, ManifestError, NATIVE_ARTIFACT_MAX_BYTES, NATIVE_ARTIFACT_MAX_COUNT,
    NATIVE_ARTIFACT_MAX_TOTAL_BYTES, NativeArtifact, NativePackage,
    PACKAGE_MODULE_SOURCE_LIMIT_CODE, PackageArtifact, RegistryReleaseMetadata,
    RegistryVulnerability, ResolutionCapabilities, ResolutionGraph, ResolvedDependency,
    ResolvedImportFile, SUPPORTED_LOCK_FORMATS, SUPPORTED_MANIFEST_FORMATS, VendorManifest,
    VendorPackage, WindowConfig, current_target, runtime_version_satisfies,
};
pub use pack::pack_package;
pub use registry::registry_release_metadata;
pub use resolver::{
    ResolutionCacheScope, ensure_lock, ensure_lock_with_dev, plan_update, read_lock,
    resolution_cache_scope, resolve_graph, resolve_graph_with_capabilities, update_lock,
    validate_lock, with_locked_resolution, with_locked_resolution_capabilities,
};
pub use security::{
    safe_advisory_source_value_for_display, safe_artifact_source_value_for_display,
    safe_dependency_source_for_display, safe_git_revision_for_display,
    safe_git_source_value_for_display, safe_local_source_path_for_display,
    safe_registry_source_value_for_display, safe_source_value_for_display, secure_https_source,
    validate_advisory_source_security, validate_artifact_source_security,
    validate_dependency_source_security, validate_git_source_security,
    validate_local_source_path_text, validate_registry_source_security,
    validate_source_url_security,
};
pub use snapshot::{
    read_module_source_snapshot, read_module_source_snapshot_in,
    read_resolved_module_source_snapshot, read_resolved_regular_file_snapshot,
    read_stable_regular_file_snapshot, read_stable_regular_file_snapshot_in,
    validate_module_source_size,
};
pub use vendor::vendor_dependencies;

#[cfg(not(target_os = "wasi"))]
pub(crate) use snapshot::cap_metadata_is_reparse;
pub(crate) use snapshot::standard_metadata_is_reparse;

// Sibling internal helpers shared across package submodules.
#[allow(unused_imports)]
use discovery::*;
#[allow(unused_imports)]
use git::*;
#[allow(unused_imports)]
use manifest::*;
#[allow(unused_imports)]
use model::*;
#[allow(unused_imports)]
use pack::*;
#[allow(unused_imports)]
use registry::*;
#[allow(unused_imports)]
use resolver::*;
#[allow(unused_imports)]
use security::*;
#[allow(unused_imports)]
use snapshot::*;
#[allow(unused_imports)]
use vendor::*;
