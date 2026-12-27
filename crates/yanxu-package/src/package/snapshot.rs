//! 身份稳定的文件/包目录树快照、内容校验和与解析代次发布。

use super::*;

/// 从已经规范化的模块路径读取一份身份稳定的 UTF-8 快照。
///
/// 打开前、已打开句柄和读取后路径必须始终指向同一普通文件；受支持平台会以
/// no-follow、non-blocking 或重解析点检查避免竞态替换成链接或特殊文件后阻塞。
#[doc(hidden)]
pub fn read_module_source_snapshot(path: &Path) -> Result<String, ManifestError> {
    if !path.is_absolute() {
        return Err(manifest_error(path, None, "模块快照路径必须是规范绝对路径"));
    }
    let expected_root = path
        .parent()
        .ok_or_else(|| manifest_error(path, None, "模块快照路径缺少父目录"))?;
    let bytes = read_package_file_snapshot(
        expected_root,
        path,
        MODULE_SOURCE_MAX_BYTES,
        "模块源码",
        Some(PACKAGE_MODULE_SOURCE_LIMIT_CODE),
    )?;
    String::from_utf8(bytes)
        .map_err(|error| manifest_error(path, None, format!("模块源码不是 UTF-8：{error}")))
}

/// 相对已经打开的可信包根读取模块；包根被重命名或同名替换时，仍只访问
/// 原目录句柄所代表的树。包外路径沿用普通稳定快照。
#[doc(hidden)]
pub fn read_module_source_snapshot_in(
    roots: &TrustedPackageRoots,
    path: &Path,
) -> Result<String, ManifestError> {
    match roots
        .resolve_existing_module_file(path)
        .map_err(|error| package_path_manifest_error(path, error))?
    {
        Some(resolved) => read_resolved_module_source_snapshot(resolved),
        None => {
            let expected_root = path
                .parent()
                .ok_or_else(|| manifest_error(path, None, "模块快照路径缺少父目录"))?;
            let bytes = read_package_file_snapshot(
                expected_root,
                path,
                MODULE_SOURCE_MAX_BYTES,
                "模块源码",
                Some(PACKAGE_MODULE_SOURCE_LIMIT_CODE),
            )?;
            String::from_utf8(bytes)
                .map_err(|error| manifest_error(path, None, format!("模块源码不是 UTF-8：{error}")))
        }
    }
}

/// 从已经规范化的普通文件路径读取一份身份稳定且有界的字节快照。
#[doc(hidden)]
pub fn read_stable_regular_file_snapshot(
    path: &Path,
    max_bytes: u64,
) -> Result<Vec<u8>, ManifestError> {
    if !path.is_absolute() {
        return Err(manifest_error(path, None, "文件快照路径必须是规范绝对路径"));
    }
    let expected_root = path
        .parent()
        .ok_or_else(|| manifest_error(path, None, "文件快照路径缺少父目录"))?;
    read_package_file_snapshot(expected_root, path, max_bytes, "文件", None)
}

/// 相对已经打开的可信包根读取普通文件；包外路径沿用普通稳定快照。
#[doc(hidden)]
pub fn read_stable_regular_file_snapshot_in(
    roots: &TrustedPackageRoots,
    path: &Path,
    max_bytes: u64,
) -> Result<Vec<u8>, ManifestError> {
    match roots
        .resolve_existing_file(path, PackagePathPurpose::ManifestReference)
        .map_err(|error| package_path_manifest_error(path, error))?
    {
        Some(resolved) => read_resolved_regular_file_snapshot(resolved, max_bytes, "文件"),
        None => read_stable_regular_file_snapshot(path, max_bytes),
    }
}

/// 统一验证内存或宿主直接提供的模块源码字节数。
#[doc(hidden)]
pub fn validate_module_source_size(
    path: impl AsRef<Path>,
    byte_len: u64,
) -> Result<(), ManifestError> {
    if byte_len > MODULE_SOURCE_MAX_BYTES {
        return Err(snapshot_limit_error(
            path.as_ref(),
            "模块源码",
            MODULE_SOURCE_MAX_BYTES,
            Some(PACKAGE_MODULE_SOURCE_LIMIT_CODE),
        ));
    }
    Ok(())
}

/// 只消费安全解析令牌中已经打开的模块句柄。
#[doc(hidden)]
pub fn read_resolved_module_source_snapshot(
    resolved: ResolvedPackageFile,
) -> Result<String, ManifestError> {
    let path = resolved.path().to_path_buf();
    let bytes = read_opened_regular_file_snapshot(
        resolved.into_file(),
        &path,
        MODULE_SOURCE_MAX_BYTES,
        "模块源码",
        Some(PACKAGE_MODULE_SOURCE_LIMIT_CODE),
    )?;
    String::from_utf8(bytes)
        .map_err(|error| manifest_error(&path, None, format!("模块源码不是 UTF-8：{error}")))
}

/// 从解析阶段持有的普通文件句柄读取有界快照。
#[doc(hidden)]
pub fn read_resolved_regular_file_snapshot(
    resolved: ResolvedPackageFile,
    max_bytes: u64,
    kind: &str,
) -> Result<Vec<u8>, ManifestError> {
    let path = resolved.path().to_path_buf();
    read_opened_regular_file_snapshot(resolved.into_file(), &path, max_bytes, kind, None)
}

pub(super) fn read_opened_regular_file_snapshot(
    file: fs::File,
    path: &Path,
    max_bytes: u64,
    kind: &str,
    limit_code: Option<&str>,
) -> Result<Vec<u8>, ManifestError> {
    read_opened_regular_file_snapshot_with_hook(file, path, max_bytes, kind, limit_code, || Ok(()))
}

pub(super) fn read_opened_regular_file_snapshot_with_hook(
    mut file: fs::File,
    path: &Path,
    max_bytes: u64,
    kind: &str,
    limit_code: Option<&str>,
    after_first_read: impl FnOnce() -> Result<(), ManifestError>,
) -> Result<Vec<u8>, ManifestError> {
    let before = file
        .metadata()
        .map_err(|error| manifest_error(path, None, format!("不能检查已打开的{kind}：{error}")))?;
    if !before.is_file() {
        return Err(manifest_error(path, None, format!("{kind}必须是普通文件")));
    }
    if before.len() > max_bytes {
        return Err(snapshot_limit_error(path, kind, max_bytes, limit_code));
    }
    let capacity = usize::try_from(before.len())
        .map_err(|_| manifest_error(path, None, format!("{kind}大小无法由当前平台安全分配")))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).map_err(|error| {
        manifest_error(path, None, format!("不能为{kind}快照分配内存：{error}"))
    })?;
    (&mut file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| manifest_error(path, None, format!("不能读取{kind}：{error}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(snapshot_limit_error(path, kind, max_bytes, limit_code));
    }
    let after_first = file
        .metadata()
        .map_err(|error| manifest_error(path, None, format!("不能复验已打开的{kind}：{error}")))?;
    if !after_first.is_file()
        || before.len() != bytes.len() as u64
        || after_first.len() != bytes.len() as u64
        || metadata_modified_changed(&before, &after_first)
    {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}在读取期间发生变化"),
        ));
    }

    after_first_read()?;
    file.seek(SeekFrom::Start(0)).map_err(|error| {
        manifest_error(path, None, format!("不能重新定位{kind}以复验内容：{error}"))
    })?;
    let offset = {
        let mut verifier = (&mut file).take(max_bytes.saturating_add(1));
        let mut buffer = [0_u8; 64 * 1024];
        let mut offset = 0_usize;
        loop {
            let read = verifier.read(&mut buffer).map_err(|error| {
                manifest_error(path, None, format!("不能再次读取{kind}以复验内容：{error}"))
            })?;
            if read == 0 {
                break;
            }
            let end = offset.saturating_add(read);
            if end > bytes.len() || bytes[offset..end] != buffer[..read] {
                return Err(manifest_error(
                    path,
                    None,
                    format!("{kind}在快照复验期间发生同长或原地变化"),
                ));
            }
            offset = end;
        }
        offset
    };
    let after_second = file
        .metadata()
        .map_err(|error| manifest_error(path, None, format!("不能完成{kind}内容复验：{error}")))?;
    if offset != bytes.len()
        || !after_second.is_file()
        || after_second.len() != bytes.len() as u64
        || metadata_modified_changed(&after_first, &after_second)
    {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}在快照复验期间发生变化"),
        ));
    }
    Ok(bytes)
}

pub(super) fn snapshot_limit_error(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    code: Option<&str>,
) -> ManifestError {
    let message = format!("{kind}不得超过 {max_bytes} 字节");
    manifest_error(
        path,
        None,
        code.map_or(message.clone(), |code| format!("[{code}] {message}")),
    )
}

#[cfg(not(target_os = "wasi"))]
pub(super) fn open_regular_file_for_snapshot(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !is_regular_file_metadata(&file.metadata()?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "文件必须是普通文件，不得为符号链接、重解析点或特殊文件",
        ));
    }
    Ok(file)
}

#[cfg(target_os = "wasi")]
pub(super) fn open_regular_file_for_snapshot(path: &Path) -> io::Result<fs::File> {
    use rustix::fs::{AtFlags, Mode, OFlags, fstat, openat, readlinkat, statat};

    let before =
        statat(rustix::fs::CWD, path, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
    let before_identity = wasi_regular_file_identity(&before)?;
    match readlinkat(rustix::fs::CWD, path, Vec::new()) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "文件不得为符号链接",
            ));
        }
        Err(error) if error == rustix::io::Errno::INVAL => {}
        Err(error) => return Err(io::Error::from(error)),
    }
    let descriptor = openat(
        rustix::fs::CWD,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let opened = fstat(&descriptor).map_err(io::Error::from)?;
    let opened_identity = wasi_regular_file_identity(&opened)?;
    let after =
        statat(rustix::fs::CWD, path, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
    let after_identity = wasi_regular_file_identity(&after)?;
    if before_identity != opened_identity || opened_identity != after_identity {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "文件在打开期间被替换或 WASI 宿主没有保持描述符绑定",
        ));
    }
    Ok(descriptor.into())
}

#[cfg(target_os = "wasi")]
pub(super) fn wasi_regular_file_identity(metadata: &rustix::fs::Stat) -> io::Result<(u64, u64)> {
    if rustix::fs::FileType::from_raw_mode(metadata.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "文件必须是普通文件，不得为符号链接或特殊文件",
        ));
    }
    if metadata.st_dev == 0 || metadata.st_ino == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "WASI 宿主未提供非零文件设备号与索引号",
        ));
    }
    Ok((metadata.st_dev, metadata.st_ino))
}

#[cfg(windows)]
pub(super) fn windows_file_identity(file: &fs::File) -> io::Result<(u64, [u8; 16])> {
    use std::mem::MaybeUninit;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut information = MaybeUninit::<FILE_ID_INFO>::zeroed();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            information.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let information = unsafe { information.assume_init() };
    Ok((
        information.VolumeSerialNumber,
        information.FileId.Identifier,
    ))
}

#[cfg(all(unix, not(target_os = "wasi")))]
pub(super) fn same_opened_file_identity(left: &fs::File, right: &fs::File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let left = left.metadata()?;
    let right = right.metadata()?;
    Ok(left.dev() == right.dev() && left.ino() == right.ino())
}

#[cfg(windows)]
pub(super) fn same_opened_file_identity(left: &fs::File, right: &fs::File) -> io::Result<bool> {
    Ok(windows_file_identity(left)? == windows_file_identity(right)?)
}

#[cfg(target_os = "wasi")]
pub(super) fn same_opened_file_identity(left: &fs::File, right: &fs::File) -> io::Result<bool> {
    let left = rustix::fs::fstat(left).map_err(io::Error::from)?;
    let right = rustix::fs::fstat(right).map_err(io::Error::from)?;
    Ok(wasi_regular_file_identity(&left)? == wasi_regular_file_identity(&right)?)
}

#[cfg(not(any(unix, windows, target_os = "wasi")))]
pub(super) fn same_opened_file_identity(left: &fs::File, right: &fs::File) -> io::Result<bool> {
    let left = left.metadata()?;
    let right = right.metadata()?;
    Ok(left.is_file()
        && right.is_file()
        && left.len() == right.len()
        && left.created().ok() == right.created().ok())
}

pub(super) fn is_regular_file_metadata(metadata: &fs::Metadata) -> bool {
    metadata.is_file()
        && !metadata.file_type().is_symlink()
        && !standard_metadata_is_reparse(metadata)
}

#[cfg(windows)]
pub(crate) fn standard_metadata_is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn standard_metadata_is_reparse(_metadata: &fs::Metadata) -> bool {
    false
}

pub(super) fn metadata_modified_changed(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    matches!((left.modified(), right.modified()), (Ok(left), Ok(right)) if left != right)
}
#[derive(Debug, Clone)]
pub(super) struct PackageTreeEntry {
    pub(super) relative: PathBuf,
    pub(super) bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(super) struct PackageTreeSnapshot {
    pub(super) root: PathBuf,
    pub(super) files: Vec<PackageTreeEntry>,
}

impl PackageTreeSnapshot {
    pub(super) fn paths(&self) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|entry| entry.relative.clone())
            .collect()
    }

    pub(super) fn get(&self, relative: &Path) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|entry| entry.relative == relative)
            .map(|entry| entry.bytes.as_slice())
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PackageTreeCaptureLimits {
    pub(super) file_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) files: usize,
    pub(super) directories: usize,
    pub(super) scanned_entries: usize,
    pub(super) depth: usize,
    pub(super) path_bytes: Option<usize>,
}

impl PackageTreeCaptureLimits {
    pub(super) fn dependency() -> Self {
        Self {
            file_bytes: PACKAGE_TREE_MAX_FILE_BYTES,
            total_bytes: PACKAGE_TREE_MAX_BYTES,
            files: PACKAGE_TREE_MAX_ENTRIES,
            directories: PACKAGE_TREE_MAX_ENTRIES.saturating_add(1),
            scanned_entries: PACKAGE_TREE_MAX_ENTRIES.saturating_mul(2),
            depth: PACKAGE_TREE_MAX_DEPTH,
            path_bytes: None,
        }
    }

    pub(super) fn archive(limits: ArchiveLimits) -> Self {
        Self {
            file_bytes: limits.file_bytes,
            total_bytes: limits.expanded_bytes,
            files: limits.entries,
            directories: limits.entries.saturating_add(1),
            scanned_entries: limits.entries.saturating_mul(4).saturating_add(1_024),
            depth: PACKAGE_TREE_MAX_DEPTH,
            path_bytes: Some(limits.path_bytes),
        }
    }
}

pub(super) fn capture_package_tree(
    root: &Path,
    purpose: PackagePathPurpose,
    limits: PackageTreeCaptureLimits,
    excluded: Option<&Path>,
) -> Result<PackageTreeSnapshot, ManifestError> {
    let mut roots = TrustedPackageRoots::default();
    roots
        .insert(root)
        .map_err(|error| package_path_manifest_error(root, error))?;
    capture_package_tree_in(&roots, root, purpose, limits, excluded)
}

pub(super) fn capture_package_tree_in(
    roots: &TrustedPackageRoots,
    root: &Path,
    purpose: PackagePathPurpose,
    limits: PackageTreeCaptureLimits,
    excluded: Option<&Path>,
) -> Result<PackageTreeSnapshot, ManifestError> {
    let canonical_root = roots
        .exact_root_identity(root)
        .ok_or_else(|| manifest_error(root, None, "包根不属于已打开的可信根集合"))?
        .to_path_buf();
    let mut snapshot = PackageTreeSnapshot {
        root: canonical_root.clone(),
        files: Vec::new(),
    };
    let mut portable_paths = PortablePackagePaths::default();
    let mut total_bytes = 0_u64;
    let mut directory_count = 1_usize;
    let mut scanned_entries = 0_usize;

    #[cfg(not(target_os = "wasi"))]
    {
        let directory = roots
            .clone_exact_root_directory(root)
            .map_err(|error| manifest_error(root, None, format!("不能复制包根句柄：{error}")))?
            .ok_or_else(|| manifest_error(root, None, "包根目录句柄不存在"))?;
        capture_package_directory_capability(
            &directory,
            &canonical_root,
            Path::new(""),
            0,
            purpose,
            limits,
            excluded,
            &mut portable_paths,
            &mut total_bytes,
            &mut directory_count,
            &mut scanned_entries,
            &mut snapshot.files,
        )?;
    }
    #[cfg(target_os = "wasi")]
    {
        let directory = roots
            .clone_exact_root_directory(root)
            .map_err(|error| manifest_error(root, None, format!("不能复制包根句柄：{error}")))?
            .ok_or_else(|| manifest_error(root, None, "包根目录句柄不存在"))?;
        capture_package_directory_wasi(
            &directory,
            &canonical_root,
            Path::new(""),
            0,
            purpose,
            limits,
            excluded,
            &mut portable_paths,
            &mut total_bytes,
            &mut directory_count,
            &mut scanned_entries,
            &mut snapshot.files,
        )?;
    }

    snapshot.files.sort_by(|left, right| {
        let left = portable_package_path(&left.relative).unwrap_or_default();
        let right = portable_package_path(&right.relative).unwrap_or_default();
        left.cmp(&right)
    });
    Ok(snapshot)
}

pub(super) fn resolution_generation_cache_root() -> Result<PathBuf, ManifestError> {
    let cache = cache_root();
    fs::create_dir_all(&cache).map_err(|error| {
        manifest_error(
            &cache,
            None,
            format!("不能创建依赖 generation 缓存根：{error}"),
        )
    })?;
    let cache_metadata = fs::symlink_metadata(&cache).map_err(|error| {
        manifest_error(
            &cache,
            None,
            format!("不能检查依赖 generation 缓存根：{error}"),
        )
    })?;
    if cache_metadata.file_type().is_symlink()
        || !cache_metadata.is_dir()
        || standard_metadata_is_reparse(&cache_metadata)
    {
        return Err(manifest_error(
            &cache,
            None,
            "依赖 generation 缓存根不得为链接、重解析点或特殊文件",
        ));
    }
    let mut directory = cache.clone();
    for component in ["resolution", RESOLUTION_GENERATION_LAYOUT] {
        directory.push(component);
        match fs::create_dir(&directory) {
            Ok(()) => sync_registry_directory_parent(&directory)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(manifest_error(
                    &directory,
                    None,
                    format!("不能创建依赖 generation 缓存目录：{error}"),
                ));
            }
        }
        let metadata = fs::symlink_metadata(&directory).map_err(|error| {
            manifest_error(
                &directory,
                None,
                format!("不能检查依赖 generation 缓存目录：{error}"),
            )
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                &directory,
                None,
                "依赖 generation 缓存目录不得为链接、重解析点或特殊文件",
            ));
        }
    }
    let canonical_cache = fs::canonicalize(&cache)
        .map_err(|error| manifest_error(&cache, None, format!("不能定位依赖缓存根：{error}")))?;
    let canonical_directory = fs::canonicalize(&directory).map_err(|error| {
        manifest_error(
            &directory,
            None,
            format!("不能定位依赖 generation 缓存目录：{error}"),
        )
    })?;
    if !canonical_directory.starts_with(canonical_cache) {
        return Err(manifest_error(
            &directory,
            None,
            "依赖 generation 缓存目录越出缓存根",
        ));
    }
    Ok(canonical_directory)
}

pub(super) fn acquire_resolution_generation_lock(
    cache: &Path,
    checksum: &str,
) -> Result<crate::storage::ProjectLock, ManifestError> {
    let locks = cache.join(".locks");
    match fs::create_dir(&locks) {
        Ok(()) => sync_registry_directory_parent(&locks)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(manifest_error(
                &locks,
                None,
                format!("不能创建依赖 generation 缓存锁目录：{error}"),
            ));
        }
    }
    let locks_metadata = fs::symlink_metadata(&locks).map_err(|error| {
        manifest_error(
            &locks,
            None,
            format!("不能检查依赖 generation 缓存锁目录：{error}"),
        )
    })?;
    if locks_metadata.file_type().is_symlink()
        || !locks_metadata.is_dir()
        || standard_metadata_is_reparse(&locks_metadata)
    {
        return Err(manifest_error(
            &locks,
            None,
            "依赖 generation 缓存锁目录不得为链接、重解析点或特殊文件",
        ));
    }
    let lock_root = locks.join(checksum);
    match fs::symlink_metadata(&lock_root) {
        Ok(metadata)
            if metadata.file_type().is_symlink()
                || !metadata.is_dir()
                || standard_metadata_is_reparse(&metadata) =>
        {
            return Err(manifest_error(
                &lock_root,
                None,
                "依赖 generation 缓存锁组件不得为链接、重解析点或特殊文件",
            ));
        }
        Ok(_) => {
            let lock_state = lock_root.join(".yanxu");
            match fs::symlink_metadata(&lock_state) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || !metadata.is_dir()
                        || standard_metadata_is_reparse(&metadata) =>
                {
                    return Err(manifest_error(
                        &lock_state,
                        None,
                        "依赖 generation 缓存锁组件不得为链接、重解析点或特殊文件",
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(manifest_error(
                        &lock_state,
                        None,
                        format!("不能预先检查依赖 generation 缓存锁状态：{error}"),
                    ));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(manifest_error(
                &lock_root,
                None,
                format!("不能预先检查依赖 generation 缓存锁：{error}"),
            ));
        }
    }
    let lock = crate::storage::ProjectLock::acquire_under(cache, &[".locks", checksum]).map_err(
        |error| {
            manifest_error(
                &lock_root,
                None,
                format!("不能取得依赖 generation 缓存锁：{error}"),
            )
        },
    )?;
    let canonical_lock = fs::canonicalize(&lock_root).map_err(|error| {
        manifest_error(
            &lock_root,
            None,
            format!("不能定位依赖 generation 缓存锁：{error}"),
        )
    })?;
    if !canonical_lock.starts_with(cache) {
        return Err(manifest_error(
            &lock_root,
            None,
            "依赖 generation 缓存锁越出缓存根",
        ));
    }
    let lock_state = lock_root.join(".yanxu");
    for directory in [&lock_root, &lock_state] {
        let metadata = fs::symlink_metadata(directory).map_err(|error| {
            manifest_error(
                directory,
                None,
                format!("不能检查依赖 generation 缓存锁组件：{error}"),
            )
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                directory,
                None,
                "依赖 generation 缓存锁组件不得为链接、重解析点或特殊文件",
            ));
        }
    }
    let lock_file = lock_root.join(".yanxu/package.lock");
    let metadata = fs::symlink_metadata(&lock_file).map_err(|error| {
        manifest_error(
            &lock_file,
            None,
            format!("不能检查依赖 generation 缓存锁文件：{error}"),
        )
    })?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            &lock_file,
            None,
            "依赖 generation 缓存锁文件不得为链接、重解析点或特殊文件",
        ));
    }
    Ok(lock)
}

pub(super) fn create_resolution_checksum_root(
    cache: &Path,
    checksum: &str,
) -> Result<PathBuf, ManifestError> {
    let root = cache.join(checksum);
    match fs::create_dir(&root) {
        Ok(()) => sync_registry_directory_parent(&root)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(manifest_error(
                &root,
                None,
                format!("不能创建依赖 generation 摘要目录：{error}"),
            ));
        }
    }
    let metadata = fs::symlink_metadata(&root).map_err(|error| {
        manifest_error(
            &root,
            None,
            format!("不能检查依赖 generation 摘要目录：{error}"),
        )
    })?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            &root,
            None,
            "依赖 generation 摘要目录不得为链接、重解析点或特殊文件",
        ));
    }
    let canonical = fs::canonicalize(&root).map_err(|error| {
        manifest_error(
            &root,
            None,
            format!("不能定位依赖 generation 摘要目录：{error}"),
        )
    })?;
    if !canonical.starts_with(cache) {
        return Err(manifest_error(
            &root,
            None,
            "依赖 generation 摘要目录越出缓存根",
        ));
    }
    Ok(canonical)
}

pub(super) fn existing_resolution_generation(
    checksum_root: &Path,
    checksum: &str,
) -> Result<Option<PathBuf>, ManifestError> {
    let mut candidates = fs::read_dir(checksum_root)
        .map_err(|error| {
            manifest_error(
                checksum_root,
                None,
                format!("不能枚举依赖 generation：{error}"),
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            manifest_error(
                checksum_root,
                None,
                format!("不能读取依赖 generation 目录项：{error}"),
            )
        })?;
    candidates.sort_by_key(fs::DirEntry::file_name);
    for candidate in candidates {
        if candidate.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = candidate.file_type().map_err(|error| {
            manifest_error(
                candidate.path(),
                None,
                format!("不能检查依赖 generation 目录项：{error}"),
            )
        })?;
        if !file_type.is_dir() || file_type.is_symlink() {
            continue;
        }
        let root = candidate.path().join("package");
        if matches!(resolution_generation_checksum(&root), Ok(actual) if actual == checksum) {
            set_resolution_generation_read_only(&candidate.path())?;
            return fs::canonicalize(&root).map(Some).map_err(|error| {
                manifest_error(&root, None, format!("不能定位依赖 generation：{error}"))
            });
        }
    }
    Ok(None)
}

pub(super) fn resolution_generation_checksum(root: &Path) -> Result<String, ManifestError> {
    let snapshot = capture_package_tree(
        root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )?;
    portable_tree_snapshot_checksum(&snapshot)
}

pub(super) fn write_resolution_snapshot(
    snapshot: &PackageTreeSnapshot,
    root: &Path,
) -> Result<(), ManifestError> {
    fs::create_dir(root).map_err(|error| {
        manifest_error(root, None, format!("不能创建依赖 generation 包根：{error}"))
    })?;
    for entry in &snapshot.files {
        let path = root.join(&entry.relative);
        let parent = path
            .parent()
            .ok_or_else(|| manifest_error(&path, None, "依赖 generation 文件缺少父目录"))?;
        fs::create_dir_all(parent).map_err(|error| {
            manifest_error(
                parent,
                None,
                format!("不能创建依赖 generation 子目录：{error}"),
            )
        })?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|error| {
            manifest_error(
                &path,
                None,
                format!("不能创建依赖 generation 文件：{error}"),
            )
        })?;
        file.write_all(&entry.bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| {
                manifest_error(
                    &path,
                    None,
                    format!("不能写入依赖 generation 文件：{error}"),
                )
            })?;
    }
    sync_resolution_directories(root)
}

#[cfg(unix)]
pub(super) fn sync_resolution_directories(root: &Path) -> Result<(), ManifestError> {
    let mut directories = vec![root.to_path_buf()];
    let mut index = 0;
    while index < directories.len() {
        let directory = directories[index].clone();
        for entry in fs::read_dir(&directory).map_err(|error| {
            manifest_error(
                &directory,
                None,
                format!("不能枚举依赖 generation 目录以同步：{error}"),
            )
        })? {
            let entry = entry.map_err(|error| {
                manifest_error(
                    &directory,
                    None,
                    format!("不能读取依赖 generation 目录项：{error}"),
                )
            })?;
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                directories.push(entry.path());
            }
        }
        index += 1;
    }
    for directory in directories.into_iter().rev() {
        fs::File::open(&directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| {
                manifest_error(
                    &directory,
                    None,
                    format!("不能同步依赖 generation 目录：{error}"),
                )
            })?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn sync_resolution_directories(_root: &Path) -> Result<(), ManifestError> {
    Ok(())
}

pub(super) fn set_resolution_generation_read_only(path: &Path) -> Result<(), ManifestError> {
    set_resolution_generation_read_only_inner(path, true)
}

pub(super) fn set_resolution_generation_read_only_inner(
    path: &Path,
    lock_self: bool,
) -> Result<(), ManifestError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        manifest_error(path, None, format!("不能检查依赖 generation 权限：{error}"))
    })?;
    if metadata.file_type().is_symlink() || standard_metadata_is_reparse(&metadata) {
        return Err(manifest_error(
            path,
            None,
            "依赖 generation 不得包含链接或重解析点",
        ));
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path).map_err(|error| {
            manifest_error(
                path,
                None,
                format!("不能枚举依赖 generation 以收紧权限：{error}"),
            )
        })? {
            let entry = entry.map_err(|error| {
                manifest_error(
                    path,
                    None,
                    format!("不能读取依赖 generation 目录项：{error}"),
                )
            })?;
            set_resolution_generation_read_only_inner(&entry.path(), true)?;
        }
    } else if !metadata.is_file() {
        return Err(manifest_error(
            path,
            None,
            "依赖 generation 只能包含普通目录和文件",
        ));
    }
    if !lock_self {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        permissions.set_mode(if metadata.is_dir() { 0o500 } else { 0o400 });
    }
    #[cfg(not(unix))]
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions).map_err(|error| {
        manifest_error(path, None, format!("不能锁定依赖 generation 权限：{error}"))
    })
}

pub(super) fn prepare_resolution_generation_for_publish(path: &Path) -> Result<(), ManifestError> {
    // 保持临时根目录本身可写，避免 macOS 15 APFS / BSD 上 rename(2) 对 0o500 目录返回 EACCES；
    // 全部子目录与文件仍在原子发布前收紧为只读并落盘，发布后立即锁定根目录权限。
    set_resolution_generation_read_only_inner(path, false)?;
    sync_resolution_generation_metadata(path)
}

pub(super) fn finalize_published_resolution_generation_root(
    path: &Path,
) -> Result<(), ManifestError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        manifest_error(
            path,
            None,
            format!("不能检查已发布 generation 权限：{error}"),
        )
    })?;
    if metadata.file_type().is_symlink()
        || standard_metadata_is_reparse(&metadata)
        || !metadata.is_dir()
    {
        return Err(manifest_error(
            path,
            None,
            "已发布 generation 根目录必须是普通目录",
        ));
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        permissions.set_mode(0o500);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions).map_err(|error| {
        manifest_error(
            path,
            None,
            format!("不能锁定已发布 generation 根目录权限：{error}"),
        )
    })?;
    #[cfg(unix)]
    {
        fs::File::open(path)
            .and_then(|entry| entry.sync_all())
            .map_err(|error| {
                manifest_error(
                    path,
                    None,
                    format!("不能同步已发布 generation 根目录：{error}"),
                )
            })?;
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn sync_resolution_generation_metadata(root: &Path) -> Result<(), ManifestError> {
    let mut entries = vec![root.to_path_buf()];
    let mut index = 0;
    while index < entries.len() {
        let path = entries[index].clone();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            manifest_error(&path, None, format!("不能检查待发布 generation：{error}"))
        })?;
        if metadata.file_type().is_symlink()
            || standard_metadata_is_reparse(&metadata)
            || (!metadata.is_dir() && !metadata.is_file())
        {
            return Err(manifest_error(
                &path,
                None,
                "待发布 generation 只能包含普通目录和文件",
            ));
        }
        if metadata.is_dir() {
            for entry in fs::read_dir(&path).map_err(|error| {
                manifest_error(&path, None, format!("不能枚举待发布 generation：{error}"))
            })? {
                entries.push(
                    entry
                        .map_err(|error| {
                            manifest_error(
                                &path,
                                None,
                                format!("不能读取待发布 generation 目录项：{error}"),
                            )
                        })?
                        .path(),
                );
            }
        }
        index += 1;
    }
    for path in entries.into_iter().rev() {
        fs::File::open(&path)
            .and_then(|entry| entry.sync_all())
            .map_err(|error| {
                manifest_error(&path, None, format!("不能同步待发布 generation：{error}"))
            })?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn sync_resolution_generation_metadata(_root: &Path) -> Result<(), ManifestError> {
    Ok(())
}

pub(super) fn resolution_generation_destination(
    checksum_root: &Path,
) -> Result<PathBuf, ManifestError> {
    let primary = checksum_root.join("complete");
    match fs::symlink_metadata(&primary) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(primary),
        Ok(_) => {}
        Err(error) => {
            return Err(manifest_error(
                &primary,
                None,
                format!("不能检查依赖 generation 发布位置：{error}"),
            ));
        }
    }
    for _ in 0..1_024 {
        let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let repair = checksum_root.join(format!("repair-{}-{sequence}", std::process::id()));
        match fs::symlink_metadata(&repair) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(repair),
            Ok(_) => continue,
            Err(error) => {
                return Err(manifest_error(
                    &repair,
                    None,
                    format!("不能检查依赖 generation 修复位置：{error}"),
                ));
            }
        }
    }
    Err(manifest_error(
        checksum_root,
        None,
        "不能分配唯一依赖 generation 发布位置",
    ))
}

pub(super) fn publish_resolution_generation(
    snapshot: &PackageTreeSnapshot,
    checksum: &str,
) -> Result<PathBuf, ManifestError> {
    let cache = resolution_generation_cache_root()?;
    let _lock = acquire_resolution_generation_lock(&cache, checksum)?;
    let checksum_root = create_resolution_checksum_root(&cache, checksum)?;
    if let Some(root) = existing_resolution_generation(&checksum_root, checksum)? {
        return Ok(root);
    }
    let temporary =
        RegistryTemporaryDirectory::create_within(&cache, &checksum_root, "resolution-generation")?;
    write_resolution_snapshot(snapshot, &temporary.path().join("package"))?;
    let destination = resolution_generation_destination(&checksum_root)?;
    temporary.publish(&destination)?;
    sync_registry_directory_parent(&destination)?;
    set_resolution_generation_read_only(&destination)?;
    let root = destination.join("package");
    let actual = resolution_generation_checksum(&root)?;
    if actual != checksum {
        return Err(manifest_error(
            &root,
            None,
            format!("依赖 generation 发布后摘要改变：预期 {checksum}，实际 {actual}"),
        ));
    }
    fs::canonicalize(&root).map_err(|error| {
        manifest_error(
            &root,
            None,
            format!("不能定位已发布依赖 generation：{error}"),
        )
    })
}

pub(super) fn validate_resolution_generation(
    root: &Path,
    checksum: &str,
    locked: &LockedPackage,
    target: &str,
) -> Result<TrustedPackageRoots, ManifestError> {
    let mut roots = TrustedPackageRoots::new();
    roots
        .insert(root)
        .map_err(|error| package_path_manifest_error(root, error))?;
    let snapshot = capture_package_tree_in(
        &roots,
        root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )?;
    if portable_tree_snapshot_checksum(&snapshot)? != checksum {
        return Err(manifest_error(
            root,
            None,
            "依赖 generation 内容与锁定摘要不一致",
        ));
    }
    let manifest_path = root.join(MANIFEST_NAME);
    let manifest_bytes = snapshot
        .get(Path::new(MANIFEST_NAME))
        .ok_or_else(|| manifest_error(&manifest_path, None, "依赖 generation 缺少规范包清单"))?;
    let manifest_text = std::str::from_utf8(manifest_bytes).map_err(|error| {
        manifest_error(
            &manifest_path,
            None,
            format!("依赖 generation 包清单不是 UTF-8：{error}"),
        )
    })?;
    let manifest = parse(manifest_text, manifest_path, root.to_path_buf())?;
    validate_package_root(&manifest)?;
    let exports = manifest
        .exports
        .iter()
        .map(|(name, path)| (name.clone(), path.to_string_lossy().into_owned()))
        .collect::<BTreeMap<_, _>>();
    let native = selected_native_artifact(&manifest, target)?;
    if locked.name != manifest.name
        || locked.version != manifest.version.to_string()
        || locked.entry != manifest.entry.to_string_lossy()
        || locked.exports != exports
        || locked.minimum_yanxu != manifest.minimum_yanxu.as_ref().map(ToString::to_string)
        || locked.target != target
        || locked.native != native
    {
        return Err(manifest_error(
            &manifest.path,
            None,
            format!(
                "依赖“{}”的不可变 generation 与锁定身份、导出、目标或原生制品不一致",
                locked.name
            ),
        ));
    }
    Ok(roots)
}

#[cfg(not(target_os = "wasi"))]
pub(super) struct CapabilityDirectoryFrame {
    pub(super) directory: cap_std::fs::Dir,
    pub(super) relative: PathBuf,
    pub(super) depth: usize,
    pub(super) entries: std::vec::IntoIter<PathBuf>,
}

#[cfg(not(target_os = "wasi"))]
pub(super) fn capability_directory_frame(
    directory: cap_std::fs::Dir,
    canonical_root: &Path,
    relative: PathBuf,
    depth: usize,
    scan_limit: usize,
    scanned_entries: &mut usize,
) -> Result<CapabilityDirectoryFrame, ManifestError> {
    let display_directory = canonical_root.join(&relative);
    let read_dir = directory.entries().map_err(|error| {
        manifest_error(
            &display_directory,
            None,
            format!("不能从稳定目录句柄遍历包：{error}"),
        )
    })?;
    let mut entries = Vec::new();
    for entry in read_dir {
        *scanned_entries = scanned_entries.saturating_add(1);
        if *scanned_entries > scan_limit {
            return Err(manifest_error(
                &display_directory,
                None,
                format!("包目录项不得超过 {scan_limit} 个"),
            ));
        }
        let entry = entry.map_err(|error| {
            manifest_error(
                &display_directory,
                None,
                format!("不能读取包目录项：{error}"),
            )
        })?;
        entries.push(PathBuf::from(entry.file_name()));
    }
    entries.sort();
    Ok(CapabilityDirectoryFrame {
        directory,
        relative,
        depth,
        entries: entries.into_iter(),
    })
}

#[cfg(not(target_os = "wasi"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn capture_package_directory_capability(
    directory: &cap_std::fs::Dir,
    canonical_root: &Path,
    relative_directory: &Path,
    depth: usize,
    purpose: PackagePathPurpose,
    limits: PackageTreeCaptureLimits,
    excluded: Option<&Path>,
    portable_paths: &mut PortablePackagePaths,
    total_bytes: &mut u64,
    directory_count: &mut usize,
    scanned_entries: &mut usize,
    files: &mut Vec<PackageTreeEntry>,
) -> Result<(), ManifestError> {
    let scan_limit = limits.scanned_entries;
    let root = directory.try_clone().map_err(|error| {
        manifest_error(canonical_root, None, format!("不能复制包目录句柄：{error}"))
    })?;
    let mut pending = vec![capability_directory_frame(
        root,
        canonical_root,
        relative_directory.to_path_buf(),
        depth,
        scan_limit,
        scanned_entries,
    )?];

    loop {
        let (name, relative_directory, depth) = loop {
            let Some(frame) = pending.last_mut() else {
                return Ok(());
            };
            if let Some(name) = frame.entries.next() {
                break (name, frame.relative.clone(), frame.depth);
            }
            pending.pop();
        };
        let directory = &pending
            .last()
            .expect("an entry always belongs to the current directory frame")
            .directory;
        let relative = relative_directory.join(&name);
        let display = canonical_root.join(&relative);
        match package_path_decision(&relative, purpose)
            .map_err(|error| package_path_manifest_error(&display, error))?
        {
            PackagePathDecision::Include => {}
            PackagePathDecision::Exclude(_) => continue,
        }
        let metadata = directory.symlink_metadata(&name).map_err(|error| {
            manifest_error(&display, None, format!("不能检查包目录项：{error}"))
        })?;
        let file_type = metadata.file_type();
        if metadata.is_dir() {
            portable_paths
                .insert_directory(&relative)
                .map_err(|error| package_path_manifest_error(&display, error))?;
        } else {
            portable_paths
                .insert(&relative)
                .map_err(|error| package_path_manifest_error(&display, error))?;
        }
        if excluded.is_some_and(|excluded| excluded == relative) {
            continue;
        }
        if file_type.is_symlink() {
            return Err(manifest_error(&display, None, "包不得包含符号链接"));
        }
        if file_type.is_dir() {
            *directory_count = directory_count.saturating_add(1);
            if *directory_count > limits.directories {
                let kind = if purpose == PackagePathPurpose::YxpEntry {
                    "打包目录"
                } else {
                    "包目录"
                };
                return Err(manifest_error(
                    &display,
                    None,
                    format!("{kind}不得超过 {} 个", limits.directories),
                ));
            }
            let child_depth = depth.saturating_add(1);
            if child_depth > limits.depth {
                let kind = if purpose == PackagePathPurpose::YxpEntry {
                    "打包目录深度"
                } else {
                    "包目录深度"
                };
                return Err(manifest_error(
                    &display,
                    None,
                    format!("{kind}不得超过 {} 层", limits.depth),
                ));
            }
            let child = directory.open_dir_nofollow(&name).map_err(|error| {
                manifest_error(&display, None, format!("不能安全打开包目录：{error}"))
            })?;
            let metadata = child.dir_metadata().map_err(|error| {
                manifest_error(&display, None, format!("不能检查已打开的包目录：{error}"))
            })?;
            if !metadata.is_dir() || cap_metadata_is_reparse(&metadata) {
                return Err(manifest_error(
                    &display,
                    None,
                    "包目录必须是真实目录，不得为重解析点或特殊文件",
                ));
            }
            let child = capability_directory_frame(
                child,
                canonical_root,
                relative,
                child_depth,
                scan_limit,
                scanned_entries,
            )?;
            pending.push(child);
            continue;
        }
        if !file_type.is_file() {
            return Err(manifest_error(&display, None, "包不得包含特殊文件"));
        }
        if files.len() >= limits.files {
            let kind = if purpose == PackagePathPurpose::YxpEntry {
                "打包条目"
            } else {
                "包文件"
            };
            return Err(manifest_error(
                &display,
                None,
                format!("{kind}不得超过 {} 个", limits.files),
            ));
        }
        if let Some(path_bytes) = limits.path_bytes {
            validated_yxp_archive_path(&relative, &display, path_bytes)?;
        }
        let mut options = cap_std::fs::OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No).nonblock(true);
        let file = directory.open_with(&name, &options).map_err(|error| {
            manifest_error(&display, None, format!("不能安全打开包文件：{error}"))
        })?;
        let metadata = file.metadata().map_err(|error| {
            manifest_error(&display, None, format!("不能检查已打开的包文件：{error}"))
        })?;
        if !metadata.is_file() || cap_metadata_is_reparse(&metadata) {
            return Err(manifest_error(
                &display,
                None,
                "包文件必须是普通文件，不得为重解析点或特殊文件",
            ));
        }
        let bytes = read_opened_regular_file_snapshot(
            file.into_std(),
            &display,
            limits.file_bytes,
            "包内容",
            None,
        )?;
        *total_bytes = total_bytes
            .checked_add(bytes.len() as u64)
            .filter(|total| *total <= limits.total_bytes)
            .ok_or_else(|| {
                let kind = if purpose == PackagePathPurpose::YxpEntry {
                    "打包内容"
                } else {
                    "包内容"
                };
                manifest_error(
                    &display,
                    None,
                    format!("{kind}不得超过 {} 字节", limits.total_bytes),
                )
            })?;
        files.push(PackageTreeEntry { relative, bytes });
    }
}

#[cfg(windows)]
pub(crate) fn cap_metadata_is_reparse(metadata: &cap_std::fs::Metadata) -> bool {
    use cap_std::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(all(not(windows), not(target_os = "wasi")))]
pub(crate) fn cap_metadata_is_reparse(_metadata: &cap_std::fs::Metadata) -> bool {
    false
}

#[cfg(target_os = "wasi")]
pub(super) struct WasiDirectoryFrame {
    pub(super) directory: WasiPackageDirectory,
    pub(super) relative: PathBuf,
    pub(super) depth: usize,
    pub(super) entries: std::vec::IntoIter<WasiPackageDirectoryEntry>,
}

#[cfg(target_os = "wasi")]
pub(super) fn wasi_directory_frame(
    directory: WasiPackageDirectory,
    canonical_root: &Path,
    relative: PathBuf,
    depth: usize,
    scan_limit: usize,
    scanned_entries: &mut usize,
) -> Result<WasiDirectoryFrame, ManifestError> {
    let display_directory = canonical_root.join(&relative);
    let entries = directory
        .entries(scan_limit.saturating_add(1))
        .map_err(|error| {
            if error.to_string().starts_with("包目录项不得超过 ") {
                manifest_error(
                    &display_directory,
                    None,
                    format!("包目录项不得超过 {scan_limit} 个"),
                )
            } else {
                manifest_error(
                    &display_directory,
                    None,
                    format!("不能从稳定目录句柄遍历包：{error}"),
                )
            }
        })?;
    *scanned_entries = scanned_entries.saturating_add(entries.len());
    if *scanned_entries > scan_limit {
        return Err(manifest_error(
            &display_directory,
            None,
            format!("包目录项不得超过 {scan_limit} 个"),
        ));
    }
    Ok(WasiDirectoryFrame {
        directory,
        relative,
        depth,
        entries: entries.into_iter(),
    })
}

#[cfg(target_os = "wasi")]
#[allow(clippy::too_many_arguments)]
pub(super) fn capture_package_directory_wasi(
    directory: &WasiPackageDirectory,
    canonical_root: &Path,
    relative_directory: &Path,
    depth: usize,
    purpose: PackagePathPurpose,
    limits: PackageTreeCaptureLimits,
    excluded: Option<&Path>,
    portable_paths: &mut PortablePackagePaths,
    total_bytes: &mut u64,
    directory_count: &mut usize,
    scanned_entries: &mut usize,
    files: &mut Vec<PackageTreeEntry>,
) -> Result<(), ManifestError> {
    let scan_limit = limits.scanned_entries;
    let root = directory.try_clone().map_err(|error| {
        manifest_error(canonical_root, None, format!("不能复制包目录句柄：{error}"))
    })?;
    let mut pending = vec![wasi_directory_frame(
        root,
        canonical_root,
        relative_directory.to_path_buf(),
        depth,
        scan_limit,
        scanned_entries,
    )?];

    loop {
        let (entry, relative_directory, depth) = loop {
            let Some(frame) = pending.last_mut() else {
                return Ok(());
            };
            if let Some(entry) = frame.entries.next() {
                break (entry, frame.relative.clone(), frame.depth);
            }
            pending.pop();
        };
        let directory = &pending
            .last()
            .expect("an entry always belongs to the current directory frame")
            .directory;
        let relative = relative_directory.join(entry.name());
        let display = canonical_root.join(&relative);
        match package_path_decision(&relative, purpose)
            .map_err(|error| package_path_manifest_error(&display, error))?
        {
            PackagePathDecision::Include => {}
            PackagePathDecision::Exclude(_) => continue,
        }
        match directory.open_entry_nofollow(&entry).map_err(|error| {
            manifest_error(
                &display,
                None,
                format!("不能从稳定目录句柄安全打开包目录项：{error}"),
            )
        })? {
            WasiPackageEntry::Directory(child) => {
                portable_paths
                    .insert_directory(&relative)
                    .map_err(|error| package_path_manifest_error(&display, error))?;
                if excluded.is_some_and(|excluded| excluded == relative) {
                    continue;
                }
                *directory_count = directory_count.saturating_add(1);
                if *directory_count > limits.directories {
                    let kind = if purpose == PackagePathPurpose::YxpEntry {
                        "打包目录"
                    } else {
                        "包目录"
                    };
                    return Err(manifest_error(
                        &display,
                        None,
                        format!("{kind}不得超过 {} 个", limits.directories),
                    ));
                }
                let child_depth = depth.saturating_add(1);
                if child_depth > limits.depth {
                    let kind = if purpose == PackagePathPurpose::YxpEntry {
                        "打包目录深度"
                    } else {
                        "包目录深度"
                    };
                    return Err(manifest_error(
                        &display,
                        None,
                        format!("{kind}不得超过 {} 层", limits.depth),
                    ));
                }
                pending.push(wasi_directory_frame(
                    child,
                    canonical_root,
                    relative,
                    child_depth,
                    scan_limit,
                    scanned_entries,
                )?);
            }
            WasiPackageEntry::File(file) => {
                portable_paths
                    .insert(&relative)
                    .map_err(|error| package_path_manifest_error(&display, error))?;
                if excluded.is_some_and(|excluded| excluded == relative) {
                    continue;
                }
                if files.len() >= limits.files {
                    let kind = if purpose == PackagePathPurpose::YxpEntry {
                        "打包条目"
                    } else {
                        "包文件"
                    };
                    return Err(manifest_error(
                        &display,
                        None,
                        format!("{kind}不得超过 {} 个", limits.files),
                    ));
                }
                if let Some(path_bytes) = limits.path_bytes {
                    validated_yxp_archive_path(&relative, &display, path_bytes)?;
                }
                let bytes = read_opened_regular_file_snapshot(
                    file,
                    &display,
                    limits.file_bytes,
                    "包内容",
                    None,
                )?;
                *total_bytes = total_bytes
                    .checked_add(bytes.len() as u64)
                    .filter(|total| *total <= limits.total_bytes)
                    .ok_or_else(|| {
                        let kind = if purpose == PackagePathPurpose::YxpEntry {
                            "打包内容"
                        } else {
                            "包内容"
                        };
                        manifest_error(
                            &display,
                            None,
                            format!("{kind}不得超过 {} 字节", limits.total_bytes),
                        )
                    })?;
                files.push(PackageTreeEntry { relative, bytes });
            }
        }
    }
}
pub(super) fn tree_checksum(root: &Path) -> Result<String, ManifestError> {
    let snapshot = capture_package_tree(
        root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )?;
    portable_tree_snapshot_checksum(&snapshot)
}

pub(super) fn portable_tree_snapshot_checksum(
    snapshot: &PackageTreeSnapshot,
) -> Result<String, ManifestError> {
    let mut digest = Sha256::new();
    for entry in &snapshot.files {
        let portable = portable_package_path(&entry.relative).map_err(|error| {
            package_path_manifest_error(snapshot.root.join(&entry.relative), error)
        })?;
        digest.update(portable.as_bytes());
        digest.update([0]);
        digest.update((entry.bytes.len() as u64).to_le_bytes());
        digest.update(&entry.bytes);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn tree_checksum_matches(root: &Path, expected: &str) -> Result<bool, ManifestError> {
    let snapshot = capture_package_tree(
        root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )?;
    tree_snapshot_checksum_matches(&snapshot, expected)
}

pub(super) fn tree_snapshot_checksum_matches(
    snapshot: &PackageTreeSnapshot,
    expected: &str,
) -> Result<bool, ManifestError> {
    if portable_tree_snapshot_checksum(snapshot)? == expected {
        return Ok(true);
    }
    for separator in ["/", "\\"] {
        if legacy_tree_snapshot_checksum(snapshot, separator) == expected {
            return Ok(true);
        }
        if legacy_normalized_tree_snapshot_checksum(snapshot, separator, false) == expected
            || legacy_normalized_tree_snapshot_checksum(snapshot, separator, true) == expected
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn legacy_tree_snapshot_checksum(
    snapshot: &PackageTreeSnapshot,
    separator: &str,
) -> String {
    let mut files = snapshot.files.iter().collect::<Vec<_>>();
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    let mut digest = Sha256::new();
    for entry in files {
        let legacy = entry
            .relative
            .iter()
            .map(|component| component.to_string_lossy())
            .collect::<Vec<_>>()
            .join(separator);
        digest.update(legacy.as_bytes());
        digest.update([0]);
        digest.update((entry.bytes.len() as u64).to_le_bytes());
        digest.update(&entry.bytes);
    }
    format!("{:x}", digest.finalize())
}

#[cfg(test)]
pub(super) fn legacy_tree_checksum(root: &Path, separator: &str) -> Result<String, ManifestError> {
    let snapshot = capture_package_tree(
        root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )?;
    Ok(legacy_tree_snapshot_checksum(&snapshot, separator))
}

pub(super) fn legacy_normalized_tree_snapshot_checksum(
    snapshot: &PackageTreeSnapshot,
    separator: &str,
    decomposed: bool,
) -> String {
    let mut keyed = snapshot
        .files
        .iter()
        .map(|entry| {
            let path = entry
                .relative
                .iter()
                .map(|component| component.to_string_lossy())
                .collect::<Vec<_>>()
                .join(separator);
            let key = if decomposed {
                path.nfd().collect::<String>()
            } else {
                path.nfc().collect::<String>()
            };
            (key, entry)
        })
        .collect::<Vec<_>>();
    keyed.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    for (key, entry) in keyed {
        digest.update(key.as_bytes());
        digest.update([0]);
        digest.update((entry.bytes.len() as u64).to_le_bytes());
        digest.update(&entry.bytes);
    }
    format!("{:x}", digest.finalize())
}

pub(super) fn sort_portable_paths(paths: &mut Vec<PathBuf>) -> Result<(), ManifestError> {
    let mut keyed = Vec::with_capacity(paths.len());
    for path in std::mem::take(paths) {
        let key = portable_package_path(&path)
            .map_err(|error| package_path_manifest_error(&path, error))?;
        keyed.push((key, path));
    }
    keyed.sort_by(|left, right| left.0.cmp(&right.0));
    paths.extend(keyed.into_iter().map(|(_, path)| path));
    Ok(())
}

pub(super) fn collect_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<(), ManifestError> {
    let mut portable_paths = PortablePackagePaths::default();
    collect_files_with_paths(root, directory, files, &mut portable_paths)
}

pub(super) fn collect_files_with_paths(
    root: &Path,
    directory: &Path,
    files: &mut Vec<PathBuf>,
    portable_paths: &mut PortablePackagePaths,
) -> Result<(), ManifestError> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| manifest_error(directory, None, format!("不能遍历依赖：{error}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| manifest_error(directory, None, format!("不能读取目录项：{error}")))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let relative = path.strip_prefix(root).expect("walk remains under root");
        match package_path_decision(relative, PackagePathPurpose::TreeChecksum)
            .map_err(|error| package_path_manifest_error(&path, error))?
        {
            PackagePathDecision::Include => {}
            PackagePathDecision::Exclude(_) => continue,
        }
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| manifest_error(&path, None, error.to_string()))?;
        if metadata.is_dir() {
            portable_paths
                .insert_directory(relative)
                .map_err(|error| package_path_manifest_error(&path, error))?;
        } else {
            portable_paths
                .insert(relative)
                .map_err(|error| package_path_manifest_error(&path, error))?;
        }
        if metadata.file_type().is_symlink() {
            return Err(manifest_error(&path, None, "依赖包不得包含符号链接"));
        }
        if metadata.is_dir() {
            collect_files_with_paths(root, &path, files, portable_paths)?;
        } else if metadata.is_file() {
            files.push(relative.into());
        } else {
            return Err(manifest_error(&path, None, "依赖包不得包含特殊文件"));
        }
    }
    Ok(())
}

pub(super) fn file_checksum(path: &Path) -> Result<String, ManifestError> {
    let bytes = fs::read(path)
        .map_err(|error| manifest_error(path, None, format!("不能校验清单：{error}")))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
