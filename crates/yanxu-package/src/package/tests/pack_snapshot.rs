use super::*;

#[cfg(all(not(windows), not(target_os = "wasi")))]
#[test]
fn pack_reads_from_the_open_root_after_an_ordinary_root_replacement() {
    let root = temp("pack-root-handle");
    let backup = root.with_extension("original");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='根快照'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言「可信根」；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output_root = temp("pack-root-handle-output");
    fs::create_dir_all(&output_root).unwrap();
    let output = output_root.join("package.yxp");

    pack_package_with_limits_and_hook(&manifest, &output, ARCHIVE_LIMITS, |_| {
        fs::rename(&root, &backup)
            .map_err(|error| manifest_error(&root, None, format!("不能模拟包根替换：{error}")))?;
        write(
            &root.join(MANIFEST_NAME),
            "[包]\n格式=2\n名称='根快照'\n版本='1.0.0'\n入口='主.yx'\n",
        );
        write(&root.join("主.yx"), "言「替换根」；\n");
        Ok(())
    })
    .unwrap();

    let unpacked = output_root.join("unpacked");
    extract_archive_safely(&output, &unpacked).unwrap();
    assert_eq!(
        fs::read_to_string(unpacked.join("package/主.yx")).unwrap(),
        "言「可信根」；\n"
    );
    fs::remove_dir_all(root).ok();
    fs::remove_dir_all(backup).ok();
    fs::remove_dir_all(output_root).ok();
}

#[test]
fn stable_module_snapshot_rejects_replacement_between_check_and_open() {
    let root = temp("module-snapshot-race");
    let requested = root.join("src/模块.yx");
    write(&requested, "言「可信」；\n");
    let canonical_root = fs::canonicalize(&root).unwrap();
    let canonical = fs::canonicalize(&requested).unwrap();
    let backup = canonical_root.join("src/原模块.yx");
    assert_eq!(
        fs::metadata(&canonical).unwrap().len(),
        "言「替换」；\n".len() as u64
    );

    let error = read_package_file_snapshot_with_hook(
        &canonical_root,
        &canonical,
        ARCHIVE_MAX_FILE_BYTES,
        "模块源码",
        None,
        || {
            fs::rename(&canonical, &backup).map_err(|error| {
                manifest_error(&canonical, None, format!("不能模拟模块替换：{error}"))
            })?;
            fs::write(&canonical, "言「替换」；\n").map_err(|error| {
                manifest_error(&canonical, None, format!("不能模拟模块写入：{error}"))
            })?;
            Ok(())
        },
    )
    .unwrap_err();
    assert!(error.message.contains("被替换"), "{error}");

    fs::remove_dir_all(root).ok();
}

#[test]
fn opened_snapshot_rejects_same_length_in_place_writes_even_with_restored_mtime() {
    let root = temp("snapshot-in-place-rewrite");
    let path = root.join("resource.bin");
    write(&path, "trusted-bytes");
    let original_modified = fs::metadata(&path).unwrap().modified().unwrap();
    let file = open_regular_file_for_snapshot(&path).unwrap();

    let error =
        read_opened_regular_file_snapshot_with_hook(file, &path, 1024, "资源", None, || {
            fs::write(&path, b"changed-bytes").map_err(|error| {
                manifest_error(&path, None, format!("不能模拟同长原地写入：{error}"))
            })?;
            let writable = OpenOptions::new()
                .write(true)
                .open(&path)
                .map_err(|error| {
                    manifest_error(&path, None, format!("不能重开测试资源：{error}"))
                })?;
            writable
                .set_times(fs::FileTimes::new().set_modified(original_modified))
                .map_err(|error| {
                    manifest_error(&path, None, format!("不能恢复测试修改时间：{error}"))
                })?;
            Ok(())
        })
        .unwrap_err();

    assert!(error.message.contains("同长或原地变化"), "{error}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn external_module_resolution_reads_only_from_its_bound_handle() {
    let root = temp("external-module-handle");
    let requested = root.join("模块.yx");
    write(&requested, "言「外部模块」；\n");
    let mut roots = TrustedPackageRoots::default();
    let (resolved, authority) = roots.resolve_import_file(&root, &requested, false).unwrap();
    assert!(!authority.is_verified());

    let resolved = resolved.open().unwrap();
    assert_eq!(
        read_resolved_module_source_snapshot(resolved).unwrap(),
        "言「外部模块」；\n"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(not(windows))]
#[test]
fn external_module_open_rejects_replacement_before_binding() {
    let root = temp("external-module-replacement");
    let module = root.join("模块.yx");
    let original = root.join("原模块.yx");
    write(&module, "言「可信」；\n");
    let canonical = fs::canonicalize(&module).unwrap();

    let error = open_external_module_file_with_hook(&canonical, || {
        fs::rename(&canonical, &original).map_err(|error| {
            manifest_error(&canonical, None, format!("不能模拟模块替换：{error}"))
        })?;
        write(&canonical, "言「替换」；\n");
        Ok(())
    })
    .unwrap_err();
    assert!(error.message.contains("被替换"), "{error}");
    fs::remove_dir_all(root).ok();
}

#[cfg(not(windows))]
#[test]
fn external_module_open_rejects_symlink_replacement_before_binding() {
    let root = temp("external-module-symlink-race");
    let module = root.join("模块.yx");
    let original = root.join("原模块.yx");
    let replacement = root.join("替换.yx");
    write(&module, "言「可信」；\n");
    write(&replacement, "言「替换」；\n");
    let canonical = fs::canonicalize(&module).unwrap();

    let error = open_external_module_file_with_hook(&canonical, || {
        fs::rename(&canonical, &original).map_err(|error| {
            manifest_error(&canonical, None, format!("不能模拟模块替换：{error}"))
        })?;
        #[cfg(all(unix, not(target_os = "wasi")))]
        std::os::unix::fs::symlink(Path::new("替换.yx"), &canonical).map_err(|error| {
            manifest_error(&canonical, None, format!("不能模拟模块链接：{error}"))
        })?;
        #[cfg(target_os = "wasi")]
        rustix::fs::symlinkat(Path::new("替换.yx"), rustix::fs::CWD, &canonical).map_err(
            |error| manifest_error(&canonical, None, format!("不能模拟模块链接：{error}")),
        )?;
        Ok(())
    })
    .unwrap_err();
    assert!(
        error.message.contains("被替换")
            || error.message.contains("符号链接")
            || error.message.contains("不能打开模块"),
        "{error}"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(not(windows))]
#[test]
fn external_module_snapshot_rejects_a_final_symlink() {
    let root = temp("external-module-final-symlink");
    let target = root.join("目标.yx");
    let link = root.join("链接.yx");
    write(&target, "言 1；\n");
    #[cfg(all(unix, not(target_os = "wasi")))]
    std::os::unix::fs::symlink(Path::new("目标.yx"), &link).unwrap();
    #[cfg(target_os = "wasi")]
    rustix::fs::symlinkat(Path::new("目标.yx"), rustix::fs::CWD, &link).unwrap();

    let error = read_module_source_snapshot(&link).unwrap_err();
    assert!(
        error.message.contains("符号链接") || error.message.contains("不能预先打开"),
        "{error}"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(all(not(windows), not(target_os = "wasi")))]
#[test]
fn resolved_module_handle_survives_ordinary_ancestor_replacement() {
    let root = temp("resolved-module-ancestor");
    let source_directory = root.join("src");
    let requested = source_directory.join("模块.yx");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='句柄回归'\n版本='1.0.0'\n入口='src/模块.yx'\n",
    );
    write(&requested, "言「可信」；\n");
    let mut roots = TrustedPackageRoots::default();
    roots.insert(&root).unwrap();
    let (resolved, authority) = roots
        .resolve_import_file(&source_directory, &requested, false)
        .unwrap();
    assert!(authority.is_verified());

    let backup = root.join("src-original");
    fs::rename(&source_directory, &backup).unwrap();
    write(&requested, "言「替换」；\n");

    let resolved = resolved.open().unwrap();
    assert_eq!(
        read_resolved_module_source_snapshot(resolved).unwrap(),
        "言「可信」；\n"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(all(not(windows), not(target_os = "wasi")))]
#[test]
fn resolved_module_handle_survives_package_root_replacement() {
    let root = temp("resolved-module-root");
    let requested = root.join("src/模块.yx");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='根句柄回归'\n版本='1.0.0'\n入口='src/模块.yx'\n",
    );
    write(&requested, "言「可信根」；\n");
    let mut roots = TrustedPackageRoots::default();
    roots.insert(&root).unwrap();
    let (resolved, authority) = roots
        .resolve_import_file(requested.parent().unwrap(), &requested, false)
        .unwrap();
    assert!(authority.is_verified());

    let backup = root.with_extension("original");
    fs::rename(&root, &backup).unwrap();
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='根句柄回归'\n版本='1.0.0'\n入口='src/模块.yx'\n",
    );
    write(&requested, "言「替换根」；\n");

    let resolved = resolved.open().unwrap();
    assert_eq!(
        read_resolved_module_source_snapshot(resolved).unwrap(),
        "言「可信根」；\n"
    );
    fs::remove_dir_all(root).ok();
    fs::remove_dir_all(backup).ok();
}

#[cfg(all(unix, not(target_os = "wasi")))]
#[test]
fn stable_file_snapshot_rejects_fifo_without_blocking() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let root = temp("snapshot-fifo");
    let fifo = root.join("resource.pipe");
    write(&fifo, "regular\n");
    let canonical_root = fs::canonicalize(&root).unwrap();
    let canonical = fs::canonicalize(&fifo).unwrap();
    let fifo_name = CString::new(canonical.as_os_str().as_bytes()).unwrap();
    let started = std::time::Instant::now();

    let error = read_package_file_snapshot_with_hook(
        &canonical_root,
        &canonical,
        1024,
        "资源",
        None,
        || {
            fs::remove_file(&canonical).map_err(|error| {
                manifest_error(&canonical, None, format!("不能模拟删除资源：{error}"))
            })?;
            if unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) } != 0 {
                return Err(manifest_error(
                    &canonical,
                    None,
                    format!("不能模拟命名管道：{}", io::Error::last_os_error()),
                ));
            }
            Ok(())
        },
    )
    .unwrap_err();

    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(error.message.contains("被替换"), "{error}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_rejects_a_noncanonical_manifest_object_from_the_same_root() {
    let root = temp("pack-manifest-identity");
    let text = "[包]\n格式=2\n名称='清单身份'\n版本='1.0.0'\n入口='主.yx'\n";
    write(&root.join(MANIFEST_NAME), text);
    write(&root.join("other.toml"), text);
    write(&root.join("主.yx"), "言 1；\n");
    let other = load(root.join("other.toml")).unwrap();
    let output = root.join("build/package.yxp");
    let error = pack_package(&other, &output).unwrap_err();
    assert!(error.message.contains("规范清单"));
    assert!(!output.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn pack_stops_at_real_entry_and_path_limits_without_replacing_output() {
    let root = temp("pack-real-entry-limit");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='真实限额'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    for index in 0..ARCHIVE_MAX_ENTRIES {
        write(&root.join("wide").join(format!("{index:04}.txt")), "x");
    }
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/package.yxp");
    write(&output, "previous artifact\n");
    let previous = fs::read(&output).unwrap();
    let error = pack_package(&manifest, &output).unwrap_err();
    assert!(error.message.contains("条目不得超过"));
    assert_eq!(fs::read(&output).unwrap(), previous);
    fs::remove_dir_all(root).ok();

    let root = temp("pack-real-path-limit");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='深路径'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let mut deep = root.clone();
    for _ in 0..64 {
        deep.push("abcdefgh");
    }
    write(&deep.join("file.txt"), "x");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/package.yxp");
    let error = pack_package(&manifest, &output).unwrap_err();
    assert!(error.message.contains("过长路径"));
    assert!(!output.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn reserved_directory_aliases_are_rejected_on_every_filesystem() {
    let root = temp("reserved-case-aliases");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='大小写保留目录'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    for name in ["Build", "TARGET", "Vendor", ".YANXU"] {
        write(&root.join("src").join(name).join("noise.txt"), "before\n");
    }
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output_root = temp("reserved-case-output");
    let error = pack_package(&manifest, output_root.join("package.yxp")).unwrap_err();
    assert!(
        error
            .message
            .contains(crate::path_policy::PACKAGE_PATH_NON_PORTABLE_CODE)
    );
    let mut manifest_path = manifest.clone();
    manifest_path.entry = PathBuf::from("src/Build/入口.yx");
    let error = validate_package_manifest_paths(&manifest_path).unwrap_err();
    assert!(
        error
            .message
            .contains(crate::path_policy::PACKAGE_PATH_NON_PORTABLE_CODE)
    );
    fs::remove_dir_all(output_root).ok();
    fs::remove_dir_all(root).ok();
}

#[test]
fn archive_consumer_rejects_portable_case_and_unicode_path_collisions() {
    for (label, first, second) in [
        ("case", "package/src/Foo.yx", "package/src/foo.yx"),
        ("unicode", "package/src/é.yx", "package/src/e\u{301}.yx"),
        (
            "ancestor-case",
            "package/src/Foo/甲.yx",
            "package/src/foo/乙.yx",
        ),
        ("wrapper-case", "Package/额外.yx", "package/其他.yx"),
    ] {
        let root = temp(&format!("archive-portable-collision-{label}"));
        fs::create_dir_all(&root).unwrap();
        let archive = root.join("package.yxp");
        write_archive(
            &archive,
            &[
                (
                    "package/言序.toml",
                    "[包]\n格式=2\n名称='碰撞'\n版本='1.0.0'\n入口='src/Foo.yx'\n".as_bytes(),
                ),
                (first, "言 1；\n".as_bytes()),
                (second, "言 2；\n".as_bytes()),
            ],
        );
        let error = extract_archive_safely(&archive, &root.join("unpacked")).unwrap_err();
        assert_eq!(
            error.code(),
            crate::path_policy::PACKAGE_PATH_COLLISION_CODE
        );
        fs::remove_dir_all(root).ok();
    }
}

#[test]
fn portable_tree_checksum_accepts_legacy_windows_paths_and_normalizes_nfc() {
    let root = temp("portable-checksum-compatibility");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='摘要兼容'\n版本='1.0.0'\n入口='src/主.yx'\n",
    );
    write(&root.join("src/主.yx"), "言 1；\n");
    write(&root.join("assets/e\u{301}.txt"), "accent\n");

    let portable = tree_checksum(&root).unwrap();
    let legacy_unix = legacy_tree_checksum(&root, "/").unwrap();
    let legacy_windows = legacy_tree_checksum(&root, "\\").unwrap();
    assert_ne!(portable, legacy_unix);
    assert_ne!(portable, legacy_windows);
    assert!(tree_checksum_matches(&root, &legacy_unix).unwrap());
    assert!(tree_checksum_matches(&root, &legacy_windows).unwrap());

    fs::rename(root.join("assets/e\u{301}.txt"), root.join("assets/é.txt")).unwrap();
    assert_eq!(portable, tree_checksum(&root).unwrap());
    assert!(tree_checksum_matches(&root, &legacy_unix).unwrap());
    assert!(tree_checksum_matches(&root, &legacy_windows).unwrap());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nfd_manifest_paths_resolve_after_nfc_yxp_materialization() {
    let root = temp("nfd-manifest-nfc-yxp");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='规范等价路径'\n版本='1.0.0'\n入口='src/e\u{301}.yx'\n[导出]\n默认='src/e\u{301}.yx'\n[资源]\n目录=['assets/e\u{301}']\n",
    );
    write(&root.join("src/e\u{301}.yx"), "言 1；\n");
    write(&root.join("assets/e\u{301}/data.txt"), "resource\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output_root = temp("nfd-manifest-nfc-yxp-output");
    fs::create_dir_all(&output_root).unwrap();
    let archive = output_root.join("package.yxp");
    pack_package(&manifest, &archive).unwrap();
    let unpacked = output_root.join("unpacked");
    extract_archive_safely(&archive, &unpacked).unwrap();
    let unpacked_root = unpacked.join("package");
    let unpacked_manifest = load(unpacked_root.join(MANIFEST_NAME)).unwrap();
    validate_package_root(&unpacked_manifest).unwrap();
    assert!(
        resolve_existing_package_path(
            &unpacked_root,
            &unpacked_manifest.entry,
            PackagePathPurpose::ModuleSource,
        )
        .unwrap()
        .is_file()
    );
    assert!(
        resolve_existing_package_path(
            &unpacked_root,
            &unpacked_manifest.resources[0],
            PackagePathPurpose::ManifestReference,
        )
        .unwrap()
        .is_dir()
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(output_root).unwrap();
}

#[test]
fn manifest_paths_reject_raw_backslashes_and_package_names_require_nfc() {
    let manifest_path = Path::new("言序.toml");
    for kind in ["入口", "导出", "资源", "工作区成员", "原生制品", "权限文件"] {
        let error = manifest_relative_path(r"dir\file.yx", manifest_path, kind).unwrap_err();
        assert_eq!(error.code(), PACKAGE_PATH_NON_PORTABLE_CODE, "{kind}");
    }
    for path in [r"dir\dependency", r"C:relative\dependency"] {
        let error = manifest_dependency_path(path, manifest_path, "依赖").unwrap_err();
        assert_eq!(error.code(), PACKAGE_PATH_NON_PORTABLE_CODE, "{path}");
    }
    #[cfg(not(windows))]
    {
        let error =
            manifest_dependency_path(r"/absolute\dependency", manifest_path, "依赖").unwrap_err();
        assert_eq!(error.code(), PACKAGE_PATH_NON_PORTABLE_CODE);
    }
    #[cfg(windows)]
    assert_eq!(
        manifest_dependency_path(r"C:\absolute\dependency", manifest_path, "依赖").unwrap(),
        PathBuf::from(r"C:\absolute\dependency")
    );
    let error = validate_package_name("e\u{301}").unwrap_err();
    assert!(error.contains(PACKAGE_PATH_NON_PORTABLE_CODE), "{error}");
    assert!(validate_package_name("é").is_ok());
}

#[test]
fn package_root_resource_remains_valid_and_yxp_uses_nfc_paths() {
    let root = temp("root-resource-nfc-yxp");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='根资源'\n版本='1.0.0'\n入口='src/主.yx'\n[资源]\n目录=['.']\n",
    );
    write(&root.join("src/主.yx"), "言 1；\n");
    write(&root.join("assets/e\u{301}.txt"), "accent\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output_root = temp("root-resource-nfc-output");
    fs::create_dir_all(&output_root).unwrap();
    let archive = output_root.join("package.yxp");
    pack_package(&manifest, &archive).unwrap();
    let decoder = flate2::read::GzDecoder::new(fs::File::open(&archive).unwrap());
    let mut tar = tar::Archive::new(decoder);
    let archive_paths = tar
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    assert!(
        archive_paths
            .iter()
            .any(|path| path == "package/assets/é.txt")
    );
    assert!(
        archive_paths
            .iter()
            .all(|path| path != "package/assets/e\u{301}.txt")
    );
    let unpacked = output_root.join("unpacked");
    extract_archive_safely(&archive, &unpacked).unwrap();
    assert!(unpacked.join("package/assets/é.txt").is_file());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(output_root).unwrap();
}

#[test]
fn yxp_path_limit_uses_the_final_nfc_archive_name() {
    let root = temp("nfc-path-limit");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='规范路径限额'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let decomposed = "e\u{301}".repeat(40);
    let relative = PathBuf::from(&decomposed).join("data.txt");
    write(&root.join(&relative), "data\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let portable = portable_package_path(&relative).unwrap();
    let final_archive_path = Path::new("package").join(&portable);
    let final_length = final_archive_path.as_os_str().as_encoded_bytes().len();
    assert!(
        Path::new("package")
            .join(&relative)
            .as_os_str()
            .as_encoded_bytes()
            .len()
            > final_length
    );
    assert_eq!(
        validated_yxp_archive_path(&relative, &root.join(&relative), final_length).unwrap(),
        final_archive_path
    );
    assert!(
        validated_yxp_archive_path(&relative, &root.join(&relative), final_length - 1).is_err()
    );
    let limits = ArchiveLimits {
        path_bytes: final_length,
        ..ARCHIVE_LIMITS
    };
    let output_root = temp("nfc-path-limit-output");
    fs::create_dir_all(&output_root).unwrap();
    let output = output_root.join("package.yxp");

    pack_package_with_limits(&manifest, &output, limits).unwrap();

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(output_root).unwrap();
}

#[test]
fn pack_output_conflicts_use_portable_case_and_unicode_identity() {
    let root = temp("portable-output-conflicts");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='输出身份'\n版本='1.0.0'\n入口='src/Main.yx'\n[导出]\n重音='src/é.yx'\n[资源]\n目录=['Assets']\n",
    );
    write(&root.join("src/Main.yx"), "言 1；\n");
    write(&root.join("src/é.yx"), "言 2；\n");
    write(&root.join("Assets/data.txt"), "data\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();

    let case_error =
        validate_pack_output_conflicts(&manifest, Some(Path::new("src/main.yx"))).unwrap_err();
    assert!(case_error.message.contains("入口"), "{case_error}");
    let unicode_error =
        validate_pack_output_conflicts(&manifest, Some(Path::new("src/e\u{301}.yx"))).unwrap_err();
    assert!(unicode_error.message.contains("导出"), "{unicode_error}");
    let resource_error =
        validate_pack_output_conflicts(&manifest, Some(Path::new("assets/package.yxp")))
            .unwrap_err();
    assert!(
        resource_error.message.contains("资源目录"),
        "{resource_error}"
    );
    assert!(
        validate_pack_output_conflicts(&manifest, Some(Path::new("assets-old/package.yxp")))
            .is_ok()
    );
    let mut root_resource = manifest.clone();
    root_resource.resources = vec![PathBuf::from(".")];
    let root_error =
        validate_pack_output_conflicts(&root_resource, Some(Path::new("dist/package.yxp")))
            .unwrap_err();
    assert!(root_error.message.contains("资源目录"), "{root_error}");

    let mut workspace = manifest.clone();
    workspace.workspace_members = vec![PathBuf::from("Workspace")];
    let workspace_error =
        validate_pack_output_conflicts(&workspace, Some(Path::new("workspace/member.yxp")))
            .unwrap_err();
    assert!(
        workspace_error.message.contains("工作区成员"),
        "{workspace_error}"
    );

    let mut application = manifest.clone();
    application.application = Some(ApplicationConfig {
        kind: ApplicationKind::CommandLine,
        name: "输出身份".into(),
        identifier: "dev.yanxu.output-identity".into(),
        version: Version::new(1, 0, 0),
        icon: Some(PathBuf::from("Assets/É.png")),
        company: None,
        minimum_system_version: None,
        window: WindowConfig::default(),
    });
    let icon_error =
        validate_pack_output_conflicts(&application, Some(Path::new("assets/e\u{301}.png")))
            .unwrap_err();
    assert!(icon_error.message.contains("应用图标"), "{icon_error}");

    let mut native = manifest.clone();
    native.native = Some(NativePackage {
        abi_version: 2,
        artifacts: BTreeMap::from([(
            "fixture-target".into(),
            NativeArtifact {
                abi: 2,
                target: "fixture-target".into(),
                path: "Native/é.bin".into(),
                checksum: "0".repeat(64),
                size: 1,
            },
        )]),
    });
    let native_error =
        validate_pack_output_conflicts(&native, Some(Path::new("native/e\u{301}.bin")))
            .unwrap_err();
    assert!(native_error.message.contains("原生制品"), "{native_error}");

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_tree_outputs_are_self_excluding_and_never_clobber_source_content() {
    let root = temp("pack-output-location");
    let valid_manifest = "[包]\n格式=2\n名称='输出位置'\n版本='1.0.0'\n入口='主.yx'\n";
    write(&root.join(MANIFEST_NAME), valid_manifest);
    let source = root.join("主.yx");
    write(&source, "言 1；\n");
    let source_before = fs::read(&source).unwrap();
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();

    let overwrite = pack_package(&manifest, &source).unwrap_err();
    assert!(overwrite.message.contains("不是可安全替换的 YXP"));
    assert_eq!(fs::read(&source).unwrap(), source_before);

    let invalid_output = root.join("existing.bin");
    write(&invalid_output, "ordinary source content\n");
    let invalid_before = fs::read(&invalid_output).unwrap();
    let error = pack_package(&manifest, &invalid_output).unwrap_err();
    assert!(error.message.contains("不是可安全替换的 YXP"));
    assert_eq!(fs::read(&invalid_output).unwrap(), invalid_before);

    let duplicate_output = root.join("duplicate.yxp");
    write_archive(
        &duplicate_output,
        &[
            ("package/言序.toml", valid_manifest.as_bytes()),
            ("package/言序.toml", valid_manifest.as_bytes()),
            ("package/主.yx", "言 1；\n".as_bytes()),
        ],
    );
    let duplicate_before = fs::read(&duplicate_output).unwrap();
    let error = pack_package(&manifest, &duplicate_output).unwrap_err();
    assert_eq!(
        error.code(),
        crate::path_policy::PACKAGE_PATH_COLLISION_CODE
    );
    assert_eq!(fs::read(&duplicate_output).unwrap(), duplicate_before);

    let self_contained = root.join("package.yxp");
    let first = pack_package(&manifest, &self_contained).unwrap();
    let first_bytes = fs::read(&self_contained).unwrap();
    let second = pack_package(&manifest, &self_contained).unwrap();
    assert_eq!(first.checksum, second.checksum);
    assert_eq!(first_bytes, fs::read(&self_contained).unwrap());
    let normalized_escape = root.join("build/../package.yxp");
    let normalized = pack_package(&manifest, normalized_escape).unwrap();
    assert_eq!(first.checksum, normalized.checksum);

    let upper = root.join("dist/package.YXP");
    let upper_first = pack_package(&manifest, &upper).unwrap();
    let upper_bytes = fs::read(&upper).unwrap();
    let upper_second = pack_package(&manifest, &upper).unwrap();
    assert_eq!(upper_first.checksum, upper_second.checksum);
    assert_eq!(upper_bytes, fs::read(&upper).unwrap());

    let extensionless = root.join("artifacts/package");
    let extensionless_first = pack_package(&manifest, &extensionless).unwrap();
    let extensionless_bytes = fs::read(&extensionless).unwrap();
    let extensionless_second = pack_package(&manifest, &extensionless).unwrap();
    assert_eq!(extensionless_first.checksum, extensionless_second.checksum);
    assert_eq!(extensionless_bytes, fs::read(&extensionless).unwrap());

    let directory_output = root.join("build/directory.yxp");
    fs::create_dir_all(&directory_output).unwrap();
    let error = pack_package(&manifest, &directory_output).unwrap_err();
    assert!(error.message.contains("必须是普通文件"));
    assert!(directory_output.is_dir());

    write(&root.join("assets/data.txt"), "resource\n");
    write(
        &root.join(MANIFEST_NAME),
        &format!("{valid_manifest}[资源]\n目录=['assets']\n"),
    );
    let resource_output = root.join("assets/package.yxp");
    let error = pack_package(&manifest, &resource_output).unwrap_err();
    assert!(error.message.contains("位于资源目录"));
    assert!(!resource_output.exists());
    write(&root.join(MANIFEST_NAME), valid_manifest);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let alias_root = temp("pack-output-alias");
        fs::create_dir_all(&alias_root).unwrap();
        let alias = alias_root.join("project");
        symlink(&root, &alias).unwrap();
        let direct = pack_package(&manifest, &self_contained).unwrap();
        let aliased = pack_package(&manifest, alias.join("package.yxp")).unwrap();
        assert_eq!(direct.checksum, aliased.checksum);
        fs::remove_dir_all(alias_root).ok();

        let sentinel_root = temp("pack-output-symlink");
        fs::create_dir_all(&sentinel_root).unwrap();
        let sentinel = sentinel_root.join("sentinel");
        write(&sentinel, "sentinel content\n");
        let linked_output = root.join("build/linked.yxp");
        symlink(&sentinel, &linked_output).unwrap();
        let error = pack_package(&manifest, &linked_output).unwrap_err();
        assert!(error.message.contains("必须是普通文件"));
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel content\n");
        assert!(
            fs::symlink_metadata(&linked_output)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::remove_dir_all(sentinel_root).ok();
    }

    let generated = root.join("build/package.yxp");
    write(&generated, "replaceable generated content\n");
    pack_package(&manifest, &generated).unwrap();
    validate_existing_package_archive(&generated, ARCHIVE_LIMITS).unwrap();

    let external_root = temp("pack-output-external");
    let external = external_root.join("package.yxp");
    pack_package(&manifest, &external).unwrap();
    assert!(external.is_file());
    fs::remove_dir_all(external_root).ok();
    fs::remove_dir_all(root).ok();
}

#[test]
fn parses_full_manifest_and_validates_semver() {
    let root = temp("manifest");
    let path = root.join(MANIFEST_NAME);
    let text = r#"
        [包]
        名 = "算书"
        版 = "1.2.3"
        入口 = "src/主.yx"
        作者 = ["言序团队"]
        许可 = "MIT"

        [依赖]
        工具 = { 路径 = "../tools", 版 = "^1" }
        远程 = { git = "https://example.invalid/repo", 修订 = "main" }
        JSON = { 版 = ">=1, <2", 源 = "file:///registry" }

        [权限]
        文件 = ["data"]
        网络 = ["api.example.com"]
        本地网络 = true
        TCP监听 = ["127.0.0.1"]
        UDP绑定 = ["127.0.0.1"]
        环境 = ["YANXU_HOME"]
        进程 = true
    "#;
    let manifest = parse(text, path, root).unwrap();
    assert_eq!(manifest.format_version, 1);
    assert_eq!(manifest.name, "算书");
    assert_eq!(manifest.version, Version::new(1, 2, 3));
    assert!(matches!(
        manifest.dependencies["工具"],
        Dependency::Path { .. }
    ));
    assert!(
        manifest
            .permissions
            .check_file(manifest.root.join("data/a.txt"))
            .is_ok()
    );
    assert!(
        manifest
            .permissions
            .check_network("http://api.example.com/v1")
            .is_ok()
    );
    assert!(
        manifest
            .permissions
            .check_resolved_network("api.example.com:80", "10.0.0.1:80".parse().unwrap())
            .is_ok()
    );
    assert!(manifest.permissions.check_tcp_listen("127.0.0.1:0").is_ok());
    assert!(manifest.permissions.check_udp_bind("127.0.0.1:0").is_ok());
    assert!(manifest.permissions.check_environment("YANXU_HOME").is_ok());
    assert!(manifest.permissions.check_process().is_ok());

    let error = parse(
        "[包]\n名='坏/名'\n版='latest'\n入口='/主.yx'",
        PathBuf::from("言序.toml"),
        PathBuf::from("."),
    )
    .unwrap_err();
    assert!(error.message.contains("包名"));

    let error = parse(
        "[包]\n格式=3\n名='未来'\n版='1.0.0'\n入口='主.yx'",
        PathBuf::from("言序.toml"),
        PathBuf::from("."),
    )
    .unwrap_err();
    assert!(error.message.contains("不支持包清单格式版本 3"));
}

#[test]
fn graphical_application_template_is_complete_and_valid() {
    let root = temp("gui-template");
    write(&root.join("src/主.yx"), "言「善哉」；\n");
    write(
        &root.join(MANIFEST_NAME),
        &gui_manifest_template("窗口应用", Some(Path::new("../yanxu-gui"))).unwrap(),
    );

    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let application = manifest.application.as_ref().unwrap();
    assert_eq!(
        manifest.minimum_yanxu.as_ref().unwrap().to_string(),
        ">=1.1.15"
    );
    assert_eq!(application.kind, ApplicationKind::Graphical);
    assert_eq!(application.name, "窗口应用");
    assert!(application.identifier.starts_with("dev.yanxu.app-"));
    assert_eq!(application.window.width, 800);
    assert_eq!(application.window.minimum_width, 480);
    assert!(manifest.permissions.check_graphical_interface().is_ok());
    assert!(
        manifest
            .permissions
            .check_native_extension("backend")
            .is_ok()
    );
    assert!(manifest.permissions.check_clipboard().is_err());
    assert!(matches!(
        manifest.dependencies.get("言窗"),
        Some(Dependency::Path { requirement: Some(requirement), .. })
            if requirement.to_string() == "^1.0"
    ));
    fs::remove_dir_all(root).ok();
}

#[test]
fn gui_permission_cannot_authorize_named_path_or_git_native_packages() {
    let root = temp("gui-native-permission");
    let path_dependency = root.join("path-dependency");
    write_native_package(&path_dependency, "yanxu-gui");

    let path_application = root.join("path-application");
    let path_manifest = "[包]\n格式=2\n名称='路径应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n言窗={包='yanxu-gui',路径='../path-dependency',版='^1'}\n[权限]\n图形界面=true\n";
    write(&path_application.join(MANIFEST_NAME), path_manifest);
    write(&path_application.join("主.yx"), "言 1；\n");
    let manifest = load(path_application.join(MANIFEST_NAME)).unwrap();
    let error = plan_update(&manifest, false).unwrap_err();
    assert!(error.message.contains("原生扩展 = true"), "{error}");
    assert!(error.message.contains("图形界面权限不能代替"), "{error}");

    write(
        &path_application.join(MANIFEST_NAME),
        &path_manifest.replace("图形界面=true", "图形界面=true\n原生扩展=true"),
    );
    let manifest = load(path_application.join(MANIFEST_NAME)).unwrap();
    assert_eq!(plan_update(&manifest, false).unwrap().packages.len(), 1);

    let git_dependency = root.join("git-dependency");
    write_native_package(&git_dependency, "yanxu-gui");
    for arguments in [
        ["init", "--quiet"].as_slice(),
        ["config", "user.email", "yanxu@example.invalid"].as_slice(),
        ["config", "user.name", "Yanxu Tests"].as_slice(),
        ["add", "."].as_slice(),
        ["commit", "--quiet", "-m", "initial"].as_slice(),
    ] {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(&git_dependency)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let git_url = git_dependency.to_string_lossy().into_owned();
    let git_application = root.join("git-application");
    write(
        &git_application.join(MANIFEST_NAME),
        &format!(
            "[包]\n格式=2\n名称='Git应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n言窗={{包='yanxu-gui',git={git_url:?},修订='HEAD',版='^1'}}\n[权限]\n图形界面=true\n"
        ),
    );
    write(&git_application.join("主.yx"), "言 1；\n");
    let manifest = load(git_application.join(MANIFEST_NAME)).unwrap();
    let error = plan_update(&manifest, false).unwrap_err();
    assert!(error.message.contains("原生扩展 = true"), "{error}");
    assert!(error.message.contains("图形界面权限不能代替"), "{error}");
    remove_git_fixture_cache(&git_url);
    fs::remove_dir_all(root).ok();
}

#[test]
fn graphical_application_rejects_invalid_identity_dimensions_and_permissions() {
    let root = temp("invalid-gui-manifest");
    write(&root.join("src/主.yx"), "言「善哉」；\n");
    let valid = gui_manifest_template("窗口应用", Some(Path::new("../yanxu-gui"))).unwrap();
    let cases = [
        (
            valid.replace("dev.yanxu.app-", "没有反向域名-"),
            "ASCII 反向域名",
        ),
        (
            valid.replace("最小宽 = 480", "最小宽 = 900"),
            "最小尺寸不得大于默认尺寸",
        ),
        (
            valid.replace("图形界面 = true", "图形界面 = false"),
            "图形界面 = true",
        ),
    ];
    for (index, (text, expected)) in cases.into_iter().enumerate() {
        let path = root.join(format!("无效-{index}.toml"));
        write(&path, &text);
        let error = load(path).unwrap_err();
        assert!(
            error.message.contains(expected),
            "expected {expected:?} in {:?}",
            error.message
        );
    }
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn graphical_application_icon_must_be_a_regular_in_package_file() {
    use std::os::unix::fs::symlink;

    let root = temp("gui-icon-symlink");
    write(&root.join("src/主.yx"), "言「善哉」；\n");
    let outside = root.with_extension("outside.png");
    write(&outside, "not an icon");
    fs::create_dir_all(root.join("assets")).unwrap();
    symlink(&outside, root.join("assets/icon.png")).unwrap();
    let manifest = gui_manifest_template("窗口应用", Some(Path::new("../yanxu-gui")))
        .unwrap()
        .replace(
            "版本 = \"0.1.0\"\n\n[应用.窗口]",
            "版本 = \"0.1.0\"\n图标 = \"assets/icon.png\"\n\n[应用.窗口]",
        );
    write(&root.join(MANIFEST_NAME), &manifest);

    let error = load(root.join(MANIFEST_NAME)).unwrap_err();
    assert!(error.message.contains("不得为符号链接"));
    fs::remove_dir_all(root).ok();
    fs::remove_file(outside).ok();
}

#[test]
fn accepts_standard_toml_quoted_chinese_keys() {
    let root = temp("quoted-manifest");
    let path = root.join(MANIFEST_NAME);
    let text = r#"
        ["包"]
        "格式" = 1
        "名" = "标准清单"
        "版" = "1.0.0"
        "入口" = "主.yx"

        ["依赖"]
        "工具" = { "路径" = "../工具", "版" = "^1" }
    "#;
    let manifest = parse(text, path, root).unwrap();
    assert_eq!(manifest.name, "标准清单");
    assert!(matches!(
        manifest.dependencies["工具"],
        Dependency::Path { .. }
    ));
}

#[test]
fn metadata_snapshots_enforce_explicit_size_limits() {
    fn sparse(path: &Path, bytes: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = fs::File::create(path).unwrap();
        file.set_len(bytes).unwrap();
    }

    let root = temp("metadata-size-limits");
    let manifest_path = root.join("manifest").join(MANIFEST_NAME);
    sparse(&manifest_path, MANIFEST_MAX_BYTES + 1);
    let manifest_error = load(&manifest_path).unwrap_err();
    assert!(manifest_error.message.contains("包清单不得超过"));

    let lock_path = root.join("lock").join(LOCK_NAME);
    sparse(&lock_path, LOCK_MAX_BYTES + 1);
    let lock_error = read_lock(&lock_path).unwrap_err();
    assert!(lock_error.message.contains("锁文件不得超过"));

    let index_path = root.join("registry/index.json");
    sparse(&index_path, REGISTRY_INDEX_MAX_BYTES + 1);
    let index_error = read_registry_index(&index_path).unwrap_err();
    assert!(index_error.message.contains("索引元数据不得超过"));

    let graph = vendor_fixture_graph(&root, "metadata-limit");
    let locked = graph.packages.values().next().unwrap().locked.clone();
    let vendor_manifest = root.join("vendor/言序-vendor.json");
    sparse(&vendor_manifest, VENDOR_MANIFEST_MAX_BYTES + 1);
    let vendor_error = find_vendored_package(&root.join("application"), &locked).unwrap_err();
    assert!(vendor_error.message.contains("辖制清单不得超过"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn stable_metadata_snapshot_rejects_same_length_path_replacement() {
    let root = temp("metadata-replacement");
    let path = root.join("metadata.json");
    let backup = root.join("metadata-original.json");
    write(&path, "trusted\n");

    let error =
        read_stable_metadata_file_snapshot_with_hook(&path, 1024, "测试元数据", || {
            fs::rename(&path, &backup).map_err(|error| {
                manifest_error(&path, None, format!("不能模拟元数据替换：{error}"))
            })?;
            fs::write(&path, "changed\n").map_err(|error| {
                manifest_error(&path, None, format!("不能模拟元数据写入：{error}"))
            })?;
            Ok(())
        })
        .unwrap_err();
    assert!(error.message.contains("读取期间被替换"), "{error}");
    fs::remove_dir_all(root).ok();
}

#[cfg(all(unix, not(target_os = "wasi")))]
#[test]
fn metadata_fifo_entries_are_rejected_without_blocking() {
    const CHILD_ENV: &str = "YANXU_METADATA_FIFO_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "package::tests::pack_snapshot::metadata_fifo_entries_are_rejected_without_blocking",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "FIFO 元数据负向测试子进程失败");
                return;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().ok();
                child.wait().ok();
                panic!("FIFO 元数据读取超时，普通文件打开可能发生阻塞");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    fn fifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let encoded = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(encoded.as_ptr(), 0o600) }, 0);
    }

    let root = temp("metadata-fifo");
    let manifest_path = root.join("manifest").join(MANIFEST_NAME);
    fifo(&manifest_path);
    assert!(load(&manifest_path).is_err());
    assert!(discover(manifest_path.parent().unwrap()).is_err());

    let lock_path = root.join("lock").join(LOCK_NAME);
    fifo(&lock_path);
    assert!(read_lock(&lock_path).is_err());

    let index_path = root.join("registry/index.json");
    fifo(&index_path);
    assert!(read_registry_index(&index_path).is_err());

    let registry = root.join("registry-source");
    let release_index = registry.join("fixture/index.json");
    fifo(&release_index);
    assert!(
        registry_release_metadata(
            registry.to_str().unwrap(),
            "fixture",
            &Version::new(1, 0, 0),
            true,
        )
        .is_err()
    );

    let graph = vendor_fixture_graph(&root, "metadata-fifo");
    let locked = graph.packages.values().next().unwrap().locked.clone();
    let vendor_manifest = root.join("vendor/言序-vendor.json");
    fifo(&vendor_manifest);
    assert!(find_vendored_package(&root.join("application"), &locked).is_err());
    fs::remove_dir_all(root).ok();
}

#[test]
fn rejects_unknown_lock_format_versions() {
    let root = temp("lock-format");
    let path = root.join(LOCK_NAME);
    write(
        &path,
        "lock_version = 3\nmanifest_checksum = 'none'\npackage = []\n",
    );
    let error = read_lock(&path).unwrap_err();
    assert!(error.message.contains("不支持锁文件版本 3"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn resolution_preserves_invalid_and_future_lock_files() {
    let root = temp("lock-preserve-invalid");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言「应用」；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let lock_path = root.join(LOCK_NAME);

    let future = "lock_version = 3\nmanifest_checksum = 'none'\npackage = []\n";
    write(&lock_path, future);
    let future_error = ensure_lock(&manifest, false).unwrap_err();
    assert!(future_error.message.contains("不支持锁文件版本 3"));
    assert_eq!(fs::read_to_string(&lock_path).unwrap(), future);

    let malformed = "lock_version = [\n";
    write(&lock_path, malformed);
    let malformed_error = ensure_lock(&manifest, false).unwrap_err();
    assert!(malformed_error.message.contains("锁文件格式无效"));
    assert_eq!(fs::read_to_string(&lock_path).unwrap(), malformed);

    fs::remove_file(&lock_path).unwrap();
    fs::create_dir(&lock_path).unwrap();
    let directory_error = ensure_lock(&manifest, false).unwrap_err();
    assert!(directory_error.message.contains("锁文件必须是普通文件"));
    assert!(lock_path.is_dir());

    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn resolution_rejects_lock_file_symlinks() {
    use std::os::unix::fs::symlink;

    let root = temp("lock-symlink");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言「应用」；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let outside = root.with_extension("outside.lock");
    write(&outside, "lock_version = 2\n");
    symlink(&outside, root.join(LOCK_NAME)).unwrap();

    let error = ensure_lock(&manifest, false).unwrap_err();
    assert!(error.message.contains("不得为符号链接"));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "lock_version = 2\n");

    fs::remove_dir_all(root).ok();
    fs::remove_file(outside).ok();
}

#[test]
fn writes_and_verifies_reproducible_path_lock() {
    let root = temp("lock");
    let dependency = root.join("工具");
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n名='工具'\n版='1.4.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 答：数 为 42；\n");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n名='应用'\n版='0.5.0'\n入口='主.yx'\n[依赖]\n工具={路径='工具',版='^1'}\n",
    );
    write(&root.join("主.yx"), "引「包:工具」为 工具；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let first = ensure_lock(&manifest, false).unwrap();
    assert!(root.join(LOCK_NAME).is_file());
    let second = ensure_lock(&manifest, true).unwrap();
    assert_eq!(first["工具"].locked, second["工具"].locked);

    write(&dependency.join(".DS_Store"), "本机元数据");
    write(&dependency.join(".yanxu/bin/yanxu"), "本机工具");
    let with_workspace_artifacts = ensure_lock(&manifest, true).unwrap();
    assert_eq!(
        first["工具"].locked,
        with_workspace_artifacts["工具"].locked
    );

    write(&dependency.join("主.yx"), "公 定 答：数 为 43；\n");
    let changed = ensure_lock(&manifest, true).unwrap_err();
    assert!(changed.message.contains("锁文件"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn format_two_resolves_aliases_exports_and_the_complete_transitive_graph() {
    let root = temp("format-two-graph");
    let application = root.join("应用");
    let first = root.join("甲库");
    let second = root.join("乙库");
    write(
        &second.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='乙库'\n版本='2.1.0'\n言序='>=1.1.5'\n入口='src/库.yx'\n[导出]\n默认='src/库.yx'\n工具='src/工具.yx'\n",
    );
    write(&second.join("src/库.yx"), "公 定 值：数 为 21；\n");
    write(&second.join("src/工具.yx"), "公 定 值：数 为 42；\n");
    write(
        &first.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='甲库'\n版本='1.0.0'\n言序='>=1.1.5'\n入口='src/库.yx'\n[依赖]\n乙={包='乙库',路径='../乙库',版='^2'}\n[导出]\n默认='src/库.yx'\n子模块='src/子.yx'\n",
    );
    write(
        &first.join("src/库.yx"),
        "引「包:乙」为 乙；\n公 定 值：数 为 乙.值；\n",
    );
    write(&first.join("src/子.yx"), "公 定 子：数 为 1；\n");
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='0.1.0'\n言序='>=1.1.5'\n入口='src/主.yx'\n[依赖]\n甲={包='甲库',路径='../甲库',版='^1'}\n[开发依赖]\n测试乙={包='乙库',路径='../乙库',版='^2'}\n[导出]\n默认='src/主.yx'\n[资源]\n目录=['assets']\n[构建]\n目标='字节码'\n",
    );
    write(
        &application.join("src/主.yx"),
        "引「包:甲/子模块」为 子；\n",
    );
    fs::create_dir_all(application.join("assets")).unwrap();

    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    assert_eq!(manifest.format_version, 2);
    assert_eq!(manifest.dependency_packages["甲"], "甲库");
    assert_eq!(manifest.dev_dependency_packages["测试乙"], "乙库");
    assert_eq!(manifest.exports["默认"], PathBuf::from("src/主.yx"));
    let graph = ensure_lock_with_dev(&manifest, false).unwrap();
    assert_eq!(graph.root_dependencies.len(), 1);
    assert_eq!(graph.root_dev_dependencies.len(), 1);
    assert_eq!(graph.packages.len(), 2);
    assert!(
        graph
            .packages
            .values()
            .all(|dependency| !dependency.locked.id.is_empty())
    );
    let lock_path = application.join(LOCK_NAME);
    let first_lock = fs::read(&lock_path).unwrap();
    ensure_lock_with_dev(&manifest, true).unwrap();
    assert_eq!(first_lock, fs::read(&lock_path).unwrap());

    let exported =
        resolve_dependency_scoped(Some(&application), &application.join("src"), "甲/子模块")
            .unwrap();
    assert!(exported.entry.ends_with("src/子.yx"));
    assert_eq!(
        fs::read_to_string(&exported.entry).unwrap(),
        "公 定 子：数 为 1；\n"
    );
    let transitive =
        resolve_dependency_scoped(Some(&application), &first.join("src"), "乙/工具").unwrap();
    assert!(transitive.entry.ends_with("src/工具.yx"));
    assert_eq!(
        fs::read_to_string(&transitive.entry).unwrap(),
        "公 定 值：数 为 42；\n"
    );
    assert!(resolve_dependency_scoped(Some(&application), &application.join("src"), "乙").is_err());
    fs::remove_dir_all(root).ok();
}
