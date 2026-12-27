//! 依赖图解析、锁文件读写校验与解析缓存。

use super::*;

/// 解析全部依赖并写入或验证 `言序.lock`。
pub fn ensure_lock(
    manifest: &Manifest,
    offline: bool,
) -> Result<BTreeMap<String, ResolvedDependency>, ManifestError> {
    let resolved = resolve_graph_mode(manifest, offline, true, true)?;
    let graph = resolved.graph.clone();
    cache_graph(manifest, resolved);
    direct_dependencies(&graph, &graph.root_dependencies, &manifest.path)
}

pub fn ensure_lock_with_dev(
    manifest: &Manifest,
    offline: bool,
) -> Result<ResolutionGraph, ManifestError> {
    let resolved = resolve_graph_mode(manifest, offline, true, true)?;
    let graph = resolved.graph.clone();
    cache_graph(manifest, resolved);
    Ok(graph)
}

pub fn resolve_graph(manifest: &Manifest, offline: bool) -> Result<ResolutionGraph, ManifestError> {
    resolve_graph_mode(manifest, offline, true, true).map(|resolved| resolved.graph)
}

/// 解析公开依赖图并同时返回其 generation 的已打开目录能力。
#[doc(hidden)]
pub fn resolve_graph_with_capabilities(
    manifest: &Manifest,
    offline: bool,
) -> Result<(ResolutionGraph, ResolutionCapabilities), ManifestError> {
    let resolved = resolve_graph_mode(manifest, offline, true, true)?;
    Ok((resolved.graph, resolved.capabilities))
}

/// 在不改写锁文件和运行时图缓存的前提下重新选择依赖，用于更新预演。
pub fn plan_update(manifest: &Manifest, offline: bool) -> Result<ResolutionGraph, ManifestError> {
    resolve_graph_mode(manifest, offline, false, false).map(|resolved| resolved.graph)
}

pub(super) fn resolve_graph_mode(
    manifest: &Manifest,
    offline: bool,
    use_existing: bool,
    write: bool,
) -> Result<ResolvedGraphBundle, ManifestError> {
    let _project_lock = write
        .then(|| acquire_project_lock(&manifest.root))
        .transpose()?;
    resolve_graph_mode_locked(manifest, offline, use_existing, write)
}

pub(super) fn resolve_graph_mode_locked(
    manifest: &Manifest,
    offline: bool,
    use_existing: bool,
    write: bool,
) -> Result<ResolvedGraphBundle, ManifestError> {
    let (application_root, application_roots, manifest_checksum) =
        bind_resolution_manifest(manifest)?;
    resolve_graph_mode_locked_with_checksum(
        manifest,
        offline,
        use_existing,
        write,
        manifest_checksum,
        application_root,
        application_roots,
    )
}

pub(super) fn resolve_graph_mode_locked_with_checksum(
    manifest: &Manifest,
    offline: bool,
    use_existing: bool,
    write: bool,
    manifest_checksum: String,
    application_root: PathBuf,
    application_roots: TrustedPackageRoots,
) -> Result<ResolvedGraphBundle, ManifestError> {
    let lock_path = manifest.root.join(LOCK_NAME);
    let observed_lock = use_existing
        .then(|| read_optional_lock(&lock_path))
        .transpose()?
        .flatten();
    let existing = observed_lock.as_ref().filter(|lock| {
        lock.lock_version == LOCK_FORMAT_VERSION
            && lock.manifest_checksum == manifest_checksum
            && lock.target == current_target()
    });
    let mut builder = GraphBuilder {
        offline,
        existing,
        packages: BTreeMap::new(),
        visiting: Vec::new(),
        target: current_target(),
        native_allowed: manifest.permissions.native_extensions_allowed(),
    };
    let root_dependencies = builder.resolve_table(
        manifest,
        &manifest.dependencies,
        &manifest.dependency_packages,
    )?;
    let root_dev_dependencies = builder.resolve_table(
        manifest,
        &manifest.dev_dependencies,
        &manifest.dev_dependency_packages,
    )?;
    let graph = ResolutionGraph {
        root_dependencies,
        root_dev_dependencies,
        packages: builder.packages,
        target: builder.target,
    };
    let mut packages = graph
        .packages
        .values()
        .map(|dependency| dependency.locked.clone())
        .collect::<Vec<_>>();
    packages.sort_by(|left, right| left.id.cmp(&right.id));
    let lock = LockFile {
        lock_version: LOCK_FORMAT_VERSION,
        manifest_checksum: manifest_checksum.clone(),
        target: graph.target.clone(),
        generator: package_core_version(),
        root_dependencies: graph.root_dependencies.clone(),
        root_dev_dependencies: graph.root_dev_dependencies.clone(),
        packages,
    };
    if write && existing != Some(&lock) {
        write_lock(&lock_path, &lock)?;
    }
    let expected_lock = if write {
        Some(&lock)
    } else {
        observed_lock.as_ref()
    };
    freeze_resolution_graph(
        manifest,
        graph,
        manifest_checksum,
        application_root,
        application_roots,
        expected_lock,
    )
}

/// 在项目跨进程锁的整个生命周期内解析依赖并执行构建操作。
///
/// 调用方应把所有清单、锁文件、源码和资源读取放在闭包中，避免依赖解析
/// 完成后被并发的安装、更新或清单编辑替换输入。闭包不得再次调用会取得同一
/// 项目锁的包写操作。
pub fn with_locked_resolution<T, E>(
    manifest: &Manifest,
    offline: bool,
    operation: impl FnOnce(ResolutionGraph) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<ManifestError>,
{
    let _project_lock = acquire_project_lock(&manifest.root).map_err(E::from)?;
    let resolved = resolve_graph_mode_locked(manifest, offline, true, true).map_err(E::from)?;
    let graph = resolved.graph.clone();
    let _cache_scope = scoped_graph_cache(manifest, resolved);
    operation(graph)
}

/// 与项目锁一起把解析图和同一批已打开 generation 能力交给构建消费者。
#[doc(hidden)]
pub fn with_locked_resolution_capabilities<T, E>(
    manifest: &Manifest,
    offline: bool,
    operation: impl FnOnce(ResolutionGraph, ResolutionCapabilities) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<ManifestError>,
{
    let _project_lock = acquire_project_lock(&manifest.root).map_err(E::from)?;
    let resolved = resolve_graph_mode_locked(manifest, offline, true, true).map_err(E::from)?;
    let graph = resolved.graph.clone();
    let capabilities = resolved.capabilities.clone();
    let _cache_scope = scoped_graph_cache(manifest, resolved);
    operation(graph, capabilities)
}

pub fn update_lock(
    manifest: &Manifest,
    offline: bool,
) -> Result<BTreeMap<String, ResolvedDependency>, ManifestError> {
    let resolved = resolve_graph_mode(manifest, offline, false, true)?;
    let graph = resolved.graph.clone();
    cache_graph(manifest, resolved);
    direct_dependencies(&graph, &graph.root_dependencies, &manifest.path)
}

pub fn read_lock(path: impl AsRef<Path>) -> Result<LockFile, ManifestError> {
    let path = path.as_ref();
    let bytes = read_stable_metadata_file_snapshot(path, LOCK_MAX_BYTES, "锁文件")?;
    let text = String::from_utf8(bytes)
        .map_err(|error| manifest_error(path, None, format!("锁文件不是 UTF-8：{error}")))?;
    parse_lock_text(path, &text)
}

pub(super) fn parse_lock_text(path: &Path, text: &str) -> Result<LockFile, ManifestError> {
    let lock: LockFile = toml::from_str(text)
        .map_err(|_| manifest_error(path, None, "锁文件格式无效；请检查或重新生成锁文件"))?;
    validate_lock_source_security(path, &lock)?;
    if !SUPPORTED_LOCK_FORMATS.contains(&lock.lock_version) {
        return Err(manifest_error(
            path,
            None,
            format!(
                "不支持锁文件版本 {}，本工具支持版本 1、2",
                lock.lock_version
            ),
        ));
    }
    Ok(lock)
}

pub(super) fn read_optional_lock(path: &Path) -> Result<Option<LockFile>, ManifestError> {
    match fs::symlink_metadata(path) {
        Ok(_) => read_lock(path).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(manifest_error(
            path,
            None,
            format!("不能检查锁文件：{error}"),
        )),
    }
}

/// 只读检查锁文件与当前清单、目标和格式是否一致，不解析或下载依赖。
pub fn validate_lock(manifest: &Manifest) -> Result<LockFile, ManifestError> {
    let path = manifest.root.join(LOCK_NAME);
    let lock = read_lock(&path)?;
    if lock.lock_version != LOCK_FORMAT_VERSION {
        return Err(manifest_error(
            &path,
            None,
            format!(
                "锁文件格式 {} 应迁移为 {LOCK_FORMAT_VERSION}",
                lock.lock_version
            ),
        ));
    }
    if lock.target != current_target() {
        return Err(manifest_error(
            &path,
            None,
            format!(
                "锁文件目标 {} 与当前目标 {} 不符",
                lock.target,
                current_target()
            ),
        ));
    }
    let manifest_bytes =
        read_stable_metadata_file_snapshot(&manifest.path, MANIFEST_MAX_BYTES, "包清单")?;
    let checksum = format!("{:x}", Sha256::digest(&manifest_bytes));
    if lock.manifest_checksum != checksum {
        return Err(manifest_error(
            &path,
            None,
            "锁文件与清单不一致；请运行 yanbao install",
        ));
    }
    Ok(lock)
}
pub(super) static GRAPH_CACHE: OnceLock<Mutex<HashMap<PathBuf, ResolvedGraphBundle>>> =
    OnceLock::new();
pub(super) static GRAPH_CACHE_SCOPES: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

pub(super) fn graph_cache() -> &'static Mutex<HashMap<PathBuf, ResolvedGraphBundle>> {
    GRAPH_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn graph_cache_scopes() -> &'static Mutex<HashMap<PathBuf, usize>> {
    GRAPH_CACHE_SCOPES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn graph_cache_key(root: &Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

pub(super) fn cache_graph(manifest: &Manifest, resolved: ResolvedGraphBundle) {
    let key = graph_cache_key(&manifest.root);
    let scopes = graph_cache_scopes()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if scopes.contains_key(&key) {
        graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .insert(key, resolved);
    }
}

/// 把依赖图缓存限制在一次顶层执行或构建操作内。
///
/// 同一包根的嵌套或并发作用域共享缓存，最后一个作用域退出时才释放其中的
/// 已打开目录能力。
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "依赖图缓存作用域守卫必须保持存活到顶层操作结束"]
pub struct ResolutionCacheScope {
    pub(super) key: PathBuf,
}

impl Drop for ResolutionCacheScope {
    fn drop(&mut self) {
        let mut scopes = graph_cache_scopes()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let should_remove = match scopes.get_mut(&self.key) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            Some(_) | None => true,
        };
        if should_remove {
            graph_cache()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&self.key);
            scopes.remove(&self.key);
        }
    }
}

#[doc(hidden)]
pub fn resolution_cache_scope(root: &Path) -> ResolutionCacheScope {
    let key = graph_cache_key(root);
    let mut scopes = graph_cache_scopes()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let count = scopes.entry(key.clone()).or_default();
    *count = count
        .checked_add(1)
        .expect("resolution cache scope overflow");
    ResolutionCacheScope { key }
}

pub(super) fn scoped_graph_cache(
    manifest: &Manifest,
    resolved: ResolvedGraphBundle,
) -> ResolutionCacheScope {
    let scope = resolution_cache_scope(&manifest.root);
    cache_graph(manifest, resolved);
    scope
}

pub(super) fn cached_or_resolve_graph(
    manifest: &Manifest,
    offline: bool,
) -> Result<ResolvedGraphBundle, ManifestError> {
    cached_or_resolve_graph_mode(manifest, offline, true)
}

pub(super) fn cached_or_resolve_graph_read_only(
    manifest: &Manifest,
    offline: bool,
) -> Result<ResolvedGraphBundle, ManifestError> {
    cached_or_resolve_graph_mode(manifest, offline, false)
}

pub(super) fn cached_or_resolve_graph_mode(
    manifest: &Manifest,
    offline: bool,
    write: bool,
) -> Result<ResolvedGraphBundle, ManifestError> {
    let key = graph_cache_key(&manifest.root);
    let cached = graph_cache()
        .lock()
        .expect("graph cache poisoned")
        .get(&key)
        .cloned();
    if let Some(resolved) = cached {
        if validate_cached_resolution(&resolved)? {
            return Ok(resolved);
        }
        return Err(manifest_error(
            &manifest.path,
            None,
            "依赖图缓存的应用根、清单、锁文件、目标、来源树或不可变 generation 已改变；请显式运行 yanbao install 或 yanbao update",
        ));
    }
    let current = if write {
        load(&manifest.path)?
    } else {
        manifest.clone()
    };
    let resolved = resolve_graph_mode(&current, offline, true, write)?;
    if write {
        cache_graph(&current, resolved.clone());
    }
    Ok(resolved)
}

pub(super) fn bound_file_snapshot(
    roots: &TrustedPackageRoots,
    path: &Path,
    purpose: PackagePathPurpose,
    max_bytes: u64,
    kind: &str,
) -> Result<Vec<u8>, ManifestError> {
    let resolved = roots
        .resolve_existing_file(path, purpose)
        .map_err(|error| package_path_manifest_error(path, error))?
        .ok_or_else(|| manifest_error(path, None, format!("{kind}不属于已打开的包根")))?;
    read_resolved_regular_file_snapshot(resolved, max_bytes, kind)
}

pub(super) fn bound_file_checksum(
    roots: &TrustedPackageRoots,
    path: &Path,
    purpose: PackagePathPurpose,
    max_bytes: u64,
    kind: &str,
) -> Result<String, ManifestError> {
    let bytes = bound_file_snapshot(roots, path, purpose, max_bytes, kind)?;
    Ok(format!("{:x}", Sha256::digest(&bytes)))
}

pub(super) fn bind_resolution_manifest(
    manifest: &Manifest,
) -> Result<(PathBuf, TrustedPackageRoots, String), ManifestError> {
    let mut application_roots = TrustedPackageRoots::new();
    application_roots
        .insert(&manifest.root)
        .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
    let application_root = application_roots
        .exact_root_identity(&manifest.root)
        .ok_or_else(|| manifest_error(&manifest.root, None, "不能绑定应用包根能力"))?
        .to_path_buf();
    let bound_manifest_path = application_root.join(MANIFEST_NAME);
    let caller_manifest_path = fs::canonicalize(&manifest.path).map_err(|error| {
        manifest_error(
            &manifest.path,
            None,
            format!("不能定位调用方包清单：{error}"),
        )
    })?;
    let canonical_manifest_path = fs::canonicalize(&bound_manifest_path).map_err(|error| {
        manifest_error(
            &bound_manifest_path,
            None,
            format!("不能定位规范包清单：{error}"),
        )
    })?;
    if caller_manifest_path != canonical_manifest_path {
        return Err(manifest_error(
            &manifest.path,
            None,
            format!("依赖解析只能使用包根目录中的规范清单 {MANIFEST_NAME}"),
        ));
    }
    let bytes = bound_file_snapshot(
        &application_roots,
        &bound_manifest_path,
        PackagePathPurpose::ManifestReference,
        MANIFEST_MAX_BYTES,
        "包清单",
    )?;
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        manifest_error(
            &bound_manifest_path,
            None,
            format!("规范包清单不是 UTF-8：{error}"),
        )
    })?;
    let current = parse(text, manifest.path.clone(), manifest.root.clone())?;
    if current != *manifest {
        return Err(manifest_error(
            &manifest.path,
            None,
            "包清单在调用方读取后发生变化；请重新加载清单并重试",
        ));
    }
    Ok((
        application_root,
        application_roots,
        format!("{:x}", Sha256::digest(&bytes)),
    ))
}

pub(super) fn freeze_resolution_graph(
    manifest: &Manifest,
    mut graph: ResolutionGraph,
    manifest_checksum: String,
    application_root: PathBuf,
    application_roots: TrustedPackageRoots,
    expected_lock: Option<&LockFile>,
) -> Result<ResolvedGraphBundle, ManifestError> {
    let bound_manifest_path = application_root.join(MANIFEST_NAME);
    let bound_manifest_bytes = bound_file_snapshot(
        &application_roots,
        &bound_manifest_path,
        PackagePathPurpose::ManifestReference,
        MANIFEST_MAX_BYTES,
        "包清单",
    )?;
    let bound_manifest_checksum = format!("{:x}", Sha256::digest(&bound_manifest_bytes));
    if bound_manifest_checksum != manifest_checksum {
        return Err(manifest_error(
            &manifest.path,
            None,
            "包清单在依赖解析期间发生变化；请重试",
        ));
    }
    let bound_manifest_text = std::str::from_utf8(&bound_manifest_bytes).map_err(|error| {
        manifest_error(
            &bound_manifest_path,
            None,
            format!("规范包清单不是 UTF-8：{error}"),
        )
    })?;
    let bound_manifest = parse(
        bound_manifest_text,
        manifest.path.clone(),
        manifest.root.clone(),
    )?;
    if bound_manifest != *manifest {
        return Err(manifest_error(
            &manifest.path,
            None,
            "包清单在依赖解析期间改变了结构；请重试",
        ));
    }

    let lock_path = application_root.join(LOCK_NAME);
    let lock_checksum = match expected_lock {
        Some(expected) => {
            let bytes = bound_file_snapshot(
                &application_roots,
                &lock_path,
                PackagePathPurpose::YxpEntry,
                LOCK_MAX_BYTES,
                "锁文件",
            )?;
            let text = std::str::from_utf8(&bytes).map_err(|error| {
                manifest_error(&lock_path, None, format!("锁文件不是 UTF-8：{error}"))
            })?;
            let current = parse_lock_text(&lock_path, text)?;
            if &current != expected {
                return Err(manifest_error(
                    &lock_path,
                    None,
                    "锁文件在依赖解析期间改变了结构；请重试",
                ));
            }
            Some(format!("{:x}", Sha256::digest(&bytes)))
        }
        None => None,
    };

    let mut capabilities = application_roots.clone();
    let mut inputs = Vec::with_capacity(graph.packages.len());
    for (package_id, dependency) in &mut graph.packages {
        let source_root = dependency.root.clone();
        let source_entry = dependency.entry.clone();
        let mut source_roots = TrustedPackageRoots::new();
        source_roots
            .insert(&source_root)
            .map_err(|error| package_path_manifest_error(&source_root, error))?;
        let snapshot = capture_package_tree_in(
            &source_roots,
            &source_root,
            PackagePathPurpose::TreeChecksum,
            PackageTreeCaptureLimits::dependency(),
            None,
        )?;
        if !tree_snapshot_checksum_matches(&snapshot, &dependency.locked.checksum)? {
            return Err(manifest_error(
                &source_root,
                None,
                format!(
                    "依赖“{}”在锁定校验后发生变化；拒绝创建可执行 generation",
                    dependency.locked.name
                ),
            ));
        }
        let checksum = portable_tree_snapshot_checksum(&snapshot)?;
        let generation_root = publish_resolution_generation(&snapshot, &checksum)?;
        let generation_roots = validate_resolution_generation(
            &generation_root,
            &checksum,
            &dependency.locked,
            &graph.target,
        )?;
        let entry_relative = source_entry.strip_prefix(&source_root).map_err(|_| {
            manifest_error(&source_entry, None, "锁定导出入口不属于经过校验的依赖根")
        })?;
        dependency.root.clone_from(&generation_root);
        dependency.entry = generation_root.join(entry_relative);
        capabilities
            .extend_opened(&generation_roots)
            .map_err(|error| package_path_manifest_error(&generation_root, error))?;
        inputs.push(ResolutionInputFingerprint {
            package_id: package_id.clone(),
            source_root,
            source_roots,
            generation_root,
            generation_roots,
            checksum,
        });
    }

    if !application_roots
        .revalidate_exact_root(&application_root)
        .unwrap_or(false)
    {
        return Err(manifest_error(
            &application_root,
            None,
            "应用包根在依赖解析期间被替换；请重试",
        ));
    }

    Ok(ResolvedGraphBundle {
        graph,
        capabilities: ResolutionCapabilities {
            roots: capabilities,
        },
        application_root,
        application_roots,
        manifest_checksum,
        lock_checksum,
        inputs,
    })
}

pub(super) fn validate_cached_resolution(
    resolved: &ResolvedGraphBundle,
) -> Result<bool, ManifestError> {
    if resolved.graph.target != current_target()
        || !resolved
            .application_roots
            .revalidate_exact_root(&resolved.application_root)
            .unwrap_or(false)
    {
        return Ok(false);
    }
    let manifest_path = resolved.application_root.join(MANIFEST_NAME);
    if bound_file_checksum(
        &resolved.application_roots,
        &manifest_path,
        PackagePathPurpose::ManifestReference,
        MANIFEST_MAX_BYTES,
        "包清单",
    )
    .ok()
    .as_deref()
        != Some(resolved.manifest_checksum.as_str())
    {
        return Ok(false);
    }
    let lock_path = resolved.application_root.join(LOCK_NAME);
    let current_lock = bound_file_checksum(
        &resolved.application_roots,
        &lock_path,
        PackagePathPurpose::YxpEntry,
        LOCK_MAX_BYTES,
        "锁文件",
    )
    .ok();
    if current_lock != resolved.lock_checksum {
        return Ok(false);
    }
    for input in &resolved.inputs {
        if !input
            .source_roots
            .revalidate_exact_root(&input.source_root)
            .unwrap_or(false)
            || !input
                .generation_roots
                .revalidate_exact_root(&input.generation_root)
                .unwrap_or(false)
        {
            return Ok(false);
        }
        let source = capture_package_tree_in(
            &input.source_roots,
            &input.source_root,
            PackagePathPurpose::TreeChecksum,
            PackageTreeCaptureLimits::dependency(),
            None,
        );
        let generation = capture_package_tree_in(
            &input.generation_roots,
            &input.generation_root,
            PackagePathPurpose::TreeChecksum,
            PackageTreeCaptureLimits::dependency(),
            None,
        );
        if source
            .and_then(|snapshot| portable_tree_snapshot_checksum(&snapshot))
            .ok()
            .as_deref()
            != Some(input.checksum.as_str())
            || generation
                .and_then(|snapshot| portable_tree_snapshot_checksum(&snapshot))
                .ok()
                .as_deref()
                != Some(input.checksum.as_str())
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) struct GraphBuilder<'a> {
    pub(super) offline: bool,
    pub(super) existing: Option<&'a LockFile>,
    pub(super) packages: BTreeMap<String, ResolvedDependency>,
    pub(super) visiting: Vec<String>,
    pub(super) target: String,
    pub(super) native_allowed: bool,
}

impl GraphBuilder<'_> {
    fn resolve_table(
        &mut self,
        manifest: &Manifest,
        dependencies: &BTreeMap<String, Dependency>,
        packages: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ManifestError> {
        let mut edges = BTreeMap::new();
        for (alias, dependency) in dependencies {
            let package_name = packages.get(alias).map_or(alias.as_str(), String::as_str);
            let locked = self.locked_candidate(package_name, dependency);
            let mut resolved = resolve_one(
                manifest,
                alias,
                package_name,
                dependency,
                locked.as_ref(),
                self.offline,
            )?;
            let id = package_identity(&resolved.locked);
            edges.insert(alias.clone(), id.clone());
            if self.packages.contains_key(&id) {
                continue;
            }
            if let Some(position) = self.visiting.iter().position(|visiting| visiting == &id) {
                let mut cycle = self.visiting[position..].to_vec();
                cycle.push(id);
                return Err(manifest_error(
                    &manifest.path,
                    None,
                    format!("依赖图存在循环：{}", cycle.join(" → ")),
                ));
            }
            self.visiting.push(id.clone());
            let dependency_manifest = load(resolved.root.join(MANIFEST_NAME))?;
            if let Some(requirement) = &dependency_manifest.minimum_yanxu {
                let runtime = Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version");
                if !runtime_version_satisfies(requirement, &runtime) {
                    return Err(manifest_error(
                        &dependency_manifest.path,
                        None,
                        format!(
                            "依赖“{}”要求言序 {requirement}，当前包核心为 {runtime}",
                            dependency_manifest.name
                        ),
                    ));
                }
            }
            let dependency_edges = self.resolve_table(
                &dependency_manifest,
                &dependency_manifest.dependencies,
                &dependency_manifest.dependency_packages,
            )?;
            let native = selected_native_artifact(&dependency_manifest, &self.target)?;
            if native.is_some() && !self.native_allowed {
                return Err(manifest_error(
                    &manifest.path,
                    None,
                    format!(
                        "依赖“{}”包含原生扩展；顶层【权限】必须显式设置 原生扩展 = true，图形界面权限不能代替原生加载授权",
                        dependency_manifest.name
                    ),
                ));
            }
            resolved.locked.id = id.clone();
            resolved.locked.dependencies = dependency_edges;
            resolved.locked.exports = dependency_manifest
                .exports
                .iter()
                .map(|(name, path)| (name.clone(), path.to_string_lossy().into_owned()))
                .collect();
            resolved.locked.target = self.target.clone();
            resolved.locked.native = native;
            resolved.locked.minimum_yanxu = dependency_manifest
                .minimum_yanxu
                .as_ref()
                .map(ToString::to_string);
            let default_export = resolved
                .locked
                .exports
                .get("默认")
                .expect("manifest always has default export");
            resolved.entry = resolve_existing_package_path(
                &resolved.root,
                Path::new(default_export),
                PackagePathPurpose::ModuleSource,
            )
            .map_err(|error| package_path_manifest_error(&dependency_manifest.path, error))?;
            self.visiting.pop();
            self.packages.insert(id, resolved);
        }
        Ok(edges)
    }

    fn locked_candidate(
        &self,
        package_name: &str,
        dependency: &Dependency,
    ) -> Option<LockedPackage> {
        self.existing?.packages.iter().find_map(|locked| {
            (locked.name == package_name
                && dependency_source_matches(dependency, &locked.source)
                && dependency_requirement(dependency).is_none_or(|requirement| {
                    Version::parse(&locked.version)
                        .is_ok_and(|version| requirement.matches(&version))
                }))
            .then(|| locked.clone())
        })
    }
}

pub(super) fn dependency_source_matches(dependency: &Dependency, source: &str) -> bool {
    match dependency {
        Dependency::Path { path, .. } => source == format!("path:{}", path.display()),
        Dependency::Git { url, .. } => source == format!("git:{url}"),
        Dependency::Registry { registry, .. } => source == format!("registry:{registry}"),
    }
}

pub(super) fn locked_source_is_machine_local(source: &str) -> bool {
    if source.starts_with("path:") {
        return true;
    }
    if let Some(url) = source.strip_prefix("git:") {
        let scp_remote = url
            .split_once(':')
            .is_some_and(|(authority, path)| authority.contains('@') && !path.is_empty());
        return url.starts_with("file://")
            || Path::new(url).is_absolute()
            || Path::new(url).exists()
            || (!url.contains("://") && !scp_remote);
    }
    if let Some(registry) = source.strip_prefix("registry:") {
        return !registry.starts_with("https://") || local_registry_path(registry).is_some();
    }
    false
}

pub(super) fn dependency_requirement(dependency: &Dependency) -> Option<&VersionReq> {
    match dependency {
        Dependency::Path { requirement, .. } | Dependency::Git { requirement, .. } => {
            requirement.as_ref()
        }
        Dependency::Registry { requirement, .. } => Some(requirement),
    }
}

pub(super) fn package_identity(locked: &LockedPackage) -> String {
    format!(
        "{}@{}#{}-{}",
        locked.name,
        locked.version,
        short_hash(&locked.source)[..12].to_owned(),
        locked.checksum[..16].to_owned()
    )
}

pub(super) fn selected_native_artifact(
    manifest: &Manifest,
    target: &str,
) -> Result<Option<NativeArtifact>, ManifestError> {
    let Some(native) = &manifest.native else {
        return Ok(None);
    };
    let artifact = native.artifacts.get(target).ok_or_else(|| {
        manifest_error(
            &manifest.path,
            None,
            format!(
                "原生包“{}”没有目标 {target} 的制品；可用目标：{}",
                manifest.name,
                native
                    .artifacts
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        )
    })?;
    let path = resolve_existing_package_path(
        &manifest.root,
        Path::new(&artifact.path),
        PackagePathPurpose::ManifestReference,
    )
    .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| manifest_error(&path, None, format!("不能检查原生制品：{error}")))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(manifest_error(
            &path,
            None,
            "原生制品必须是普通文件，不得为符号链接或特殊文件",
        ));
    }
    if metadata.len() != artifact.size || metadata.len() > NATIVE_ARTIFACT_MAX_BYTES {
        return Err(manifest_error(
            &path,
            None,
            format!(
                "原生制品大小不符或超限：锁定 {}，实际 {}",
                artifact.size,
                metadata.len()
            ),
        ));
    }
    let actual = file_checksum(&path)?;
    if actual != artifact.checksum {
        return Err(manifest_error(
            &path,
            None,
            format!(
                "原生制品校验和不符：锁定 {}，实际 {actual}",
                artifact.checksum
            ),
        ));
    }
    Ok(Some(artifact.clone()))
}

pub(super) fn resolve_one(
    manifest: &Manifest,
    alias: &str,
    package_name: &str,
    dependency: &Dependency,
    locked: Option<&LockedPackage>,
    offline: bool,
) -> Result<ResolvedDependency, ManifestError> {
    validate_dependency_source_security(dependency)
        .map_err(|message| manifest_error(&manifest.path, None, message))?;
    if let Some(locked) = locked
        && let Some(root) = find_vendored_package(&manifest.root, locked)?
    {
        let requirement = dependency_requirement(dependency);
        let mut resolved = lock_local(
            package_name,
            &root,
            &locked.source,
            locked.revision.clone(),
            requirement,
        )?;
        verify_locked(alias, &root, &mut resolved, Some(locked))?;
        return Ok(resolved);
    }
    match dependency {
        Dependency::Path { path, requirement } => {
            let root = canonical_dependency_root(&manifest.root.join(path))?;
            let mut resolved = lock_local(
                package_name,
                &root,
                &format!("path:{}", path.display()),
                None,
                requirement.as_ref(),
            )?;
            verify_locked(alias, &root, &mut resolved, locked)?;
            Ok(resolved)
        }
        Dependency::Git {
            url,
            revision,
            requirement,
        } => {
            let exact_revision = locked.and_then(|locked| locked.revision.as_deref());
            let locked_checksum = locked.map(|locked| locked.checksum.as_str());
            let (root, revision) = resolve_git_for_package(
                package_name,
                url,
                exact_revision.unwrap_or(revision),
                locked_checksum,
                offline,
            )?;
            let mut resolved = lock_local(
                package_name,
                &root,
                &format!("git:{url}"),
                Some(revision),
                requirement.as_ref(),
            )?;
            verify_locked(alias, &root, &mut resolved, locked)?;
            Ok(resolved)
        }
        Dependency::Registry {
            requirement,
            registry,
        } => {
            let exact = locked
                .map(|locked| Version::parse(&locked.version))
                .transpose()
                .map_err(|error| {
                    manifest_error(&manifest.path, None, format!("锁定版本无效：{error}"))
                })?;
            let mut resolved = resolve_registry(
                package_name,
                requirement,
                registry,
                exact,
                locked.map(|locked| locked.checksum.as_str()),
                offline,
            )?;
            let resolved_root = resolved.root.clone();
            verify_locked(alias, &resolved_root, &mut resolved, locked)?;
            Ok(resolved)
        }
    }
}

pub(super) fn verify_locked(
    name: &str,
    root: &Path,
    resolved: &mut ResolvedDependency,
    locked: Option<&LockedPackage>,
) -> Result<(), ManifestError> {
    if let Some(locked) = locked {
        let checksum_matches = if locked.checksum == resolved.locked.checksum {
            true
        } else {
            tree_checksum_matches(root, &locked.checksum)?
        };
        if locked.name != resolved.locked.name
            || locked.version != resolved.locked.version
            || locked.source != resolved.locked.source
            || locked.revision != resolved.locked.revision
            || !checksum_matches
            || locked.entry != resolved.locked.entry
        {
            return Err(manifest_error(
                root,
                None,
                format!(
                    "依赖“{name}”与 {LOCK_NAME} 不符（版本、修订或内容校验已改变）；请显式更新锁文件"
                ),
            ));
        }
        resolved.locked.checksum.clone_from(&locked.checksum);
    }
    Ok(())
}

pub(super) fn lock_local(
    expected_name: &str,
    root: &Path,
    source: &str,
    revision: Option<String>,
    requirement: Option<&VersionReq>,
) -> Result<ResolvedDependency, ManifestError> {
    let root = fs::canonicalize(root)
        .map_err(|error| manifest_error(root, None, format!("不能规范化依赖包根目录：{error}")))?;
    if !root.is_dir() {
        return Err(manifest_error(&root, None, "依赖包根路径不是目录"));
    }
    let dependency_manifest = load(root.join(MANIFEST_NAME))?;
    validate_package_root(&dependency_manifest)?;
    if dependency_manifest.name != expected_name {
        return Err(manifest_error(
            &dependency_manifest.path,
            None,
            format!(
                "依赖名为“{expected_name}”，其清单却声明“{}”",
                dependency_manifest.name
            ),
        ));
    }
    if let Some(requirement) = requirement
        && !requirement.matches(&dependency_manifest.version)
    {
        return Err(manifest_error(
            &dependency_manifest.path,
            None,
            format!(
                "依赖“{expected_name}”版本 {} 不满足 {requirement}",
                dependency_manifest.version
            ),
        ));
    }
    let checksum = tree_checksum(&root)?;
    let entry = resolve_existing_package_path(
        &root,
        &dependency_manifest.entry,
        PackagePathPurpose::ModuleSource,
    )
    .map_err(|error| package_path_manifest_error(&dependency_manifest.path, error))?;
    Ok(ResolvedDependency {
        locked: LockedPackage {
            id: String::new(),
            name: expected_name.into(),
            version: dependency_manifest.version.to_string(),
            source: source.into(),
            revision,
            checksum,
            entry: dependency_manifest.entry.to_string_lossy().into_owned(),
            dependencies: BTreeMap::new(),
            exports: BTreeMap::new(),
            target: String::new(),
            native: None,
            minimum_yanxu: None,
        },
        entry,
        root,
    })
}
pub(super) fn write_lock(path: &Path, lock: &LockFile) -> Result<(), ManifestError> {
    validate_lock_source_security(path, lock)?;
    let text = toml::to_string_pretty(lock)
        .map_err(|error| manifest_error(path, None, format!("不能生成锁文件：{error}")))?;
    atomic_write(path, text.as_bytes(), "锁文件")
}

pub(super) fn canonical_dependency_root(path: &Path) -> Result<PathBuf, ManifestError> {
    let canonical = fs::canonicalize(path)
        .map_err(|error| manifest_error(path, None, format!("不能定位路径依赖：{error}")))?;
    if canonical.is_dir() {
        Ok(canonical)
    } else {
        canonical
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| manifest_error(&canonical, None, "依赖文卷没有父目录"))
    }
}
