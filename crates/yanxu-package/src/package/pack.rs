//! `.yxp` 包制品打包、路径冲突校验与原生工件核验。

use super::*;

pub(super) struct LimitedHashWriter<W> {
    pub(super) inner: W,
    pub(super) limit: u64,
    pub(super) remaining: u64,
    pub(super) written: u64,
    pub(super) digest: Sha256,
}

impl<W> LimitedHashWriter<W> {
    pub(super) fn new(inner: W, limit: u64) -> Self {
        Self {
            inner,
            limit,
            remaining: limit,
            written: 0,
            digest: Sha256::new(),
        }
    }

    pub(super) fn finish(self) -> (u64, String) {
        (self.written, format!("{:x}", self.digest.finalize()))
    }
}

impl<W: Write> Write for LimitedHashWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let requested = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if requested > self.remaining {
            return Err(io::Error::other(format!(
                "打包制品压缩后超过 {} 字节上限",
                self.limit
            )));
        }
        let written = self.inner.write(bytes)?;
        self.digest.update(&bytes[..written]);
        let written = written as u64;
        self.written = self.written.saturating_add(written);
        self.remaining = self.remaining.saturating_sub(written);
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// 将包源码与锁文件制成确定性 gzip/tar 归档。
pub fn pack_package(
    manifest: &Manifest,
    output: impl AsRef<Path>,
) -> Result<PackageArtifact, ManifestError> {
    pack_package_with_limits(manifest, output.as_ref(), ARCHIVE_LIMITS)
}

pub(super) fn pack_package_with_limits(
    manifest: &Manifest,
    output: &Path,
    limits: ArchiveLimits,
) -> Result<PackageArtifact, ManifestError> {
    pack_package_with_limits_and_hook(manifest, output, limits, |_| Ok(()))
}

pub(super) fn pack_package_with_limits_and_hook(
    manifest: &Manifest,
    output: &Path,
    limits: ArchiveLimits,
    before_archive: impl FnOnce(&Manifest) -> Result<(), ManifestError>,
) -> Result<PackageArtifact, ManifestError> {
    let _project_lock = acquire_project_lock(&manifest.root)?;
    let mut trusted_root = TrustedPackageRoots::default();
    trusted_root
        .insert(&manifest.root)
        .map_err(|error| package_path_manifest_error(&manifest.root, error))?;
    let expected_root = trusted_root
        .exact_root_identity(&manifest.root)
        .ok_or_else(|| manifest_error(&manifest.root, None, "不能绑定调用方包根目录"))?
        .to_path_buf();
    let declared_manifest = expected_root.join(MANIFEST_NAME);
    let caller_manifest = fs::canonicalize(&manifest.path).map_err(|error| {
        manifest_error(
            &manifest.path,
            None,
            format!("不能定位调用方包清单：{error}"),
        )
    })?;
    let canonical_manifest = fs::canonicalize(&declared_manifest).map_err(|error| {
        manifest_error(
            &declared_manifest,
            None,
            format!("不能定位规范包清单：{error}"),
        )
    })?;
    if caller_manifest != canonical_manifest {
        return Err(manifest_error(
            &manifest.path,
            None,
            format!("打包只能使用包根目录中的规范清单 {MANIFEST_NAME}"),
        ));
    }
    let manifest_file = trusted_root
        .resolve_existing_file(&declared_manifest, PackagePathPurpose::ManifestReference)
        .map_err(|error| package_path_manifest_error(&declared_manifest, error))?
        .ok_or_else(|| manifest_error(&declared_manifest, None, "规范包清单不属于可信包根"))?;
    let manifest_bytes = read_resolved_regular_file_snapshot(
        manifest_file,
        limits.file_bytes.min(MANIFEST_MAX_BYTES),
        "规范包清单",
    )?;
    let manifest_text = std::str::from_utf8(&manifest_bytes).map_err(|error| {
        manifest_error(
            &declared_manifest,
            None,
            format!("规范包清单不是 UTF-8：{error}"),
        )
    })?;
    let current_manifest = parse(
        manifest_text,
        declared_manifest.clone(),
        expected_root.clone(),
    )?;
    let current_root = trusted_root
        .exact_root_identity(&current_manifest.root)
        .ok_or_else(|| manifest_error(&current_manifest.root, None, "锁内包根目录身份改变"))?
        .to_path_buf();
    if current_root != expected_root {
        return Err(manifest_error(
            &current_manifest.path,
            None,
            "锁内重新读取的清单不属于调用方包根目录",
        ));
    }
    let manifest = &current_manifest;
    let in_tree_output = validate_pack_output(&manifest.root, output, limits)?;
    validate_pack_output_conflicts(manifest, in_tree_output.as_deref())?;
    validate_package_manifest_paths(manifest)?;
    let manifest_checksum = format!("{:x}", Sha256::digest(&manifest_bytes));
    let resolved = resolve_graph_mode_locked_with_checksum(
        manifest,
        false,
        true,
        true,
        manifest_checksum,
        expected_root,
        trusted_root.clone(),
    )?;
    if let Some(dependency) = resolved
        .graph
        .packages
        .values()
        .find(|dependency| locked_source_is_machine_local(&dependency.locked.source))
    {
        return Err(manifest_error(
            &manifest.path,
            None,
            format!(
                "YXP 不能发布仅本机可用的依赖“{}”（{}）；请先改用可移植的 HTTPS/SSH Git 或远程索引来源",
                dependency.locked.name,
                safe_dependency_source_for_display(&dependency.locked.source)
            ),
        ));
    }
    cache_graph(manifest, resolved);
    before_archive(manifest)?;
    let snapshot = capture_package_tree_in(
        &trusted_root,
        &manifest.root,
        PackagePathPurpose::YxpEntry,
        PackageTreeCaptureLimits::archive(limits),
        in_tree_output.as_deref(),
    )?;
    let files = snapshot.paths();
    if files.len() > limits.entries {
        return Err(manifest_error(
            output,
            None,
            format!("打包条目不得超过 {}", limits.entries),
        ));
    }
    let manifest_count = files
        .iter()
        .filter(|relative| {
            relative
                .file_name()
                .is_some_and(|name| name == MANIFEST_NAME)
        })
        .count();
    if manifest_count != 1
        || !files
            .iter()
            .any(|relative| relative == Path::new(MANIFEST_NAME))
    {
        return Err(manifest_error(
            output,
            None,
            format!("打包内容应恰含根目录一个 {MANIFEST_NAME}，实有 {manifest_count} 个"),
        ));
    }
    if snapshot.get(Path::new(MANIFEST_NAME)) != Some(manifest_bytes.as_slice()) {
        return Err(manifest_error(
            &declared_manifest,
            None,
            "规范包清单在锁内读取后发生变化",
        ));
    }
    validate_package_manifest_contents_structure(manifest, &files)?;
    let mut pending = crate::storage::AtomicFile::create(output)
        .map_err(|error| manifest_error(output, None, format!("不能创建归档：{error}")))?;
    let limited = LimitedHashWriter::new(pending.file_mut(), limits.compressed_bytes);
    let encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(limited, flate2::Compression::best());
    let mut archive = tar::Builder::new(encoder);
    archive.mode(tar::HeaderMode::Deterministic);
    let mut expanded_bytes = 0_u64;
    for relative in &files {
        let path = manifest.root.join(relative);
        let archive_path = validated_yxp_archive_path(relative, &path, limits.path_bytes)?;
        let bytes = snapshot
            .get(relative)
            .expect("captured package path has bytes");
        let length = bytes.len() as u64;
        validate_packaged_bytes(manifest, relative, bytes)?;
        expanded_bytes = expanded_bytes
            .checked_add(length)
            .filter(|total| *total <= limits.expanded_bytes)
            .ok_or_else(|| {
                manifest_error(
                    output,
                    None,
                    format!("打包内容不得超过 {} 字节", limits.expanded_bytes),
                )
            })?;
        let mut header = tar::Header::new_gnu();
        header.set_size(length);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_cksum();
        archive
            .append_data(&mut header, archive_path, bytes)
            .map_err(|error| manifest_error(&path, None, format!("不能写入归档：{error}")))?;
    }
    let encoder = archive
        .into_inner()
        .map_err(|error| manifest_error(output, None, format!("不能结束 tar：{error}")))?;
    let limited = encoder
        .finish()
        .map_err(|error| manifest_error(output, None, format!("不能结束 gzip：{error}")))?;
    let (compressed_bytes, checksum) = limited.finish();
    pending
        .commit()
        .map_err(|error| manifest_error(output, None, format!("不能安装归档：{error}")))?;
    Ok(PackageArtifact {
        path: output.to_path_buf(),
        checksum,
        bytes: compressed_bytes,
        entries: files.len(),
    })
}

pub(super) fn validate_package_manifest_paths(manifest: &Manifest) -> Result<(), ManifestError> {
    validate_package_manifest_path(manifest, "入口", &manifest.entry)?;
    for (name, path) in &manifest.exports {
        validate_package_manifest_path(manifest, &format!("导出“{name}”"), path)?;
    }
    for path in &manifest.resources {
        if path != Path::new(".") {
            validate_package_manifest_path(manifest, "资源", path)?;
        }
    }
    for path in &manifest.workspace_members {
        validate_package_manifest_path(manifest, "工作区成员", path)?;
    }
    if let Some(icon) = manifest
        .application
        .as_ref()
        .and_then(|application| application.icon.as_ref())
    {
        validate_package_manifest_path(manifest, "应用图标", icon)?;
    }
    if let Some(native) = &manifest.native {
        for (target, artifact) in &native.artifacts {
            validate_package_manifest_path(
                manifest,
                &format!("原生制品 {target}"),
                Path::new(&artifact.path),
            )?;
        }
    }
    Ok(())
}

pub(super) fn validate_package_root(manifest: &Manifest) -> Result<(), ManifestError> {
    validate_package_manifest_paths(manifest)?;
    let mut files = Vec::new();
    collect_files(&manifest.root, &manifest.root, &mut files)?;
    sort_portable_paths(&mut files)?;
    validate_package_manifest_contents(manifest, &files)
}

pub(super) fn validate_package_manifest_contents(
    manifest: &Manifest,
    files: &[PathBuf],
) -> Result<(), ManifestError> {
    validate_package_manifest_contents_structure(manifest, files)?;
    validate_native_artifacts_on_disk(manifest)
}

pub(super) fn validate_package_manifest_contents_structure(
    manifest: &Manifest,
    files: &[PathBuf],
) -> Result<(), ManifestError> {
    validate_package_file(manifest, files, "入口", &manifest.entry)?;
    for (name, path) in &manifest.exports {
        validate_package_file(manifest, files, &format!("导出“{name}”"), path)?;
    }
    if let Some(icon) = manifest
        .application
        .as_ref()
        .and_then(|application| application.icon.as_ref())
    {
        validate_package_file(manifest, files, "应用图标", icon)?;
    }
    if let Some(native) = &manifest.native {
        for (target, artifact) in &native.artifacts {
            validate_package_file(
                manifest,
                files,
                &format!("原生制品 {target}"),
                Path::new(&artifact.path),
            )?;
        }
    }
    for resource in &manifest.resources {
        let normalized = normalize_pack_relative_path(resource).ok_or_else(|| {
            manifest_error(
                &manifest.path,
                None,
                format!("资源“{}”不是规范的包内路径", resource.display()),
            )
        })?;
        let full_path = if normalized.as_os_str().is_empty() {
            fs::canonicalize(&manifest.root).map_err(|error| {
                manifest_error(
                    &manifest.root,
                    None,
                    format!("不能定位包资源根目录：{error}"),
                )
            })?
        } else {
            resolve_existing_package_path(
                &manifest.root,
                &normalized,
                PackagePathPurpose::ManifestReference,
            )
            .map_err(|error| package_path_manifest_error(&manifest.path, error))?
        };
        let metadata = fs::symlink_metadata(&full_path).map_err(|error| {
            manifest_error(&full_path, None, format!("不能检查包资源目录：{error}"))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(manifest_error(&full_path, None, "包资源必须是包内普通目录"));
        }
        let contains_resource = if normalized.as_os_str().is_empty() {
            !files.is_empty()
        } else {
            let prefix = format!(
                "{}/",
                portable_package_path(&normalized)
                    .map_err(|error| package_path_manifest_error(&manifest.path, error))?
            );
            files
                .iter()
                .any(|file| portable_package_path(file).is_ok_and(|file| file.starts_with(&prefix)))
        };
        if !contains_resource {
            return Err(manifest_error(
                &full_path,
                None,
                "包资源目录为空或其内容全部被排除，无法形成自包含内容",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_native_artifacts_on_disk(manifest: &Manifest) -> Result<(), ManifestError> {
    let Some(native) = &manifest.native else {
        return Ok(());
    };
    for (target, artifact) in &native.artifacts {
        let path = resolve_existing_package_path(
            &manifest.root,
            Path::new(&artifact.path),
            PackagePathPurpose::ManifestReference,
        )
        .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
        let (actual_size, actual_checksum) =
            hash_regular_file_limited(&path, NATIVE_ARTIFACT_MAX_BYTES, "原生制品")?;
        if actual_size != artifact.size || actual_checksum != artifact.checksum {
            return Err(native_artifact_mismatch(
                &path,
                target,
                artifact,
                actual_size,
                &actual_checksum,
            ));
        }
    }
    Ok(())
}

pub(super) fn native_artifact_mismatch(
    path: &Path,
    target: &str,
    artifact: &NativeArtifact,
    actual_size: u64,
    actual_checksum: &str,
) -> ManifestError {
    manifest_error(
        path,
        None,
        format!(
            "原生制品 {target} 的大小或 SHA-256 与清单不符：声明 {} 字节/{}，实际 {actual_size} 字节/{actual_checksum}",
            artifact.size, artifact.checksum
        ),
    )
}

pub(super) fn hash_regular_file_limited(
    path: &Path,
    max_bytes: u64,
    kind: &str,
) -> Result<(u64, String), ManifestError> {
    let file = open_regular_file_for_snapshot(path)
        .map_err(|error| manifest_error(path, None, format!("不能打开{kind}：{error}")))?;
    let metadata = file
        .metadata()
        .map_err(|error| manifest_error(path, None, format!("不能检查{kind}：{error}")))?;
    if !metadata.is_file() {
        return Err(manifest_error(path, None, format!("{kind}必须是普通文件")));
    }
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut buffer = [0_u8; 64 * 1024];
    let mut size = 0_u64;
    let mut digest = Sha256::new();
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| manifest_error(path, None, format!("不能读取{kind}：{error}")))?;
        if read == 0 {
            break;
        }
        size = size.saturating_add(read as u64);
        if size > max_bytes {
            return Err(manifest_error(
                path,
                None,
                format!("{kind}不得超过 {max_bytes} 字节"),
            ));
        }
        digest.update(&buffer[..read]);
    }
    Ok((size, format!("{:x}", digest.finalize())))
}

pub(super) fn read_stable_metadata_file_snapshot(
    path: &Path,
    max_bytes: u64,
    kind: &str,
) -> Result<Vec<u8>, ManifestError> {
    read_stable_metadata_file_snapshot_with_hook(path, max_bytes, kind, || Ok(()))
}

pub(super) fn read_stable_metadata_file_snapshot_with_hook(
    path: &Path,
    max_bytes: u64,
    kind: &str,
    after_open: impl FnOnce() -> Result<(), ManifestError>,
) -> Result<Vec<u8>, ManifestError> {
    let file = match open_regular_file_for_snapshot(path) {
        Ok(file) => file,
        Err(_)
            if fs::symlink_metadata(path)
                .is_ok_and(|metadata| !is_regular_file_metadata(&metadata)) =>
        {
            return Err(manifest_error(
                path,
                None,
                format!("{kind}必须是普通文件，不得为符号链接、重解析点或特殊文件"),
            ));
        }
        Err(error) => {
            return Err(manifest_error(
                path,
                None,
                format!("不能打开{kind}：{error}"),
            ));
        }
    };
    let identity = file.try_clone().map_err(|error| {
        manifest_error(path, None, format!("不能保留已打开的{kind}身份：{error}"))
    })?;
    after_open()?;
    let bytes = read_opened_regular_file_snapshot(file, path, max_bytes, kind, None)?;
    let verification = open_regular_file_for_snapshot(path).map_err(|error| {
        manifest_error(
            path,
            None,
            format!("不能重新打开{kind}以复验读取后身份：{error}"),
        )
    })?;
    let unchanged = same_opened_file_identity(&identity, &verification).map_err(|error| {
        manifest_error(path, None, format!("不能复验读取后的{kind}身份：{error}"))
    })?;
    if !unchanged {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}在读取期间被替换"),
        ));
    }
    Ok(bytes)
}

pub(super) fn read_package_file_snapshot(
    canonical_root: &Path,
    path: &Path,
    max_bytes: u64,
    kind: &str,
    limit_code: Option<&str>,
) -> Result<Vec<u8>, ManifestError> {
    read_package_file_snapshot_with_hook(canonical_root, path, max_bytes, kind, limit_code, || {
        Ok(())
    })
}

pub(super) fn read_package_file_snapshot_with_hook(
    canonical_root: &Path,
    path: &Path,
    max_bytes: u64,
    kind: &str,
    limit_code: Option<&str>,
    before_open: impl FnOnce() -> Result<(), ManifestError>,
) -> Result<Vec<u8>, ManifestError> {
    let before_file = open_regular_file_for_snapshot(path)
        .map_err(|error| manifest_error(path, None, format!("不能预先打开{kind}：{error}")))?;
    let before = before_file.metadata().map_err(|error| {
        manifest_error(path, None, format!("不能检查预先打开的{kind}：{error}"))
    })?;
    if !is_regular_file_metadata(&before) {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}必须是普通文件，不得为符号链接或特殊文件"),
        ));
    }
    if before.len() > max_bytes {
        return Err(snapshot_limit_error(path, kind, max_bytes, limit_code));
    }

    before_open()?;
    let mut file = open_regular_file_for_snapshot(path).map_err(|error| {
        manifest_error(
            path,
            None,
            format!("不能打开{kind}；文件可能在检查后被替换：{error}"),
        )
    })?;
    let opened = file
        .metadata()
        .map_err(|error| manifest_error(path, None, format!("不能检查已打开的{kind}：{error}")))?;
    let canonical = fs::canonicalize(path)
        .map_err(|error| manifest_error(path, None, format!("不能定位{kind}：{error}")))?;
    let canonical_file = open_regular_file_for_snapshot(&canonical).map_err(|error| {
        manifest_error(
            &canonical,
            None,
            format!("不能打开已定位的{kind}以复验身份：{error}"),
        )
    })?;
    let canonical_metadata = canonical_file.metadata().map_err(|error| {
        manifest_error(&canonical, None, format!("不能检查已定位的{kind}：{error}"))
    })?;
    let before_matches_opened =
        same_opened_file_identity(&before_file, &file).map_err(|error| {
            manifest_error(path, None, format!("不能比较{kind}打开前后的身份：{error}"))
        })?;
    let opened_matches_canonical =
        same_opened_file_identity(&file, &canonical_file).map_err(|error| {
            manifest_error(path, None, format!("不能复验已定位的{kind}身份：{error}"))
        })?;
    if !is_regular_file_metadata(&opened)
        || !is_regular_file_metadata(&canonical_metadata)
        || !canonical.starts_with(canonical_root)
        || !before_matches_opened
        || !opened_matches_canonical
    {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}在读取前被替换、经链接越出包根目录或身份不稳定"),
        ));
    }

    let mut bytes = Vec::new();
    (&mut file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| manifest_error(path, None, format!("不能读取{kind}：{error}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(snapshot_limit_error(path, kind, max_bytes, limit_code));
    }

    let after_file = open_regular_file_for_snapshot(path).map_err(|error| {
        manifest_error(
            path,
            None,
            format!("不能重新打开{kind}以复验读取后身份：{error}"),
        )
    })?;
    let after = after_file
        .metadata()
        .map_err(|error| manifest_error(path, None, format!("不能复验读取后的{kind}：{error}")))?;
    let path_identity_unchanged =
        same_opened_file_identity(&file, &after_file).map_err(|error| {
            manifest_error(path, None, format!("不能复验读取后的{kind}身份：{error}"))
        })?;
    if !is_regular_file_metadata(&after)
        || !path_identity_unchanged
        || opened.len() != bytes.len() as u64
        || after.len() != bytes.len() as u64
        || metadata_modified_changed(&opened, &after)
    {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}在打包读取期间发生变化"),
        ));
    }
    Ok(bytes)
}
pub(super) fn validate_packaged_bytes(
    manifest: &Manifest,
    relative: &Path,
    bytes: &[u8],
) -> Result<(), ManifestError> {
    if relative == Path::new(MANIFEST_NAME) {
        let text = std::str::from_utf8(bytes).map_err(|error| {
            manifest_error(
                &manifest.path,
                None,
                format!("归档中的规范包清单不是 UTF-8：{error}"),
            )
        })?;
        let archived = parse(text, manifest.path.clone(), manifest.root.clone())?;
        if &archived != manifest {
            return Err(manifest_error(
                &manifest.path,
                None,
                "规范包清单在锁内读取后发生变化，已取消打包",
            ));
        }
    }
    if let Some((target, artifact)) = manifest.native.as_ref().and_then(|native| {
        native.artifacts.iter().find(|(_, artifact)| {
            normalize_pack_relative_path(Path::new(&artifact.path)).is_some_and(|artifact_path| {
                portable_package_path(&artifact_path).is_ok_and(|artifact_path| {
                    portable_package_path(relative).is_ok_and(|relative| artifact_path == relative)
                })
            })
        })
    }) {
        let actual_size = bytes.len() as u64;
        let actual_checksum = format!("{:x}", Sha256::digest(bytes));
        if actual_size != artifact.size || actual_checksum != artifact.checksum {
            return Err(native_artifact_mismatch(
                &manifest.root.join(&artifact.path),
                target,
                artifact,
                actual_size,
                &actual_checksum,
            ));
        }
    }
    Ok(())
}

pub(super) fn validated_yxp_archive_path(
    relative: &Path,
    source: &Path,
    max_bytes: usize,
) -> Result<PathBuf, ManifestError> {
    let portable_relative = portable_package_path(relative)
        .map_err(|error| package_path_manifest_error(source, error))?;
    let archive_path = Path::new("package").join(portable_relative);
    validate_archive_relative_path(&archive_path, max_bytes)
        .map_err(|message| manifest_error(source, None, message))?;
    Ok(archive_path)
}

pub(super) fn validate_package_file(
    manifest: &Manifest,
    files: &[PathBuf],
    kind: &str,
    path: &Path,
) -> Result<(), ManifestError> {
    let normalized = normalize_pack_relative_path(path).ok_or_else(|| {
        manifest_error(
            &manifest.path,
            None,
            format!("{kind}“{}”不是规范的包内路径", path.display()),
        )
    })?;
    let expected = portable_package_path(&normalized)
        .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
    let found = files
        .iter()
        .any(|file| portable_package_path(file).is_ok_and(|candidate| candidate == expected));
    if !found {
        return Err(manifest_error(
            &manifest.path,
            None,
            format!(
                "{kind}“{}”不存在、不是普通文件或未进入包内容",
                path.display()
            ),
        ));
    }
    Ok(())
}

pub(super) fn normalize_pack_relative_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(component) => normalized.push(component),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(normalized)
}

pub(super) fn validate_package_manifest_path(
    manifest: &Manifest,
    kind: &str,
    path: &Path,
) -> Result<(), ManifestError> {
    match package_path_decision(path, PackagePathPurpose::ManifestReference) {
        Ok(PackagePathDecision::Include) => Ok(()),
        Ok(PackagePathDecision::Exclude(_)) => {
            unreachable!("manifest references reject reserved paths")
        }
        Err(mut error) => {
            error.message = format!("{kind}无效：{}", error.message);
            Err(package_path_manifest_error(&manifest.path, error))
        }
    }
}

pub(super) fn validate_pack_output(
    root: &Path,
    output: &Path,
    limits: ArchiveLimits,
) -> Result<Option<PathBuf>, ManifestError> {
    if output.as_os_str().is_empty() {
        return Err(manifest_error(output, None, "打包输出路径不得为空"));
    }
    let output_absolute = absolute_normalized(output)?;
    let output_exists = match fs::symlink_metadata(&output_absolute) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => true,
        Ok(_) => {
            return Err(manifest_error(
                output,
                None,
                "打包输出已存在时必须是普通文件，不得为目录、符号链接或特殊文件",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(manifest_error(
                output,
                None,
                format!("不能检查打包输出类型：{error}"),
            ));
        }
    };

    let canonical_root = fs::canonicalize(root).map_err(|error| {
        manifest_error(
            root,
            None,
            format!("不能定位包根目录以校验打包输出：{error}"),
        )
    })?;
    let resolved_output = match fs::canonicalize(&output_absolute) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            resolve_output_parent(&output_absolute, output)?
        }
        Err(error) => {
            return Err(manifest_error(
                output,
                None,
                format!("不能定位打包输出：{error}"),
            ));
        }
    };
    validate_pack_output_location(
        &canonical_root,
        &resolved_output,
        output,
        output_exists,
        limits,
    )
}

pub(super) fn validate_pack_output_location(
    root: &Path,
    output: &Path,
    display: &Path,
    output_exists: bool,
    limits: ArchiveLimits,
) -> Result<Option<PathBuf>, ManifestError> {
    let Ok(relative) = output.strip_prefix(root) else {
        return Ok(None);
    };
    if relative.as_os_str().is_empty() {
        return Err(manifest_error(display, None, "打包输出不能覆盖包根目录"));
    }
    let output_decision = package_path_decision(relative, PackagePathPurpose::YxpEntry)
        .map_err(|error| package_path_manifest_error(display, error))?;
    let generated_output = matches!(
        output_decision,
        PackagePathDecision::Exclude(PackagePathReason::ReservedComponent { ref component })
            if matches!(component.as_str(), ".yanxu" | "target" | "build" | "vendor")
    );
    if output_exists && !generated_output {
        validate_existing_package_archive(output, limits).map_err(|error| {
            let message = if error.code() == "PACKAGE000" {
                format!("源树内既有输出不是可安全替换的 YXP：{}", error.message)
            } else {
                format!(
                    "[{}] 源树内既有输出不是可安全替换的 YXP：{}",
                    error.code(),
                    error.diagnostic_message()
                )
            };
            manifest_error(display, error.line, message)
        })?;
    }
    Ok(Some(relative.to_path_buf()))
}

pub(super) fn validate_pack_output_conflicts(
    manifest: &Manifest,
    relative: Option<&Path>,
) -> Result<(), ManifestError> {
    let Some(relative) = relative else {
        return Ok(());
    };
    let output_identity = portable_pack_path_identity(relative)
        .map_err(|error| package_path_manifest_error(relative, error))?;
    let mut protected = vec![
        ("包清单".to_owned(), PathBuf::from(MANIFEST_NAME)),
        ("锁文件".to_owned(), PathBuf::from(LOCK_NAME)),
        ("入口".to_owned(), manifest.entry.clone()),
    ];
    protected.extend(
        manifest
            .exports
            .iter()
            .map(|(name, path)| (format!("导出“{name}”"), path.clone())),
    );
    if let Some(icon) = manifest
        .application
        .as_ref()
        .and_then(|application| application.icon.as_ref())
    {
        protected.push(("应用图标".into(), icon.clone()));
    }
    if let Some(native) = &manifest.native {
        protected.extend(native.artifacts.iter().map(|(target, artifact)| {
            (format!("原生制品 {target}"), PathBuf::from(&artifact.path))
        }));
    }
    for (kind, path) in protected {
        let protected_identity = portable_pack_path_identity(&path)
            .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
        if protected_identity == output_identity {
            return Err(manifest_error(
                &manifest.path,
                None,
                format!("打包输出会覆盖{kind}“{}”", path.display()),
            ));
        }
    }
    for (kind, paths) in [
        ("资源目录", &manifest.resources),
        ("工作区成员", &manifest.workspace_members),
    ] {
        for path in paths {
            let protected_identity = portable_pack_path_identity(path)
                .map_err(|error| package_path_manifest_error(&manifest.path, error))?;
            if output_identity.starts_with(&protected_identity) {
                return Err(manifest_error(
                    &manifest.path,
                    None,
                    format!("打包输出位于{kind}“{}”内", path.display()),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn portable_pack_path_identity(path: &Path) -> Result<Vec<String>, PackagePathError> {
    if path
        .components()
        .all(|component| component == Component::CurDir)
    {
        return Ok(Vec::new());
    }
    portable_package_path(path).map(|path| path.split('/').map(portable_case_fold).collect())
}

pub(super) fn absolute_normalized(path: &Path) -> Result<PathBuf, ManifestError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| manifest_error(path, None, format!("不能定位当前目录：{error}")))?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    let mut normal_depth = 0_usize;
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    normalized.pop();
                    normal_depth -= 1;
                }
            }
            Component::Prefix(_) | Component::RootDir => {
                normalized.push(component.as_os_str());
                normal_depth = 0;
            }
            Component::Normal(_) => {
                normalized.push(component.as_os_str());
                normal_depth += 1;
            }
        }
    }
    Ok(normalized)
}

pub(super) fn resolve_output_parent(
    absolute: &Path,
    display: &Path,
) -> Result<PathBuf, ManifestError> {
    let file_name = absolute
        .file_name()
        .ok_or_else(|| manifest_error(display, None, "打包输出必须包含普通文件名"))?;
    let mut cursor = absolute
        .parent()
        .ok_or_else(|| manifest_error(display, None, "打包输出缺少父目录"))?;
    let mut missing = Vec::new();
    let mut resolved = loop {
        match fs::canonicalize(cursor) {
            Ok(resolved) => break resolved,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let component = cursor.file_name().ok_or_else(|| {
                    manifest_error(display, None, format!("不能定位打包输出父目录：{error}"))
                })?;
                missing.push(component.to_os_string());
                cursor = cursor.parent().ok_or_else(|| {
                    manifest_error(display, None, format!("不能定位打包输出父目录：{error}"))
                })?;
            }
            Err(error) => {
                return Err(manifest_error(
                    display,
                    None,
                    format!("不能定位打包输出父目录：{error}"),
                ));
            }
        }
    };
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    resolved.push(file_name);
    Ok(resolved)
}
