use super::*;

#[test]
fn registry_staging_rejects_wrong_identity_and_incomplete_content() {
    let root = temp("registry-staging-identity");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "正确包",
        version: &version,
        requirement: &requirement,
    };
    let legacy = registry_legacy_root(&key);
    write(
        &legacy.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='正确包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&legacy.join("主.yx"), "旧缓存内容\n");
    let previous = fs::read(legacy.join("主.yx")).unwrap();
    let cases = [
        ("错误包", "1.0.0", "主.yx", true, "依赖名"),
        ("正确包", "1.1.0", "主.yx", true, "索引选择版本"),
        ("正确包", "1.0.0", "主.yx", false, "未进入包内容"),
    ];
    for (name, declared_version, entry, include_entry, expected) in cases {
        let error = staged_registry_fixture(&key, name, declared_version, entry, include_entry)
            .unwrap_err();
        assert!(
            error.message.contains(expected),
            "{name}@{declared_version}: {error}"
        );
        assert_eq!(fs::read(legacy.join("主.yx")).unwrap(), previous);
    }
    let legacy_checksum = tree_checksum(&legacy).unwrap();
    let checksum_error = staged_registry_fixture_with_expected(
        &key,
        "正确包",
        "1.0.0",
        "主.yx",
        true,
        Some(&legacy_checksum),
    )
    .unwrap_err();
    assert!(checksum_error.message.contains("内容校验不符"));
    assert_eq!(fs::read(legacy.join("主.yx")).unwrap(), previous);
    let staging = registry_cache.join(".staging");
    assert!(
        !staging.exists()
            || fs::read_dir(staging)
                .unwrap()
                .all(|entry| !entry.unwrap().path().is_dir())
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn registry_staging_extracts_the_exact_hashed_archive_bytes() {
    let root = temp("registry-staging-hash-binding");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "绑定包",
        version: &version,
        requirement: &requirement,
    };
    let temporary = RegistryTemporaryDirectory::create_within(
        &registry_cache,
        &registry_cache.join(".staging"),
        "archive-binding",
    )
    .unwrap();
    let archive = temporary.path().join("package.tar.gz");
    let original_manifest = "[包]\n格式=2\n名称='绑定包'\n版本='1.0.0'\n入口='主.yx'\n";
    write_archive(
        &archive,
        &[
            ("package/言序.toml", original_manifest.as_bytes()),
            ("package/主.yx", "原始已校验内容\n".as_bytes()),
        ],
    );
    let expected_artifact_checksum = file_checksum(&archive).unwrap();

    let replacement = root.join("replacement.tar.gz");
    write_archive(
        &replacement,
        &[
            ("package/言序.toml", original_manifest.as_bytes()),
            ("package/主.yx", "摘要后替换内容\n".as_bytes()),
        ],
    );
    let replacement_bytes = fs::read(replacement).unwrap();
    let staged = prepare_staged_registry_package_with_hook(
        &key,
        temporary,
        &archive,
        &expected_artifact_checksum,
        None,
        |path| {
            crate::storage::atomic_write(path, &replacement_bytes).map_err(|error| {
                manifest_error(path, None, format!("不能模拟替换索引制品：{error}"))
            })
        },
    )
    .unwrap();
    assert_eq!(
        fs::read(staged.root.join("主.yx")).unwrap(),
        "原始已校验内容\n".as_bytes()
    );
    assert_eq!(staged.artifact_checksum, expected_artifact_checksum);
    drop(staged);
    fs::remove_dir_all(root).ok();
}

#[test]
fn registry_publish_failures_preserve_legacy_cache_and_hide_candidates() {
    let root = temp("registry-copy-transaction");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let legacy = registry_cache.join("缓存包/1.0.0");
    write(
        &legacy.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缓存包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&legacy.join("主.yx"), "旧缓存内容\n");
    let previous = fs::read(legacy.join("主.yx")).unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "缓存包",
        version: &version,
        requirement: &requirement,
    };
    for failure in [
        RegistryInstallCheckpoint::BeforeCopyEntry,
        RegistryInstallCheckpoint::BeforePublish,
    ] {
        let staged = staged_registry_fixture(&key, "缓存包", "1.0.0", "主.yx", true).unwrap();
        let checksum_root = registry_snapshot_checksum_root(&key, &staged.tree_checksum);
        let error = publish_registry_snapshot_with_checkpoint(&key, staged, |point, path| {
            if point == failure {
                Err(manifest_error(path, None, "模拟索引缓存发布失败"))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(error.message.contains("模拟索引缓存发布失败"));
        assert_eq!(fs::read(legacy.join("主.yx")).unwrap(), previous);
        assert!(
            !checksum_root.exists()
                || fs::read_dir(checksum_root).unwrap().all(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('.'))
        );
    }
    fs::remove_dir_all(root).ok();
}

#[test]
fn concurrent_registry_publishers_share_one_complete_snapshot() {
    use std::sync::{Arc, Barrier};

    let root = temp("concurrent-registry-publish");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "并发包",
        version: &version,
        requirement: &requirement,
    };
    let first = staged_registry_fixture(&key, "并发包", "1.0.0", "主.yx", true).unwrap();
    let second = staged_registry_fixture(&key, "并发包", "1.0.0", "主.yx", true).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let mut threads = Vec::new();
    for staged in [first, second] {
        let registry_cache = registry_cache.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            let version = Version::new(1, 0, 0);
            let requirement = VersionReq::parse("^1").unwrap();
            let key = RegistryPackageKey {
                registry_cache: &registry_cache,
                registry: "https://packages.example.invalid/v1",
                name: "并发包",
                version: &version,
                requirement: &requirement,
            };
            barrier.wait();
            publish_registry_snapshot(&key, staged)
        }));
    }
    let first = threads.remove(0).join().unwrap().unwrap();
    let second = threads.remove(0).join().unwrap().unwrap();
    assert_eq!(first.root, second.root);
    assert_eq!(first.locked.checksum, second.locked.checksum);

    let checksum_root = registry_snapshot_checksum_root(&key, &first.locked.checksum);
    let generations = fs::read_dir(&checksum_root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .count();
    assert_eq!(generations, 1);

    let _cache_lock = acquire_registry_package_lock(&key).unwrap();
    let valid = find_cached_registry_package_locked(&key, &first.locked.checksum, false).unwrap();
    assert_eq!(valid.resolved.unwrap().root, first.root);
    let entry = first.root.join("主.yx");
    let mut permissions = fs::metadata(&entry).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        permissions.set_mode(0o600);
    }
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&entry, permissions).unwrap();
    write(&entry, "损坏内容\n");
    let invalid = find_cached_registry_package_locked(&key, &first.locked.checksum, false).unwrap();
    assert!(invalid.resolved.is_none());
    assert!(invalid.invalid.is_some());
    assert!(first.root.is_dir());
    drop(_cache_lock);
    make_git_fixture_cache_writable(&root);
    fs::remove_dir_all(root).ok();
}

#[test]
fn damaged_registry_snapshot_is_preserved_while_a_complete_repair_is_published() {
    let root = temp("registry-snapshot-repair");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "修复包",
        version: &version,
        requirement: &requirement,
    };
    let initial = staged_registry_fixture(&key, "修复包", "1.0.0", "主.yx", true).unwrap();
    let initial = publish_registry_snapshot(&key, initial).unwrap();
    let checksum = initial.locked.checksum.clone();
    let initial_entry = initial.root.join("主.yx");
    let mut permissions = fs::metadata(&initial_entry).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        permissions.set_mode(0o600);
    }
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&initial_entry, permissions).unwrap();
    write(&initial_entry, "已损坏的旧快照\n");
    let damaged = fs::read(&initial_entry).unwrap();

    let replacement = staged_registry_fixture_with_expected(
        &key,
        "修复包",
        "1.0.0",
        "主.yx",
        true,
        Some(&checksum),
    )
    .unwrap();
    let replacement = publish_registry_snapshot(&key, replacement).unwrap();
    assert_ne!(initial.root, replacement.root);
    assert_eq!(fs::read(initial.root.join("主.yx")).unwrap(), damaged);
    assert_eq!(replacement.locked.checksum, checksum);

    let checksum_root = registry_snapshot_checksum_root(&key, &checksum);
    let generations = fs::read_dir(checksum_root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .count();
    assert_eq!(generations, 2);
    let _cache_lock = acquire_registry_package_lock(&key).unwrap();
    let lookup = find_cached_registry_package_locked(&key, &checksum, false).unwrap();
    assert_eq!(lookup.resolved.unwrap().root, replacement.root);
    drop(_cache_lock);
    make_git_fixture_cache_writable(&root);
    fs::remove_dir_all(root).ok();
}

#[cfg(windows)]
#[test]
fn windows_absolute_paths_accept_drive_letter_case_and_backslashes() {
    let root = temp("windows-paths");
    let dependency = root.join("Dependency");
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 值 为 1；\n");
    let mut dependency_path = fs::canonicalize(&dependency)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    if let Some(first) = dependency_path.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    let application = root.join("Application");
    write(
        &application.join(MANIFEST_NAME),
        &format!(
            "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具={{路径='{dependency_path}',版='^1'}}\n"
        ),
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    let dependencies = ensure_lock(&manifest, false).unwrap();
    assert_ne!(
        dependencies["工具"].root,
        fs::canonicalize(dependency).unwrap()
    );
    assert_eq!(
        fs::read_to_string(&dependencies["工具"].entry).unwrap(),
        "公 定 值 为 1；\n"
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_replaces_an_owned_directory_without_leaving_transaction_artifacts() {
    let root = temp("vendor-replace");
    fs::create_dir_all(&root).unwrap();
    let destination = root.join("vendor");
    let old_graph = vendor_fixture_graph(&root, "old");
    let old = vendor_dependencies(&old_graph, &destination).unwrap();
    let old_bytes = vendor_tree_bytes(&destination);
    let new_graph = vendor_fixture_graph(&root, "new");

    let installed = vendor_dependencies(&new_graph, &destination).unwrap();

    assert_ne!(installed, old);
    assert_eq!(
        validate_owned_vendor_directory(&destination).unwrap(),
        installed
    );
    assert_ne!(vendor_tree_bytes(&destination), old_bytes);
    assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_refuses_to_replace_an_unowned_existing_directory() {
    let root = temp("vendor-owned-target");
    let destination = root.join("important-data");
    let sentinel = destination.join("keep.txt");
    write(&sentinel, "must survive\n");
    let graph = ResolutionGraph {
        root_dependencies: BTreeMap::new(),
        root_dev_dependencies: BTreeMap::new(),
        packages: BTreeMap::new(),
        target: current_target(),
    };

    let error = vendor_dependencies(&graph, &destination).unwrap_err();

    assert!(error.message.contains("拒绝覆盖"), "{error}");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "must survive\n");
    assert!(vendor_transaction_artifacts(&root, "important-data").is_empty());
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_build_failure_preserves_the_old_tree_and_cleans_staging() {
    let root = temp("vendor-build-failure");
    fs::create_dir_all(&root).unwrap();
    let destination = root.join("vendor");
    let old_graph = vendor_fixture_graph(&root, "old");
    let old = vendor_dependencies(&old_graph, &destination).unwrap();
    let old_bytes = vendor_tree_bytes(&destination);
    let mut broken_graph = vendor_fixture_graph(&root, "broken");
    broken_graph
        .packages
        .values_mut()
        .next()
        .unwrap()
        .locked
        .checksum = "0".repeat(64);

    let error = vendor_dependencies(&broken_graph, &destination).unwrap_err();

    assert!(error.message.contains("辖制包校验不符"), "{error}");
    assert_eq!(validate_owned_vendor_directory(&destination).unwrap(), old);
    assert_eq!(vendor_tree_bytes(&destination), old_bytes);
    assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_refuses_damaged_or_extended_owned_directories() {
    for damage in ["extra", "changed"] {
        let root = temp(&format!("vendor-owned-{damage}"));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("vendor");
        let old_graph = vendor_fixture_graph(&root, "old");
        let old = vendor_dependencies(&old_graph, &destination).unwrap();
        let package = old.packages.values().next().unwrap();
        if damage == "extra" {
            write(&destination.join("unexpected.txt"), "must survive\n");
        } else {
            write(
                &destination.join(&package.path).join("主.yx"),
                "公 定 标记 为「changed」；\n",
            );
        }
        let damaged_bytes = vendor_tree_bytes(&destination);
        let new_graph = vendor_fixture_graph(&root, "new");

        let error = vendor_dependencies(&new_graph, &destination).unwrap_err();

        assert!(error.message.contains("拒绝覆盖"), "{error}");
        assert_eq!(vendor_tree_bytes(&destination), damaged_bytes);
        assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
        fs::remove_dir_all(root).ok();
    }
}

#[test]
fn vendor_refuses_a_non_directory_target() {
    let root = temp("vendor-file-target");
    fs::create_dir_all(&root).unwrap();
    let destination = root.join("vendor");
    write(&destination, "must survive\n");
    let graph = vendor_fixture_graph(&root, "new");

    let error = vendor_dependencies(&graph, &destination).unwrap_err();

    assert!(error.message.contains("必须是真实目录"), "{error}");
    assert_eq!(fs::read_to_string(&destination).unwrap(), "must survive\n");
    assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn vendor_refuses_a_link_target_without_touching_its_referent() {
    use std::os::unix::fs::symlink;

    let root = temp("vendor-link-target");
    let referent = root.join("referent");
    let sentinel = referent.join("keep.txt");
    write(&sentinel, "must survive\n");
    let destination = root.join("vendor");
    symlink(&referent, &destination).unwrap();
    let graph = vendor_fixture_graph(&root, "new");

    let error = vendor_dependencies(&graph, &destination).unwrap_err();

    assert!(error.message.contains("必须是真实目录"), "{error}");
    assert!(
        fs::symlink_metadata(&destination)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "must survive\n");
    assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_primary_failures_restore_exact_bytes() {
    for failure in [
        VendorInstallCheckpoint::Backup,
        VendorInstallCheckpoint::BackupSync,
        VendorInstallCheckpoint::Publish,
        VendorInstallCheckpoint::PublishValidation,
        VendorInstallCheckpoint::PublishSync,
        VendorInstallCheckpoint::BackupCleanup,
    ] {
        let root = temp(&format!("vendor-rollback-{failure:?}"));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("vendor");
        let old_graph = vendor_fixture_graph(&root, "old");
        let old = vendor_dependencies(&old_graph, &destination).unwrap();
        let old_bytes = vendor_tree_bytes(&destination);
        let new_graph = vendor_fixture_graph(&root, "new");

        let error = vendor_dependencies_with_checkpoint(&new_graph, &destination, |point, path| {
            if point == failure {
                Err(manifest_error(path, None, "模拟辖制事务失败"))
            } else {
                Ok(())
            }
        })
        .unwrap_err();

        assert!(error.message.contains("模拟辖制事务失败"), "{error}");
        assert_eq!(vendor_tree_bytes(&destination), old_bytes);
        assert_eq!(validate_owned_vendor_directory(&destination).unwrap(), old);
        assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
        fs::remove_dir_all(root).ok();
    }
}

#[test]
fn vendor_restore_failure_reports_both_errors_and_preserves_recovery_trees() {
    let root = temp("vendor-restore-failure");
    fs::create_dir_all(&root).unwrap();
    let destination = root.join("vendor");
    let old_graph = vendor_fixture_graph(&root, "old");
    let old = vendor_dependencies(&old_graph, &destination).unwrap();
    let new_graph = vendor_fixture_graph(&root, "new");

    let error =
        vendor_dependencies_with_checkpoint(&new_graph, &destination, |point, path| match point {
            VendorInstallCheckpoint::PublishSync => {
                Err(manifest_error(path, None, "模拟辖制发布同步失败"))
            }
            VendorInstallCheckpoint::Restore => {
                Err(manifest_error(path, None, "模拟旧辖制目录恢复失败"))
            }
            _ => Ok(()),
        })
        .unwrap_err();

    assert!(error.message.contains("模拟辖制发布同步失败"), "{error}");
    assert!(error.message.contains("模拟旧辖制目录恢复失败"), "{error}");
    assert!(!destination.exists());
    let artifacts = vendor_transaction_artifacts(&root, "vendor");
    assert_eq!(artifacts.len(), 2);
    let backup = artifacts
        .iter()
        .find(|path| path.to_string_lossy().contains(".backup-"))
        .unwrap();
    let staging = artifacts
        .iter()
        .find(|path| path.to_string_lossy().contains(".staging-"))
        .unwrap();
    assert_eq!(validate_owned_vendor_directory(backup).unwrap(), old);
    assert_ne!(validate_owned_vendor_directory(staging).unwrap(), old);
    for artifact in artifacts {
        assert!(
            error.message.contains(&artifact.display().to_string()),
            "{error}"
        );
    }
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_failures_after_restore_keep_recovery_staging() {
    for (secondary, message) in [
        (
            VendorInstallCheckpoint::RollbackValidation,
            "模拟辖制回滚复验失败",
        ),
        (
            VendorInstallCheckpoint::RollbackSync,
            "模拟辖制回滚同步失败",
        ),
        (
            VendorInstallCheckpoint::RollbackCleanup,
            "模拟辖制回滚清理失败",
        ),
    ] {
        let root = temp(&format!("vendor-secondary-{secondary:?}"));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("vendor");
        let old_graph = vendor_fixture_graph(&root, "old");
        let old = vendor_dependencies(&old_graph, &destination).unwrap();
        let old_bytes = vendor_tree_bytes(&destination);
        let new_graph = vendor_fixture_graph(&root, "new");

        let error =
            vendor_dependencies_with_checkpoint(
                &new_graph,
                &destination,
                |point, path| match point {
                    VendorInstallCheckpoint::PublishSync => {
                        Err(manifest_error(path, None, "模拟辖制发布同步失败"))
                    }
                    point if point == secondary => Err(manifest_error(path, None, message)),
                    _ => Ok(()),
                },
            )
            .unwrap_err();

        assert!(error.message.contains(message), "{error}");
        assert_eq!(vendor_tree_bytes(&destination), old_bytes);
        assert_eq!(validate_owned_vendor_directory(&destination).unwrap(), old);
        let artifacts = vendor_transaction_artifacts(&root, "vendor");
        assert_eq!(artifacts.len(), 1);
        assert!(artifacts[0].to_string_lossy().contains(".staging-"));
        assert!(
            error.message.contains(&artifacts[0].display().to_string()),
            "{error}"
        );
        fs::remove_dir_all(root).ok();
    }
}

#[test]
fn vendor_failures_before_restore_preserve_both_valid_trees() {
    for (secondary, message) in [
        (
            VendorInstallCheckpoint::RestoreValidation,
            "模拟旧辖制目录备份复验失败",
        ),
        (
            VendorInstallCheckpoint::RollbackPublished,
            "模拟新辖制目录撤回失败",
        ),
    ] {
        let root = temp(&format!("vendor-preserve-{secondary:?}"));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("vendor");
        let old_graph = vendor_fixture_graph(&root, "old");
        let old = vendor_dependencies(&old_graph, &destination).unwrap();
        let new_graph = vendor_fixture_graph(&root, "new");

        let error =
            vendor_dependencies_with_checkpoint(
                &new_graph,
                &destination,
                |point, path| match point {
                    VendorInstallCheckpoint::PublishSync => {
                        Err(manifest_error(path, None, "模拟辖制发布同步失败"))
                    }
                    point if point == secondary => Err(manifest_error(path, None, message)),
                    _ => Ok(()),
                },
            )
            .unwrap_err();

        assert!(error.message.contains(message), "{error}");
        assert_ne!(validate_owned_vendor_directory(&destination).unwrap(), old);
        let artifacts = vendor_transaction_artifacts(&root, "vendor");
        assert_eq!(artifacts.len(), 1);
        assert!(artifacts[0].to_string_lossy().contains(".backup-"));
        assert_eq!(validate_owned_vendor_directory(&artifacts[0]).unwrap(), old);
        assert!(
            error.message.contains(&artifacts[0].display().to_string()),
            "{error}"
        );
        fs::remove_dir_all(root).ok();
    }
}

#[test]
fn vendor_refuses_to_delete_a_backup_changed_during_commit() {
    let root = temp("vendor-backup-changed");
    fs::create_dir_all(&root).unwrap();
    let destination = root.join("vendor");
    let old_graph = vendor_fixture_graph(&root, "old");
    let old = vendor_dependencies(&old_graph, &destination).unwrap();
    let new_graph = vendor_fixture_graph(&root, "new");

    let error = vendor_dependencies_with_checkpoint(&new_graph, &destination, |point, path| {
        if point == VendorInstallCheckpoint::BackupCleanup {
            write(&path.join("unexpected.txt"), "must survive\n");
        }
        Ok(())
    })
    .unwrap_err();

    assert_ne!(validate_owned_vendor_directory(&destination).unwrap(), old);
    let artifacts = vendor_transaction_artifacts(&root, "vendor");
    assert_eq!(artifacts.len(), 1);
    let backup = &artifacts[0];
    assert!(backup.to_string_lossy().contains(".backup-"));
    assert_eq!(
        fs::read_to_string(backup.join("unexpected.txt")).unwrap(),
        "must survive\n"
    );
    assert!(
        error.message.contains(&backup.display().to_string()),
        "{error}"
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_first_install_sync_failure_leaves_no_visible_directory() {
    let root = temp("vendor-first-sync-failure");
    fs::create_dir_all(&root).unwrap();
    let destination = root.join("vendor");
    let graph = vendor_fixture_graph(&root, "new");

    let error = vendor_dependencies_with_checkpoint(&graph, &destination, |point, path| {
        if point == VendorInstallCheckpoint::PublishSync {
            Err(manifest_error(path, None, "模拟首次辖制发布同步失败"))
        } else {
            Ok(())
        }
    })
    .unwrap_err();

    assert!(
        error.message.contains("模拟首次辖制发布同步失败"),
        "{error}"
    );
    assert!(!destination.exists());
    assert!(vendor_transaction_artifacts(&root, "vendor").is_empty());
    fs::remove_dir_all(root).ok();
}

#[test]
fn vendor_restore_works_but_portable_pack_rejects_a_path_dependency() {
    let root = temp("pack-vendor");
    let app = root.join("app");
    let dependency = root.join("dependency");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::create_dir_all(dependency.join("src")).unwrap();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='src/主.yx'\n[导出]\n默认='src/主.yx'\n",
    );
    write(&dependency.join("src/主.yx"), "公 定 值 为 1；\n");
    write(
        &app.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='src/主.yx'\n[依赖]\n工具='../dependency'\n[导出]\n默认='src/主.yx'\n",
    );
    write(
        &app.join("src/主.yx"),
        "引「包:工具」为 工具；言 工具.值；\n",
    );
    let manifest = load(app.join(MANIFEST_NAME)).unwrap();
    let graph = ensure_lock_with_dev(&manifest, false).unwrap();
    let vendor = app.join("vendor");
    let vendored = vendor_dependencies(&graph, &vendor).unwrap();
    assert_eq!(vendored.packages.len(), 1);
    fs::remove_dir_all(&dependency).unwrap();
    let restored = ensure_lock_with_dev(&manifest, true).unwrap();
    assert_eq!(restored.packages.len(), 1);
    let restored_dependency = restored.packages.values().next().unwrap();
    assert!(!restored_dependency.root.starts_with(&vendor));
    assert_eq!(
        fs::read_to_string(&restored_dependency.entry).unwrap(),
        "公 定 值 为 1；\n"
    );

    let first = app.join("build/first.yxp");
    let second = app.join("build/second.yxp");
    for output in [first, second] {
        let error = pack_package(&manifest, &output).unwrap_err();
        assert!(error.message.contains("仅本机可用的依赖"));
        assert!(error.message.contains("path:../dependency"));
        assert!(!output.exists());
    }
    fs::remove_dir_all(root).ok();
}

#[test]
fn portable_pack_rejects_local_git_and_registry_source_forms() {
    assert!(locked_source_is_machine_local("path:../dependency"));
    assert!(locked_source_is_machine_local(
        "git:file:///tmp/package.git"
    ));
    assert!(locked_source_is_machine_local("git:../package.git"));
    assert!(locked_source_is_machine_local("registry:file:///tmp/index"));
    assert!(locked_source_is_machine_local("registry:../index"));
    assert!(!locked_source_is_machine_local(
        "git:https://example.invalid/package.git"
    ));
    assert!(!locked_source_is_machine_local(
        "git:git@example.invalid:group/package.git"
    ));
    assert!(!locked_source_is_machine_local(
        "registry:https://packages.example.invalid/v1"
    ));

    let root = temp("pack-local-registry");
    let registry = root.join("registry");
    let dependency = registry.join("工具/1.0.0");
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 值 为 1；\n");
    let app = root.join("app");
    write(
        &app.join(MANIFEST_NAME),
        &format!(
            "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具={{源={:?},版='^1'}}\n",
            registry.to_string_lossy()
        ),
    );
    write(&app.join("主.yx"), "言 1；\n");
    let manifest = load(app.join(MANIFEST_NAME)).unwrap();
    let output = app.join("build/package.yxp");
    let error = pack_package(&manifest, &output).unwrap_err();
    assert!(error.message.contains("仅本机可用的依赖"));
    assert!(error.message.contains("registry:"));
    assert!(!output.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn reserved_directory_names_and_nested_lockfiles_remain_derived_content() {
    let root = temp("nested-generated-names");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='嵌套目录'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    for name in ["build", "target", "vendor", ".yanxu"] {
        write(
            &root.join("src").join(name).join("模块.yx"),
            &format!("公 定 名称 为「{name}」；\n"),
        );
    }
    write(&root.join("src").join(LOCK_NAME), "nested lock content\n");

    let checksum_before = tree_checksum(&root).unwrap();
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let first = root.join("build/first.yxp");
    let first_artifact = pack_package(&manifest, &first).unwrap();
    let unpacked = temp("nested-generated-names-unpacked");
    extract_archive_safely(&first, &unpacked).unwrap();
    assert_eq!(
        find_manifest_root(&unpacked).unwrap(),
        unpacked.join("package")
    );
    let unpacked_manifest = load(unpacked.join("package").join(MANIFEST_NAME)).unwrap();
    assert!(
        unpacked_manifest
            .root
            .join(&unpacked_manifest.entry)
            .is_file()
    );
    assert!(!unpacked.join("package/src").join(LOCK_NAME).exists());
    for name in ["build", "target", "vendor", ".yanxu"] {
        assert!(!unpacked.join("package/src").join(name).exists());
        write(
            &root.join("src").join(name).join("模块.yx"),
            &format!("公 定 名称 为「changed-{name}」；\n"),
        );
    }
    write(&root.join("src").join(LOCK_NAME), "changed nested lock\n");

    let checksum_after = tree_checksum(&root).unwrap();
    assert_eq!(checksum_before, checksum_after);
    let second = root.join("build/second.yxp");
    let second_artifact = pack_package(&manifest, &second).unwrap();
    assert_eq!(first_artifact.checksum, second_artifact.checksum);
    fs::remove_dir_all(unpacked).ok();
    fs::remove_dir_all(root).ok();
}

#[test]
fn root_generated_directories_remain_excluded_from_packages_and_hashes() {
    let root = temp("root-generated-names");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='根目录排除'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    for name in ["build", "target", "vendor", ".yanxu"] {
        write(&root.join(name).join("noise.txt"), "before\n");
    }
    let checksum_before = tree_checksum(&root).unwrap();
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let first = root.join("build/first.yxp");
    let first_artifact = pack_package(&manifest, &first).unwrap();

    for name in ["build", "target", "vendor", ".yanxu"] {
        write(&root.join(name).join("noise.txt"), "after\n");
    }
    assert_eq!(checksum_before, tree_checksum(&root).unwrap());
    let second = root.join("build/second.yxp");
    let second_artifact = pack_package(&manifest, &second).unwrap();
    assert_eq!(first_artifact.checksum, second_artifact.checksum);

    let unpacked = root.join("unpacked");
    extract_archive_safely(&second, &unpacked).unwrap();
    for name in ["build", "target", "vendor", ".yanxu"] {
        assert!(!unpacked.join("package").join(name).exists());
    }
    fs::remove_dir_all(root).ok();
}

#[test]
fn manifest_validator_rejects_reserved_components_at_every_depth() {
    let root = temp("pack-excluded-manifest-paths");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='排除路径'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let base = load(root.join(MANIFEST_NAME)).unwrap();
    let mut cases = Vec::new();

    let mut entry = base.clone();
    entry.entry = PathBuf::from("src/build/主.yx");
    cases.push(entry);

    let mut export = base.clone();
    export
        .exports
        .insert("排除".into(), PathBuf::from("src/target/导出.yx"));
    cases.push(export);

    let mut resource = base.clone();
    resource.resources.push(PathBuf::from("src/vendor/assets"));
    cases.push(resource);

    let mut workspace = base.clone();
    workspace
        .workspace_members
        .push(PathBuf::from("workspace/.yanxu/member"));
    cases.push(workspace);

    let mut application = base.clone();
    application.application = Some(ApplicationConfig {
        kind: ApplicationKind::CommandLine,
        name: "排除路径".into(),
        identifier: "dev.yanxu.excluded".into(),
        version: Version::new(1, 0, 0),
        icon: Some(PathBuf::from("assets/.git/icon.png")),
        company: None,
        minimum_system_version: None,
        window: WindowConfig::default(),
    });
    cases.push(application);

    let mut native = base;
    native.native = Some(NativePackage {
        abi_version: 2,
        artifacts: BTreeMap::from([(
            "x86_64-unknown-linux-gnu".into(),
            NativeArtifact {
                abi: 2,
                target: "x86_64-unknown-linux-gnu".into(),
                path: "native/target/native.so".into(),
                checksum: "0".repeat(64),
                size: 1,
            },
        )]),
    });
    cases.push(native);

    for manifest in cases {
        let error = validate_package_manifest_paths(&manifest).unwrap_err();
        assert!(error.message.contains("保留路径组件"));
    }
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_rejects_nested_manifests_before_publishing() {
    let root = temp("nested-pack-manifest");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='额外清单'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    write(
        &root.join("nested").join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='嵌套'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/package.yxp");
    let error = pack_package(&manifest, &output).unwrap_err();
    assert!(error.message.contains("恰含根目录一个"));
    assert!(!output.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_validates_the_complete_archive_path() {
    let root = temp("pack-path-limit");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='路径限制'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let relative = Path::new("abcdefghijklmnop");
    write(&root.join(relative), "content\n");
    assert!(validate_archive_relative_path(relative, 20).is_ok());
    assert!(validate_archive_relative_path(&Path::new("package").join(relative), 20).is_err());

    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/package.yxp");
    let mut limits = ARCHIVE_LIMITS;
    limits.path_bytes = 20;
    let error = pack_package_with_limits(&manifest, &output, limits).unwrap_err();
    assert!(error.message.contains("过长路径"));
    assert!(!output.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_rejects_compressed_output_over_the_consumer_limit() {
    let root = temp("pack-compressed-limit");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='压缩限制'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/package.yxp");
    write(&output, "previous artifact\n");
    let previous = fs::read(&output).unwrap();
    let mut limits = ARCHIVE_LIMITS;
    limits.compressed_bytes = 1;
    let error = pack_package_with_limits(&manifest, &output, limits).unwrap_err();
    assert!(error.message.contains("压缩后"));
    assert_eq!(fs::read(output).unwrap(), previous);
    assert!(fs::read_dir(root.join("build")).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")
    }));
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_rejects_each_producer_resource_limit_without_replacing_output() {
    let root = temp("pack-producer-limits");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='生产限额'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();

    let mut entries = ARCHIVE_LIMITS;
    entries.entries = 1;
    let mut file = ARCHIVE_LIMITS;
    file.file_bytes = 1;
    let mut expanded = ARCHIVE_LIMITS;
    expanded.expanded_bytes = 1;
    for (name, limits, expected) in [
        ("entries", entries, "条目"),
        ("file", file, "规范包清单"),
        ("expanded", expanded, "打包内容"),
    ] {
        let output = root.join("build").join(format!("{name}.yxp"));
        write(&output, "previous artifact\n");
        let previous = fs::read(&output).unwrap();
        let error = pack_package_with_limits(&manifest, &output, limits).unwrap_err();
        assert!(error.message.contains(expected), "{name}: {error}");
        assert_eq!(fs::read(&output).unwrap(), previous);
    }
    assert!(fs::read_dir(root.join("build")).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")
    }));
    fs::remove_dir_all(root).ok();
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn wide_package_tree_keeps_open_directory_handles_bounded() {
    #[cfg(unix)]
    const CHILD_ENV: &str = "YANXU_WIDE_TREE_CHILD";
    #[cfg(unix)]
    if std::env::var_os(CHILD_ENV).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("wide_package_tree_keeps_open_directory_handles_bounded")
            .arg("--nocapture")
            .env(CHILD_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "低句柄上限子进程遍历宽目录失败");
        return;
    }

    let root = temp("wide-package-tree");
    for index in 0..128 {
        write(
            &root.join(format!("directory-{index:03}/module.yx")),
            "言 1；\n",
        );
    }

    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        limit.rlim_cur = limit.rlim_max.min(64 as libc::rlim_t);
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    }

    let snapshot = capture_package_tree(
        &root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )
    .unwrap();
    assert_eq!(snapshot.files.len(), 128);
    fs::remove_dir_all(root).ok();
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn package_tree_rejects_excessive_directory_depth() {
    let root = temp("deep-package-tree");
    let excessive = root.join("one/two/three/four");
    write(&excessive.join("module.yx"), "言 1；\n");
    let mut limits = PackageTreeCaptureLimits::dependency();
    limits.depth = 3;

    let error =
        capture_package_tree(&root, PackagePathPurpose::TreeChecksum, limits, None).unwrap_err();
    assert_eq!(error.path, fs::canonicalize(&excessive).unwrap());
    assert_eq!(error.message, "包目录深度不得超过 3 层");
    fs::remove_dir_all(root).ok();
}

#[test]
fn package_tree_rejects_entries_beyond_the_global_scan_limit() {
    let root = temp("package-tree-scan-limit");
    for name in ["one.yx", "two.yx", "three.yx"] {
        write(&root.join(name), "言 1；\n");
    }
    let mut limits = PackageTreeCaptureLimits::dependency();
    limits.scanned_entries = 2;

    let error =
        capture_package_tree(&root, PackagePathPurpose::TreeChecksum, limits, None).unwrap_err();
    assert_eq!(error.path, fs::canonicalize(&root).unwrap());
    assert_eq!(error.message, "包目录项不得超过 2 个");
    fs::remove_dir_all(root).ok();
}

#[cfg(not(windows))]
#[test]
fn package_tree_snapshot_survives_bound_root_replacement() {
    let root = temp("tree-bound-root-replacement");
    let backup = root.with_extension("original");
    write(&root.join("old.yx"), "言「可信根」；\n");
    let mut roots = TrustedPackageRoots::default();
    roots.insert(&root).unwrap();

    fs::rename(&root, &backup).unwrap();
    write(&root.join("new.yx"), "言「替换根」；\n");

    let captured = capture_package_tree_in(
        &roots,
        &root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    );
    #[cfg(target_os = "wasi")]
    if std::env::var_os("YANXU_EXPECT_WASI_BINDING_DRIFT").is_some() {
        let error = captured.unwrap_err();
        assert!(error.message.contains("WASI 宿主目录描述符绑定发生漂移"));
        fs::remove_dir_all(root).ok();
        fs::remove_dir_all(backup).ok();
        return;
    }
    let snapshot = captured.unwrap();
    assert_eq!(
        snapshot.get(Path::new("old.yx")),
        Some("言「可信根」；\n".as_bytes())
    );
    assert!(snapshot.get(Path::new("new.yx")).is_none());

    fs::remove_dir_all(root).ok();
    fs::remove_dir_all(backup).ok();
}

#[test]
fn module_source_reader_enforces_the_exact_byte_boundary() {
    let root = temp("module-source-byte-limit");
    fs::create_dir_all(&root).unwrap();
    let accepted = root.join("恰好上限.yx");
    let accepted_file = fs::File::create(&accepted).unwrap();
    accepted_file.set_len(MODULE_SOURCE_MAX_BYTES).unwrap();
    drop(accepted_file);

    let accepted = open_external_module_file(&fs::canonicalize(accepted).unwrap()).unwrap();
    let source = read_resolved_module_source_snapshot(accepted).unwrap();
    assert_eq!(source.len() as u64, MODULE_SOURCE_MAX_BYTES);

    let rejected = root.join("超过上限.yx");
    let rejected_file = fs::File::create(&rejected).unwrap();
    rejected_file.set_len(MODULE_SOURCE_MAX_BYTES + 1).unwrap();
    drop(rejected_file);

    let rejected = open_external_module_file(&fs::canonicalize(rejected).unwrap()).unwrap();
    let error = read_resolved_module_source_snapshot(rejected).unwrap_err();
    assert_eq!(error.code(), PACKAGE_MODULE_SOURCE_LIMIT_CODE);
    assert_eq!(
        error.diagnostic_message(),
        format!("模块源码不得超过 {MODULE_SOURCE_MAX_BYTES} 字节")
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(all(not(windows), not(target_os = "wasi")))]
#[test]
fn replacing_an_oversized_module_path_cannot_bypass_the_bound_limit() {
    let root = temp("module-source-limit-replacement");
    fs::create_dir_all(&root).unwrap();
    let requested = root.join("模块.yx");
    let original = root.join("原模块.yx");
    let file = fs::File::create(&requested).unwrap();
    file.set_len(MODULE_SOURCE_MAX_BYTES + 1).unwrap();
    drop(file);
    let canonical = fs::canonicalize(&requested).unwrap();
    let resolved = open_external_module_file(&canonical).unwrap();

    fs::rename(&requested, &original).unwrap();
    write(&requested, "言「替换后很小」；\n");

    let error = read_resolved_module_source_snapshot(resolved).unwrap_err();
    assert_eq!(error.code(), PACKAGE_MODULE_SOURCE_LIMIT_CODE);
    assert_eq!(error.path, canonical);
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_rejects_missing_declared_content_without_replacing_output() {
    let root = temp("pack-missing-content");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缺失内容'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    fs::create_dir_all(root.join("assets")).unwrap();
    let base = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/package.yxp");
    write(&output, "previous artifact\n");
    let previous = fs::read(&output).unwrap();

    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缺失内容'\n版本='1.0.0'\n入口='missing.yx'\n",
    );
    let error = pack_package(&base, &output).unwrap_err();
    assert!(error.message.contains("不存在、不是普通文件或未进入包内容"));
    assert_eq!(fs::read(&output).unwrap(), previous);

    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缺失内容'\n版本='1.0.0'\n入口='主.yx'\n[导出]\n缺失='missing-export.yx'\n",
    );
    let error = pack_package(&base, &output).unwrap_err();
    assert!(error.message.contains("不存在、不是普通文件或未进入包内容"));
    assert_eq!(fs::read(&output).unwrap(), previous);

    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缺失内容'\n版本='1.0.0'\n入口='主.yx'\n[资源]\n目录=['assets']\n",
    );
    let error = pack_package(&base, &output).unwrap_err();
    assert!(error.message.contains("无法形成自包含内容"));
    assert_eq!(fs::read(&output).unwrap(), previous);
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_uses_the_locked_manifest_and_exact_native_bytes_written_to_the_archive() {
    let root = temp("pack-snapshot-integrity");
    let manifest_path = root.join(MANIFEST_NAME);
    let valid_manifest = "[包]\n格式=2\n名称='快照完整性'\n版本='1.0.0'\n入口='主.yx'\n";
    write(&manifest_path, valid_manifest);
    write(&root.join("主.yx"), "言 1；\n");
    write(&root.join("另.yx"), "言 2；\n");
    let manifest = load(&manifest_path).unwrap();
    let output = root.join("build/package.yxp");
    write(&output, "previous artifact\n");
    let previous = fs::read(&output).unwrap();

    let error = pack_package_with_limits_and_hook(&manifest, &output, ARCHIVE_LIMITS, |_| {
        write(
            &manifest_path,
            "[包]\n格式=2\n名称='快照完整性'\n版本='1.0.0'\n入口='另.yx'\n",
        );
        Ok(())
    })
    .unwrap_err();
    assert!(error.message.contains("锁内读取后发生变化"));
    assert_eq!(fs::read(&output).unwrap(), previous);

    let native_path = root.join("native/library.bin");
    let native_before = b"AAAA";
    write(&native_path, std::str::from_utf8(native_before).unwrap());
    let native_checksum = format!("{:x}", Sha256::digest(native_before));
    write(
        &manifest_path,
        &format!(
            "{valid_manifest}[原生]\nABI=2\n[原生.linux.x86_64]\n文件='native/library.bin'\n校验和='{native_checksum}'\n大小=4\n"
        ),
    );
    let native_manifest = load(&manifest_path).unwrap();
    let error =
        pack_package_with_limits_and_hook(&native_manifest, &output, ARCHIVE_LIMITS, |_| {
            write(&native_path, "BBBB");
            Ok(())
        })
        .unwrap_err();
    assert!(error.message.contains("大小或 SHA-256 与清单不符"));
    assert_eq!(fs::read(&output).unwrap(), previous);
    assert!(fs::read_dir(root.join("build")).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")
    }));
    fs::remove_dir_all(root).ok();
}
