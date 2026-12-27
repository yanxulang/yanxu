use super::*;

#[test]
fn format_diagnostics_report_the_running_package_version() {
    let unsupported_build = parse(
        "[包]\n格式=2\n名称='示例'\n版本='1.0.0'\n入口='主.yx'\n[构建]\n目标='原生'\n",
        PathBuf::from(MANIFEST_NAME),
        PathBuf::from("."),
    )
    .unwrap_err();
    assert!(
        unsupported_build
            .message
            .contains(&format!("言序 {}", env!("CARGO_PKG_VERSION")))
    );

    let unsupported_abi = parse(
        "[包]\n格式=2\n名称='示例'\n版本='1.0.0'\n入口='主.yx'\n[原生]\nABI=3\n",
        PathBuf::from(MANIFEST_NAME),
        PathBuf::from("."),
    )
    .unwrap_err();
    assert!(
        unsupported_abi
            .message
            .contains(&format!("言序 {}", env!("CARGO_PKG_VERSION")))
    );
}

#[test]
fn malformed_manifest_toml_diagnostics_never_echo_sensitive_source_lines() {
    let package = "[包]\n格式=2\n名称='fixture-app'\n版本='1.0.0'\n入口='main.yx'\n[依赖]\n";
    let cases = [
        (
            "userinfo",
            "userinfo-value-must-not-appear",
            format!(
                "{package}fixture = {{ git = https://user:userinfo-value-must-not-appear@example.invalid/package.git }}\n"
            ),
        ),
        (
            "query",
            "query-value-must-not-appear",
            format!(
                "{package}fixture = {{ git = \"https://example.invalid/package.git?access_token=query-value-must-not-appear\" invalid = true }}\n"
            ),
        ),
        (
            "fragment",
            "fragment-value-must-not-appear",
            format!(
                "{package}fixture = {{ git = \"https://example.invalid/package.git#fragment-value-must-not-appear\", revision = }}\n"
            ),
        ),
    ];

    for (name, marker, contents) in cases {
        let root = temp(&format!("malformed-sensitive-{name}"));
        let manifest_path = root.join(MANIFEST_NAME);
        write(&manifest_path, &contents);
        let error = load(&manifest_path).unwrap_err();
        assert_eq!(error.message, MANIFEST_TOML_SYNTAX_ERROR);
        assert!(error.line.is_some());
        let diagnostic = error.to_string();
        assert!(!diagnostic.contains(marker), "{diagnostic}");
        assert!(!diagnostic.contains("https://"), "{diagnostic}");
        assert!(!diagnostic.contains("access_token"), "{diagnostic}");
        assert!(!diagnostic.contains("fragment-value"), "{diagnostic}");
        fs::remove_dir_all(root).ok();
    }
}

#[test]
fn discovers_relative_projects_with_absolute_manifest_identity() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let relative_root = PathBuf::from(format!(".yanxu-relative-discovery-{unique}"));
    write(
        &relative_root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='相对工程'\n版本='1.0.0'\n入口='src/主.yx'\n",
    );
    write(&relative_root.join("src/主.yx"), "言「相对工程」；\n");

    let manifest = discover(relative_root.join("src/主.yx")).unwrap().unwrap();
    assert!(manifest.root.is_absolute());
    assert!(manifest.path.is_absolute());
    assert_eq!(manifest.root, fs::canonicalize(&relative_root).unwrap());
    fs::remove_dir_all(relative_root).unwrap();
}

#[test]
fn pack_accepts_a_manifest_loaded_from_a_relative_path() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let relative_root = PathBuf::from(format!("relative-pack-{unique}"));
    write(
        &relative_root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='相对打包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&relative_root.join("主.yx"), "言「相对打包」；\n");
    let manifest = load(relative_root.join(MANIFEST_NAME)).unwrap();
    assert!(manifest.root.is_relative());
    let output_root = temp("relative-pack-output");
    fs::create_dir_all(&output_root).unwrap();
    let output = output_root.join("package.yxp");

    pack_package(&manifest, &output).unwrap();
    let unpacked = output_root.join("unpacked");
    extract_archive_safely(&output, &unpacked).unwrap();
    assert_eq!(
        fs::read_to_string(unpacked.join("package/主.yx")).unwrap(),
        "言「相对打包」；\n"
    );
    fs::remove_dir_all(relative_root).unwrap();
    fs::remove_dir_all(output_root).unwrap();
}

#[test]
fn discovers_the_deepest_unicode_equivalent_nested_project() {
    let root = temp("unicode-nested-discovery");
    let nested = root.join("packages/é");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='外层'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言「外层」；\n");
    write(
        &nested.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='内层'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&nested.join("主.yx"), "言「内层」；\n");

    let manifest = discover(root.join("packages/e\u{301}")).unwrap().unwrap();
    assert_eq!(manifest.name, "内层");
    assert_eq!(
        fs::canonicalize(&manifest.root).unwrap(),
        fs::canonicalize(&nested).unwrap()
    );
    let case_error = discover(root.join("packages/É")).unwrap_err();
    assert_eq!(case_error.code(), PACKAGE_PATH_NON_PORTABLE_CODE);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn import_resolution_uses_the_discovered_unicode_equivalent_nested_root() {
    let root = temp("unicode-nested-import");
    let nested = root.join("packages/é");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='外层'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言「外层」；\n");
    write(
        &nested.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='内层'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&nested.join("主.yx"), "言「内层」；\n");

    let requested = root.join("packages/e\u{301}/主.yx");
    let mut roots = TrustedPackageRoots::default();
    let (resolved, authority) = roots
        .resolve_import_file(requested.parent().unwrap(), &requested, false)
        .unwrap();
    assert!(authority.is_verified());
    assert_eq!(
        read_resolved_module_source_snapshot(resolved.open().unwrap()).unwrap(),
        "言「内层」；\n"
    );

    drop(roots);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn safely_extracts_regular_registry_archives() {
    let root = temp("safe-archive");
    fs::create_dir_all(&root).unwrap();
    let archive = root.join("package.tar.gz");
    let destination = root.join("unpacked");
    write_archive(
        &archive,
        &[
            (
                "package/言序.toml",
                b"[package]\nname='safe'\nversion='1.0.0'\nentry='main.yx'\n",
            ),
            ("package/main.yx", "言「善哉」；\n".as_bytes()),
        ],
    );
    extract_archive_safely(&archive, &destination).unwrap();
    assert_eq!(
        fs::read_to_string(destination.join("package/main.yx")).unwrap(),
        "言「善哉」；\n"
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn rejects_archive_links_devices_fifos_and_unsafe_paths() {
    let root = temp("special-archive");
    fs::create_dir_all(&root).unwrap();
    for (index, entry_type) in [
        tar::EntryType::Symlink,
        tar::EntryType::Link,
        tar::EntryType::Char,
        tar::EntryType::Block,
        tar::EntryType::Fifo,
        tar::EntryType::GNULongName,
        tar::EntryType::GNULongLink,
        tar::EntryType::XHeader,
        tar::EntryType::XGlobalHeader,
    ]
    .into_iter()
    .enumerate()
    {
        let archive = root.join(format!("special-{index}.tar.gz"));
        write_special_archive(&archive, entry_type);
        let error =
            extract_archive_safely(&archive, &root.join(format!("out-{index}"))).unwrap_err();
        assert!(error.message.contains("特殊条目"));
    }
    assert!(validate_archive_relative_path(Path::new("../escape"), 512).is_err());
    assert!(validate_archive_relative_path(Path::new("/absolute"), 512).is_err());
    assert!(validate_archive_relative_path(Path::new("safe/file"), 4).is_err());
    fs::remove_dir_all(root).ok();
}

#[test]
fn rejects_archive_resource_bombs_before_expansion() {
    let root = temp("archive-limits");
    fs::create_dir_all(&root).unwrap();
    let archive = root.join("limits.tar.gz");
    write_archive(&archive, &[("one", b"1234"), ("two", b"5678")]);

    let mut limits = ARCHIVE_LIMITS;
    limits.compressed_bytes = 1;
    assert!(extract_archive_with_limits(&archive, &root.join("compressed"), limits).is_err());

    let mut limits = ARCHIVE_LIMITS;
    limits.file_bytes = 3;
    assert!(extract_archive_with_limits(&archive, &root.join("single"), limits).is_err());

    let mut limits = ARCHIVE_LIMITS;
    limits.expanded_bytes = 7;
    assert!(extract_archive_with_limits(&archive, &root.join("expanded"), limits).is_err());

    let mut limits = ARCHIVE_LIMITS;
    limits.entries = 1;
    assert!(extract_archive_with_limits(&archive, &root.join("entries"), limits).is_err());
    fs::remove_dir_all(root).ok();
}

#[test]
fn core_edits_format_two_dependencies_and_restores_valid_manifests() {
    let root = temp("edit-dependency");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/主.yx"), "言「善哉」；\n").unwrap();
    fs::write(root.join(MANIFEST_NAME), manifest_template("工程").unwrap()).unwrap();
    let dependency = Dependency::Path {
        path: PathBuf::from("../实际包"),
        requirement: Some(VersionReq::parse("^1.2").unwrap()),
    };
    let manifest = edit_dependency(
        root.join(MANIFEST_NAME),
        "别名",
        Some("实际包"),
        Some(&dependency),
        true,
    )
    .unwrap();
    assert_eq!(manifest.format_version, 2);
    assert_eq!(manifest.dev_dependency_packages["别名"], "实际包");
    assert!(matches!(
        &manifest.dev_dependencies["别名"],
        Dependency::Path { requirement: Some(requirement), .. } if requirement.to_string() == "^1.2"
    ));
    let manifest = edit_dependency(root.join(MANIFEST_NAME), "别名", None, None, true).unwrap();
    assert!(manifest.dev_dependencies.is_empty());
    fs::remove_dir_all(root).ok();
}

#[test]
fn concurrent_manifest_edits_are_serialized_and_leave_no_partial_files() {
    let root = temp("concurrent-edit");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/主.yx"), "言「善哉」；\n").unwrap();
    let manifest_path = root.join(MANIFEST_NAME);
    fs::write(&manifest_path, manifest_template("并发工程").unwrap()).unwrap();
    let threads = (0..8)
        .map(|index| {
            let manifest_path = manifest_path.clone();
            std::thread::spawn(move || {
                edit_dependency(
                    manifest_path,
                    &format!("依赖{index}"),
                    None,
                    Some(&Dependency::Path {
                        path: PathBuf::from(format!("../dependency-{index}")),
                        requirement: None,
                    }),
                    false,
                )
            })
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    let manifest = load(&manifest_path).unwrap();
    assert_eq!(manifest.dependencies.len(), 8);
    assert!(fs::read_dir(&root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")
    }));
    fs::remove_dir_all(root).ok();
}

#[test]
fn concurrent_install_update_and_build_leave_complete_artifacts() {
    let root = temp("concurrent-package-operations");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='并发应用'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let output = root.join("build/application.yxp");
    let threads = (0..6)
        .map(|index| {
            let manifest = manifest.clone();
            let output = output.clone();
            std::thread::spawn(move || match index % 3 {
                0 => ensure_lock_with_dev(&manifest, false).map(|_| ()),
                1 => update_lock(&manifest, false).map(|_| ()),
                _ => pack_package(&manifest, output).map(|_| ()),
            })
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    let lock = read_lock(root.join(LOCK_NAME)).unwrap();
    assert_eq!(lock.generator, env!("CARGO_PKG_VERSION"));
    assert!(output.is_file());
    let unpacked = root.join("unpacked");
    extract_archive_safely(&output, &unpacked).unwrap();
    assert!(unpacked.join("package/主.yx").is_file());
    fs::remove_dir_all(root).ok();
}

#[test]
fn locked_build_cache_uses_canonical_key_only_during_operation() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let relative = PathBuf::from(format!(".yanxu-relative-cache-{unique}"));
    write(
        &relative.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='相对缓存'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&relative.join("主.yx"), "言 1；\n");
    let manifest = load(relative.join(MANIFEST_NAME)).unwrap();
    let canonical = fs::canonicalize(&relative).unwrap();
    with_locked_resolution(&manifest, false, |graph| {
        let cached = graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .get(&canonical)
            .map(|resolved| resolved.graph.clone());
        assert_eq!(cached, Some(graph));
        Ok::<_, ManifestError>(())
    })
    .unwrap();
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&canonical)
    );

    let error = with_locked_resolution(&manifest, false, |_| {
        assert!(
            graph_cache()
                .lock()
                .expect("graph cache poisoned")
                .contains_key(&canonical)
        );
        Err::<(), _>(manifest_error(&manifest.path, None, "构建操作失败"))
    })
    .unwrap_err();
    assert_eq!(error.message, "构建操作失败");
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&canonical)
    );
    fs::remove_dir_all(relative).unwrap();
}

#[test]
fn locked_capability_cache_is_removed_after_operation_exit() {
    let root = temp("locked-capability-cache");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='能力缓存'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let key = graph_cache_key(&manifest.root);

    with_locked_resolution_capabilities(&manifest, false, |_, capabilities| {
        assert!(
            graph_cache()
                .lock()
                .expect("graph cache poisoned")
                .contains_key(&key)
        );
        assert!(capabilities.roots().matching_root(&root).is_some());
        Ok::<_, ManifestError>(())
    })
    .unwrap();
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&key)
    );

    let error = with_locked_resolution_capabilities(&manifest, false, |_, _| {
        Err::<(), _>(manifest_error(&manifest.path, None, "构建操作失败"))
    })
    .unwrap_err();
    assert_eq!(error.message, "构建操作失败");
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&key)
    );

    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), ManifestError> =
            with_locked_resolution_capabilities(&manifest, false, |_, _| panic!("构建操作中断"));
    }));
    assert!(unwind.is_err());
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&key)
    );

    drop(manifest);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nested_resolution_cache_scopes_release_after_outer_exit() {
    let root = temp("nested-resolution-cache-scope");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='嵌套缓存作用域'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let key = graph_cache_key(&manifest.root);
    let outer = resolution_cache_scope(&manifest.root);

    with_locked_resolution(&manifest, false, |_| Ok::<_, ManifestError>(())).unwrap();
    assert!(
        graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&key)
    );

    drop(outer);
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&key)
    );
    assert!(
        !graph_cache_scopes()
            .lock()
            .expect("graph cache scope poisoned")
            .contains_key(&key)
    );
    drop(manifest);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unscoped_resolution_does_not_retain_open_capabilities() {
    let root = temp("unscoped-resolution-cache");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='无作用域缓存'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let key = graph_cache_key(&manifest.root);

    ensure_lock(&manifest, false).unwrap();
    assert!(
        !graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .contains_key(&key)
    );

    drop(manifest);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cached_resolution_rejects_replaced_source_root_and_keeps_verified_generation() {
    let root = temp("resolution-root-replacement");
    let application = root.join("application");
    let dependency = root.join("dependency");
    let marker = root.file_name().unwrap().to_string_lossy();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    let verified = format!("# {marker}\n公 定 值：数 为 1；\n");
    let replaced = format!("# {marker}\n公 定 值：数 为 2；\n");
    write(&dependency.join("主.yx"), &verified);
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let (resolved, capabilities) =
        resolve_dependency_scoped_with_capabilities(Some(&application), &application, "工具")
            .unwrap();
    assert_eq!(read_dependency_entry(&resolved, &capabilities), verified);

    let original = root.join("dependency-original");
    fs::rename(&dependency, &original).unwrap();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), &replaced);
    let error = resolve_dependency_scoped(Some(&application), &application, "工具").unwrap_err();
    assert!(error.message.contains("锁") || error.message.contains("变化"));
    assert_eq!(read_dependency_entry(&resolved, &capabilities), verified);

    fs::remove_dir_all(&dependency).unwrap();
    fs::rename(original, dependency).unwrap();
    fs::remove_dir_all(root).ok();
}

#[test]
fn tooling_dependency_resolution_binds_the_discovered_application_root() {
    let root = temp("tooling-resolution-root");
    let application = root.join("application");
    let original = root.join("application-original");
    let dependency = root.join("dependency");
    let manifest_text =
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n";
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 值：数 为 1；\n");
    write(&application.join(MANIFEST_NAME), manifest_text);
    write(&application.join("主.yx"), "引「包:工具」为 工具；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let lock_before = fs::read(application.join(LOCK_NAME)).unwrap();
    graph_cache()
        .lock()
        .expect("graph cache poisoned")
        .remove(&graph_cache_key(&application));
    let mut opened_roots = TrustedPackageRoots::default();
    opened_roots.insert(&application).unwrap();

    let (resolved, capabilities) = resolve_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &application,
        "工具",
    )
    .unwrap();
    assert_eq!(
        read_dependency_entry(&resolved, &capabilities),
        "公 定 值：数 为 1；\n"
    );
    assert_eq!(fs::read(application.join(LOCK_NAME)).unwrap(), lock_before);
    let (reused, reused_capabilities) = resolve_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &application,
        "工具",
    )
    .unwrap();
    assert_eq!(
        read_dependency_entry(&reused, &reused_capabilities),
        "公 定 值：数 为 1；\n"
    );

    let lock_path = application.join(LOCK_NAME);
    let mut stale_lock = read_optional_lock(&lock_path).unwrap().unwrap();
    stale_lock.manifest_checksum = "0".repeat(64);
    write(&lock_path, &toml::to_string(&stale_lock).unwrap());
    let stale_lock_before = fs::read(&lock_path).unwrap();
    graph_cache()
        .lock()
        .expect("graph cache poisoned")
        .remove(&graph_cache_key(&application));
    for _ in 0..2 {
        let (resolved, capabilities) = resolve_dependency_scoped_with_opened_capabilities(
            &opened_roots,
            Some(&application),
            &application,
            "工具",
        )
        .unwrap();
        assert_eq!(
            read_dependency_entry(&resolved, &capabilities),
            "公 定 值：数 为 1；\n"
        );
        assert_eq!(fs::read(&lock_path).unwrap(), stale_lock_before);
    }

    #[cfg(not(windows))]
    {
        fs::rename(&application, &original).unwrap();
        write(&application.join(MANIFEST_NAME), manifest_text);
        write(&application.join("主.yx"), "引「包:工具」为 工具；\n");
        graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .remove(&graph_cache_key(&application));
        let error = resolve_dependency_scoped_with_opened_capabilities(
            &opened_roots,
            Some(&application),
            &application,
            "工具",
        )
        .unwrap_err();
        assert!(
            error.message.contains("工具包根在目录发现后被替换"),
            "{error}"
        );
    }

    #[cfg(windows)]
    {
        let error = fs::rename(&application, &original).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(32), "{error}");
        assert!(application.is_dir());
        assert!(!original.exists());
    }

    drop(reused_capabilities);
    drop(reused);
    drop(capabilities);
    drop(resolved);
    drop(opened_roots);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn native_dependency_resolution_uses_real_name_direct_edge_without_lock_side_effects() {
    let root = temp("native-resolution-direct-edge");
    let application = root.join("application");
    let original = root.join("application-original");
    let dependency = root.join("dependency");
    let manifest_text = "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n别名={包='真实工具',路径='../dependency',版='^1'}\n";
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='真实工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 值：数 为 1；\n");
    write(&application.join(MANIFEST_NAME), manifest_text);
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let lock_path = application.join(LOCK_NAME);
    let lock_before = fs::read(&lock_path).unwrap();
    graph_cache()
        .lock()
        .expect("graph cache poisoned")
        .remove(&graph_cache_key(&application));
    let mut opened_roots = TrustedPackageRoots::default();
    opened_roots.insert(&application).unwrap();

    let (resolved, capabilities) = resolve_native_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &application,
        "真实工具",
    )
    .unwrap();
    assert_eq!(resolved.locked.name, "真实工具");
    assert!(capabilities.roots().matching_root(&resolved.root).is_some());
    assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
    let error = resolve_native_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &application,
        "别名",
    )
    .unwrap_err();
    assert!(error.message.contains("没有直接声明名为“别名”"), "{error}");

    #[cfg(not(windows))]
    {
        fs::rename(&application, &original).unwrap();
        write(&application.join(MANIFEST_NAME), manifest_text);
        write(&application.join("主.yx"), "言 2；\n");
        graph_cache()
            .lock()
            .expect("graph cache poisoned")
            .remove(&graph_cache_key(&application));
        let error = resolve_native_dependency_scoped_with_opened_capabilities(
            &opened_roots,
            Some(&application),
            &application,
            "真实工具",
        )
        .unwrap_err();
        assert!(
            error.message.contains("应用包根在执行开始后被替换"),
            "{error}"
        );
        assert!(!application.join(LOCK_NAME).exists());
        assert_eq!(fs::read(original.join(LOCK_NAME)).unwrap(), lock_before);
    }

    #[cfg(windows)]
    {
        let error = fs::rename(&application, &original).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(32), "{error}");
        assert!(application.is_dir());
        assert!(!original.exists());
        assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
    }

    drop(capabilities);
    drop(resolved);
    drop(opened_roots);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn native_dependency_resolution_binds_edges_to_the_calling_package_root() {
    let root = temp("native-resolution-calling-package");
    let application = root.join("application");
    let middle = root.join("middle");
    let native = root.join("native");
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='src/主.yx'\n[依赖]\n中间={包='中间包',路径='../middle',版='^1'}\n",
    );
    write(&application.join("src/主.yx"), "言 1；\n");
    write(
        &middle.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='中间包'\n版本='1.0.0'\n入口='src/主.yx'\n[依赖]\n原生别名={包='真实原生',路径='../native',版='^1'}\n",
    );
    write(&middle.join("src/主.yx"), "公 定 值：数 为 1；\n");
    write(
        &native.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='真实原生'\n版本='1.0.0'\n入口='src/主.yx'\n",
    );
    write(&native.join("src/主.yx"), "公 定 ABI：数 为 2；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let lock_path = application.join(LOCK_NAME);
    let lock_before = fs::read(&lock_path).unwrap();
    let mut opened_roots = TrustedPackageRoots::default();
    opened_roots.insert(&application).unwrap();
    let (middle_dependency, capabilities) = resolve_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &application,
        "中间",
    )
    .unwrap();
    capabilities.extend(&mut opened_roots).unwrap();

    let (native_dependency, _) = resolve_native_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &middle_dependency.root.join("src"),
        "真实原生",
    )
    .unwrap();
    assert_eq!(native_dependency.locked.name, "真实原生");
    let error = resolve_native_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &application.join("src"),
        "真实原生",
    )
    .unwrap_err();
    assert!(error.message.contains("没有直接声明"), "{error}");
    let error = resolve_native_dependency_scoped_with_opened_capabilities(
        &opened_roots,
        Some(&application),
        &middle_dependency.root.join("src"),
        "原生别名",
    )
    .unwrap_err();
    assert!(error.message.contains("没有直接声明"), "{error}");
    assert_eq!(fs::read(lock_path).unwrap(), lock_before);

    fs::remove_dir_all(root).ok();
}

#[test]
fn tooling_dependency_resolution_ignores_a_new_nested_manifest() {
    let root = temp("tooling-resolution-nested-manifest");
    let application = root.join("application");
    let nested = application.join("文档");
    let dependency = root.join("dependency");
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言「应用」；\n");
    write(&nested.join("用例.yx"), "引「包:工具」为 工具；\n");
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 值：数 为 1；\n");
    let mut opened_roots = TrustedPackageRoots::default();
    opened_roots.insert(&application).unwrap();

    write(
        &nested.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='替换包'\n版本='1.0.0'\n入口='用例.yx'\n[依赖]\n",
    );
    let (resolved, capabilities) =
        resolve_dependency_scoped_with_opened_capabilities(&opened_roots, None, &nested, "工具")
            .unwrap();

    assert_eq!(
        read_dependency_entry(&resolved, &capabilities),
        "公 定 值：数 为 1；\n"
    );
    let (reused, reused_capabilities) =
        resolve_dependency_scoped_with_opened_capabilities(&opened_roots, None, &nested, "工具")
            .unwrap();
    assert_eq!(
        read_dependency_entry(&reused, &reused_capabilities),
        "公 定 值：数 为 1；\n"
    );
    assert!(!application.join(LOCK_NAME).exists());
    assert!(!nested.join(LOCK_NAME).exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn cached_resolution_hashes_same_length_source_changes_before_reuse() {
    let root = temp("resolution-same-length-change");
    let application = root.join("application");
    let dependency = root.join("dependency");
    let marker = root.file_name().unwrap().to_string_lossy();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    let verified = format!("# {marker}\n公 定 值：数 为 1；\n");
    let changed = format!("# {marker}\n公 定 值：数 为 2；\n");
    assert_eq!(verified.len(), changed.len());
    write(&dependency.join("主.yx"), &verified);
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let (resolved, capabilities) =
        resolve_dependency_scoped_with_capabilities(Some(&application), &application, "工具")
            .unwrap();
    write(&dependency.join("主.yx"), &changed);
    let error = resolve_dependency_scoped(Some(&application), &application, "工具").unwrap_err();
    assert!(error.message.contains("锁") || error.message.contains("变化"));
    assert_eq!(read_dependency_entry(&resolved, &capabilities), verified);
    fs::remove_dir_all(root).ok();
}

#[test]
fn graph_cache_revalidates_manifest_lock_and_target_fingerprints() {
    let root = temp("resolution-cache-fingerprints");
    let application = root.join("application");
    let dependency = root.join("dependency");
    let marker = root.file_name().unwrap().to_string_lossy();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(
        &dependency.join("主.yx"),
        &format!("# {marker}\n公 定 值：数 为 1；\n"),
    );
    let manifest_path = application.join(MANIFEST_NAME);
    write(
        &manifest_path,
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(&manifest_path).unwrap();
    let _cache_scope = resolution_cache_scope(&manifest.root);
    ensure_lock(&manifest, false).unwrap();
    let key = graph_cache_key(&manifest.root);
    let initial_manifest_checksum = graph_cache()
        .lock()
        .unwrap()
        .get(&key)
        .unwrap()
        .manifest_checksum
        .clone();

    graph_cache()
        .lock()
        .unwrap()
        .get_mut(&key)
        .unwrap()
        .graph
        .target = "不匹配目标".into();
    let target_error =
        resolve_dependency_scoped(Some(&application), &application, "工具").unwrap_err();
    assert!(target_error.message.contains("目标"));
    ensure_lock(&manifest, false).unwrap();
    assert_eq!(
        graph_cache()
            .lock()
            .unwrap()
            .get(&key)
            .unwrap()
            .graph
            .target,
        current_target()
    );

    write(
        &manifest_path,
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n描述='缓存指纹变化'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    let manifest_error =
        resolve_dependency_scoped(Some(&application), &application, "工具").unwrap_err();
    assert!(manifest_error.message.contains("清单"));
    let current_manifest = load(&manifest_path).unwrap();
    ensure_lock(&current_manifest, false).unwrap();
    assert_ne!(
        graph_cache()
            .lock()
            .unwrap()
            .get(&key)
            .unwrap()
            .manifest_checksum,
        initial_manifest_checksum
    );

    let lock_path = application.join(LOCK_NAME);
    let mut lock = read_lock(&lock_path).unwrap();
    lock.packages[0].checksum = "f".repeat(64);
    fs::write(&lock_path, toml::to_string_pretty(&lock).unwrap()).unwrap();
    let error = resolve_dependency_scoped(Some(&application), &application, "工具").unwrap_err();
    assert!(error.message.contains("锁") || error.message.contains("校验"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn resolution_binds_manifest_structure_and_digest_to_one_snapshot() {
    let root = temp("resolution-manifest-snapshot");
    let manifest_path = root.join(MANIFEST_NAME);
    write(
        &manifest_path,
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(&manifest_path).unwrap();
    let (application_root, application_roots, _) = bind_resolution_manifest(&manifest).unwrap();

    write(
        &manifest_path,
        "[包]\n格式=2\n名称='替换应用'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    let changed_checksum = bound_file_checksum(
        &application_roots,
        &application_root.join(MANIFEST_NAME),
        PackagePathPurpose::ManifestReference,
        MANIFEST_MAX_BYTES,
        "包清单",
    )
    .unwrap();
    let error = resolve_graph_mode_locked_with_checksum(
        &manifest,
        false,
        false,
        true,
        changed_checksum,
        application_root,
        application_roots,
    )
    .unwrap_err();
    assert!(error.message.contains("清单"));
    assert!(error.message.contains("结构") || error.message.contains("变化"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn resolution_binds_lock_structure_and_digest_to_one_snapshot() {
    let root = temp("resolution-lock-snapshot");
    let manifest_path = root.join(MANIFEST_NAME);
    write(
        &manifest_path,
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(&manifest_path).unwrap();
    let (application_root, application_roots, manifest_checksum) =
        bind_resolution_manifest(&manifest).unwrap();
    let graph = ResolutionGraph {
        root_dependencies: BTreeMap::new(),
        root_dev_dependencies: BTreeMap::new(),
        packages: BTreeMap::new(),
        target: current_target(),
    };
    let expected = LockFile {
        lock_version: LOCK_FORMAT_VERSION,
        manifest_checksum: manifest_checksum.clone(),
        target: graph.target.clone(),
        generator: package_core_version(),
        root_dependencies: BTreeMap::new(),
        root_dev_dependencies: BTreeMap::new(),
        packages: Vec::new(),
    };
    let mut replaced = expected.clone();
    replaced.generator = "替换生成器".into();
    write_lock(&root.join(LOCK_NAME), &replaced).unwrap();

    let error = freeze_resolution_graph(
        &manifest,
        graph,
        manifest_checksum,
        application_root,
        application_roots,
        Some(&expected),
    )
    .unwrap_err();
    assert!(error.message.contains("锁文件"));
    assert!(error.message.contains("结构"));
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn resolution_cache_rejects_linked_lock_and_checksum_directories() {
    use std::os::unix::fs::symlink;

    let root = temp("resolution-cache-links");
    let cache = root.join("cache");
    let outside = root.join("outside");
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, cache.join(".locks")).unwrap();
    let checksum = "a".repeat(64);
    let lock_error = match acquire_resolution_generation_lock(&cache, &checksum) {
        Ok(_) => panic!("linked resolution cache lock was accepted"),
        Err(error) => error,
    };
    assert!(lock_error.message.contains("链接"));
    fs::remove_file(cache.join(".locks")).unwrap();

    fs::create_dir(cache.join(".locks")).unwrap();
    symlink(&outside, cache.join(".locks").join(&checksum)).unwrap();
    let component_error = match acquire_resolution_generation_lock(&cache, &checksum) {
        Ok(_) => panic!("linked resolution cache lock component was accepted"),
        Err(error) => error,
    };
    assert!(component_error.message.contains("链接"));
    assert!(!outside.join(".yanxu/package.lock").exists());
    fs::remove_file(cache.join(".locks").join(&checksum)).unwrap();

    symlink(&outside, cache.join(&checksum)).unwrap();
    let checksum_error = create_resolution_checksum_root(&cache, &checksum).unwrap_err();
    assert!(checksum_error.message.contains("链接"));
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn reused_resolution_generation_restores_read_only_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = temp("resolution-generation-permissions");
    let application = root.join("application");
    let dependency = root.join("dependency");
    let marker = root.file_name().unwrap().to_string_lossy();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(
        &dependency.join("主.yx"),
        &format!("# {marker}\n公 定 值：数 为 1；\n"),
    );
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    let first = ensure_lock_with_dev(&manifest, false).unwrap();
    let first = first.packages.values().next().unwrap();
    fs::set_permissions(&first.entry, fs::Permissions::from_mode(0o600)).unwrap();

    let reused = ensure_lock_with_dev(&manifest, true).unwrap();
    let reused = reused.packages.values().next().unwrap();
    assert_eq!(reused.root, first.root);
    assert_eq!(
        fs::metadata(&reused.entry).unwrap().permissions().mode() & 0o777,
        0o400
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn resolved_capability_reads_original_generation_after_path_replacement() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = temp("resolution-generation-capability");
    let application = root.join("application");
    let dependency = root.join("dependency");
    let marker = root.file_name().unwrap().to_string_lossy();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    let verified = format!("# {marker}\n公 定 值：数 为 1；\n");
    write(&dependency.join("主.yx"), &verified);
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let (resolved, capabilities) =
        resolve_dependency_scoped_with_capabilities(Some(&application), &application, "工具")
            .unwrap();

    let generation_root = resolved.root.clone();
    let generation_parent = generation_root.parent().unwrap();
    fs::set_permissions(generation_parent, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&generation_root, fs::Permissions::from_mode(0o700)).unwrap();
    let captured = generation_parent.join("captured-package");
    fs::rename(&generation_root, &captured).unwrap();
    write(&generation_root.join("主.yx"), "公 定 值：数 为 9；\n");
    assert_eq!(read_dependency_entry(&resolved, &capabilities), verified);

    fs::remove_dir_all(&generation_root).unwrap();
    fs::rename(captured, &generation_root).unwrap();
    fs::set_permissions(&generation_root, fs::Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(generation_parent, fs::Permissions::from_mode(0o500)).unwrap();
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn damaged_resolution_generation_is_preserved_while_repair_is_published() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = temp("resolution-generation-repair");
    let application = root.join("application");
    let dependency = root.join("dependency");
    let marker = root.file_name().unwrap().to_string_lossy();
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    let verified = format!("# {marker}\n公 定 值：数 为 1；\n");
    let damaged = format!("# {marker}\n公 定 值：数 为 2；\n");
    write(&dependency.join("主.yx"), &verified);
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='../dependency'\n",
    );
    write(&application.join("主.yx"), "言 1；\n");
    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    let first = ensure_lock_with_dev(&manifest, false).unwrap();
    let first = first.packages.values().next().unwrap();
    let first_root = first.root.clone();
    let first_entry = first.entry.clone();
    fs::set_permissions(&first_entry, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&first_entry, &damaged).unwrap();

    let repaired = ensure_lock_with_dev(&manifest, true).unwrap();
    let repaired = repaired.packages.values().next().unwrap();
    assert_ne!(repaired.root, first_root);
    assert_eq!(fs::read_to_string(&first_entry).unwrap(), damaged);
    assert_eq!(fs::read_to_string(&repaired.entry).unwrap(), verified);

    fs::write(&first_entry, &verified).unwrap();
    fs::set_permissions(&first_entry, fs::Permissions::from_mode(0o400)).unwrap();
    fs::remove_dir_all(root).ok();
}

#[test]
fn failed_lock_update_preserves_the_last_complete_lockfile() {
    let root = temp("atomic-lock-update");
    let dependency = root.join("dependency");
    write(
        &dependency.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='工具'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&dependency.join("主.yx"), "公 定 值 为 1；\n");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n工具='dependency'\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let lock_path = root.join(LOCK_NAME);
    let complete = fs::read(&lock_path).unwrap();
    fs::remove_dir_all(dependency).unwrap();
    assert!(update_lock(&manifest, true).is_err());
    assert_eq!(fs::read(lock_path).unwrap(), complete);
    fs::remove_dir_all(root).ok();
}

#[test]
fn offline_registry_resolution_never_attempts_an_uncached_download() {
    let root = temp("offline-registry");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='离线应用'\n版本='1.0.0'\n入口='主.yx'\n[依赖]\n远程={版='^1',源='https://127.0.0.1:1/never'}\n",
    );
    write(&root.join("主.yx"), "言 1；\n");
    let manifest = load(root.join(MANIFEST_NAME)).unwrap();
    let error = ensure_lock(&manifest, true).unwrap_err();
    assert!(error.message.contains("离线模式"));
    assert!(!root.join(LOCK_NAME).exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn offline_registry_cache_migrates_legacy_content_without_consuming_it() {
    let root = temp("offline-registry-cache-validation");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let legacy = registry_cache.join("缓存包/1.0.0");
    write(
        &legacy.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缓存包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&legacy.join("主.yx"), "公 定 值 为 1；\n");
    let checksum = tree_checksum(&legacy).unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "缓存包",
        version: &version,
        requirement: &requirement,
    };
    let _cache_lock = acquire_registry_package_lock(&key).unwrap();
    let valid = find_cached_registry_package_locked(&key, &checksum, true).unwrap();
    let resolved = valid.resolved.unwrap();
    let generation = registry_snapshot_checksum_root(&key, &checksum)
        .join(registry_legacy_generation_id(&checksum));
    assert_eq!(resolved.root, fs::canonicalize(&generation).unwrap());
    assert_ne!(resolved.root, fs::canonicalize(&legacy).unwrap());
    assert_eq!(
        fs::read_to_string(resolved.root.join("主.yx")).unwrap(),
        "公 定 值 为 1；\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&registry_cache).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&resolved.root).unwrap().permissions().mode() & 0o777,
            0o500
        );
        assert_eq!(
            fs::metadata(resolved.root.join("主.yx"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o400
        );
    }

    let mut root_permissions = fs::metadata(&resolved.root).unwrap().permissions();
    let mut entry_permissions = fs::metadata(resolved.root.join("主.yx"))
        .unwrap()
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        root_permissions.set_mode(0o700);
        entry_permissions.set_mode(0o600);
    }
    #[cfg(not(unix))]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        root_permissions.set_readonly(false);
        #[allow(clippy::permissions_set_readonly_false)]
        entry_permissions.set_readonly(false);
    }
    fs::set_permissions(&resolved.root, root_permissions).unwrap();
    fs::set_permissions(resolved.root.join("主.yx"), entry_permissions).unwrap();

    fs::remove_file(legacy.join("主.yx")).unwrap();
    let reused = find_cached_registry_package_locked(&key, &checksum, true)
        .unwrap()
        .resolved
        .unwrap();
    assert_eq!(reused.root, resolved.root);
    assert_eq!(
        fs::read_to_string(reused.root.join("主.yx")).unwrap(),
        "公 定 值 为 1；\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&reused.root).unwrap().permissions().mode() & 0o777,
            0o500
        );
        assert_eq!(
            fs::metadata(reused.root.join("主.yx"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o400
        );
    }
    #[cfg(not(unix))]
    {
        assert!(fs::metadata(&reused.root).unwrap().permissions().readonly());
        assert!(
            fs::metadata(reused.root.join("主.yx"))
                .unwrap()
                .permissions()
                .readonly()
        );
    }
    assert!(legacy.is_dir());
    assert!(legacy.join(MANIFEST_NAME).is_file());
    drop(_cache_lock);
    make_git_fixture_cache_writable(&root);
    fs::remove_dir_all(root).ok();
}

#[test]
fn legacy_registry_migration_failures_preserve_source_and_hide_candidates() {
    let root = temp("legacy-registry-migration-failure");
    let registry_cache = root.join("cache");
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let legacy = registry_cache.join("缓存包/1.0.0");
    write(
        &legacy.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='缓存包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&legacy.join("主.yx"), "迁移前内容\n");
    let checksum = tree_checksum(&legacy).unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "缓存包",
        version: &version,
        requirement: &requirement,
    };
    let _cache_lock = acquire_registry_package_lock(&key).unwrap();
    let generation_id = registry_legacy_generation_id(&checksum);
    for failure in [
        RegistryInstallCheckpoint::BeforeCopyEntry,
        RegistryInstallCheckpoint::BeforePublish,
    ] {
        let error = publish_registry_tree_locked(
            &key,
            &legacy,
            &checksum,
            &generation_id,
            &mut |point, path| {
                if point == failure {
                    Err(manifest_error(path, None, "模拟旧缓存迁移失败"))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert!(error.message.contains("模拟旧缓存迁移失败"));
        assert_eq!(
            fs::read_to_string(legacy.join("主.yx")).unwrap(),
            "迁移前内容\n"
        );
        let checksum_root = registry_snapshot_checksum_root(&key, &checksum);
        assert!(
            !checksum_root.exists()
                || fs::read_dir(checksum_root).unwrap().all(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('.'))
        );
    }
    assert!(legacy.is_dir());
    drop(_cache_lock);
    fs::remove_dir_all(root).ok();
}

#[test]
fn concurrent_legacy_registry_migration_reuses_one_generation() {
    let root = temp("concurrent-legacy-registry-migration");
    let registry_cache = root.join("cache");
    let legacy = registry_cache.join("并发包/1.0.0");
    write(
        &legacy.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='并发包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&legacy.join("主.yx"), "并发迁移内容\n");
    let checksum = tree_checksum(&legacy).unwrap();
    let threads = (0..8)
        .map(|_| {
            let registry_cache = registry_cache.clone();
            let checksum = checksum.clone();
            std::thread::spawn(move || {
                let version = Version::new(1, 0, 0);
                let requirement = VersionReq::parse("^1").unwrap();
                let key = RegistryPackageKey {
                    registry_cache: &registry_cache,
                    registry: "https://packages.example.invalid/v1",
                    name: "并发包",
                    version: &version,
                    requirement: &requirement,
                };
                let _cache_lock = acquire_registry_package_lock(&key).unwrap();
                find_cached_registry_package_locked(&key, &checksum, true)
                    .unwrap()
                    .resolved
                    .unwrap()
                    .root
            })
        })
        .collect::<Vec<_>>();
    let generations = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    assert!(generations.windows(2).all(|pair| pair[0] == pair[1]));
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "并发包",
        version: &version,
        requirement: &requirement,
    };
    let checksum_root = registry_snapshot_checksum_root(&key, &checksum);
    assert_eq!(
        fs::read_dir(checksum_root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(legacy.join("主.yx")).unwrap(),
        "并发迁移内容\n"
    );
    make_git_fixture_cache_writable(&root);
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn legacy_registry_migration_rejects_linked_cache_paths() {
    use std::os::unix::fs::symlink;

    let root = temp("legacy-registry-link-rejection");
    let registry_cache = root.join("cache");
    let outside = root.join("outside");
    fs::create_dir_all(&registry_cache).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let version = Version::new(1, 0, 0);
    let requirement = VersionReq::parse("^1").unwrap();
    let key = RegistryPackageKey {
        registry_cache: &registry_cache,
        registry: "https://packages.example.invalid/v1",
        name: "链接包",
        version: &version,
        requirement: &requirement,
    };

    symlink(&outside, registry_cache.join(".locks")).unwrap();
    let lock_error = match acquire_registry_package_lock(&key) {
        Ok(_) => panic!("linked registry cache lock was accepted"),
        Err(error) => error,
    };
    assert!(lock_error.message.contains("链接"));
    assert!(!outside.join(".yanxu/package.lock").exists());
    fs::remove_file(registry_cache.join(".locks")).unwrap();

    let package_root = registry_cache.join("链接包");
    fs::create_dir(&package_root).unwrap();
    symlink(&outside, package_root.join(".snapshots")).unwrap();
    let snapshot_lock = acquire_registry_package_lock(&key).unwrap();
    let lookup = find_cached_registry_package_locked(&key, &"a".repeat(64), false).unwrap();
    assert!(lookup.resolved.is_none());
    assert!(lookup.invalid.unwrap().message.contains("链接"));
    let snapshot_error = create_registry_snapshot_checksum_root(&key, &"a".repeat(64)).unwrap_err();
    assert!(snapshot_error.message.contains("链接"));
    drop(snapshot_lock);
    fs::remove_file(package_root.join(".snapshots")).unwrap();

    write(
        &outside.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='链接包'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(&outside.join("主.yx"), "外部内容\n");
    let checksum = tree_checksum(&outside).unwrap();
    symlink(&outside, registry_legacy_root(&key)).unwrap();
    let _cache_lock = acquire_registry_package_lock(&key).unwrap();
    let lookup = find_cached_registry_package_locked(&key, &checksum, true).unwrap();
    assert!(lookup.resolved.is_none());
    assert!(lookup.invalid.is_some());
    assert!(registry_legacy_root(&key).is_symlink());
    assert_eq!(
        fs::read_to_string(outside.join("主.yx")).unwrap(),
        "外部内容\n"
    );
    drop(_cache_lock);
    fs::remove_dir_all(root).ok();
}
