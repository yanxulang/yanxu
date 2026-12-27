//! 包清单、锁文件、依赖图与错误类型定义。

use super::*;

pub const MANIFEST_NAME: &str = "言序.toml";
pub const LOCK_NAME: &str = "言序.lock";
pub const MANIFEST_FORMAT_VERSION: u32 = 2;
pub const LOCK_FORMAT_VERSION: u32 = 2;
pub const SUPPORTED_MANIFEST_FORMATS: &[u32] = &[1, 2];
pub const SUPPORTED_LOCK_FORMATS: &[u32] = &[1, 2];
pub const DEFAULT_REGISTRY: &str = "https://get.yanxu.dev/packages/v1";
pub const ARCHIVE_MAX_COMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
pub const ARCHIVE_MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const ARCHIVE_MAX_EXPANDED_BYTES: u64 = 128 * 1024 * 1024;
pub const ARCHIVE_MAX_ENTRIES: usize = 4_096;
pub const ARCHIVE_MAX_PATH_BYTES: usize = 512;
pub const NATIVE_ARTIFACT_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const NATIVE_ARTIFACT_MAX_COUNT: usize = 32;
pub const NATIVE_ARTIFACT_MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
#[doc(hidden)]
pub const MODULE_SOURCE_MAX_BYTES: u64 = 8 * 1024 * 1024;
#[doc(hidden)]
pub const PACKAGE_MODULE_SOURCE_LIMIT_CODE: &str = "PACKAGE_MODULE_SOURCE_LIMIT";
pub(super) const PACKAGE_TREE_MAX_FILE_BYTES: u64 = NATIVE_ARTIFACT_MAX_BYTES;
pub(super) const PACKAGE_TREE_MAX_BYTES: u64 =
    NATIVE_ARTIFACT_MAX_TOTAL_BYTES + ARCHIVE_MAX_EXPANDED_BYTES;
pub(super) const PACKAGE_TREE_MAX_ENTRIES: usize = 100_000;
pub(super) const PACKAGE_TREE_MAX_DEPTH: usize = 128;
pub(super) const MANIFEST_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const LOCK_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const VENDOR_MANIFEST_MAX_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const REGISTRY_INDEX_MAX_BYTES: u64 = ARCHIVE_MAX_COMPRESSED_BYTES;
pub(super) const REGISTRY_INDEX_MAX_VERSIONS: usize = 10_000;
pub(super) const REGISTRY_RELEASE_URL_MAX_BYTES: usize = 4_096;
pub(super) const REGISTRY_VULNERABILITY_MAX_COUNT: usize = 1_024;
pub(super) const REGISTRY_VULNERABILITY_ID_MAX_BYTES: usize = 256;
pub(super) const REGISTRY_VULNERABILITY_SUMMARY_MAX_BYTES: usize = 8_192;
pub(super) const RESOLUTION_GENERATION_LAYOUT: &str = "tree-v1";
pub(super) const GIT_CACHE_LAYOUT: &str = "v2";
pub(super) const GIT_GENERATION_LAYOUT: &str = "tree-v1";
pub(super) const GIT_CONFIG_MAX_BYTES: u64 = 64 * 1024;
pub(super) const GIT_COMMAND_STDERR_MAX_BYTES: usize = 64 * 1024;
pub(super) const GIT_INSPECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const GIT_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub(super) const GIT_ARCHIVE_TIMEOUT: Duration = Duration::from_secs(2 * 60);
pub(super) const GIT_INITIALIZE_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const GIT_STORE_MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub(super) const GIT_STORE_MAX_ENTRIES: usize = 1_000_000;
pub(super) const GIT_STORE_MAX_DEPTH: usize = 256;
pub(super) const MANIFEST_TOML_SYNTAX_ERROR: &str = "TOML 格式无效；请检查对应行的语法";
pub(super) static TEMPORARY_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub format_version: u32,
    pub name: String,
    pub version: Version,
    pub entry: PathBuf,
    pub description: Option<String>,
    pub license: Option<String>,
    pub authors: Vec<String>,
    pub minimum_yanxu: Option<VersionReq>,
    pub dependencies: BTreeMap<String, Dependency>,
    pub dependency_packages: BTreeMap<String, String>,
    pub dev_dependencies: BTreeMap<String, Dependency>,
    pub dev_dependency_packages: BTreeMap<String, String>,
    pub exports: BTreeMap<String, PathBuf>,
    pub resources: Vec<PathBuf>,
    pub build: BuildConfig,
    pub application: Option<ApplicationConfig>,
    pub workspace_members: Vec<PathBuf>,
    pub native: Option<NativePackage>,
    pub permissions: crate::permissions::PermissionSet,
    pub root: PathBuf,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationConfig {
    pub kind: ApplicationKind,
    pub name: String,
    pub identifier: String,
    pub version: Version,
    pub icon: Option<PathBuf>,
    pub company: Option<String>,
    pub minimum_system_version: Option<String>,
    pub window: WindowConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplicationKind {
    CommandLine,
    Graphical,
}

impl ApplicationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CommandLine => "命令行",
            Self::Graphical => "图形",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowConfig {
    pub width: u32,
    pub height: u32,
    pub minimum_width: u32,
    pub minimum_height: u32,
    pub maximum_width: Option<u32>,
    pub maximum_height: Option<u32>,
    pub resizable: bool,
    pub high_dpi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationConfigEdit {
    pub kind: ApplicationKind,
    pub name: String,
    pub identifier: String,
    pub version: String,
    pub icon: Option<PathBuf>,
    pub company: Option<String>,
    pub minimum_system_version: Option<String>,
    pub window: WindowConfig,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            width: 960,
            height: 640,
            minimum_width: 1,
            minimum_height: 1,
            maximum_width: None,
            maximum_height: None,
            resizable: true,
            high_dpi: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub target: String,
    pub(super) max_steps: Option<u64>,
}

impl BuildConfig {
    pub fn max_steps(&self) -> Option<u64> {
        self.max_steps
    }

    pub fn with_max_steps(mut self, max_steps: Option<u64>) -> Self {
        self.max_steps = max_steps;
        self
    }
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            target: "字节码".into(),
            max_steps: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePackage {
    pub abi_version: u32,
    pub artifacts: BTreeMap<String, NativeArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeArtifact {
    #[serde(default = "default_native_abi")]
    pub abi: u32,
    pub target: String,
    pub path: String,
    pub checksum: String,
    #[serde(default)]
    pub size: u64,
}

pub(super) const fn default_native_abi() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dependency {
    Path {
        path: PathBuf,
        requirement: Option<VersionReq>,
    },
    Git {
        url: String,
        revision: String,
        requirement: Option<VersionReq>,
    },
    Registry {
        requirement: VersionReq,
        registry: String,
    },
}

impl fmt::Display for Dependency {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path { path, requirement } => {
                let path = safe_local_source_path_for_display(path);
                write!(
                    formatter,
                    "路径 {path}{}",
                    requirement
                        .as_ref()
                        .map_or_else(String::new, |version| format!(" ({version})"))
                )
            }
            Self::Git {
                url,
                revision,
                requirement,
            } => {
                let url = safe_git_source_value_for_display(url);
                let revision = safe_git_revision_for_display(revision);
                write!(
                    formatter,
                    "Git {url}#{revision}{}",
                    requirement
                        .as_ref()
                        .map_or_else(String::new, |version| format!(" ({version})"))
                )
            }
            Self::Registry {
                requirement,
                registry,
            } => write!(
                formatter,
                "索引 {} ({requirement})",
                safe_registry_source_value_for_display(registry)
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockFile {
    pub lock_version: u32,
    pub manifest_checksum: String,
    #[serde(default = "current_target")]
    pub target: String,
    #[serde(default = "package_core_version")]
    pub generator: String,
    #[serde(default)]
    pub root_dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub root_dev_dependencies: BTreeMap<String, String>,
    #[serde(rename = "package", default)]
    pub packages: Vec<LockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPackage {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub version: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub checksum: String,
    pub entry: String,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub exports: BTreeMap<String, String>,
    #[serde(default)]
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeArtifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_yanxu: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RegistryIndex {
    pub(super) versions: Vec<RegistryRelease>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RegistryRelease {
    pub(super) version: String,
    pub(super) url: String,
    pub(super) checksum: String,
    #[serde(default)]
    pub(super) yanked: Option<bool>,
    #[serde(default)]
    pub(super) vulnerabilities: Option<Vec<RegistryVulnerability>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[doc(hidden)]
pub struct RegistryVulnerability {
    pub id: String,
    pub severity: String,
    pub summary: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub withdrawn: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegistryReleaseMetadata {
    pub url: String,
    pub checksum: String,
    pub yanked: Option<bool>,
    pub vulnerabilities: Option<Vec<RegistryVulnerability>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDependency {
    pub locked: LockedPackage,
    /// 已经规范化并通过清单、版本与内容校验的不可变内容 generation。
    /// 来源位置保留在 [`Self::locked`]；调用方不得假定本路径等于原路径依赖目录。
    pub root: PathBuf,
    /// 位于同一不可变 generation 中的默认导出入口。
    pub entry: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionGraph {
    pub root_dependencies: BTreeMap<String, String>,
    pub root_dev_dependencies: BTreeMap<String, String>,
    pub packages: BTreeMap<String, ResolvedDependency>,
    pub target: String,
}

/// 一次解析中与公开依赖图逐项对应的已打开根能力。
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct ResolutionCapabilities {
    pub(super) roots: TrustedPackageRoots,
}

impl ResolutionCapabilities {
    /// 把解析阶段已经打开的根合并到模块加载上下文，不再按路径重新打开。
    pub fn extend(&self, destination: &mut TrustedPackageRoots) -> Result<(), PackagePathError> {
        destination.extend_opened(&self.roots)
    }

    pub fn roots(&self) -> &TrustedPackageRoots {
        &self.roots
    }
}

#[derive(Debug, Clone)]
pub(super) struct ResolutionInputFingerprint {
    pub(super) package_id: String,
    pub(super) source_root: PathBuf,
    pub(super) source_roots: TrustedPackageRoots,
    pub(super) generation_root: PathBuf,
    pub(super) generation_roots: TrustedPackageRoots,
    pub(super) checksum: String,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedGraphBundle {
    pub(super) graph: ResolutionGraph,
    pub(super) capabilities: ResolutionCapabilities,
    pub(super) application_root: PathBuf,
    pub(super) application_roots: TrustedPackageRoots,
    pub(super) manifest_checksum: String,
    pub(super) lock_checksum: Option<String>,
    pub(super) inputs: Vec<ResolutionInputFingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageArtifact {
    pub path: PathBuf,
    pub checksum: String,
    pub bytes: u64,
    pub entries: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorManifest {
    pub format_version: u32,
    pub target: String,
    pub packages: BTreeMap<String, VendorPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorPackage {
    pub path: String,
    pub checksum: String,
    pub source: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    pub message: String,
    pub path: PathBuf,
    pub line: Option<usize>,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(
                formatter,
                "包清单有误：{}:{line}：{}",
                self.path.display(),
                self.message
            ),
            None => write!(
                formatter,
                "包解析有误：{}：{}",
                self.path.display(),
                self.message
            ),
        }
    }
}

impl std::error::Error for ManifestError {}

impl ManifestError {
    #[doc(hidden)]
    pub fn code(&self) -> &'static str {
        match self.message.split_once(']').map(|(code, _)| code) {
            Some("[PACKAGE_MODULE_RESERVED_PATH") => {
                crate::path_policy::PACKAGE_MODULE_RESERVED_PATH_CODE
            }
            Some("[PACKAGE_PATH_NON_PORTABLE") => {
                crate::path_policy::PACKAGE_PATH_NON_PORTABLE_CODE
            }
            Some("[PACKAGE_PATH_INVALID") => crate::path_policy::PACKAGE_PATH_INVALID_CODE,
            Some("[PACKAGE_ROOT_INVALID") => crate::path_policy::PACKAGE_ROOT_INVALID_CODE,
            Some("[PACKAGE_MODULE_OUTSIDE_ROOT") => {
                crate::path_policy::PACKAGE_MODULE_OUTSIDE_ROOT_CODE
            }
            Some("[PACKAGE_MODULE_SOURCE_LIMIT") => PACKAGE_MODULE_SOURCE_LIMIT_CODE,
            Some("[PACKAGE_PATH_RESERVED") => crate::path_policy::PACKAGE_PATH_RESERVED_CODE,
            Some("[PACKAGE_PATH_COLLISION") => crate::path_policy::PACKAGE_PATH_COLLISION_CODE,
            _ => "PACKAGE000",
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

/// 模块导入解析结果。可信包内容在解析阶段已经打开；包外路径必须先由宿主
/// 权限系统授权，再调用 [`Self::open`] 建立绑定最终对象的文件令牌。
#[derive(Debug)]
#[doc(hidden)]
pub struct ResolvedImportFile {
    pub(super) inner: ResolvedImportFileInner,
}

#[derive(Debug)]
pub(super) enum ResolvedImportFileInner {
    Package(ResolvedPackageFile),
    External(PathBuf),
}

impl ResolvedImportFile {
    pub(super) fn package(resolved: ResolvedPackageFile) -> Self {
        Self {
            inner: ResolvedImportFileInner::Package(resolved),
        }
    }

    pub(super) fn external(path: PathBuf) -> Self {
        Self {
            inner: ResolvedImportFileInner::External(path),
        }
    }

    pub fn path(&self) -> &Path {
        match &self.inner {
            ResolvedImportFileInner::Package(resolved) => resolved.path(),
            ResolvedImportFileInner::External(path) => path,
        }
    }

    pub fn open(self) -> Result<ResolvedPackageFile, ManifestError> {
        match self.inner {
            ResolvedImportFileInner::Package(resolved) => Ok(resolved),
            ResolvedImportFileInner::External(path) => open_external_module_file(&path),
        }
    }
}

pub(super) fn atomic_write(path: &Path, bytes: &[u8], kind: &str) -> Result<(), ManifestError> {
    crate::storage::atomic_write(path, bytes)
        .map_err(|error| manifest_error(path, None, format!("不能原子写入{kind}：{error}")))
}

pub(super) fn acquire_project_lock(
    root: &Path,
) -> Result<crate::storage::ProjectLock, ManifestError> {
    crate::storage::ProjectLock::acquire(root)
        .map_err(|error| manifest_error(root, None, format!("不能取得包项目锁：{error}")))
}
pub fn current_target() -> String {
    let architecture = std::env::consts::ARCH;
    if cfg!(target_os = "windows") {
        format!(
            "{architecture}-pc-windows-{}",
            std::env::consts::DLL_SUFFIX.trim_start_matches('.')
        )
        .replace("-dll", "-msvc")
    } else if cfg!(target_os = "macos") {
        format!("{architecture}-apple-darwin")
    } else if cfg!(target_os = "linux") {
        let environment = if cfg!(target_env = "musl") {
            "musl"
        } else {
            "gnu"
        };
        format!("{architecture}-unknown-linux-{environment}")
    } else {
        format!("{architecture}-{}", std::env::consts::OS)
    }
}

pub(super) fn package_core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// 判定当前言序工具链版本是否满足包的最低言序版本要求。
///
/// 对预发布工具链（如 `2.0.0-alpha.1`），若需求未针对同一 `major.minor.patch`
/// 指定精确约束，则按其核心版本号核对跨版本最低下界（如 `>=1.1.5`），
/// 同时严格拒绝 `>=2.0.0`、`^1.5` 或 `<2.0.0` 等不满足的约束。
pub fn runtime_version_satisfies(requirement: &VersionReq, runtime: &Version) -> bool {
    if requirement.matches(runtime) {
        return true;
    }
    if runtime.pre.is_empty() {
        return false;
    }
    let mentions_same_core = requirement.comparators.iter().any(|cmp| {
        cmp.major == runtime.major
            && cmp.minor.unwrap_or(0) == runtime.minor
            && cmp.patch.unwrap_or(0) == runtime.patch
    });
    if mentions_same_core {
        return false;
    }
    let core = Version::new(runtime.major, runtime.minor, runtime.patch);
    requirement.matches(&core)
}
pub(super) fn manifest_error(
    path: impl AsRef<Path>,
    line: Option<usize>,
    message: impl Into<String>,
) -> ManifestError {
    ManifestError {
        message: message.into(),
        path: path.as_ref().to_path_buf(),
        line,
    }
}

pub(super) fn package_path_manifest_error(
    path: impl AsRef<Path>,
    error: crate::path_policy::PackagePathError,
) -> ManifestError {
    ManifestError {
        message: format!("[{}] {}", error.code, error.diagnostic_message()),
        path: path.as_ref().to_path_buf(),
        line: None,
    }
}
