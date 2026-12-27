use super::*;

#[test]
fn model_types_display_codes_and_runtime_version_satisfies_matrix() {
    assert_eq!(ApplicationKind::CommandLine.as_str(), "命令行");
    assert_eq!(ApplicationKind::Graphical.as_str(), "图形");

    let build = BuildConfig::default().with_max_steps(Some(123_456));
    assert_eq!(build.target, "字节码");
    assert_eq!(build.max_steps(), Some(123_456));
    assert_eq!(build.with_max_steps(None).max_steps(), None);

    let dep_path = Dependency::Path {
        path: PathBuf::from("../dep"),
        requirement: Some(VersionReq::parse("^1.2").unwrap()),
    };
    assert!(dep_path.to_string().contains("路径 ../dep (^1.2)"));
    let dep_path_no_req = Dependency::Path {
        path: PathBuf::from("../dep"),
        requirement: None,
    };
    assert_eq!(dep_path_no_req.to_string(), "路径 ../dep");

    let dep_git = Dependency::Git {
        url: "https://github.com/yanxulang/yanxu-http.git".into(),
        revision: "v1.2.0".into(),
        requirement: Some(VersionReq::parse("^1.2").unwrap()),
    };
    assert!(
        dep_git
            .to_string()
            .contains("Git https://github.com/yanxulang/yanxu-http.git#v1.2.0")
    );
    let dep_git_no_req = Dependency::Git {
        url: "https://github.com/yanxulang/yanxu-http.git".into(),
        revision: "main".into(),
        requirement: None,
    };
    assert!(!dep_git_no_req.to_string().contains('('));

    let dep_reg = Dependency::Registry {
        requirement: VersionReq::parse("^1.0").unwrap(),
        registry: DEFAULT_REGISTRY.into(),
    };
    assert!(dep_reg.to_string().contains("索引"));
    assert!(dep_reg.to_string().contains("^1.0"));

    // ManifestError Display, code() & diagnostic_message() across all diagnostic codes
    let with_line = manifest_error("言序.toml", Some(7), "[PACKAGE_PATH_INVALID] 路径无效");
    assert!(with_line.to_string().contains("言序.toml:7"));
    assert_eq!(
        with_line.code(),
        crate::path_policy::PACKAGE_PATH_INVALID_CODE
    );
    assert_eq!(with_line.diagnostic_message(), "路径无效");

    for (raw, expected) in [
        (
            "[PACKAGE_MODULE_RESERVED_PATH] msg",
            crate::path_policy::PACKAGE_MODULE_RESERVED_PATH_CODE,
        ),
        (
            "[PACKAGE_PATH_NON_PORTABLE] msg",
            crate::path_policy::PACKAGE_PATH_NON_PORTABLE_CODE,
        ),
        (
            "[PACKAGE_PATH_INVALID] msg",
            crate::path_policy::PACKAGE_PATH_INVALID_CODE,
        ),
        (
            "[PACKAGE_ROOT_INVALID] msg",
            crate::path_policy::PACKAGE_ROOT_INVALID_CODE,
        ),
        (
            "[PACKAGE_MODULE_OUTSIDE_ROOT] msg",
            crate::path_policy::PACKAGE_MODULE_OUTSIDE_ROOT_CODE,
        ),
        (
            "[PACKAGE_MODULE_SOURCE_LIMIT] msg",
            PACKAGE_MODULE_SOURCE_LIMIT_CODE,
        ),
        (
            "[PACKAGE_PATH_RESERVED] msg",
            crate::path_policy::PACKAGE_PATH_RESERVED_CODE,
        ),
        (
            "[PACKAGE_PATH_COLLISION] msg",
            crate::path_policy::PACKAGE_PATH_COLLISION_CODE,
        ),
        ("普通错误消息", "PACKAGE000"),
    ] {
        let err = manifest_error("言序.toml", None, raw);
        assert_eq!(err.code(), expected);
        assert!(err.to_string().contains("包解析有误"));
    }

    // runtime_version_satisfies across stable & pre-release combinations
    let req_ge_115 = VersionReq::parse(">=1.1.5").unwrap();
    let req_ge_200 = VersionReq::parse(">=2.0.0").unwrap();
    let req_caret_15 = VersionReq::parse("^1.5").unwrap();
    let req_lt_200 = VersionReq::parse("<2.0.0").unwrap();
    let v2_alpha = Version::parse("2.0.0-alpha.1").unwrap();
    let v1_5 = Version::new(1, 5, 0);
    let v1_1_4 = Version::new(1, 1, 4);

    assert!(runtime_version_satisfies(&req_ge_115, &v2_alpha));
    assert!(runtime_version_satisfies(&req_ge_115, &v1_5));
    assert!(!runtime_version_satisfies(&req_ge_115, &v1_1_4));
    assert!(!runtime_version_satisfies(&req_ge_200, &v2_alpha));
    assert!(!runtime_version_satisfies(&req_caret_15, &v2_alpha));
    assert!(!runtime_version_satisfies(&req_lt_200, &v2_alpha));
    assert!(!current_target().is_empty());
}

#[test]
fn manifest_templates_edits_validation_and_error_rollbacks() {
    let root = temp("manifest-edits");
    fs::create_dir_all(root.join("src")).unwrap();
    let manifest_path = root.join(MANIFEST_NAME);
    write(&manifest_path, &manifest_template("示例包").unwrap());
    write(&root.join("src/主.yx"), "公 定 值：数 为 1；\n");
    write(&root.join("icon.png"), "png-bytes");

    let gui_reg = gui_manifest_template("窗口示例", None).unwrap();
    assert!(gui_reg.contains("言窗 = { 包 = \"yanxu-gui\", 版 = \"^1.0\" }"));
    let gui_local = gui_manifest_template("窗口示例", Some(Path::new("../yanxu-gui"))).unwrap();
    assert!(gui_local.contains("../yanxu-gui"));

    // edit_dependency: add registry, git, path, dev, and remove + missing removal error
    let dep_dir = root.join("sublib");
    write(
        &dep_dir.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"子库\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
    );
    write(&dep_dir.join("src/主.yx"), "公 定 码：数 为 2；\n");

    let m = edit_dependency(
        &manifest_path,
        "本地子库",
        Some("子库"),
        Some(&Dependency::Path {
            path: PathBuf::from("sublib"),
            requirement: Some(VersionReq::parse("^1.0").unwrap()),
        }),
        false,
    )
    .unwrap();
    assert!(m.dependencies.contains_key("本地子库"));

    let m = edit_dependency(
        &manifest_path,
        "开发库",
        Some("开发库"),
        Some(&Dependency::Registry {
            requirement: VersionReq::parse("^1.0").unwrap(),
            registry: DEFAULT_REGISTRY.into(),
        }),
        true,
    )
    .unwrap();
    assert!(m.dev_dependencies.contains_key("开发库"));

    let m = edit_dependency(
        &manifest_path,
        "远端库",
        Some("远端库"),
        Some(&Dependency::Git {
            url: "https://github.com/yanxulang/yanxu-http.git".into(),
            revision: "v1.2.0".into(),
            requirement: Some(VersionReq::parse("^1.2").unwrap()),
        }),
        false,
    )
    .unwrap();
    assert!(m.dependencies.contains_key("远端库"));

    // Removing existing & nonexistent dependencies
    let m = edit_dependency(&manifest_path, "远端库", None, None, false).unwrap();
    assert!(!m.dependencies.contains_key("远端库"));
    let missing_err = edit_dependency(&manifest_path, "不存在", None, None, false).unwrap_err();
    assert!(missing_err.to_string().contains("未声明依赖别名"));

    // edit_application: full fields, invalid rollback, and removal
    let app_edit = ApplicationConfigEdit {
        kind: ApplicationKind::CommandLine,
        name: "示例工具".into(),
        identifier: "dev.yanxu.example-tool".into(),
        version: "0.2.0".into(),
        icon: Some(PathBuf::from("icon.png")),
        company: Some("言序工坊".into()),
        minimum_system_version: Some("12.0".into()),
        window: WindowConfig {
            width: 1024,
            height: 768,
            minimum_width: 640,
            minimum_height: 480,
            maximum_width: Some(1920),
            maximum_height: Some(1080),
            resizable: true,
            high_dpi: true,
        },
    };
    let m = edit_application(&manifest_path, Some(&app_edit)).unwrap();
    let app = m.application.expect("application written");
    assert_eq!(app.name, "示例工具");
    assert_eq!(app.company.as_deref(), Some("言序工坊"));
    assert_eq!(app.window.maximum_width, Some(1920));

    // Invalid application edit triggers rollback preserving valid manifest
    let bad_edit = ApplicationConfigEdit {
        identifier: "not valid id!".into(),
        ..app_edit
    };
    assert!(edit_application(&manifest_path, Some(&bad_edit)).is_err());
    assert!(load(&manifest_path).unwrap().application.is_some());

    // Removing application config
    let m = edit_application(&manifest_path, None).unwrap();
    assert!(m.application.is_none());

    // validate_package_name & validate_entry error paths
    assert!(validate_package_name("").is_err());
    assert!(validate_package_name("bad/name").is_err());
    assert!(validate_package_name("..").is_err());
    assert!(validate_package_name("has space").is_err());
    assert!(validate_entry(Path::new("/abs/main.yx")).is_err());
    assert!(validate_entry(Path::new("../escape.yx")).is_err());
    assert!(validate_entry(Path::new("src/main.txt")).is_err());
    assert!(validate_entry(Path::new("src/主.yx")).is_ok());

    fs::remove_dir_all(&root).ok();
}

#[test]
fn security_redaction_and_native_abi_v2_pack_and_resolution_helpers() {
    // All safe_*_for_display & validate_* helpers for safe vs unsafe inputs
    assert_eq!(
        safe_source_value_for_display("https://example.com/pkg"),
        "https://example.com/pkg"
    );
    assert_eq!(
        safe_source_value_for_display("https://user:secret@example.com/pkg"),
        "<已隐藏的不安全来源>"
    );
    assert_eq!(
        safe_local_source_path_for_display(Path::new("../safe/lib")),
        "../safe/lib"
    );
    assert_eq!(
        safe_local_source_path_for_display(Path::new("https://user:pass@evil.example/lib")),
        "<已隐藏的不安全来源>"
    );
    assert_eq!(
        safe_git_source_value_for_display("https://github.com/yanxulang/yanxu.git"),
        "https://github.com/yanxulang/yanxu.git"
    );
    assert_eq!(
        safe_git_source_value_for_display("https://tok:sec@github.com/a/b.git"),
        "<已隐藏的不安全来源>"
    );
    assert_eq!(
        safe_registry_source_value_for_display(DEFAULT_REGISTRY),
        DEFAULT_REGISTRY
    );
    assert_eq!(
        safe_registry_source_value_for_display("https://example.com/v1?token=abc"),
        "<已隐藏的不安全来源>"
    );
    assert_eq!(
        safe_artifact_source_value_for_display("https://example.com/pkg.yxp"),
        "https://example.com/pkg.yxp"
    );
    assert_eq!(
        safe_artifact_source_value_for_display("https://example.com/pkg.yxp#frag"),
        "<已隐藏的不安全来源>"
    );
    assert_eq!(
        safe_advisory_source_value_for_display("https://example.com/adv"),
        "https://example.com/adv"
    );
    assert_eq!(
        safe_advisory_source_value_for_display("http://insecure.example/adv"),
        "<已隐藏的不安全来源>"
    );
    assert_eq!(safe_git_revision_for_display("v1.5.0"), "v1.5.0");
    assert_eq!(
        safe_git_revision_for_display("-bad-flag"),
        "<已隐藏的不安全修订>"
    );
    assert_eq!(
        safe_dependency_source_for_display("path:../lib"),
        "path:../lib"
    );
    assert_eq!(
        safe_dependency_source_for_display("git:https://u:p@github.com/a/b.git"),
        "git:<已隐藏的不安全来源>"
    );
    assert_eq!(
        safe_dependency_source_for_display("registry:https://get.yanxu.dev/packages/v1"),
        "registry:https://get.yanxu.dev/packages/v1"
    );
    assert_eq!(
        safe_dependency_source_for_display("unknown:source"),
        "<已隐藏的不安全来源>"
    );

    // Native ABI v2 pack & ABI v1 rejection + mismatch detection
    let root = temp("native-v2-pack");
    let pkg = root.join("natpkg");
    fs::create_dir_all(pkg.join("native")).unwrap();
    fs::create_dir_all(pkg.join("src")).unwrap();
    let os_key = std::env::consts::OS;
    let arch_key = std::env::consts::ARCH;
    let payload = b"fake-native-abi-v2-binary-bytes";
    let sha = format!("{:x}", Sha256::digest(payload));
    let bin_path = pkg.join("native/libdemo.so");
    fs::write(&bin_path, payload).unwrap();
    write(&pkg.join("src/主.yx"), "公 定 值：数 为 9；\n");

    // ABI v1 must be rejected in V2
    write(
        &pkg.join(MANIFEST_NAME),
        &format!(
            "[包]\n格式 = 2\n名称 = \"原生测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[原生]\nabi = 1\n\n[原生.{os_key}.{arch_key}]\n文件 = \"native/libdemo.so\"\n校验和 = \"{sha}\"\n大小 = {}\n",
            payload.len()
        ),
    );
    assert!(load(pkg.join(MANIFEST_NAME)).is_err());

    // ABI v2 loads and packs cleanly
    write(
        &pkg.join(MANIFEST_NAME),
        &format!(
            "[包]\n格式 = 2\n名称 = \"原生测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[原生]\nabi = 2\n\n[原生.{os_key}.{arch_key}]\n文件 = \"native/libdemo.so\"\n校验和 = \"{sha}\"\n大小 = {}\n",
            payload.len()
        ),
    );
    let manifest = load(pkg.join(MANIFEST_NAME)).unwrap();
    let out = root.join("natpkg-1.0.0.yxp");
    let artifact = pack_package(&manifest, &out).unwrap();
    assert!(artifact.path.is_file());
    assert!(artifact.bytes > 0);

    // Tampered native artifact fails pack validation
    fs::write(&bin_path, b"tampered-bytes-different-length!!").unwrap();
    assert!(pack_package(&manifest, root.join("bad.yxp")).is_err());

    // Missing native artifact fails pack validation
    fs::remove_file(&bin_path).unwrap();
    assert!(pack_package(&manifest, root.join("missing.yxp")).is_err());

    // Resolver entrypoints: ensure_lock_with_dev, plan_update, update_lock, resolve_dependency, resolve_dependency_info, with_locked_resolution
    let app = root.join("app");
    let dep = root.join("dep");
    let dev_dep = root.join("devdep");
    write(
        &dep.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"依赖库\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
    );
    write(&dep.join("src/主.yx"), "公 定 数甲：数 为 10；\n");
    write(
        &dev_dep.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"开发依赖\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
    );
    write(&dev_dep.join("src/主.yx"), "公 定 数乙：数 为 20；\n");
    write(
        &app.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"主应用\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n依赖库 = { 路径 = \"../dep\", 版 = \"^1.0\" }\n\n[开发依赖]\n开发依赖 = { 路径 = \"../devdep\", 版 = \"^1.0\" }\n",
    );
    write(&app.join("src/主.yx"), "言 1；\n");

    let app_manifest = load(app.join(MANIFEST_NAME)).unwrap();
    let graph = ensure_lock_with_dev(&app_manifest, true).unwrap();
    assert!(graph.root_dependencies.contains_key("依赖库"));
    assert!(graph.root_dev_dependencies.contains_key("开发依赖"));

    let plan = plan_update(&app_manifest, true).unwrap();
    assert!(plan.root_dependencies.contains_key("依赖库"));

    let updated = update_lock(&app_manifest, true).unwrap();
    assert!(updated.contains_key("依赖库"));

    let validated = validate_lock(&app_manifest).unwrap();
    assert_eq!(validated.lock_version, LOCK_FORMAT_VERSION);

    let entry = resolve_dependency(&app, "依赖库").unwrap();
    assert!(entry.ends_with("主.yx"));
    let info = resolve_dependency_info(&app, "依赖库").unwrap();
    assert_eq!(info.locked.name, "依赖库");

    let out_val = with_locked_resolution(&app_manifest, true, |graph| {
        Ok::<_, ManifestError>(graph.packages.len())
    })
    .unwrap();
    assert_eq!(out_val, 2);

    fs::remove_dir_all(&root).ok();
}

#[test]
fn manifest_parser_rejects_malformed_sections_and_invalid_constraints() {
    let root = temp("manifest-errors");
    fs::create_dir_all(root.join("src")).unwrap();
    write(&root.join("src/主.yx"), "言 1；\n");

    let bad_cases = [
        // Missing [包]
        "[依赖]\n",
        // Unsupported format version
        "[包]\n格式 = 99\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
        // Missing name
        "[包]\n格式 = 2\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
        // Invalid version
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"not-semver\"\n入口 = \"src/主.yx\"\n",
        // Invalid minimum_yanxu
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n言序 = \"not-req\"\n入口 = \"src/主.yx\"\n",
        // Invalid entry
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"../bad.yx\"\n",
        // Format 0 unsupported
        "[包]\n格式 = 0\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
        // Unknown build target
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[构建]\n目标 = \"未知目标\"\n",
        // Invalid max_steps
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[构建]\n最大步数 = -1\n",
        // Invalid dependency spec: empty table
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n坏依赖 = {}\n",
        // Non-string/non-table dependency spec
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n坏依赖 = 123\n",
        // Git dependency with unsafe revision
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n坏依赖 = { git = \"https://github.com/a/b.git\", 修订 = \"-evil\" }\n",
        // Registry dependency with invalid version req
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n坏依赖 = { 版 = \"not-a-req\" }\n",
        // Invalid native section: missing artifacts
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[原生]\nabi = 2\n",
        // Invalid native artifact: bad checksum
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[原生]\nabi = 2\n\n[原生.linux.x86_64]\n文件 = \"native/a.so\"\n校验和 = \"bad\"\n大小 = 10\n",
        // Invalid native artifact: missing file
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[原生]\nabi = 2\n\n[原生.linux.x86_64]\n校验和 = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n大小 = 10\n",
        // Invalid application kind
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[应用]\n类型 = \"其他\"\n名称 = \"a\"\n标识 = \"dev.yanxu.a\"\n版本 = \"1.0.0\"\n",
        // Invalid application window bounds (min > width)
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[应用]\n类型 = \"命令行\"\n名称 = \"a\"\n标识 = \"dev.yanxu.a\"\n版本 = \"1.0.0\"\n\n[应用.窗口]\n宽 = 200\n高 = 200\n最小宽 = 500\n最小高 = 100\n",
        // Invalid application window bounds (max < width)
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[应用]\n类型 = \"命令行\"\n名称 = \"a\"\n标识 = \"dev.yanxu.a\"\n版本 = \"1.0.0\"\n\n[应用.窗口]\n宽 = 800\n高 = 600\n最大宽 = 400\n",
        // Invalid export path
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[导出]\n默认 = \"../outside.yx\"\n",
        // Invalid workspace member path
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[工作区]\n成员 = [\"../escape\"]\n",
        // Invalid resource path
        "[包]\n格式 = 2\n名称 = \"测试\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[资源]\n目录 = [\"/abs/path\"]\n",
    ];

    for (idx, content) in bad_cases.iter().enumerate() {
        let p = root.join(format!("bad-{idx}.toml"));
        write(&p, content);
        assert!(
            load(&p).is_err(),
            "expected bad manifest case #{idx} to fail:\n{content}"
        );
    }

    // Valid manifest with max_steps, authors, license, description, exports, resources, workspace, and English aliases
    let full = root.join("full.toml");
    write(
        &full,
        "[package]\nformat = 2\nname = \"en-pkg\"\nversion = \"1.2.3\"\nyanxu = \">=1.1.5\"\nentry = \"src/主.yx\"\ndescription = \"desc\"\nlicense = \"MIT\"\nauthors = [\"Liu Xiu\"]\n\n[build]\ntarget = \"bytecode\"\nmax_steps = 500000\n\n[exports]\ndefault = \"src/主.yx\"\n\n[resources]\ndirectories = [\"assets\"]\n\n[workspace]\nmembers = [\"crates/a\"]\n",
    );
    let parsed = load(&full).unwrap();
    assert_eq!(parsed.name, "en-pkg");
    assert_eq!(parsed.build.max_steps(), Some(500_000));
    assert_eq!(parsed.authors, vec!["Liu Xiu"]);
    assert_eq!(parsed.license.as_deref(), Some("MIT"));

    // Lock validation failure paths (missing lockfile, stale manifest checksum, missing dependency)
    let lock_test = root.join("locktest");
    write(
        &lock_test.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"锁测\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
    );
    write(&lock_test.join("src/主.yx"), "言 1；\n");
    let lm = load(lock_test.join(MANIFEST_NAME)).unwrap();
    assert!(validate_lock(&lm).is_err());
    ensure_lock(&lm, true).unwrap();
    assert!(validate_lock(&lm).is_ok());
    // Mutate manifest so manifest_checksum mismatches lockfile
    write(
        &lock_test.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"锁测\"\n版本 = \"1.0.1\"\n入口 = \"src/主.yx\"\n",
    );
    let lm2 = load(lock_test.join(MANIFEST_NAME)).unwrap();
    assert!(validate_lock(&lm2).is_err());

    // Dependency resolution errors: missing dependency, cyclic dependency
    let cyc_a = root.join("cyc_a");
    let cyc_b = root.join("cyc_b");
    write(
        &cyc_a.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"甲\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n乙 = { 路径 = \"../cyc_b\" }\n",
    );
    write(&cyc_a.join("src/主.yx"), "言 1；\n");
    write(
        &cyc_b.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"乙\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n甲 = { 路径 = \"../cyc_a\" }\n",
    );
    write(&cyc_b.join("src/主.yx"), "言 2；\n");
    let ma = load(cyc_a.join(MANIFEST_NAME)).unwrap();
    let cyc_err = resolve_graph(&ma, true).unwrap_err();
    assert!(cyc_err.to_string().contains("循环"));

    // Unsatisfied version requirement on path dependency
    let ver_app = root.join("ver_app");
    write(
        &ver_app.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"版测\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n锁测 = { 路径 = \"../locktest\", 版 = \"^9.0\" }\n",
    );
    write(&ver_app.join("src/主.yx"), "言 1；\n");
    let mv = load(ver_app.join(MANIFEST_NAME)).unwrap();
    assert!(resolve_graph(&mv, true).is_err());

    // Unsatisfied minimum_yanxu on dependency
    let min_dep = root.join("min_dep");
    write(
        &min_dep.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"高版库\"\n版本 = \"1.0.0\"\n言序 = \">=99.0.0\"\n入口 = \"src/主.yx\"\n",
    );
    write(&min_dep.join("src/主.yx"), "言 1；\n");
    let min_app = root.join("min_app");
    write(
        &min_app.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"调用方\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n高版库 = { 路径 = \"../min_dep\" }\n",
    );
    write(&min_app.join("src/主.yx"), "言 1；\n");
    let mm = load(min_app.join(MANIFEST_NAME)).unwrap();
    assert!(resolve_graph(&mm, true).is_err());

    // Unregistered dependency name in resolve_dependency
    assert!(resolve_dependency(&lock_test, "未声明").is_err());
    assert!(discover(root.join("no-manifest-here")).unwrap().is_none());

    fs::remove_dir_all(&root).ok();
}

#[test]
fn snapshot_discovery_pack_and_capability_paths() {
    let root = temp("snap-disc-pack");
    let pkg = root.join("demo");
    let dep = root.join("dep");
    write(
        &dep.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"辅助\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n",
    );
    write(&dep.join("src/主.yx"), "公 定 值：数 为 7；\n");
    write(
        &pkg.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"主包\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[依赖]\n辅助 = { 路径 = \"../dep\", 版 = \"^1.0\" }\n\n[导出]\n默认 = \"src/主.yx\"\n\n[资源]\n目录 = [\"assets\"]\n",
    );
    write(&pkg.join("src/主.yx"), "言 7；\n");
    write(&pkg.join("assets/hello.txt"), "hello-asset");
    let bad_utf8 = pkg.join("assets/bad.bin");
    fs::write(&bad_utf8, [0xffu8, 0xfe, 0xfd]).unwrap();

    // Snapshot APIs: relative rejection, valid read, size limit, non-UTF8 rejection, *_in variants
    assert!(read_module_source_snapshot(Path::new("relative.yx")).is_err());
    let main_abs = fs::canonicalize(pkg.join("src/主.yx")).unwrap();
    let asset_abs = fs::canonicalize(pkg.join("assets/hello.txt")).unwrap();
    let mut snap_roots = TrustedPackageRoots::default();
    snap_roots.insert(&pkg).unwrap();
    let pkg_abs = fs::canonicalize(&pkg).unwrap();
    let loaded = load_manifest_from_roots(&snap_roots, &pkg_abs).unwrap();
    assert_eq!(loaded.name, "主包");
    let resolved_manifest = snap_roots
        .resolve_existing_file(
            &pkg_abs.join(MANIFEST_NAME),
            PackagePathPurpose::ManifestReference,
        )
        .unwrap()
        .unwrap();
    let loaded_from_file = load_manifest_from_resolved_file(resolved_manifest, &pkg_abs).unwrap();
    assert_eq!(loaded_from_file.name, "主包");
    let dep_roots = TrustedPackageRoots::default();

    assert_eq!(read_module_source_snapshot(&main_abs).unwrap(), "言 7；\n");
    assert_eq!(
        read_module_source_snapshot_in(&snap_roots, &main_abs).unwrap(),
        "言 7；\n"
    );
    assert!(read_module_source_snapshot(&fs::canonicalize(&bad_utf8).unwrap()).is_err());
    assert_eq!(
        read_module_source_snapshot_in(&dep_roots, &main_abs).unwrap(),
        "言 7；\n"
    );

    assert_eq!(
        read_stable_regular_file_snapshot(&asset_abs, 1024).unwrap(),
        b"hello-asset"
    );
    assert!(read_stable_regular_file_snapshot(&asset_abs, 3).is_err());
    assert!(read_stable_regular_file_snapshot(Path::new("rel.txt"), 1024).is_err());
    assert_eq!(
        read_stable_regular_file_snapshot_in(&snap_roots, &asset_abs, 1024).unwrap(),
        b"hello-asset"
    );
    assert_eq!(
        read_stable_regular_file_snapshot_in(&dep_roots, &asset_abs, 1024).unwrap(),
        b"hello-asset"
    );

    assert!(validate_module_source_size(&main_abs, 100).is_ok());
    let size_err = validate_module_source_size(&main_abs, MODULE_SOURCE_MAX_BYTES + 1).unwrap_err();
    assert_eq!(size_err.code(), PACKAGE_MODULE_SOURCE_LIMIT_CODE);

    // ResolvedImportFile external path open & snapshot
    let ext = ResolvedImportFile::external(main_abs.clone());
    assert_eq!(ext.path(), main_abs.as_path());
    let opened = ext.open().unwrap();
    assert_eq!(
        read_resolved_module_source_snapshot(opened).unwrap(),
        "言 7；\n"
    );

    let ext_bin = ResolvedImportFile::external(asset_abs.clone());
    let opened_bin = ext_bin.open().unwrap();
    assert_eq!(
        read_resolved_regular_file_snapshot(opened_bin, 1024, "资产").unwrap(),
        b"hello-asset"
    );

    // Discovery + capability-scoped resolution
    let (graph, caps) = resolve_graph_with_capabilities(&loaded, true).unwrap();
    assert!(graph.root_dependencies.contains_key("辅助"));
    let mut dest_roots = TrustedPackageRoots::default();
    caps.extend(&mut dest_roots).unwrap();
    assert!(!caps.roots().is_empty());

    let scoped = resolve_dependency_scoped(Some(&pkg), &pkg, "辅助").unwrap();
    assert_eq!(scoped.locked.name, "辅助");
    let (scoped2, caps2) =
        resolve_dependency_scoped_with_capabilities(Some(&pkg), &pkg, "辅助").unwrap();
    assert_eq!(scoped2.locked.name, "辅助");
    assert!(!caps2.roots().is_empty());

    let locked_count = with_locked_resolution_capabilities(&loaded, true, |g, c| {
        assert!(!c.roots().is_empty());
        Ok::<_, ManifestError>(g.packages.len())
    })
    .unwrap();
    assert_eq!(locked_count, 1);

    // Checksums & file collection helpers
    let sum = tree_checksum(&dep).unwrap();
    assert!(tree_checksum_matches(&dep, &sum).unwrap());
    assert!(
        !tree_checksum_matches(
            &dep,
            "0000000000000000000000000000000000000000000000000000000000000000"
        )
        .unwrap()
    );
    let leg = legacy_tree_checksum(&dep, "\\").unwrap();
    assert_eq!(leg.len(), 64);
    assert!(tree_checksum_matches(&dep, &leg).unwrap());
    let mut collected = Vec::new();
    collect_files(&dep, &dep, &mut collected).unwrap();
    assert!(!collected.is_empty());
    assert_eq!(file_checksum(&asset_abs).unwrap().len(), 64);

    // Pack validation error paths: missing entry, missing export, missing resource, output conflict
    let broken = root.join("broken");
    write(
        &broken.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"残缺包\"\n版本 = \"1.0.0\"\n入口 = \"src/不存在.yx\"\n",
    );
    let broken_m = load(broken.join(MANIFEST_NAME)).unwrap();
    assert!(pack_package(&broken_m, root.join("broken.yxp")).is_err());

    let bad_export = root.join("bad_export");
    write(
        &bad_export.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"坏导出\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[导出]\n坏项 = \"src/无.yx\"\n",
    );
    write(&bad_export.join("src/主.yx"), "言 1；\n");
    let bad_export_m = load(bad_export.join(MANIFEST_NAME)).unwrap();
    assert!(pack_package(&bad_export_m, root.join("bad_export.yxp")).is_err());

    let bad_res = root.join("bad_res");
    write(
        &bad_res.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"坏资源\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[资源]\n目录 = [\"不存在目录\"]\n",
    );
    write(&bad_res.join("src/主.yx"), "言 1；\n");
    let bad_res_m = load(bad_res.join(MANIFEST_NAME)).unwrap();
    assert!(pack_package(&bad_res_m, root.join("bad_res.yxp")).is_err());

    // Normalize pack relative path & absolute_normalized helpers
    assert_eq!(
        normalize_pack_relative_path(Path::new("./src/主.yx")),
        Some(PathBuf::from("src/主.yx"))
    );
    assert_eq!(normalize_pack_relative_path(Path::new("../escape")), None);
    assert_eq!(normalize_pack_relative_path(Path::new("/abs/path")), None);
    assert_eq!(
        normalize_pack_relative_path(Path::new("")),
        Some(PathBuf::new())
    );
    assert!(
        absolute_normalized(Path::new("a/./b/../c"))
            .unwrap()
            .ends_with("a/c")
    );

    // Pack valid package with resources and exports succeeds
    let clean_pkg = root.join("clean");
    write(
        &clean_pkg.join(MANIFEST_NAME),
        "[包]\n格式 = 2\n名称 = \"完整包\"\n版本 = \"1.0.0\"\n入口 = \"src/主.yx\"\n\n[导出]\n默认 = \"src/主.yx\"\n\n[资源]\n目录 = [\"assets\"]\n",
    );
    write(&clean_pkg.join("src/主.yx"), "公 定 标：数 为 1；\n");
    write(&clean_pkg.join("assets/info.txt"), "ok");
    let clean_m = load(clean_pkg.join(MANIFEST_NAME)).unwrap();
    let packed = pack_package(&clean_m, root.join("clean-1.0.0.yxp")).unwrap();
    assert!(packed.entries >= 3);
    // Reject packing over an existing source file inside the package
    assert!(pack_package(&clean_m, clean_pkg.join("src/主.yx")).is_err());
    // Reject empty output path
    assert!(pack_package(&clean_m, Path::new("")).is_err());

    fs::remove_dir_all(&root).ok();
}
