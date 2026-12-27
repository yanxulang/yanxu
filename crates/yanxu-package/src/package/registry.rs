//! 中央与本地注册表索引校验、制品缓存发布与元数据查询。

use super::*;

pub(super) fn resolve_registry(
    name: &str,
    requirement: &VersionReq,
    registry: &str,
    locked: Option<Version>,
    locked_checksum: Option<&str>,
    offline: bool,
) -> Result<ResolvedDependency, ManifestError> {
    validate_source_url_security(registry)
        .map_err(|message| manifest_error("索引来源", None, message))?;
    let source = format!("registry:{registry}");
    if let Some(registry_path) = local_registry_path(registry) {
        let package_root = registry_path.join(name);
        let version = select_registry_version(&package_root, requirement, locked.as_ref())?;
        let root = package_root.join(version.to_string());
        let resolved = lock_local(name, &root, &source, None, Some(requirement))?;
        if resolved.locked.version != version.to_string() {
            return Err(manifest_error(
                &root,
                None,
                "索引目录版本与包清单版本不一致",
            ));
        }
        return Ok(resolved);
    }
    if !secure_https_source(registry) {
        return Err(manifest_error("索引来源", None, "远程包索引须使用 HTTPS"));
    }
    if offline && locked.is_none() {
        return Err(manifest_error(
            "索引来源",
            None,
            format!("离线模式须由锁文件固定索引依赖“{name}”"),
        ));
    }
    let registry_cache = cache_root().join("registry").join(short_hash(registry));
    if let Some(version) = &locked {
        let expected_checksum = locked_checksum.ok_or_else(|| {
            manifest_error(
                &registry_cache,
                None,
                format!("锁定索引依赖“{name}”缺少内容 SHA-256"),
            )
        })?;
        if !valid_sha256(expected_checksum) {
            return Err(manifest_error(
                &registry_cache,
                None,
                format!("锁定索引依赖“{name}”的内容 SHA-256 无效"),
            ));
        }
        let key = RegistryPackageKey {
            registry_cache: &registry_cache,
            registry,
            name,
            version,
            requirement,
        };
        let _cache_lock = acquire_registry_package_lock(&key)?;
        let lookup = find_cached_registry_package_locked(&key, expected_checksum, true)?;
        if let Some(resolved) = lookup.resolved {
            return Ok(resolved);
        }
        if offline {
            if let Some(error) = lookup.invalid {
                let message = if error.code() == "PACKAGE000" {
                    format!(
                        "离线索引缓存损坏或与锁文件校验和不一致：{}；请联网重新安装",
                        error.message
                    )
                } else {
                    format!(
                        "[{}] 离线索引缓存损坏或与锁文件校验和不一致：{}；请联网重新安装",
                        error.code(),
                        error.diagnostic_message()
                    )
                };
                return Err(manifest_error(error.path, None, message));
            }
            return Err(manifest_error(
                &registry_cache,
                None,
                format!("离线模式下未缓存索引依赖“{name}”"),
            ));
        }
    }
    if offline {
        return Err(manifest_error(
            &registry_cache,
            None,
            format!("离线模式下未缓存索引依赖“{name}”"),
        ));
    }
    fs::create_dir_all(&registry_cache).map_err(|error| {
        manifest_error(&registry_cache, None, format!("不能创建索引缓存：{error}"))
    })?;
    let (index, index_path) = download_registry_index(&registry_cache, registry, name)?;
    let (version, release) =
        select_remote_registry_release(index.versions, requirement, locked.as_ref()).ok_or_else(
            || {
                manifest_error(
                    &index_path,
                    None,
                    format!("远程索引中没有满足 {requirement} 的“{name}”版本"),
                )
            },
        )?;
    if !valid_sha256(&release.checksum) {
        return Err(manifest_error(
            &index_path,
            None,
            format!("索引版本 {version} 缺少合法的制品 SHA-256"),
        ));
    }
    if !secure_https_source(&release.url) {
        return Err(manifest_error(
            &index_path,
            None,
            format!("索引版本 {version} 的制品地址须使用 HTTPS"),
        ));
    }
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry,
        name,
        version: &version,
        requirement,
    };
    let staged = stage_registry_release(&key, &release, locked_checksum)?;
    publish_registry_snapshot(&key, staged)
}

pub(super) const REGISTRY_SNAPSHOT_LAYOUT: &str = "tree-v1";

pub(super) struct RegistryPackageKey<'a> {
    pub(super) registry_cache: &'a Path,
    pub(super) registry: &'a str,
    pub(super) name: &'a str,
    pub(super) version: &'a Version,
    pub(super) requirement: &'a VersionReq,
}

pub(super) struct RegistryCacheLookup {
    pub(super) resolved: Option<ResolvedDependency>,
    pub(super) invalid: Option<ManifestError>,
}

#[derive(Debug)]
pub(super) struct RegistryTemporaryDirectory {
    pub(super) path: PathBuf,
    pub(super) retained: bool,
}

impl RegistryTemporaryDirectory {
    pub(super) fn create(parent: &Path, purpose: &str) -> Result<Self, ManifestError> {
        fs::create_dir_all(parent).map_err(|error| {
            manifest_error(parent, None, format!("不能创建索引临时目录：{error}"))
        })?;
        for _ in 0..1_024 {
            let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".{purpose}-{}-{sequence}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        retained: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(manifest_error(
                        &path,
                        None,
                        format!("不能创建唯一索引临时目录：{error}"),
                    ));
                }
            }
        }
        Err(manifest_error(parent, None, "不能分配唯一索引临时目录"))
    }

    pub(super) fn create_within(
        boundary: &Path,
        parent: &Path,
        purpose: &str,
    ) -> Result<Self, ManifestError> {
        let temporary = Self::create(parent, purpose)?;
        let canonical_boundary = fs::canonicalize(boundary).map_err(|error| {
            manifest_error(boundary, None, format!("不能定位索引缓存根目录：{error}"))
        })?;
        let canonical_temporary = fs::canonicalize(temporary.path()).map_err(|error| {
            manifest_error(
                temporary.path(),
                None,
                format!("不能定位索引临时目录：{error}"),
            )
        })?;
        if !canonical_temporary.starts_with(canonical_boundary) {
            return Err(manifest_error(
                temporary.path(),
                None,
                "索引临时目录越出缓存根目录",
            ));
        }
        Ok(temporary)
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn publish(mut self, destination: &Path) -> Result<(), ManifestError> {
        rename_directory(&self.path, destination).map_err(|error| {
            manifest_error(destination, None, format!("不能原子发布索引缓存：{error}"))
        })?;
        self.retained = true;
        Ok(())
    }
}

impl Drop for RegistryTemporaryDirectory {
    fn drop(&mut self) {
        if !self.retained {
            fs::remove_dir_all(&self.path).ok();
        }
    }
}

#[cfg(not(windows))]
pub(super) fn rename_directory(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
pub(super) fn rename_directory(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
        if encoded.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains an interior NUL",
            ));
        }
        encoded.push(0);
        Ok(encoded)
    }

    let source = wide(source)?;
    let destination = wide(destination)?;
    if unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } != 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[derive(Debug)]
pub(super) struct StagedRegistryPackage {
    pub(super) _temporary: RegistryTemporaryDirectory,
    pub(super) root: PathBuf,
    pub(super) tree_checksum: String,
    pub(super) artifact_checksum: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RegistryInstallCheckpoint {
    BeforeCopyEntry,
    CandidateCopied,
    BeforePublish,
}

pub(super) fn download_registry_index(
    registry_cache: &Path,
    registry: &str,
    name: &str,
) -> Result<(RegistryIndex, PathBuf), ManifestError> {
    let temporary = RegistryTemporaryDirectory::create_within(
        registry_cache,
        &registry_cache.join(".staging"),
        "index-download",
    )?;
    let downloaded = temporary.path().join("index.json");
    download(
        &format!("{}/{name}/index.json", registry.trim_end_matches('/')),
        &downloaded,
    )?;
    let (index, bytes) = read_registry_index_snapshot(&downloaded)?;
    let cached = registry_cache.join(format!("{}-index.json", short_hash(name)));
    crate::storage::atomic_write(&cached, &bytes).map_err(|error| {
        manifest_error(&cached, None, format!("不能原子保存索引下载结果：{error}"))
    })?;
    Ok((index, cached))
}

pub(super) fn stage_registry_release(
    key: &RegistryPackageKey<'_>,
    release: &RegistryRelease,
    expected_tree_checksum: Option<&str>,
) -> Result<StagedRegistryPackage, ManifestError> {
    let temporary = RegistryTemporaryDirectory::create_within(
        key.registry_cache,
        &key.registry_cache.join(".staging"),
        "package-download",
    )?;
    let archive = temporary.path().join("package.tar.gz");
    download(&release.url, &archive)?;
    prepare_staged_registry_package(
        key,
        temporary,
        &archive,
        &release.checksum,
        expected_tree_checksum,
    )
}

pub(super) fn prepare_staged_registry_package(
    key: &RegistryPackageKey<'_>,
    temporary: RegistryTemporaryDirectory,
    archive: &Path,
    expected_artifact_checksum: &str,
    expected_tree_checksum: Option<&str>,
) -> Result<StagedRegistryPackage, ManifestError> {
    prepare_staged_registry_package_with_hook(
        key,
        temporary,
        archive,
        expected_artifact_checksum,
        expected_tree_checksum,
        |_| Ok(()),
    )
}

pub(super) fn prepare_staged_registry_package_with_hook(
    key: &RegistryPackageKey<'_>,
    temporary: RegistryTemporaryDirectory,
    archive: &Path,
    expected_artifact_checksum: &str,
    expected_tree_checksum: Option<&str>,
    after_archive_snapshot: impl FnOnce(&Path) -> Result<(), ManifestError>,
) -> Result<StagedRegistryPackage, ManifestError> {
    if !valid_sha256(expected_artifact_checksum) {
        return Err(manifest_error(archive, None, "索引制品 SHA-256 无效"));
    }
    let archive_bytes = read_registry_archive_snapshot(archive)?;
    let actual_checksum = format!("{:x}", Sha256::digest(&archive_bytes));
    if !actual_checksum.eq_ignore_ascii_case(expected_artifact_checksum) {
        return Err(manifest_error(
            archive,
            None,
            format!("索引制品校验不符：应为 {expected_artifact_checksum}，实为 {actual_checksum}"),
        ));
    }
    after_archive_snapshot(archive)?;
    let unpacked = temporary.path().join("unpacked");
    fs::create_dir(&unpacked).map_err(|error| {
        manifest_error(&unpacked, None, format!("不能创建制品展开目录：{error}"))
    })?;
    extract_archive_bytes_safely(&archive_bytes, archive, &unpacked)?;
    let root = find_manifest_root(&unpacked)?;
    let resolved = validate_registry_root(key, &root, expected_tree_checksum)?;
    Ok(StagedRegistryPackage {
        _temporary: temporary,
        root,
        tree_checksum: resolved.locked.checksum,
        artifact_checksum: expected_artifact_checksum.to_ascii_lowercase(),
    })
}

pub(super) fn read_registry_archive_snapshot(archive: &Path) -> Result<Vec<u8>, ManifestError> {
    let metadata = fs::symlink_metadata(archive)
        .map_err(|error| manifest_error(archive, None, format!("不能检查索引制品：{error}")))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(manifest_error(
            archive,
            None,
            "索引制品必须是普通文件，不得为符号链接或特殊文件",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .open(archive)
        .map_err(|error| manifest_error(archive, None, format!("不能打开索引制品：{error}")))?;
    let opened = file.metadata().map_err(|error| {
        manifest_error(archive, None, format!("不能检查已打开的索引制品：{error}"))
    })?;
    if !opened.is_file() || opened.len() > ARCHIVE_MAX_COMPRESSED_BYTES {
        return Err(manifest_error(
            archive,
            None,
            format!(
                "索引制品压缩后为 {} 字节，超过 {} 字节上限或不是普通文件",
                opened.len(),
                ARCHIVE_MAX_COMPRESSED_BYTES
            ),
        ));
    }
    let capacity = usize::try_from(opened.len()).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(ARCHIVE_MAX_COMPRESSED_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| manifest_error(archive, None, format!("不能读取索引制品：{error}")))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > ARCHIVE_MAX_COMPRESSED_BYTES {
        return Err(manifest_error(
            archive,
            None,
            format!("索引制品压缩后超过 {ARCHIVE_MAX_COMPRESSED_BYTES} 字节上限"),
        ));
    }
    Ok(bytes)
}

pub(super) fn acquire_registry_package_lock(
    key: &RegistryPackageKey<'_>,
) -> Result<crate::storage::ProjectLock, ManifestError> {
    let identity = format!("{}\0{}", key.name, key.version);
    #[cfg(any(windows, target_os = "macos"))]
    let identity = identity.to_ascii_lowercase();
    let digest = format!("{:x}", Sha256::digest(identity.as_bytes()));
    fs::create_dir_all(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能创建索引缓存根目录：{error}"),
        )
    })?;
    let cache_metadata = fs::symlink_metadata(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能检查索引缓存根目录：{error}"),
        )
    })?;
    if cache_metadata.file_type().is_symlink()
        || !cache_metadata.is_dir()
        || standard_metadata_is_reparse(&cache_metadata)
    {
        return Err(manifest_error(
            key.registry_cache,
            None,
            "索引缓存根目录不得为链接、重解析点或特殊文件",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = cache_metadata.permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(key.registry_cache, permissions).map_err(|error| {
            manifest_error(
                key.registry_cache,
                None,
                format!("不能收紧索引缓存根目录权限：{error}"),
            )
        })?;
    }
    let canonical_cache = fs::canonicalize(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能定位索引缓存根目录：{error}"),
        )
    })?;
    let locks = canonical_cache.join(".locks");
    let lock_root = locks.join(&digest);
    reject_invalid_existing_cache_directory(&locks, "索引缓存锁目录")?;
    reject_invalid_existing_cache_directory(&lock_root, "索引缓存锁组件")?;
    reject_invalid_existing_cache_directory(&lock_root.join(".yanxu"), "索引缓存锁状态")?;
    let lock =
        crate::storage::ProjectLock::acquire_under(&canonical_cache, &[".locks", digest.as_str()])
            .map_err(|error| {
                manifest_error(&lock_root, None, format!("不能取得索引版本缓存锁：{error}"))
            })?;
    for directory in [&locks, &lock_root, &lock_root.join(".yanxu")] {
        let metadata = fs::symlink_metadata(directory).map_err(|error| {
            manifest_error(directory, None, format!("不能复验索引缓存锁组件：{error}"))
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                directory,
                None,
                "索引缓存锁组件不得为链接、重解析点或特殊文件",
            ));
        }
    }
    let lock_file = lock_root.join(".yanxu/package.lock");
    let lock_metadata = fs::symlink_metadata(&lock_file).map_err(|error| {
        manifest_error(&lock_file, None, format!("不能复验索引缓存锁文件：{error}"))
    })?;
    if lock_metadata.file_type().is_symlink()
        || !lock_metadata.is_file()
        || standard_metadata_is_reparse(&lock_metadata)
    {
        return Err(manifest_error(
            &lock_file,
            None,
            "索引缓存锁文件不得为链接、重解析点或特殊文件",
        ));
    }
    let canonical_lock = fs::canonicalize(&lock_root).map_err(|error| {
        manifest_error(&lock_root, None, format!("不能定位索引版本缓存锁：{error}"))
    })?;
    if !canonical_lock.starts_with(&canonical_cache) {
        return Err(manifest_error(
            &lock_root,
            None,
            "索引版本缓存锁越出缓存根目录",
        ));
    }
    Ok(lock)
}

#[cfg(test)]
pub(super) fn registry_snapshot_checksum_root(
    key: &RegistryPackageKey<'_>,
    checksum: &str,
) -> PathBuf {
    key.registry_cache
        .join(key.name)
        .join(".snapshots")
        .join(REGISTRY_SNAPSHOT_LAYOUT)
        .join(key.version.to_string())
        .join(checksum.to_ascii_lowercase())
}

pub(super) fn existing_registry_snapshot_checksum_root(
    key: &RegistryPackageKey<'_>,
    checksum: &str,
) -> Result<Option<PathBuf>, ManifestError> {
    let cache_metadata = fs::symlink_metadata(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能检查索引缓存根目录：{error}"),
        )
    })?;
    if cache_metadata.file_type().is_symlink()
        || !cache_metadata.is_dir()
        || standard_metadata_is_reparse(&cache_metadata)
    {
        return Err(manifest_error(
            key.registry_cache,
            None,
            "索引缓存根目录不得为链接、重解析点或特殊文件",
        ));
    }
    let mut directory = fs::canonicalize(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能定位索引缓存根目录：{error}"),
        )
    })?;
    for component in [
        key.name.to_owned(),
        ".snapshots".to_owned(),
        REGISTRY_SNAPSHOT_LAYOUT.to_owned(),
        key.version.to_string(),
        checksum.to_ascii_lowercase(),
    ] {
        let relative = Path::new(&component);
        if relative.components().count() != 1
            || !matches!(relative.components().next(), Some(Component::Normal(_)))
        {
            return Err(manifest_error(
                &directory,
                None,
                "索引快照目录组件不是单一普通路径名",
            ));
        }
        let path = directory.join(component);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(manifest_error(
                    &path,
                    None,
                    format!("不能检查索引快照目录：{error}"),
                ));
            }
        };
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                &path,
                None,
                "索引快照目录不得为链接、重解析点或特殊文件",
            ));
        }
        let canonical = fs::canonicalize(&path).map_err(|error| {
            manifest_error(&path, None, format!("不能定位索引快照目录：{error}"))
        })?;
        if !canonical.starts_with(&directory) {
            return Err(manifest_error(&path, None, "索引快照目录越出缓存边界"));
        }
        directory = canonical;
    }
    Ok(Some(directory))
}

pub(super) fn create_registry_snapshot_checksum_root(
    key: &RegistryPackageKey<'_>,
    checksum: &str,
) -> Result<PathBuf, ManifestError> {
    let mut directory = fs::canonicalize(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能定位索引缓存根目录：{error}"),
        )
    })?;
    for component in [
        key.name.to_owned(),
        ".snapshots".to_owned(),
        REGISTRY_SNAPSHOT_LAYOUT.to_owned(),
        key.version.to_string(),
        checksum.to_ascii_lowercase(),
    ] {
        directory = create_checked_cache_directory(&directory, &component, "索引快照目录")?;
    }
    Ok(directory)
}

#[cfg(unix)]
pub(super) fn sync_registry_directory_parent(path: &Path) -> Result<(), ManifestError> {
    let parent = path
        .parent()
        .ok_or_else(|| manifest_error(path, None, "索引快照目录没有可同步的父目录"))?;
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| manifest_error(parent, None, format!("不能同步索引快照父目录：{error}")))
}

#[cfg(not(unix))]
pub(super) fn sync_registry_directory_parent(_path: &Path) -> Result<(), ManifestError> {
    Ok(())
}

pub(super) fn registry_legacy_root(key: &RegistryPackageKey<'_>) -> PathBuf {
    key.registry_cache
        .join(key.name)
        .join(key.version.to_string())
}

pub(super) fn registry_generation_destination(
    checksum_root: &Path,
    artifact_checksum: &str,
) -> Result<PathBuf, ManifestError> {
    if !valid_sha256(artifact_checksum) {
        return Err(manifest_error(
            checksum_root,
            None,
            "索引 generation 身份必须是 SHA-256",
        ));
    }
    let primary = checksum_root.join(artifact_checksum);
    match fs::symlink_metadata(&primary) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(primary),
        Ok(_) => {}
        Err(error) => {
            return Err(manifest_error(
                &primary,
                None,
                format!("不能检查索引快照发布位置：{error}"),
            ));
        }
    }
    for _ in 0..1_024 {
        let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let repair = checksum_root.join(format!(
            "{artifact_checksum}-repair-{}-{sequence}",
            std::process::id()
        ));
        match fs::symlink_metadata(&repair) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(repair),
            Ok(_) => continue,
            Err(error) => {
                return Err(manifest_error(
                    &repair,
                    None,
                    format!("不能检查索引快照修复位置：{error}"),
                ));
            }
        }
    }
    Err(manifest_error(
        checksum_root,
        None,
        "不能分配唯一索引快照发布位置",
    ))
}

pub(super) fn validate_registry_root(
    key: &RegistryPackageKey<'_>,
    root: &Path,
    expected_tree_checksum: Option<&str>,
) -> Result<ResolvedDependency, ManifestError> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|error| manifest_error(root, None, format!("不能检查索引包缓存：{error}")))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            root,
            None,
            "索引包缓存根必须是普通非重解析目录",
        ));
    }
    if let Some(expected) = expected_tree_checksum
        && !valid_sha256(expected)
    {
        return Err(manifest_error(root, None, "索引包内容 SHA-256 无效"));
    }
    validate_published_package_tree(root)?;
    let source = format!("registry:{}", key.registry);
    let mut resolved = lock_local(key.name, root, &source, None, Some(key.requirement))?;
    if resolved.locked.version != key.version.to_string() {
        return Err(manifest_error(
            &resolved.root,
            None,
            format!(
                "索引选择版本 {}，包清单却声明 {}",
                key.version, resolved.locked.version
            ),
        ));
    }
    if let Some(expected) = expected_tree_checksum {
        if resolved.locked.checksum != expected && !tree_checksum_matches(&resolved.root, expected)?
        {
            return Err(manifest_error(
                &resolved.root,
                None,
                format!(
                    "索引包内容校验不符：应为 {expected}，实为 {}",
                    resolved.locked.checksum
                ),
            ));
        }
        resolved.locked.checksum = expected.to_owned();
    }
    let canonical_cache = fs::canonicalize(key.registry_cache).map_err(|error| {
        manifest_error(
            key.registry_cache,
            None,
            format!("不能定位索引缓存根目录：{error}"),
        )
    })?;
    if !resolved.root.starts_with(&canonical_cache) {
        return Err(manifest_error(
            &resolved.root,
            None,
            "索引包缓存越出缓存根目录",
        ));
    }
    Ok(resolved)
}

pub(super) fn validate_published_package_tree(root: &Path) -> Result<(), ManifestError> {
    let mut directories = vec![root.to_path_buf()];
    let mut paths = PortablePackagePaths::default();
    while let Some(directory) = directories.pop() {
        let entries = fs::read_dir(&directory).map_err(|error| {
            manifest_error(&directory, None, format!("不能遍历发布包内容：{error}"))
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                manifest_error(&directory, None, format!("不能读取发布包目录项：{error}"))
            })?;
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("walk under published root");
            match package_path_decision(relative, PackagePathPurpose::YxpEntry)
                .map_err(|error| package_path_manifest_error(&path, error))?
            {
                PackagePathDecision::Include => {}
                PackagePathDecision::Exclude(_) => {
                    let error =
                        package_path_decision(relative, PackagePathPurpose::ManifestReference)
                            .expect_err(
                                "excluded package path must be rejected as a manifest reference",
                            );
                    return Err(package_path_manifest_error(&path, error));
                }
            }
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                manifest_error(&path, None, format!("不能检查发布包内容：{error}"))
            })?;
            if metadata.is_dir() {
                paths
                    .insert_directory(relative)
                    .map_err(|error| package_path_manifest_error(&path, error))?;
            } else {
                paths
                    .insert(relative)
                    .map_err(|error| package_path_manifest_error(&path, error))?;
            }
            if metadata.file_type().is_symlink() || standard_metadata_is_reparse(&metadata) {
                return Err(manifest_error(
                    &path,
                    None,
                    "发布包不得包含符号链接或重解析点",
                ));
            }
            if metadata.is_dir() {
                directories.push(path);
            } else if !metadata.is_file() {
                return Err(manifest_error(&path, None, "发布包不得包含特殊文件"));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_registry_generation(
    key: &RegistryPackageKey<'_>,
    root: &Path,
    expected_tree_checksum: &str,
) -> Result<ResolvedDependency, ManifestError> {
    validate_registry_root(key, root, Some(expected_tree_checksum))?;
    set_resolution_generation_read_only(root)?;
    validate_registry_root(key, root, Some(expected_tree_checksum))
}

pub(super) fn registry_legacy_generation_id(expected_tree_checksum: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"yanxu-registry-legacy-generation-v1\0");
    digest.update(expected_tree_checksum.to_ascii_lowercase().as_bytes());
    format!("{:x}", digest.finalize())
}

pub(super) fn publish_registry_tree_locked(
    key: &RegistryPackageKey<'_>,
    source_root: &Path,
    tree_checksum: &str,
    generation_id: &str,
    checkpoint: &mut impl FnMut(RegistryInstallCheckpoint, &Path) -> Result<(), ManifestError>,
) -> Result<ResolvedDependency, ManifestError> {
    if !valid_sha256(tree_checksum) || !valid_sha256(generation_id) {
        return Err(manifest_error(
            source_root,
            None,
            "索引 generation 的内容摘要或身份不是 SHA-256",
        ));
    }
    validate_registry_root(key, source_root, Some(tree_checksum))?;
    let checksum_root = create_registry_snapshot_checksum_root(key, tree_checksum)?;
    let candidate =
        RegistryTemporaryDirectory::create_within(key.registry_cache, &checksum_root, "candidate")?;
    copy_registry_tree_with_checkpoint(source_root, candidate.path(), checkpoint)?;
    checkpoint(RegistryInstallCheckpoint::CandidateCopied, candidate.path())?;
    validate_registry_root(key, candidate.path(), Some(tree_checksum))?;

    let generation = registry_generation_destination(&checksum_root, generation_id)?;
    checkpoint(RegistryInstallCheckpoint::BeforePublish, &generation)?;
    prepare_resolution_generation_for_publish(candidate.path())?;
    validate_registry_root(key, candidate.path(), Some(tree_checksum))?;
    candidate.publish(&generation)?;
    sync_registry_directory_parent(&generation)?;
    finalize_published_resolution_generation_root(&generation)?;
    validate_registry_generation(key, &generation, tree_checksum)
}

pub(super) fn migrate_legacy_registry_package_locked(
    key: &RegistryPackageKey<'_>,
    legacy: &Path,
    expected_tree_checksum: &str,
) -> Result<ResolvedDependency, ManifestError> {
    let generation_id = registry_legacy_generation_id(expected_tree_checksum);
    publish_registry_tree_locked(
        key,
        legacy,
        expected_tree_checksum,
        &generation_id,
        &mut |_, _| Ok(()),
    )
}

pub(super) fn find_cached_registry_package_locked(
    key: &RegistryPackageKey<'_>,
    expected_tree_checksum: &str,
    include_legacy: bool,
) -> Result<RegistryCacheLookup, ManifestError> {
    let package_component = Path::new(key.name);
    if package_component.components().count() != 1
        || !matches!(
            package_component.components().next(),
            Some(Component::Normal(_))
        )
    {
        return Err(manifest_error(
            key.registry_cache,
            None,
            "索引包名不能用作单一缓存路径组件",
        ));
    }
    if !valid_sha256(expected_tree_checksum) {
        return Err(manifest_error(
            key.registry_cache,
            None,
            "索引包内容 SHA-256 无效",
        ));
    }
    let mut invalid = None;
    match existing_registry_snapshot_checksum_root(key, expected_tree_checksum) {
        Ok(Some(checksum_root)) => {
            let mut generations = fs::read_dir(&checksum_root)
                .map_err(|error| {
                    manifest_error(
                        &checksum_root,
                        None,
                        format!("不能读取索引快照目录：{error}"),
                    )
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| {
                    manifest_error(&checksum_root, None, format!("不能读取索引快照项：{error}"))
                })?;
            generations.sort_by_key(std::fs::DirEntry::file_name);
            for generation in generations {
                if generation.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                let path = generation.path();
                match generation.file_type() {
                    Ok(file_type) if file_type.is_dir() && !file_type.is_symlink() => {
                        match validate_registry_generation(key, &path, expected_tree_checksum) {
                            Ok(resolved) => {
                                return Ok(RegistryCacheLookup {
                                    resolved: Some(resolved),
                                    invalid,
                                });
                            }
                            Err(error) => {
                                invalid.get_or_insert(error);
                            }
                        }
                    }
                    Ok(_) => {
                        invalid.get_or_insert_with(|| {
                            manifest_error(&path, None, "索引快照项类型无效")
                        });
                    }
                    Err(error) => {
                        invalid.get_or_insert_with(|| {
                            manifest_error(&path, None, format!("不能检查索引快照项：{error}"))
                        });
                    }
                }
            }
        }
        Ok(None) => {}
        Err(error) => invalid = Some(error),
    }
    if include_legacy {
        let legacy = registry_legacy_root(key);
        match fs::symlink_metadata(&legacy) {
            Ok(_) => {
                match migrate_legacy_registry_package_locked(key, &legacy, expected_tree_checksum) {
                    Ok(resolved) => {
                        return Ok(RegistryCacheLookup {
                            resolved: Some(resolved),
                            invalid,
                        });
                    }
                    Err(error) => {
                        invalid.get_or_insert(error);
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                invalid.get_or_insert_with(|| {
                    manifest_error(&legacy, None, format!("不能检查旧索引缓存：{error}"))
                });
            }
        }
    }
    Ok(RegistryCacheLookup {
        resolved: None,
        invalid,
    })
}

pub(super) fn publish_registry_snapshot(
    key: &RegistryPackageKey<'_>,
    staged: StagedRegistryPackage,
) -> Result<ResolvedDependency, ManifestError> {
    publish_registry_snapshot_with_checkpoint(key, staged, |_, _| Ok(()))
}

pub(super) fn publish_registry_snapshot_with_checkpoint(
    key: &RegistryPackageKey<'_>,
    staged: StagedRegistryPackage,
    mut checkpoint: impl FnMut(RegistryInstallCheckpoint, &Path) -> Result<(), ManifestError>,
) -> Result<ResolvedDependency, ManifestError> {
    let staged_resolved = validate_registry_root(key, &staged.root, Some(&staged.tree_checksum))?;
    if staged_resolved.locked.checksum != staged.tree_checksum {
        return Err(manifest_error(
            &staged.root,
            None,
            "索引暂存内容在发布前发生变化",
        ));
    }
    let _cache_lock = acquire_registry_package_lock(key)?;
    let lookup = find_cached_registry_package_locked(key, &staged.tree_checksum, false)?;
    if let Some(resolved) = lookup.resolved {
        return Ok(resolved);
    }
    publish_registry_tree_locked(
        key,
        &staged.root,
        &staged.tree_checksum,
        &staged.artifact_checksum,
        &mut checkpoint,
    )
}

#[doc(hidden)]
pub fn registry_release_metadata(
    registry: &str,
    name: &str,
    version: &Version,
    offline: bool,
) -> Result<Option<RegistryReleaseMetadata>, ManifestError> {
    validate_source_url_security(registry)
        .map_err(|message| manifest_error("索引来源", None, message))?;
    let index_path = if let Some(registry_path) = local_registry_path(registry) {
        registry_path.join(name).join("index.json")
    } else {
        if !secure_https_source(registry) {
            return Err(manifest_error("索引来源", None, "远程包索引须使用 HTTPS"));
        }
        let registry_cache = cache_root().join("registry").join(short_hash(registry));
        if !offline {
            fs::create_dir_all(&registry_cache).map_err(|error| {
                manifest_error(&registry_cache, None, format!("不能创建索引缓存：{error}"))
            })?;
        }
        let index_path = registry_cache.join(format!("{}-index.json", short_hash(name)));
        if !offline {
            download(
                &format!("{}/{name}/index.json", registry.trim_end_matches('/')),
                &index_path,
            )?;
        }
        index_path
    };
    match fs::symlink_metadata(&index_path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(manifest_error(
                &index_path,
                None,
                format!("不能检查索引元数据：{error}"),
            ));
        }
    }
    let index = read_registry_index(&index_path)?;
    Ok(index
        .versions
        .into_iter()
        .find(|release| release.version == version.to_string())
        .map(|release| RegistryReleaseMetadata {
            url: release.url,
            checksum: release.checksum,
            yanked: release.yanked,
            vulnerabilities: release.vulnerabilities,
        }))
}

pub(super) fn local_registry_path(registry: &str) -> Option<PathBuf> {
    registry
        .strip_prefix("file://")
        .map(PathBuf::from)
        .or_else(|| {
            let path = PathBuf::from(registry);
            path.is_dir().then_some(path)
        })
}

pub(super) fn read_registry_index(path: &Path) -> Result<RegistryIndex, ManifestError> {
    read_registry_index_snapshot(path).map(|(index, _)| index)
}

pub(super) fn read_registry_index_snapshot(
    path: &Path,
) -> Result<(RegistryIndex, Vec<u8>), ManifestError> {
    let bytes = read_stable_metadata_file_snapshot(path, REGISTRY_INDEX_MAX_BYTES, "索引元数据")?;
    reject_duplicate_registry_json_keys(path, &bytes)?;
    let index: RegistryIndex = serde_json::from_slice(&bytes)
        .map_err(|error| manifest_error(path, None, format!("索引元数据无效：{error}")))?;
    validate_registry_index(path, &index)?;
    Ok((index, bytes))
}

pub(super) fn reject_duplicate_registry_json_keys(
    path: &Path,
    payload: &[u8],
) -> Result<(), ManifestError> {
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
        .map_err(|error| manifest_error(path, None, format!("索引元数据无效：{error}")))
}

pub(super) fn validate_registry_index(
    path: &Path,
    index: &RegistryIndex,
) -> Result<(), ManifestError> {
    if index.versions.len() > REGISTRY_INDEX_MAX_VERSIONS {
        return Err(manifest_error(
            path,
            None,
            format!(
                "索引版本数量 {} 超过上限 {REGISTRY_INDEX_MAX_VERSIONS}",
                index.versions.len()
            ),
        ));
    }
    let mut versions = BTreeSet::new();
    for release in &index.versions {
        Version::parse(&release.version).map_err(|error| {
            manifest_error(
                path,
                None,
                format!("索引版本“{}”无效：{error}", release.version),
            )
        })?;
        if !versions.insert(release.version.as_str()) {
            return Err(manifest_error(
                path,
                None,
                format!("索引版本重复：{}", release.version),
            ));
        }
        if release.url.is_empty()
            || release.checksum.is_empty()
            || release.version.len() > 128
            || release.url.len() > REGISTRY_RELEASE_URL_MAX_BYTES
            || release.checksum.len() > 128
            || release
                .version
                .chars()
                .chain(release.url.chars())
                .chain(release.checksum.chars())
                .any(char::is_control)
        {
            return Err(manifest_error(
                path,
                None,
                "索引版本字段为空、过长或包含控制字符",
            ));
        }
        if validate_artifact_source_security(&release.url).is_err() {
            return Err(manifest_error(path, None, SOURCE_SECURITY_ERROR));
        }
        let Some(vulnerabilities) = &release.vulnerabilities else {
            continue;
        };
        if vulnerabilities.len() > REGISTRY_VULNERABILITY_MAX_COUNT {
            return Err(manifest_error(
                path,
                None,
                format!(
                    "版本 {} 的漏洞数量超过上限 {REGISTRY_VULNERABILITY_MAX_COUNT}",
                    release.version
                ),
            ));
        }
        for vulnerability in vulnerabilities {
            let reference = vulnerability.url.as_deref().unwrap_or("");
            if vulnerability.id.len() > REGISTRY_VULNERABILITY_ID_MAX_BYTES
                || vulnerability.severity.len() > 32
                || vulnerability.summary.len() > REGISTRY_VULNERABILITY_SUMMARY_MAX_BYTES
                || reference.len() > REGISTRY_RELEASE_URL_MAX_BYTES
                || vulnerability
                    .id
                    .chars()
                    .chain(vulnerability.severity.chars())
                    .chain(vulnerability.summary.chars())
                    .chain(reference.chars())
                    .any(char::is_control)
            {
                return Err(manifest_error(
                    path,
                    None,
                    format!("版本 {} 的漏洞元数据过长或包含控制字符", release.version),
                ));
            }
            if !reference.is_empty() && validate_advisory_source_security(reference).is_err() {
                return Err(manifest_error(path, None, SOURCE_SECURITY_ERROR));
            }
        }
    }
    Ok(())
}

pub(super) fn select_remote_registry_release(
    releases: Vec<RegistryRelease>,
    requirement: &VersionReq,
    locked: Option<&Version>,
) -> Option<(Version, RegistryRelease)> {
    let mut candidates = releases
        .into_iter()
        .filter_map(|release| {
            let version = Version::parse(&release.version).ok()?;
            (requirement.matches(&version)
                && locked.is_none_or(|locked| locked == &version)
                && (locked.is_some() || release.yanked != Some(true)))
            .then_some((version, release))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    candidates.pop()
}

pub(super) fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn select_registry_version(
    package_root: &Path,
    requirement: &VersionReq,
    locked: Option<&Version>,
) -> Result<Version, ManifestError> {
    let index_path = package_root.join("index.json");
    match fs::symlink_metadata(&index_path) {
        Ok(_) => {
            let index = read_registry_index(&index_path)?;
            return select_remote_registry_release(
                index
                    .versions
                    .into_iter()
                    .filter(|release| package_root.join(&release.version).is_dir())
                    .collect(),
                requirement,
                locked,
            )
            .map(|(version, _)| version)
            .ok_or_else(|| {
                manifest_error(
                    package_root,
                    None,
                    format!("索引中没有满足 {requirement} 的未撤回版本"),
                )
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(manifest_error(
                &index_path,
                None,
                format!("不能检查索引元数据：{error}"),
            ));
        }
    }
    if let Some(locked) = locked {
        if requirement.matches(locked) && package_root.join(locked.to_string()).is_dir() {
            return Ok(locked.clone());
        }
        return Err(manifest_error(
            package_root,
            None,
            format!("锁定版本 {locked} 不在索引中或不满足 {requirement}"),
        ));
    }
    let mut versions = fs::read_dir(package_root)
        .map_err(|error| manifest_error(package_root, None, format!("不能读取包索引：{error}")))?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| Version::parse(&entry.file_name().to_string_lossy()).ok())
        .filter(|version| requirement.matches(version))
        .collect::<Vec<_>>();
    versions.sort();
    versions.pop().ok_or_else(|| {
        manifest_error(
            package_root,
            None,
            format!("索引中没有满足 {requirement} 的版本"),
        )
    })
}
pub(super) fn short_hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..24].into()
}

pub(super) fn cache_root() -> PathBuf {
    if let Some(root) = std::env::var_os("YANXU_CACHE") {
        return PathBuf::from(root);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".yanxu")
        .join("缓存")
}

pub(super) fn download(url: &str, destination: &Path) -> Result<(), ManifestError> {
    validate_artifact_source_security(url)
        .map_err(|message| manifest_error(destination, None, message))?;
    if !secure_https_source(url) {
        return Err(manifest_error(
            destination,
            None,
            "远程下载来源须使用 HTTPS",
        ));
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| manifest_error(destination, None, format!("不能创建下载目录：{error}")))?;
    let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let file_name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "registry-download".into());
    let temporary = parent.join(format!(
        ".{file_name}.download-{}-{sequence}",
        std::process::id()
    ));
    let result = (|| {
        run_command(
            Command::new("curl")
                .arg("--proto")
                .arg("=https")
                .arg("--proto-redir")
                .arg("=https")
                .arg("--tlsv1.2")
                .arg("--fail")
                .arg("--silent")
                .arg("--show-error")
                .arg("--location")
                .arg("--max-time")
                .arg("30")
                .arg("--max-filesize")
                .arg(ARCHIVE_MAX_COMPRESSED_BYTES.to_string())
                .arg("--output")
                .arg(&temporary)
                .arg(url),
            destination,
            "下载索引资源",
        )?;
        let bytes = read_stable_metadata_file_snapshot(
            &temporary,
            ARCHIVE_MAX_COMPRESSED_BYTES,
            "下载结果",
        )?;
        crate::storage::atomic_write(destination, &bytes).map_err(|error| {
            manifest_error(destination, None, format!("不能原子保存下载结果：{error}"))
        })
    })();
    fs::remove_file(temporary).ok();
    result
}

pub(super) fn copy_registry_tree_with_checkpoint(
    source: &Path,
    destination: &Path,
    checkpoint: &mut impl FnMut(RegistryInstallCheckpoint, &Path) -> Result<(), ManifestError>,
) -> Result<(), ManifestError> {
    fs::create_dir_all(destination)
        .map_err(|error| manifest_error(destination, None, format!("不能创建缓存目录：{error}")))?;
    for entry in fs::read_dir(source)
        .map_err(|error| manifest_error(source, None, format!("不能读取展开制品：{error}")))?
    {
        let entry = entry
            .map_err(|error| manifest_error(source, None, format!("不能读取制品项：{error}")))?;
        let destination = destination.join(entry.file_name());
        let file_type = entry.file_type().map_err(|error| {
            manifest_error(entry.path(), None, format!("不能检查制品项类型：{error}"))
        })?;
        checkpoint(RegistryInstallCheckpoint::BeforeCopyEntry, &entry.path())?;
        if file_type.is_dir() {
            copy_registry_tree_with_checkpoint(&entry.path(), &destination, checkpoint)?;
        } else if file_type.is_file() {
            let mut source = OpenOptions::new()
                .read(true)
                .open(entry.path())
                .map_err(|error| {
                    manifest_error(entry.path(), None, format!("不能读取制品缓存源：{error}"))
                })?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)
                .map_err(|error| {
                    manifest_error(&destination, None, format!("不能创建制品缓存：{error}"))
                })?;
            io::copy(&mut source, &mut output).map_err(|error| {
                manifest_error(&destination, None, format!("不能写入制品缓存：{error}"))
            })?;
            output.sync_all().map_err(|error| {
                manifest_error(&destination, None, format!("不能同步制品缓存：{error}"))
            })?;
        } else {
            return Err(manifest_error(entry.path(), None, "制品含特殊文件"));
        }
    }
    #[cfg(unix)]
    fs::File::open(destination)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| {
            manifest_error(destination, None, format!("不能同步制品缓存目录：{error}"))
        })?;
    Ok(())
}
