//! 项目清单发现、可信根目录与模块导入路径解析。

use super::*;

pub fn discover(start: impl AsRef<Path>) -> Result<Option<Manifest>, ManifestError> {
    let start = start.as_ref();
    let absolute_start = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| manifest_error(start, None, format!("不能定位当前目录：{error}")))?
            .join(start)
    };
    let absolute_start = absolute_normalized(&absolute_start)?;
    let host_candidates = discovery_manifest_candidates(&absolute_start)?;
    let Some(host_nearest) = host_candidates.first() else {
        return Ok(None);
    };
    let Some(outer_root) = host_candidates
        .last()
        .and_then(|manifest| manifest.parent())
    else {
        return load(host_nearest).map(Some);
    };
    let Some(resolved_start) = resolve_discovery_start_within_root(outer_root, &absolute_start)?
    else {
        return load(host_nearest).map(Some);
    };
    let resolved_candidates = discovery_manifest_candidates(&resolved_start)?;
    load(resolved_candidates.first().unwrap_or(host_nearest)).map(Some)
}

pub(super) fn discovery_manifest_candidates(start: &Path) -> Result<Vec<PathBuf>, ManifestError> {
    let mut directory = if start.is_dir() {
        start.to_path_buf()
    } else {
        start
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };
    let mut manifests = Vec::new();
    loop {
        let candidate = directory.join(MANIFEST_NAME);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => manifests.push(candidate),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(manifest_error(
                    &candidate,
                    None,
                    format!("不能检查包清单候选：{error}"),
                ));
            }
        }
        if !directory.pop() {
            break;
        }
    }
    Ok(manifests)
}

pub(super) fn resolve_discovery_start_within_root(
    root: &Path,
    requested: &Path,
) -> Result<Option<PathBuf>, ManifestError> {
    let Ok(relative) = requested.strip_prefix(root) else {
        return Ok(None);
    };
    let mut probe = relative.to_path_buf();
    loop {
        match resolve_existing_portable_relative_path(root, &probe) {
            Ok(path) => return Ok(Some(path)),
            Err(error)
                if error.code == crate::path_policy::PACKAGE_PATH_INVALID_CODE
                    && error.message.contains("不存在") => {}
            Err(error) => return Err(package_path_manifest_error(requested, error)),
        }
        if !probe.pop() {
            return Ok(fs::canonicalize(root).ok());
        }
    }
}

pub(super) fn resolve_existing_discovered_path(
    path: &Path,
) -> Result<Option<PathBuf>, ManifestError> {
    let absolute = absolute_normalized(path)?;
    let candidates = discovery_manifest_candidates(&absolute)?;
    let Some(outer_root) = candidates.last().and_then(|manifest| manifest.parent()) else {
        return Ok(None);
    };
    let Ok(relative) = absolute.strip_prefix(outer_root) else {
        return Ok(None);
    };
    match resolve_existing_portable_relative_path(outer_root, relative) {
        Ok(resolved) => Ok(Some(resolved)),
        Err(error)
            if error.code == crate::path_policy::PACKAGE_PATH_INVALID_CODE
                && error.message.contains("不存在") =>
        {
            Ok(None)
        }
        Err(error) => Err(package_path_manifest_error(path, error)),
    }
}

pub(super) fn has_nested_manifest_between(
    root: &Path,
    target: &Path,
) -> Result<bool, ManifestError> {
    let mut current = if target.is_dir() {
        target.to_path_buf()
    } else {
        target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };
    while current != root && current.starts_with(root) {
        let candidate = current.join(MANIFEST_NAME);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(manifest_error(
                    &candidate,
                    None,
                    format!("不能检查包清单候选：{error}"),
                ));
            }
        }
        if !current.pop() {
            break;
        }
    }
    Ok(false)
}

impl TrustedPackageRoots {
    /// 发现包含 `start` 的最深包并把其规范根加入当前授权集合。
    ///
    /// 模块加载器在校验普通文件导入前调用此方法，可识别尚未通过 `包:`
    /// 导入访问过的嵌套路径依赖，避免把依赖私有源码误当成应用自身内容。
    #[doc(hidden)]
    pub fn insert_discovered(
        &mut self,
        start: impl AsRef<Path>,
    ) -> Result<Option<Manifest>, ManifestError> {
        let start = start.as_ref();
        let manifest = discover(start)?;
        if let Some(manifest) = &manifest {
            self.insert(&manifest.root)
                .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
            let absolute_start = if start.is_absolute() {
                start.to_path_buf()
            } else {
                std::env::current_dir()
                    .map_err(|error| {
                        manifest_error(start, None, format!("不能定位当前目录：{error}"))
                    })?
                    .join(start)
            };
            let manifest_identity = fs::canonicalize(&manifest.path).map_err(|error| {
                manifest_error(
                    &manifest.path,
                    None,
                    format!("不能复验发现的包清单：{error}"),
                )
            })?;
            if let Some(alias_root) = discovery_manifest_candidates(&absolute_start)?
                .into_iter()
                .find(|candidate| {
                    fs::canonicalize(candidate).is_ok_and(|path| path == manifest_identity)
                })
                .and_then(|candidate| candidate.parent().map(Path::to_path_buf))
            {
                self.insert_alias(&alias_root, &manifest.root)
                    .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
            }
        }
        Ok(manifest)
    }

    /// 在文件系统读取前准备普通或 `包:` 导入的可信根并完成词法授权。
    fn prepare_import(
        &mut self,
        current_base: &Path,
        requested_or_joined: &Path,
        allow_cross_package: bool,
    ) -> Result<(), ManifestError> {
        self.validate_requested_portability(requested_or_joined)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
        if let Err(discovery_error) = self.insert_discovered(requested_or_joined) {
            self.validate_requested_import(current_base, requested_or_joined, allow_cross_package)
                .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
            return Err(discovery_error);
        }
        self.validate_requested_import(current_base, requested_or_joined, allow_cross_package)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))
    }

    /// 完成模块导入授权并返回解析阶段已经打开的最终文件句柄。
    #[doc(hidden)]
    pub fn resolve_import_file(
        &mut self,
        current_base: &Path,
        requested_or_joined: &Path,
        allow_cross_package: bool,
    ) -> Result<(ResolvedImportFile, ModuleAuthority), ManifestError> {
        if let Some(root_identity) = self
            .matching_root_identity(requested_or_joined)
            .map(Path::to_path_buf)
            && requested_or_joined.starts_with(&root_identity)
            && current_base.starts_with(&root_identity)
            && !has_nested_manifest_between(&root_identity, requested_or_joined)?
        {
            self.validate_requested_portability(requested_or_joined)
                .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
            self.validate_requested_import(current_base, requested_or_joined, allow_cross_package)
                .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
            if let Ok(Some(resolved)) = self.resolve_existing_module_file(requested_or_joined) {
                let canonical = resolved.path().to_path_buf();
                if canonical == requested_or_joined
                    || !has_nested_manifest_between(&root_identity, &canonical)?
                {
                    let authority = self
                        .authorize_import(
                            current_base,
                            requested_or_joined,
                            &canonical,
                            allow_cross_package,
                        )
                        .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
                    return Ok((ResolvedImportFile::package(resolved), authority));
                }
            }
        }
        self.prepare_import(current_base, requested_or_joined, allow_cross_package)?;
        let resolved_requested = resolve_existing_discovered_path(requested_or_joined)?;
        let requested_for_resolution = resolved_requested.as_deref().unwrap_or(requested_or_joined);
        let resolved = match self
            .resolve_existing_module_file(requested_for_resolution)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?
        {
            Some(resolved) => ResolvedImportFile::package(resolved),
            None => {
                let canonical = fs::canonicalize(requested_for_resolution).map_err(|error| {
                    manifest_error(
                        requested_or_joined,
                        None,
                        format!("不能定位模块路径：{error}"),
                    )
                })?;
                self.insert_discovered(&canonical)?;
                match self
                    .resolve_existing_module_file(&canonical)
                    .map_err(|error| package_path_manifest_error(&canonical, error))?
                {
                    Some(resolved) => ResolvedImportFile::package(resolved),
                    None => ResolvedImportFile::external(canonical),
                }
            }
        };
        let canonical = resolved.path().to_path_buf();
        self.insert_discovered(&canonical)?;
        let resolved_current = resolve_existing_discovered_path(current_base)?;
        let current_for_authority = resolved_current.as_deref().unwrap_or(current_base);
        let authority = self
            .authorize_import(
                current_for_authority,
                requested_for_resolution,
                &canonical,
                allow_cross_package,
            )
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
        Ok((resolved, authority))
    }

    /// 只从调用方已经打开的根能力解析导入，不再执行环境路径包发现。
    ///
    /// 目录工具在完成快照后使用此入口，避免替换目录通过新增更深包清单改变
    /// 根选择。包外路径一律失败闭合；`包:` 依赖须先把解析所得能力并入本集合。
    #[doc(hidden)]
    pub fn resolve_import_file_from_opened_roots(
        &self,
        current_base: &Path,
        requested_or_joined: &Path,
        allow_cross_package: bool,
    ) -> Result<(ResolvedImportFile, ModuleAuthority), ManifestError> {
        self.validate_requested_portability(requested_or_joined)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
        self.validate_requested_import(current_base, requested_or_joined, allow_cross_package)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
        let resolved = self
            .resolve_existing_module_file(requested_or_joined)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?
            .ok_or_else(|| {
                manifest_error(
                    requested_or_joined,
                    None,
                    "模块不属于发现阶段已经打开的工具根",
                )
            })?;
        let canonical = resolved.path().to_path_buf();
        let authority = self
            .authorize_module(requested_or_joined, &canonical)
            .map_err(|error| package_path_manifest_error(requested_or_joined, error))?;
        Ok((ResolvedImportFile::package(resolved), authority))
    }
}

pub(super) fn open_external_module_file(path: &Path) -> Result<ResolvedPackageFile, ManifestError> {
    open_external_module_file_with_hook(path, || Ok(()))
}

pub(super) fn open_external_module_file_with_hook(
    path: &Path,
    before_bound_open: impl FnOnce() -> Result<(), ManifestError>,
) -> Result<ResolvedPackageFile, ManifestError> {
    let canonical = path.to_path_buf();
    let before_file = open_regular_file_for_snapshot(&canonical)
        .map_err(|error| manifest_error(&canonical, None, format!("不能预先打开模块：{error}")))?;
    let before = before_file.metadata().map_err(|error| {
        manifest_error(&canonical, None, format!("不能检查预先打开的模块：{error}"))
    })?;
    if !is_regular_file_metadata(&before) {
        return Err(manifest_error(
            &canonical,
            None,
            "模块必须是普通文件，不得为符号链接或特殊文件",
        ));
    }
    before_bound_open()?;
    let file = open_regular_file_for_snapshot(&canonical)
        .map_err(|error| manifest_error(&canonical, None, format!("不能打开模块：{error}")))?;
    let opened = file.metadata().map_err(|error| {
        manifest_error(&canonical, None, format!("不能检查已打开的模块：{error}"))
    })?;
    let verified = fs::canonicalize(path)
        .map_err(|error| manifest_error(path, None, format!("不能复验模块路径：{error}")))?;
    let verification = open_regular_file_for_snapshot(&verified).map_err(|error| {
        manifest_error(
            &verified,
            None,
            format!("不能重新打开模块以复验身份：{error}"),
        )
    })?;
    let verified_metadata = verification
        .metadata()
        .map_err(|error| manifest_error(&verified, None, format!("不能复验模块身份：{error}")))?;
    let before_matches_opened =
        same_opened_file_identity(&before_file, &file).map_err(|error| {
            manifest_error(
                &canonical,
                None,
                format!("不能比较模块打开前后的身份：{error}"),
            )
        })?;
    let opened_matches_verified =
        same_opened_file_identity(&file, &verification).map_err(|error| {
            manifest_error(&canonical, None, format!("不能复验模块文件身份：{error}"))
        })?;
    if verified != canonical
        || !is_regular_file_metadata(&opened)
        || !is_regular_file_metadata(&verified_metadata)
        || !before_matches_opened
        || !opened_matches_verified
    {
        return Err(manifest_error(
            &canonical,
            None,
            "模块在解析期间被替换或经目录重定向改变了身份",
        ));
    }
    Ok(ResolvedPackageFile::new(canonical, file))
}

pub fn load(path: impl AsRef<Path>) -> Result<Manifest, ManifestError> {
    let path = path.as_ref().to_path_buf();
    let bytes = read_stable_metadata_file_snapshot(&path, MANIFEST_MAX_BYTES, "包清单")?;
    let text = String::from_utf8(bytes)
        .map_err(|error| manifest_error(&path, None, format!("包清单不是 UTF-8：{error}")))?;
    let root = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    parse(&text, path, root)
}

/// 从解析阶段已经打开的根能力读取规范清单，不根据 generation 路径重新打开。
#[doc(hidden)]
pub fn load_manifest_from_roots(
    roots: &TrustedPackageRoots,
    root: &Path,
) -> Result<Manifest, ManifestError> {
    let canonical_root = roots
        .exact_root_identity(root)
        .ok_or_else(|| manifest_error(root, None, "包根不属于解析阶段的目录能力"))?
        .to_path_buf();
    let path = canonical_root.join(MANIFEST_NAME);
    let resolved = roots
        .resolve_existing_file(&path, PackagePathPurpose::ManifestReference)
        .map_err(|error| package_path_manifest_error(&path, error))?
        .ok_or_else(|| manifest_error(&path, None, "规范包清单不属于已打开的包根"))?;
    let bytes = read_resolved_regular_file_snapshot(resolved, MANIFEST_MAX_BYTES, "规范包清单")?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| manifest_error(&path, None, format!("规范包清单不是 UTF-8：{error}")))?;
    parse(text, path, canonical_root)
}

/// 从调用方已经在可信根内绑定的规范清单句柄解析包，不再按路径重新打开。
#[doc(hidden)]
pub fn load_manifest_from_resolved_file(
    resolved: ResolvedPackageFile,
    root: &Path,
) -> Result<Manifest, ManifestError> {
    let path = resolved.path().to_path_buf();
    if path.file_name().is_none_or(|name| name != MANIFEST_NAME)
        || path.parent().is_none_or(|parent| parent != root)
    {
        return Err(manifest_error(
            &path,
            None,
            "已打开的包清单必须是所属包根下的规范清单",
        ));
    }
    let bytes = read_resolved_regular_file_snapshot(resolved, MANIFEST_MAX_BYTES, "规范包清单")?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| manifest_error(&path, None, format!("规范包清单不是 UTF-8：{error}")))?;
    parse(text, path, root.to_path_buf())
}

pub fn resolve_dependency(base: &Path, name: &str) -> Result<PathBuf, ManifestError> {
    resolve_dependency_info(base, name).map(|dependency| dependency.entry)
}

/// 解析依赖并同时返回它经过锁文件校验的包根与入口。
pub fn resolve_dependency_info(
    base: &Path,
    name: &str,
) -> Result<ResolvedDependency, ManifestError> {
    let manifest = discover(base)?.ok_or_else(|| {
        manifest_error(
            base,
            None,
            format!("引用包“{name}”时未找到 {MANIFEST_NAME}"),
        )
    })?;
    resolve_dependency_scoped(Some(&manifest.root), base, name)
}

/// 在一次顶层包执行或检查中解析依赖。
///
/// 依赖只能通过顶层预解析图与各包锁定的依赖边访问；不再于运行时回退读取
/// 任意传递包清单，也不能绕过公开导出表访问包内文件。
pub fn resolve_dependency_scoped(
    package_root: Option<&Path>,
    current_base: &Path,
    name: &str,
) -> Result<ResolvedDependency, ManifestError> {
    resolve_dependency_scoped_with_capabilities(package_root, current_base, name)
        .map(|(dependency, _)| dependency)
}

/// 解析依赖并返回与缓存校验、内容 generation 相同的已打开目录能力。
#[doc(hidden)]
pub fn resolve_dependency_scoped_with_capabilities(
    package_root: Option<&Path>,
    current_base: &Path,
    name: &str,
) -> Result<(ResolvedDependency, ResolutionCapabilities), ManifestError> {
    resolve_dependency_scoped_with_capabilities_inner(None, None, package_root, current_base, name)
}

/// 解析目录工具中的包依赖，并证明解析实际使用的应用根就是发现阶段的根能力。
#[doc(hidden)]
pub fn resolve_dependency_scoped_with_opened_capabilities(
    opened_roots: &TrustedPackageRoots,
    package_root: Option<&Path>,
    current_base: &Path,
    name: &str,
) -> Result<(ResolvedDependency, ResolutionCapabilities), ManifestError> {
    let expected_root = package_root
        .or_else(|| opened_roots.matching_root(current_base))
        .ok_or_else(|| manifest_error(current_base, None, "工具模块没有发现阶段的包根能力"))?;
    if !opened_roots
        .revalidate_exact_root(expected_root)
        .map_err(|error| package_path_manifest_error(expected_root, error))?
    {
        return Err(manifest_error(
            expected_root,
            None,
            "工具包根在目录发现后被替换；拒绝重新解析包依赖",
        ));
    }
    let manifest = load_manifest_from_roots(opened_roots, expected_root).map_err(|error| {
        if error.message == "规范包清单不属于已打开的包根" {
            manifest_error(
                current_base,
                None,
                format!("引用包“{name}”时未找到 {MANIFEST_NAME}"),
            )
        } else {
            error
        }
    })?;
    resolve_dependency_scoped_with_capabilities_inner(
        Some(opened_roots),
        Some(manifest),
        package_root,
        current_base,
        name,
    )
}

/// 按真实包名选择当前模块所属的锁定包自身或它的直接锁定依赖，并返回解析阶段
/// 已经打开的 generation 能力。该入口不改写锁文件；路径在选择前后都必须与
/// 顶层执行建立的根能力保持同一身份。
#[doc(hidden)]
pub fn resolve_native_dependency_scoped_with_opened_capabilities(
    opened_roots: &TrustedPackageRoots,
    package_root: Option<&Path>,
    current_base: &Path,
    package_name: &str,
) -> Result<(ResolvedDependency, ResolutionCapabilities), ManifestError> {
    validate_package_name(package_name)
        .map_err(|message| manifest_error(current_base, None, message))?;
    let expected_root = package_root
        .or_else(|| opened_roots.matching_root(current_base))
        .ok_or_else(|| manifest_error(current_base, None, "当前模块没有执行阶段的包根能力"))?;
    let current_root_identity = opened_roots
        .matching_root_identity(current_base)
        .ok_or_else(|| manifest_error(current_base, None, "当前模块不属于执行阶段的包根能力"))?;
    if !opened_roots
        .revalidate_exact_root(expected_root)
        .map_err(|error| package_path_manifest_error(expected_root, error))?
    {
        return Err(manifest_error(
            expected_root,
            None,
            "应用包根在执行开始后被替换；拒绝解析原生扩展",
        ));
    }
    let manifest = load_manifest_from_roots(opened_roots, expected_root).map_err(|error| {
        if error.message == "规范包清单不属于已打开的包根" {
            manifest_error(
                current_base,
                None,
                format!("装载原生包“{package_name}”时未找到 {MANIFEST_NAME}"),
            )
        } else {
            error
        }
    })?;
    let _cache_scope = resolution_cache_scope(&manifest.root);
    let offline = std::env::var_os("YANXU_OFFLINE").is_some();
    let resolved = cached_or_resolve_graph_read_only(&manifest, offline)?;
    let expected_application_root = opened_roots
        .exact_root_identity(&resolved.application_root)
        .is_some();
    let mut combined = opened_roots.clone();
    let same_identity = combined.extend_opened(&resolved.application_roots).is_ok();
    if !expected_application_root || !same_identity {
        return Err(manifest_error(
            &resolved.application_root,
            None,
            "应用包根在执行开始后被替换；拒绝解析原生扩展",
        ));
    }
    cache_graph(&manifest, resolved.clone());

    let owner = dependency_for_bound_current_root(&resolved, &manifest, current_root_identity)?;
    if let Some(owner) = owner
        && owner.locked.name == package_name
    {
        return Ok((owner.clone(), resolved.capabilities));
    }
    let dependency_edges = owner.map_or(&resolved.graph.root_dependencies, |dependency| {
        &dependency.locked.dependencies
    });
    let mut seen = BTreeSet::new();
    let mut matches = Vec::new();
    for id in dependency_edges.values() {
        if !seen.insert(id) {
            continue;
        }
        let dependency = resolved.graph.packages.get(id).ok_or_else(|| {
            manifest_error(
                manifest.root.join(LOCK_NAME),
                None,
                format!("锁文件依赖边指向不存在的包“{id}”"),
            )
        })?;
        if dependency.locked.name == package_name {
            matches.push(dependency.clone());
        }
    }
    let dependency = match matches.len() {
        1 => matches.pop().expect("one direct native dependency"),
        0 => {
            return Err(manifest_error(
                &manifest.path,
                None,
                format!("当前包没有直接声明名为“{package_name}”的锁定依赖"),
            ));
        }
        _ => {
            return Err(manifest_error(
                &manifest.path,
                None,
                format!("当前包直接依赖多个名为“{package_name}”的包，不能消歧"),
            ));
        }
    };
    Ok((dependency, resolved.capabilities))
}

pub(super) fn dependency_for_bound_current_root<'a>(
    resolved: &'a ResolvedGraphBundle,
    manifest: &Manifest,
    current_root: &Path,
) -> Result<Option<&'a ResolvedDependency>, ManifestError> {
    if current_root == resolved.application_root || current_root == manifest.root {
        return Ok(None);
    }
    let mut owners = resolved.graph.packages.values().filter(|dependency| {
        dependency.root == current_root
            || resolved
                .inputs
                .iter()
                .find(|input| input.package_id == dependency.locked.id)
                .is_some_and(|input| {
                    input.source_root == current_root || input.generation_root == current_root
                })
    });
    let owner = owners.next().ok_or_else(|| {
        manifest_error(
            current_root,
            None,
            "当前模块的包根身份不属于已验证依赖图；拒绝解析锁定依赖",
        )
    })?;
    if owners.next().is_some() {
        return Err(manifest_error(
            current_root,
            None,
            "当前模块的包根身份对应多个锁定包；拒绝解析锁定依赖",
        ));
    }
    Ok(Some(owner))
}

pub(super) fn dependency_edges_for_current_base<'a>(
    resolved: &'a ResolvedGraphBundle,
    manifest: &Manifest,
    current_base: &Path,
) -> &'a BTreeMap<String, String> {
    let canonical_base =
        fs::canonicalize(current_base).unwrap_or_else(|_| current_base.to_path_buf());
    let canonical_manifest_root =
        fs::canonicalize(&manifest.root).unwrap_or_else(|_| manifest.root.clone());
    let current_is_application_source = canonical_base.starts_with(&canonical_manifest_root);
    resolved
        .graph
        .packages
        .values()
        .filter(|dependency| {
            let source_root = resolved
                .inputs
                .iter()
                .find(|input| input.package_id == dependency.locked.id)
                .map_or(dependency.root.as_path(), |input| {
                    input.source_root.as_path()
                });
            (canonical_base.starts_with(&dependency.root)
                || canonical_base.starts_with(source_root))
                && (!current_is_application_source
                    || (source_root != canonical_manifest_root
                        && source_root.starts_with(&canonical_manifest_root)))
        })
        .max_by_key(|dependency| {
            resolved
                .inputs
                .iter()
                .find(|input| input.package_id == dependency.locked.id)
                .map_or_else(
                    || dependency.root.components().count(),
                    |input| input.source_root.components().count(),
                )
        })
        .map_or(&resolved.graph.root_dependencies, |dependency| {
            &dependency.locked.dependencies
        })
}

pub(super) fn resolve_dependency_scoped_with_capabilities_inner(
    opened_roots: Option<&TrustedPackageRoots>,
    bound_manifest: Option<Manifest>,
    package_root: Option<&Path>,
    current_base: &Path,
    name: &str,
) -> Result<(ResolvedDependency, ResolutionCapabilities), ManifestError> {
    let manifest = match bound_manifest {
        Some(manifest) => manifest,
        None => match package_root {
            Some(root) => discover(root)?,
            None => discover(current_base)?,
        }
        .ok_or_else(|| {
            manifest_error(
                current_base,
                None,
                format!("引用包“{name}”时未找到 {MANIFEST_NAME}"),
            )
        })?,
    };
    let _cache_scope = resolution_cache_scope(&manifest.root);
    let offline = std::env::var_os("YANXU_OFFLINE").is_some();
    let resolved = if opened_roots.is_some() {
        cached_or_resolve_graph_read_only(&manifest, offline)?
    } else {
        cached_or_resolve_graph(&manifest, offline)?
    };
    if let Some(opened_roots) = opened_roots {
        let expected_root = opened_roots
            .exact_root_identity(&resolved.application_root)
            .is_some();
        let mut combined = opened_roots.clone();
        let same_identity = combined.extend_opened(&resolved.application_roots).is_ok();
        if !expected_root || !same_identity {
            return Err(manifest_error(
                &resolved.application_root,
                None,
                "工具包根在目录发现后被替换；拒绝重新解析包依赖",
            ));
        }
        cache_graph(&manifest, resolved.clone());
    }
    let graph = &resolved.graph;
    let (alias, export) = name
        .split_once('/')
        .map_or((name, None), |(alias, export)| (alias, Some(export)));
    let dependency_edges = if let Some(opened_roots) = opened_roots {
        let current_root = opened_roots
            .matching_root_identity(current_base)
            .ok_or_else(|| {
                manifest_error(current_base, None, "当前模块不属于发现阶段的包根能力")
            })?;
        dependency_for_bound_current_root(&resolved, &manifest, current_root)?
            .map_or(&graph.root_dependencies, |dependency| {
                &dependency.locked.dependencies
            })
    } else {
        dependency_edges_for_current_base(&resolved, &manifest, current_base)
    };
    let id = dependency_edges.get(alias).ok_or_else(|| {
        manifest_error(
            &manifest.path,
            None,
            format!("当前包未声明依赖别名“{alias}”；请先执行 yanbao 加 {alias}"),
        )
    })?;
    let mut dependency = graph.packages.get(id).cloned().ok_or_else(|| {
        manifest_error(
            manifest.root.join(LOCK_NAME),
            None,
            format!("锁文件依赖边指向不存在的包“{id}”"),
        )
    })?;
    let export_name = export.unwrap_or("默认");
    let exported = dependency.locked.exports.get(export_name).ok_or_else(|| {
        manifest_error(
            &manifest.path,
            None,
            format!(
                "包“{}”未公开导出模块“{export_name}”；可用导出：{}",
                dependency.locked.name,
                dependency
                    .locked
                    .exports
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        )
    })?;
    package_path_decision(Path::new(exported), PackagePathPurpose::ModuleSource)
        .map_err(|error| package_path_manifest_error(&dependency.root, error))?;
    let mut roots = TrustedPackageRoots::default();
    resolved
        .capabilities
        .extend(&mut roots)
        .map_err(|error| package_path_manifest_error(&dependency.root, error))?;
    let requested_entry = dependency.root.join(exported);
    let entry = roots
        .resolve_existing_module_path(&requested_entry)
        .map_err(|error| package_path_manifest_error(&requested_entry, error))?
        .ok_or_else(|| {
            manifest_error(
                &requested_entry,
                None,
                "锁定包导出模块不属于解析阶段的不可变 generation",
            )
        })?;
    roots
        .authorize_module(&entry, &entry)
        .map_err(|error| package_path_manifest_error(&entry, error))?;
    dependency.entry = entry;
    Ok((dependency, resolved.capabilities))
}
