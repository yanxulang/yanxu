//! 依赖离线辖制（vendor）事务性安装与回滚校验。

use super::*;

/// 把完整锁定图复制到项目内目录；解析器会自动优先使用祖先目录中的辖制清单。
pub fn vendor_dependencies(
    graph: &ResolutionGraph,
    destination: impl AsRef<Path>,
) -> Result<VendorManifest, ManifestError> {
    vendor_dependencies_with_checkpoint(graph, destination.as_ref(), |_, _| Ok(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VendorInstallCheckpoint {
    Backup,
    BackupSync,
    Publish,
    PublishValidation,
    PublishSync,
    BackupCleanup,
    RollbackPublished,
    RestoreValidation,
    Restore,
    RollbackValidation,
    RollbackSync,
    RollbackCleanup,
}

pub(super) fn vendor_dependencies_with_checkpoint(
    graph: &ResolutionGraph,
    destination: &Path,
    mut checkpoint: impl FnMut(VendorInstallCheckpoint, &Path) -> Result<(), ManifestError>,
) -> Result<VendorManifest, ManifestError> {
    if graph.packages.values().any(|dependency| {
        validate_locked_dependency_source(&dependency.locked.source).is_err()
            || dependency
                .locked
                .revision
                .as_deref()
                .is_some_and(|revision| validate_git_revision_security(revision).is_err())
    }) {
        return Err(manifest_error(destination, None, SOURCE_SECURITY_ERROR));
    }
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| {
        manifest_error(parent, None, format!("不能创建辖制目录父目录：{error}"))
    })?;
    let _project_lock = acquire_project_lock(parent)?;
    let previous = match fs::symlink_metadata(destination) {
        Ok(metadata)
            if metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && !standard_metadata_is_reparse(&metadata) =>
        {
            Some(validate_owned_vendor_directory(destination)?)
        }
        Ok(_) => {
            return Err(manifest_error(
                destination,
                None,
                "既有辖制目标必须是真实目录，不得为链接、重解析点或特殊文件",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(manifest_error(
                destination,
                None,
                format!("不能检查既有辖制目标：{error}"),
            ));
        }
    };
    let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("vendor");
    let staging = parent.join(format!(".{name}.staging-{}-{sequence}", std::process::id()));
    let backup = parent.join(format!(".{name}.backup-{}-{sequence}", std::process::id()));
    fs::create_dir(&staging).map_err(|error| {
        manifest_error(&staging, None, format!("不能创建辖制暂存目录：{error}"))
    })?;

    let vendor = match build_staged_vendor(graph, &staging) {
        Ok(vendor) => vendor,
        Err(error) => return Err(vendor_build_failure(&staging, error)),
    };
    let staged = match validate_owned_vendor_directory(&staging) {
        Ok(staged) => staged,
        Err(error) => return Err(vendor_build_failure(&staging, error)),
    };
    if staged != vendor {
        return Err(vendor_build_failure(
            &staging,
            manifest_error(&staging, None, "辖制暂存目录在发布前发生变化"),
        ));
    }
    install_staged_vendor_directory(
        &staging,
        destination,
        &backup,
        &vendor,
        previous.as_ref(),
        &mut checkpoint,
    )?;
    Ok(vendor)
}

pub(super) fn build_staged_vendor(
    graph: &ResolutionGraph,
    staging: &Path,
) -> Result<VendorManifest, ManifestError> {
    let mut packages = BTreeMap::new();
    for (id, dependency) in &graph.packages {
        let directory = format!("{}-{}", dependency.locked.name, &short_hash(id)[..12]);
        let target = staging.join(&directory);
        let snapshot = capture_package_tree(
            &dependency.root,
            PackagePathPurpose::TreeChecksum,
            PackageTreeCaptureLimits::dependency(),
            None,
        )?;
        let checksum = portable_tree_snapshot_checksum(&snapshot)?;
        if !tree_snapshot_checksum_matches(&snapshot, &dependency.locked.checksum)? {
            return Err(manifest_error(
                &target,
                None,
                format!(
                    "辖制包校验不符：锁定 {}，快照为 {checksum}",
                    dependency.locked.checksum
                ),
            ));
        }
        write_package_tree_snapshot(&snapshot, &target)?;
        if !tree_checksum_matches(&target, &dependency.locked.checksum)? {
            return Err(manifest_error(
                &target,
                None,
                "辖制包写入暂存目录后校验不符",
            ));
        }
        packages.insert(
            id.clone(),
            VendorPackage {
                path: directory,
                checksum: dependency.locked.checksum.clone(),
                source: dependency.locked.source.clone(),
                revision: dependency.locked.revision.clone(),
            },
        );
    }
    let vendor = VendorManifest {
        format_version: 1,
        target: graph.target.clone(),
        packages,
    };
    let manifest_path = staging.join("言序-vendor.json");
    let document = serde_json::to_vec_pretty(&vendor).map_err(|error| {
        manifest_error(&manifest_path, None, format!("不能生成辖制清单：{error}"))
    })?;
    atomic_write(&manifest_path, &document, "辖制清单")?;
    sync_vendor_tree(staging)?;
    Ok(vendor)
}

pub(super) fn vendor_build_failure(staging: &Path, primary: ManifestError) -> ManifestError {
    match fs::remove_dir_all(staging) {
        Ok(()) => primary,
        Err(error) => vendor_combined_error(
            staging,
            primary,
            &[format!("不能清理失败的辖制暂存目录：{error}")],
        ),
    }
}

pub(super) fn validate_owned_vendor_directory(
    destination: &Path,
) -> Result<VendorManifest, ManifestError> {
    if destination.join(MANIFEST_NAME).exists() {
        return Err(manifest_error(
            destination,
            None,
            "辖制目标不能覆盖言序项目根目录",
        ));
    }
    let manifest_path = destination.join("言序-vendor.json");
    let metadata = fs::symlink_metadata(&manifest_path).map_err(|error| {
        manifest_error(
            &manifest_path,
            None,
            format!("既有目录没有可验证的辖制清单，拒绝覆盖：{error}"),
        )
    })?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            &manifest_path,
            None,
            "既有目录没有普通、非重解析的辖制清单，拒绝覆盖",
        ));
    }
    let mut roots = TrustedPackageRoots::default();
    roots
        .insert(destination)
        .map_err(|error| package_path_manifest_error(destination, error))?;
    let manifest = roots
        .resolve_existing_file(&manifest_path, PackagePathPurpose::ManifestReference)
        .map_err(|error| package_path_manifest_error(&manifest_path, error))?
        .ok_or_else(|| {
            manifest_error(destination, None, "既有目录没有可验证的辖制清单，拒绝覆盖")
        })?;
    let bytes =
        read_resolved_regular_file_snapshot(manifest, VENDOR_MANIFEST_MAX_BYTES, "辖制清单")?;
    let vendor: VendorManifest = serde_json::from_slice(&bytes).map_err(|error| {
        manifest_error(
            &manifest_path,
            None,
            format!("既有辖制清单无效，拒绝覆盖：{error}"),
        )
    })?;
    if vendor.format_version != 1 {
        return Err(manifest_error(
            &manifest_path,
            None,
            "既有辖制清单格式不受支持，拒绝覆盖",
        ));
    }
    let mut allowed = BTreeSet::from([PathBuf::from("言序-vendor.json")]);
    for package in vendor.packages.values() {
        validate_locked_dependency_source(&package.source)
            .map_err(|_| manifest_error(&manifest_path, None, "既有辖制清单含不安全的依赖来源"))?;
        if let Some(revision) = &package.revision {
            validate_git_revision_security(revision).map_err(|_| {
                manifest_error(&manifest_path, None, "既有辖制清单含不安全的 Git 修订")
            })?;
        }
        if !valid_sha256(&package.checksum) {
            return Err(manifest_error(
                &manifest_path,
                None,
                "既有辖制清单含无效的内容 SHA-256",
            ));
        }
        crate::path_policy::validate_portable_path_text(&package.path)
            .map_err(|error| package_path_manifest_error(destination, error))?;
        let relative = Path::new(&package.path);
        if relative.components().count() != 1 {
            return Err(manifest_error(
                &manifest_path,
                None,
                "既有辖制清单的包目录必须是单一相对组件",
            ));
        }
        package_path_decision(relative, PackagePathPurpose::ManifestReference)
            .map_err(|error| package_path_manifest_error(&manifest_path, error))?;
        let root = destination.join(relative);
        let metadata = fs::symlink_metadata(&root)
            .map_err(|error| manifest_error(&root, None, format!("不能检查既有辖制包：{error}")))?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                &root,
                None,
                "既有辖制包必须是真实、非重解析目录",
            ));
        }
        if !tree_checksum_matches(&root, &package.checksum)? {
            return Err(manifest_error(
                &root,
                None,
                "既有辖制包内容与辖制清单不符，拒绝覆盖",
            ));
        }
        allowed.insert(relative.to_path_buf());
    }
    for entry in fs::read_dir(destination).map_err(|error| {
        manifest_error(destination, None, format!("不能枚举既有辖制目录：{error}"))
    })? {
        let entry = entry.map_err(|error| {
            manifest_error(
                destination,
                None,
                format!("不能读取既有辖制目录项：{error}"),
            )
        })?;
        if !allowed.contains(&PathBuf::from(entry.file_name())) {
            return Err(manifest_error(
                entry.path(),
                None,
                "既有目录含不属于辖制清单的内容，拒绝覆盖",
            ));
        }
    }
    Ok(vendor)
}

pub(super) fn sync_vendor_parent(path: &Path) -> Result<(), ManifestError> {
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| manifest_error(path, None, format!("不能同步辖制目录父目录：{error}")))?;
    #[cfg(not(unix))]
    // Windows 目录改名统一经过带 MOVEFILE_WRITE_THROUGH 的 rename_directory；
    // 其他非 Unix 目标没有可移植的父目录同步接口。
    let _ = path;
    Ok(())
}

pub(super) fn sync_vendor_tree(root: &Path) -> Result<(), ManifestError> {
    let mut directories = vec![root.to_path_buf()];
    let mut index = 0;
    while index < directories.len() {
        let directory = directories[index].clone();
        for entry in fs::read_dir(&directory).map_err(|error| {
            manifest_error(&directory, None, format!("不能枚举辖制暂存目录：{error}"))
        })? {
            let entry = entry.map_err(|error| {
                manifest_error(&directory, None, format!("不能读取辖制暂存目录项：{error}"))
            })?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| {
                manifest_error(
                    entry.path(),
                    None,
                    format!("不能检查辖制暂存目录项：{error}"),
                )
            })?;
            if metadata.file_type().is_symlink() || standard_metadata_is_reparse(&metadata) {
                return Err(manifest_error(
                    entry.path(),
                    None,
                    "辖制暂存目录不得包含链接或重解析点",
                ));
            }
            if metadata.is_dir() {
                directories.push(entry.path());
            } else if !metadata.is_file() {
                return Err(manifest_error(
                    entry.path(),
                    None,
                    "辖制暂存目录不得包含特殊文件",
                ));
            }
        }
        index += 1;
    }
    #[cfg(unix)]
    for directory in directories.into_iter().rev() {
        fs::File::open(&directory)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| {
                manifest_error(&directory, None, format!("不能同步辖制暂存目录：{error}"))
            })?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VendorInstallState {
    Prepared,
    BackupReady,
    Published,
    Committed,
    RolledBack,
}

pub(super) struct VendorInstallTransaction<'a, F> {
    pub(super) staging: &'a Path,
    pub(super) destination: &'a Path,
    pub(super) backup: &'a Path,
    pub(super) parent: &'a Path,
    pub(super) previous: Option<&'a VendorManifest>,
    pub(super) expected: &'a VendorManifest,
    pub(super) state: VendorInstallState,
    pub(super) checkpoint: &'a mut F,
}

impl<F> VendorInstallTransaction<'_, F>
where
    F: FnMut(VendorInstallCheckpoint, &Path) -> Result<(), ManifestError>,
{
    fn run(mut self) -> Result<(), ManifestError> {
        if self.previous.is_some()
            && let Err(error) = self.backup_existing()
        {
            return Err(self.rollback(error));
        }
        if let Err(error) = self.publish() {
            return Err(self.rollback(error));
        }
        if let Err(error) =
            (self.checkpoint)(VendorInstallCheckpoint::PublishValidation, self.destination)
        {
            return Err(self.rollback(error));
        }
        match validate_owned_vendor_directory(self.destination) {
            Ok(installed) if installed == *self.expected => {}
            Ok(_) => {
                let error =
                    manifest_error(self.destination, None, "发布后的辖制目录与暂存清单不一致");
                return Err(self.rollback(error));
            }
            Err(error) => return Err(self.rollback(error)),
        }
        if let Err(error) = self.sync_parent(VendorInstallCheckpoint::PublishSync) {
            return Err(self.rollback(error));
        }
        if self.previous.is_some() {
            if let Err(error) =
                (self.checkpoint)(VendorInstallCheckpoint::BackupCleanup, self.backup)
            {
                return Err(self.rollback(error));
            }
            if let Err(error) =
                self.validate_backup("旧辖制目录备份在最终清理前与事务开始时的清单不一致")
            {
                return Err(self.rollback(error));
            }
            if let Err(error) = fs::remove_dir_all(self.backup) {
                let error = manifest_error(
                    self.backup,
                    None,
                    format!("不能清理旧辖制目录备份：{error}"),
                );
                return Err(self.rollback(error));
            }
        }
        self.state = VendorInstallState::Committed;
        Ok(())
    }

    fn backup_existing(&mut self) -> Result<(), ManifestError> {
        (self.checkpoint)(VendorInstallCheckpoint::Backup, self.destination)?;
        rename_directory(self.destination, self.backup).map_err(|error| {
            manifest_error(
                self.destination,
                None,
                format!("不能暂存旧辖制目录：{error}"),
            )
        })?;
        self.state = VendorInstallState::BackupReady;
        self.validate_backup("旧辖制目录备份在发布前与事务开始时的清单不一致")?;
        self.sync_parent(VendorInstallCheckpoint::BackupSync)
    }

    fn validate_backup(&self, mismatch: &str) -> Result<(), ManifestError> {
        let Some(previous) = self.previous else {
            return Ok(());
        };
        match validate_owned_vendor_directory(self.backup) {
            Ok(found) if found == *previous => Ok(()),
            Ok(_) => Err(manifest_error(self.backup, None, mismatch)),
            Err(error) => Err(error),
        }
    }

    fn publish(&mut self) -> Result<(), ManifestError> {
        (self.checkpoint)(VendorInstallCheckpoint::Publish, self.destination)?;
        rename_directory(self.staging, self.destination).map_err(|error| {
            manifest_error(
                self.destination,
                None,
                format!("不能安装完整辖制目录：{error}"),
            )
        })?;
        self.state = VendorInstallState::Published;
        Ok(())
    }

    fn sync_parent(&mut self, point: VendorInstallCheckpoint) -> Result<(), ManifestError> {
        (self.checkpoint)(point, self.parent)?;
        sync_vendor_parent(self.parent)
    }

    fn rollback(&mut self, primary: ManifestError) -> ManifestError {
        let mut failures = Vec::new();
        let backup_valid = if let Some(previous) = self.previous {
            if matches!(
                self.state,
                VendorInstallState::BackupReady | VendorInstallState::Published
            ) {
                match (self.checkpoint)(VendorInstallCheckpoint::RestoreValidation, self.backup)
                    .and_then(|()| validate_owned_vendor_directory(self.backup))
                {
                    Ok(found) if found == *previous => true,
                    Ok(_) => {
                        failures.push(format!(
                            "{}：旧辖制目录备份与事务开始时的清单不一致",
                            self.backup.display()
                        ));
                        false
                    }
                    Err(error) => {
                        failures.push(vendor_transaction_failure_text(error));
                        false
                    }
                }
            } else {
                true
            }
        } else {
            true
        };

        let mut restored = backup_valid;
        if self.state == VendorInstallState::Published && restored {
            match (self.checkpoint)(VendorInstallCheckpoint::RollbackPublished, self.destination)
                .and_then(|()| {
                    rename_directory(self.destination, self.staging).map_err(|error| {
                        manifest_error(
                            self.destination,
                            None,
                            format!("不能撤回新辖制目录：{error}"),
                        )
                    })
                }) {
                Ok(()) => self.state = VendorInstallState::BackupReady,
                Err(error) => {
                    failures.push(vendor_transaction_failure_text(error));
                    restored = false;
                }
            }
        }
        if self.previous.is_some() && self.state == VendorInstallState::BackupReady && restored {
            match (self.checkpoint)(VendorInstallCheckpoint::Restore, self.destination).and_then(
                |()| {
                    rename_directory(self.backup, self.destination).map_err(|error| {
                        manifest_error(
                            self.destination,
                            None,
                            format!("不能恢复旧辖制目录：{error}"),
                        )
                    })
                },
            ) {
                Ok(()) => self.state = VendorInstallState::Prepared,
                Err(error) => {
                    failures.push(vendor_transaction_failure_text(error));
                    restored = false;
                }
            }
        }
        if restored {
            let validation = (self.checkpoint)(
                VendorInstallCheckpoint::RollbackValidation,
                self.destination,
            )
            .and_then(|()| match self.previous {
                Some(previous) => {
                    validate_owned_vendor_directory(self.destination).and_then(|found| {
                        if found == *previous {
                            Ok(())
                        } else {
                            Err(manifest_error(
                                self.destination,
                                None,
                                "恢复后的辖制目录与原清单不一致",
                            ))
                        }
                    })
                }
                None => match fs::symlink_metadata(self.destination) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Ok(_) => Err(manifest_error(
                        self.destination,
                        None,
                        "回滚后仍存在原先不存在的辖制目录",
                    )),
                    Err(error) => Err(manifest_error(
                        self.destination,
                        None,
                        format!("不能验证辖制目录回滚结果：{error}"),
                    )),
                },
            });
            if let Err(error) = validation {
                failures.push(vendor_transaction_failure_text(error));
                restored = false;
            }
        }
        if let Err(error) = self.sync_parent(VendorInstallCheckpoint::RollbackSync) {
            failures.push(vendor_transaction_failure_text(error));
            restored = false;
        }
        if restored && fs::symlink_metadata(self.staging).is_ok() {
            match (self.checkpoint)(VendorInstallCheckpoint::RollbackCleanup, self.staging)
                .and_then(|()| {
                    fs::remove_dir_all(self.staging).map_err(|error| {
                        manifest_error(
                            self.staging,
                            None,
                            format!("不能清理已撤回的辖制暂存目录：{error}"),
                        )
                    })
                }) {
                Ok(()) => {}
                Err(error) => failures.push(vendor_transaction_failure_text(error)),
            }
        }
        if restored {
            self.state = VendorInstallState::RolledBack;
        }
        for recovery in [self.staging, self.backup] {
            if fs::symlink_metadata(recovery).is_ok() {
                failures.push(format!("保留辖制事务恢复路径：{}", recovery.display()));
            }
        }
        vendor_combined_error(self.destination, primary, &failures)
    }
}

pub(super) fn install_staged_vendor_directory(
    staging: &Path,
    destination: &Path,
    backup: &Path,
    expected: &VendorManifest,
    previous: Option<&VendorManifest>,
    checkpoint: &mut impl FnMut(VendorInstallCheckpoint, &Path) -> Result<(), ManifestError>,
) -> Result<(), ManifestError> {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    VendorInstallTransaction {
        staging,
        destination,
        backup,
        parent,
        previous,
        expected,
        state: VendorInstallState::Prepared,
        checkpoint,
    }
    .run()
}

pub(super) fn vendor_transaction_failure_text(error: ManifestError) -> String {
    format!("{}：{}", error.path.display(), error.message)
}

pub(super) fn vendor_combined_error(
    path: &Path,
    primary: ManifestError,
    failures: &[String],
) -> ManifestError {
    if failures.is_empty() {
        primary
    } else {
        manifest_error(
            path,
            None,
            format!(
                "{}；辖制事务回滚不完整：{}",
                primary.message,
                failures.join("；")
            ),
        )
    }
}

pub(super) fn find_vendored_package(
    start: &Path,
    locked: &LockedPackage,
) -> Result<Option<PathBuf>, ManifestError> {
    for ancestor in start.ancestors() {
        for vendor_root in [ancestor.join("vendor"), ancestor.to_path_buf()] {
            let manifest_path = vendor_root.join("言序-vendor.json");
            match fs::symlink_metadata(&manifest_path) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(manifest_error(
                        &manifest_path,
                        None,
                        format!("不能检查辖制清单：{error}"),
                    ));
                }
            }
            let bytes = read_stable_metadata_file_snapshot(
                &manifest_path,
                VENDOR_MANIFEST_MAX_BYTES,
                "辖制清单",
            )?;
            let vendor: VendorManifest = serde_json::from_slice(&bytes).map_err(|error| {
                manifest_error(&manifest_path, None, format!("辖制清单无效：{error}"))
            })?;
            if vendor.format_version != 1 || vendor.target != current_target() {
                return Err(manifest_error(
                    &manifest_path,
                    None,
                    "辖制清单格式或目标平台与当前运行时不兼容",
                ));
            }
            let Some(package) = vendor.packages.get(&locked.id) else {
                continue;
            };
            if package.checksum != locked.checksum
                || package.source != locked.source
                || package.revision != locked.revision
            {
                return Err(manifest_error(
                    &manifest_path,
                    None,
                    "辖制包身份与锁文件不符",
                ));
            }
            let root = vendor_root.join(&package.path);
            let canonical_vendor = fs::canonicalize(&vendor_root).map_err(|error| {
                manifest_error(&vendor_root, None, format!("不能定位辖制目录：{error}"))
            })?;
            let canonical = fs::canonicalize(&root)
                .map_err(|error| manifest_error(&root, None, format!("不能定位辖制包：{error}")))?;
            if !canonical.starts_with(&canonical_vendor)
                || !tree_checksum_matches(&canonical, &locked.checksum)?
            {
                return Err(manifest_error(&root, None, "辖制包越界或内容校验不符"));
            }
            return Ok(Some(canonical));
        }
    }
    Ok(None)
}

pub(super) fn write_package_tree_snapshot(
    snapshot: &PackageTreeSnapshot,
    destination: &Path,
) -> Result<(), ManifestError> {
    fs::create_dir(destination).map_err(|error| {
        manifest_error(destination, None, format!("不能创建辖制包目录：{error}"))
    })?;
    for entry in &snapshot.files {
        let target = destination.join(&entry.relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                manifest_error(parent, None, format!("不能创建辖制目录：{error}"))
            })?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| {
                manifest_error(&target, None, format!("不能创建辖制包文件：{error}"))
            })?;
        output.write_all(&entry.bytes).map_err(|error| {
            manifest_error(&target, None, format!("不能写入辖制包文件：{error}"))
        })?;
        output.sync_all().map_err(|error| {
            manifest_error(&target, None, format!("不能同步辖制包文件：{error}"))
        })?;
    }
    Ok(())
}
