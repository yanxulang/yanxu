use super::*;

#[test]
fn application_nested_inside_a_path_dependency_uses_its_root_edges() {
    let parent = temp("nested-application-parent");
    let application = parent.join("examples/应用");
    write(
        &parent.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='父库'\n版本='1.0.0'\n入口='src/库.yx'\n[导出]\n默认='src/库.yx'\n",
    );
    write(&parent.join("src/库.yx"), "公 定 值：数 为 42；\n");
    write(
        &application.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='应用'\n版本='0.1.0'\n入口='主.yx'\n[依赖]\n父={包='父库',路径='../..',版='^1'}\n",
    );
    write(&application.join("主.yx"), "引「包:父」为 父；\n");

    let manifest = load(application.join(MANIFEST_NAME)).unwrap();
    ensure_lock(&manifest, false).unwrap();
    let dependency = resolve_dependency_scoped(Some(&application), &application, "父").unwrap();
    assert!(dependency.entry.ends_with("src/库.yx"));
    assert_eq!(
        fs::read_to_string(&dependency.entry).unwrap(),
        "公 定 值：数 为 42；\n"
    );
    fs::remove_dir_all(parent).ok();
}

#[test]
fn selects_highest_matching_local_registry_version() {
    let root = temp("registry");
    for version in ["1.0.0", "1.5.0", "2.0.0"] {
        let package = root.join("索引").join("文字").join(version);
        write(
            &package.join(MANIFEST_NAME),
            &format!("[包]\n名='文字'\n版='{version}'\n入口='主.yx'\n"),
        );
        write(&package.join("主.yx"), "公 定 名：文 为「文字」；\n");
    }
    let selected = select_registry_version(
        &root.join("索引/文字"),
        &VersionReq::parse("^1").unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(selected, Version::new(1, 5, 0));
    fs::remove_dir_all(root).ok();
}

#[test]
fn local_registry_metadata_skips_yanked_versions_unless_already_locked() {
    let root = temp("local-registry-yanked");
    let package_root = root.join("索引/文字");
    for version in ["1.0.0", "1.1.0"] {
        let package = package_root.join(version);
        write(
            &package.join(MANIFEST_NAME),
            &format!("[包]\n名='文字'\n版='{version}'\n入口='主.yx'\n"),
        );
        write(&package.join("主.yx"), "公 定 名：文 为「文字」；\n");
    }
    write(
        &package_root.join("index.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "versions": [
                {
                    "version": "1.0.0",
                    "url": "file:///tmp/文字-1.0.0.tar.gz",
                    "checksum": "a".repeat(64),
                    "yanked": false
                },
                {
                    "version": "1.1.0",
                    "url": "file:///tmp/文字-1.1.0.tar.gz",
                    "checksum": "b".repeat(64),
                    "yanked": true
                }
            ]
        }))
        .unwrap(),
    );

    let selected = select_registry_version(&package_root, &VersionReq::STAR, None).unwrap();
    assert_eq!(selected, Version::new(1, 0, 0));
    let locked = Version::new(1, 1, 0);
    assert_eq!(
        select_registry_version(&package_root, &VersionReq::STAR, Some(&locked)).unwrap(),
        locked
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn reads_explicit_registry_security_metadata_without_network_access() {
    let root = temp("registry-audit-metadata");
    let registry = root.join("索引");
    write(
        &registry.join("示例/index.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "versions": [
                {
                    "version": "1.2.3",
                    "url": "https://packages.example.invalid/示例-1.2.3.tar.gz",
                    "checksum": "a".repeat(64),
                    "yanked": true,
                    "vulnerabilities": [
                        {
                            "id": "YXSA-2026-0001",
                            "severity": "high",
                            "summary": "示例漏洞",
                            "url": "https://security.example.invalid/YXSA-2026-0001"
                        },
                        {
                            "id": "YXSA-2026-0000",
                            "severity": "low",
                            "summary": "已撤回记录",
                            "withdrawn": true
                        }
                    ]
                },
                {
                    "version": "1.2.4",
                    "url": "https://packages.example.invalid/示例-1.2.4.tar.gz",
                    "checksum": "B".repeat(64)
                }
            ]
        }))
        .unwrap(),
    );

    let metadata = registry_release_metadata(
        registry.to_str().unwrap(),
        "示例",
        &Version::new(1, 2, 3),
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(metadata.yanked, Some(true));
    assert_eq!(metadata.checksum, "a".repeat(64));
    let vulnerabilities = metadata.vulnerabilities.unwrap();
    assert_eq!(vulnerabilities.len(), 2);
    assert_eq!(vulnerabilities[0].id, "YXSA-2026-0001");
    assert!(vulnerabilities[1].withdrawn);
    let unspecified = registry_release_metadata(
        registry.to_str().unwrap(),
        "示例",
        &Version::new(1, 2, 4),
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(unspecified.yanked, None);
    assert_eq!(unspecified.vulnerabilities, None);
    assert!(valid_sha256(&unspecified.checksum));
    assert!(
        registry_release_metadata(
            registry.to_str().unwrap(),
            "示例",
            &Version::new(9, 9, 9),
            true,
        )
        .unwrap()
        .is_none()
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn registry_indexes_reject_ambiguous_and_unbounded_metadata() {
    let root = temp("registry-index-validation");
    let path = root.join("index.json");
    let checksum = "a".repeat(64);

    write(
        &path,
        &format!(
            r#"{{"versions":[{{"version":"1.0.0","url":"https://example.invalid/package.tar.gz","checksum":"{checksum}","yanked":false,"yanked":true}}]}}"#
        ),
    );
    let duplicate_key = read_registry_index(&path).unwrap_err();
    assert!(duplicate_key.message.contains("JSON 对象键重复：yanked"));

    let release = format!(
        r#"{{"version":"1.0.0","url":"https://example.invalid/package.tar.gz","checksum":"{checksum}"}}"#
    );
    write(&path, &format!(r#"{{"versions":[{release},{release}]}}"#));
    let duplicate_version = read_registry_index(&path).unwrap_err();
    assert!(duplicate_version.message.contains("索引版本重复：1.0.0"));

    write(
        &path,
        &format!(
            r#"{{"versions":[{{"version":"not-semver","url":"https://example.invalid/package.tar.gz","checksum":"{checksum}"}}]}}"#
        ),
    );
    let invalid_version = read_registry_index(&path).unwrap_err();
    assert!(invalid_version.message.contains("索引版本“not-semver”无效"));

    let oversized_id = "x".repeat(REGISTRY_VULNERABILITY_ID_MAX_BYTES + 1);
    write(
        &path,
        &format!(
            r#"{{"versions":[{{"version":"1.0.0","url":"https://example.invalid/package.tar.gz","checksum":"{checksum}","vulnerabilities":[{{"id":"{oversized_id}","severity":"high","summary":"test"}}]}}]}}"#
        ),
    );
    let oversized = read_registry_index(&path).unwrap_err();
    assert!(oversized.message.contains("漏洞元数据过长"));

    fs::remove_dir_all(root).ok();
}

#[test]
fn new_registry_resolution_skips_yanked_versions_but_locks_remain_reproducible() {
    let release = |version: &str, yanked| RegistryRelease {
        version: version.into(),
        url: format!("https://example.invalid/{version}.tar.gz"),
        checksum: "a".repeat(64),
        yanked,
        vulnerabilities: Some(Vec::new()),
    };
    let releases = vec![release("1.0.0", Some(false)), release("1.1.0", Some(true))];

    let (selected, _) =
        select_remote_registry_release(releases.clone(), &VersionReq::STAR, None).unwrap();
    assert_eq!(selected, Version::new(1, 0, 0));

    let locked = Version::new(1, 1, 0);
    let (selected, metadata) =
        select_remote_registry_release(releases, &VersionReq::STAR, Some(&locked)).unwrap();
    assert_eq!(selected, locked);
    assert_eq!(metadata.yanked, Some(true));

    assert!(
        select_remote_registry_release(
            vec![release("2.0.0", Some(true))],
            &VersionReq::STAR,
            None,
        )
        .is_none()
    );
}

#[test]
fn rejects_insecure_remote_sources_before_network_access() {
    assert!(!secure_git_source("--upload-pack=/tmp/command"));
    assert!(!secure_git_source(
        "https://example.invalid/package.git\nnext"
    ));
    assert!(secure_git_source("https://example.invalid/package.git"));
    assert!(secure_git_source("git@example.invalid:group/package.git"));

    #[cfg(unix)]
    {
        let unique = format!("yanxu-insecure-source-{}", std::process::id());
        let local_shape = Path::new("http:").join(&unique).join("package.git");
        fs::create_dir_all(&local_shape).unwrap();
        let disguised = format!("http://{unique}/package.git");
        assert!(Path::new(&disguised).exists());
        assert!(!secure_git_source(&disguised));
        fs::remove_dir_all(Path::new("http:").join(unique)).unwrap();
        fs::remove_dir("http:").ok();
    }

    let git_error = resolve_git("http://example.invalid/package.git", "HEAD", false).unwrap_err();
    assert!(git_error.message.contains("HTTPS 或 SSH"));
    let ftp_error = resolve_git("ftp://example.invalid/package.git", "HEAD", false).unwrap_err();
    assert!(ftp_error.message.contains("HTTPS 或 SSH"));

    let registry_error = resolve_registry(
        "示例",
        &VersionReq::STAR,
        "http://packages.example.invalid/v1",
        None,
        None,
        false,
    )
    .unwrap_err();
    assert!(registry_error.message.contains("索引须使用 HTTPS"));

    let metadata_error = registry_release_metadata(
        "http://packages.example.invalid/v1",
        "示例",
        &Version::new(1, 0, 0),
        true,
    )
    .unwrap_err();
    assert!(metadata_error.message.contains("索引须使用 HTTPS"));
}

#[test]
fn source_url_policy_rejects_embedded_credentials_without_hiding_safe_sources() {
    for source in [
        "https://example.invalid/group/package.git",
        "ssh://example.invalid/group/package.git",
        "ssh://git@example.invalid/group/package.git",
        "git+ssh://git@example.invalid/group/package.git",
        "git@example.invalid:group/package.git",
        "https://example.invalid/group/package.git?ref=stable&channel=release",
    ] {
        assert!(
            validate_source_url_security(source).is_ok(),
            "safe source was rejected: {source}"
        );
        assert_eq!(safe_source_value_for_display(source), source);
    }
    assert!(secure_git_source(
        "https://example.invalid/group/package.git"
    ));
    assert!(secure_git_source("ssh://example.invalid/group/package.git"));
    assert!(secure_git_source(
        "ssh://git@example.invalid/group/package.git"
    ));
    assert!(secure_git_source(
        "git+ssh://git@example.invalid/group/package.git"
    ));
    assert!(secure_git_source("git@example.invalid:group/package.git"));

    let marker = "never-print-this-value";
    for source in [
        format!("https://user:{marker}@example.invalid/package.git"),
        "https://user@example.invalid/package.git".into(),
        format!("ssh://git:{marker}@example.invalid/package.git"),
        format!("https://example.invalid/package.git#fragment-{marker}"),
        format!("https://example.invalid/package.git?access_token={marker}"),
        format!("https://example.invalid/package.git?%61ccess_%74oken={marker}"),
        format!("git@example.invalid:group/package.git?api-key={marker}"),
    ] {
        assert_eq!(
            validate_source_url_security(&source),
            Err(SOURCE_SECURITY_ERROR),
            "unsafe source was accepted"
        );
        let displayed = safe_source_value_for_display(&source);
        assert!(
            !displayed.contains(marker),
            "source value leaked: {displayed}"
        );
        assert_eq!(displayed, "<已隐藏的不安全来源>");
    }
}

#[test]
fn source_policy_rejects_encoded_confusable_and_malformed_secret_shapes() {
    let marker = "source-policy-value-must-not-appear";
    let unsafe_sources = [
        format!("plain?access_token={marker}"),
        format!("plain?authorization_code={marker}"),
        format!("plain?x-sig={marker}"),
        format!("plain?ref=stable;access_token={marker}"),
        format!("plain?ref=stable%26access_token={marker}"),
        format!("plain?ref=stable%3Baccess_token={marker}"),
        format!("plain?%2561ccess_%2574oken={marker}"),
        format!("plain?%252561ccess_%252574oken={marker}"),
        format!("plain?%25252561ccess_%25252574oken={marker}"),
        format!("plain?ａｃｃｅｓｓ＿ｔｏｋｅｎ={marker}"),
        format!("plain?sеcret={marker}"),
        format!("plain?ref=%2&value={marker}"),
        format!("https:user:{marker}@example.invalid/package.git"),
        format!("user:{marker}@example.invalid:group/package.git"),
        format!("git@example.invalid@mirror.invalid:group/{marker}.git"),
        format!("ssh://deploy%3Auser@example.invalid/group/{marker}.git"),
        format!("git@bad;host.invalid:group/{marker}.git"),
    ];
    for source in unsafe_sources {
        assert_eq!(
            validate_source_url_security(&source),
            Err(SOURCE_SECURITY_ERROR),
            "unsafe source was accepted"
        );
        let displayed = safe_source_value_for_display(&source);
        assert!(!displayed.contains(marker), "source leaked: {displayed}");
    }

    let too_many_fields = format!(
        "plain?{}",
        (0..=SOURCE_QUERY_MAX_FIELDS)
            .map(|index| format!("field{index}=value"))
            .collect::<Vec<_>>()
            .join("&")
    );
    assert_eq!(
        validate_source_url_security(&too_many_fields),
        Err(SOURCE_SECURITY_ERROR)
    );
    assert_eq!(
        validate_source_url_security(&"x".repeat(SOURCE_VALUE_MAX_BYTES + 1)),
        Err(SOURCE_SECURITY_ERROR)
    );
    for source in [
        "plain?ref=stable;channel=release",
        "https://example.invalid/package.git?ref=stable&channel=release",
        "ssh://deploy-user@example.invalid/group/package.git",
        "deploy_user@example.invalid:group/package.git?ref=stable",
    ] {
        assert!(validate_source_url_security(source).is_ok(), "{source}");
    }
}

#[test]
fn typed_source_policies_keep_safe_transports_and_local_hash_paths() {
    for source in [
        "https://example.invalid/group/package.git",
        "ssh://git@example.invalid/group/package.git",
        "ssh://deploy-user@example.invalid/group/package.git",
        "git@example.invalid:group/package.git",
        "deploy_user@example.invalid:group/package.git",
    ] {
        assert!(validate_git_source_security(source).is_ok(), "{source}");
        assert_eq!(safe_git_source_value_for_display(source), source);
    }
    for source in [
        "http://example.invalid/package.git",
        "ftp://example.invalid/package.git",
        "git://example.invalid/package.git",
        "ssh://user:password@example.invalid/package.git",
        "user:password@example.invalid:group/package.git",
        "git@example.invalid@mirror.invalid:group/package.git",
    ] {
        assert!(validate_git_source_security(source).is_err(), "{source}");
        assert_eq!(
            safe_git_source_value_for_display(source),
            HIDDEN_SOURCE_VALUE
        );
    }

    assert!(validate_registry_source_security("https://packages.example.invalid/v1").is_ok());
    assert!(validate_artifact_source_security("../archives/package.yxp#snapshot").is_ok());
    assert!(validate_advisory_source_security("https://security.example.invalid/YXSA-1").is_ok());
    for source in [
        "http://packages.example.invalid/v1",
        "ftp://packages.example.invalid/v1",
        "ssh://git@example.invalid/index",
    ] {
        assert!(
            validate_registry_source_security(source).is_err(),
            "{source}"
        );
    }
    for source in [
        "http://security.example.invalid/YXSA-1",
        "file:///tmp/YXSA-1",
        "../advisories/YXSA-1",
    ] {
        assert!(
            validate_advisory_source_security(source).is_err(),
            "{source}"
        );
    }
    for revision in [
        "+refs/heads/main",
        "refs/heads/main:refs/replace/0123456789abcdef0123456789abcdef01234567",
        "refs/heads/*",
    ] {
        assert_eq!(
            validate_git_revision_security(revision),
            Err(GIT_REVISION_ERROR),
            "Git refspec was accepted: {revision}"
        );
    }

    assert!(validate_local_source_path_text("../dependency#snapshot").is_ok());
    assert!(validate_local_source_path_text("../dependency?ref=stable").is_ok());
    for source in [
        "",
        "git:https://example.invalid/package.git",
        "git@example.invalid:group/package.git",
        "https://example.invalid/package.git",
        "https%3A%2F%2Fuser%3Ahidden%40example.invalid%2Fpackage.git",
        "git%40example.invalid%3Agroup%2Fpackage.git",
        "../dependency?access_token=hidden",
        "../dependency\nnext",
    ] {
        assert!(validate_local_source_path_text(source).is_err(), "{source}");
    }
    assert_eq!(
        safe_local_source_path_for_display(Path::new("../dependency#snapshot")),
        "../dependency#snapshot"
    );
}

#[test]
fn lock_source_dispatch_is_exact_bounded_and_redacted() {
    for source in [
        "path:../dependency#snapshot",
        "git:https://example.invalid/package.git?ref=stable",
        "git:ssh://git@example.invalid/group/package.git",
        "registry:https://packages.example.invalid/v1?channel=stable",
    ] {
        assert!(
            validate_locked_dependency_source(source).is_ok(),
            "{source}"
        );
        assert_eq!(safe_dependency_source_for_display(source), source);
    }

    let marker = "lock-source-value-must-not-appear";
    for source in [
        "path:".to_owned(),
        format!("path:https://user:{marker}@example.invalid/package.git"),
        format!("path:git@example.invalid:group/{marker}.git"),
        format!("git:plain?authorization_code={marker}"),
        format!("registry:https://packages.example.invalid/v1?x-sig={marker}"),
        format!("gitx:https://example.invalid/{marker}.git"),
        format!("path:../dependency\n{marker}"),
    ] {
        assert!(validate_locked_dependency_source(&source).is_err());
        let displayed = safe_dependency_source_for_display(&source);
        assert!(
            !displayed.contains(marker),
            "lock source leaked: {displayed}"
        );
    }
    assert_eq!(
        safe_dependency_source_for_display("path:https://user:hidden@example.invalid/repo"),
        format!("path:{HIDDEN_SOURCE_VALUE}")
    );

    let unsafe_revision = format!("HEAD?access_token={marker}");
    assert!(validate_git_revision_security(&unsafe_revision).is_err());
    assert!(!safe_git_revision_for_display(&unsafe_revision).contains(marker));
}

#[test]
fn vendor_rejects_nested_network_sources_before_writing() {
    let root = temp("unsafe-vendor-source");
    let destination = root.join("vendor");
    let marker = "vendor-source-value-must-not-appear";
    let dependency = ResolvedDependency {
        locked: LockedPackage {
            id: "fixture@1.0.0".into(),
            name: "fixture".into(),
            version: "1.0.0".into(),
            source: format!("path:https://user:{marker}@example.invalid/package.git"),
            revision: None,
            checksum: "a".repeat(64),
            entry: "main.yx".into(),
            dependencies: BTreeMap::new(),
            exports: BTreeMap::new(),
            target: current_target(),
            native: None,
            minimum_yanxu: None,
        },
        root: root.join("dependency"),
        entry: root.join("dependency/main.yx"),
    };
    let graph = ResolutionGraph {
        root_dependencies: BTreeMap::from([("fixture".into(), "fixture@1.0.0".into())]),
        root_dev_dependencies: BTreeMap::new(),
        packages: BTreeMap::from([("fixture@1.0.0".into(), dependency)]),
        target: current_target(),
    };
    let error = vendor_dependencies(&graph, &destination)
        .unwrap_err()
        .to_string();
    assert!(!error.contains(marker), "{error}");
    assert!(!destination.exists());
    fs::remove_dir_all(root).ok();
}

#[cfg(any(unix, windows))]
#[test]
fn external_command_failures_do_not_echo_stderr() {
    let marker = "external-stderr-value-must-not-appear";
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("printf '{marker}\\nsecond-line' >&2; exit 17"));
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("cmd");
        command
            .arg("/C")
            .arg(format!("echo {marker} 1>&2 & exit /B 17"));
        command
    };
    let error = run_command(&mut command, Path::new("external-command"), "执行外部命令")
        .unwrap_err()
        .to_string();
    assert!(!error.contains(marker), "{error}");
    assert!(!error.chars().any(char::is_control), "{error:?}");
    assert!(error.contains("退出码 17"), "{error}");
}

#[cfg(any(unix, windows))]
#[test]
fn subprocess_timeout_reaps_descendants() {
    const ROLE: &str = "YANXU_SUBPROCESS_TIMEOUT_TEST_ROLE";
    const ROOT: &str = "YANXU_SUBPROCESS_TIMEOUT_TEST_ROOT";
    const TEST: &str = "package::tests::security_git::subprocess_timeout_reaps_descendants";
    if let Some(role) = std::env::var_os(ROLE) {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        if role == "leaf" {
            publish_test_process_id(&root, "leaf.pid");
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let mut leaf = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(ROLE, "leaf")
            .env(ROOT, &root)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !root.join("leaf.pid").exists() {
            if std::time::Instant::now() >= deadline {
                leaf.kill().ok();
                leaf.wait().ok();
                panic!("后代测试进程未能启动");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_secs(30));
        leaf.kill().ok();
        leaf.wait().ok();
        return;
    }

    let root = temp("subprocess-timeout-tree");
    fs::create_dir_all(&root).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, "controller")
        .env(ROOT, &root);
    let error = bounded_command_output(
        &mut command,
        &root,
        "测试进程树超时",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::from_secs(3),
            stdout_bytes: 64 * 1024,
            stderr_bytes: 64 * 1024,
            disk: None,
            cancellation: None,
        },
    )
    .unwrap_err();
    assert!(
        error.message.contains("PACKAGE_SUBPROCESS_TIMEOUT"),
        "{error}"
    );
    let process_id = fs::read_to_string(root.join("leaf.pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while test_process_is_running(process_id) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!test_process_is_running(process_id), "后代测试进程仍在运行");
    fs::remove_dir_all(root).ok();
}

#[cfg(any(unix, windows))]
#[test]
fn subprocess_parent_death_reaps_the_running_tree() {
    const ROLE: &str = "YANXU_SUBPROCESS_PARENT_DEATH_TEST_ROLE";
    const ROOT: &str = "YANXU_SUBPROCESS_PARENT_DEATH_TEST_ROOT";
    const TEST: &str =
        "package::tests::security_git::subprocess_parent_death_reaps_the_running_tree";
    if let Some(role) = std::env::var_os(ROLE) {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        if role == "leaf" {
            publish_test_process_id(&root, "leaf.pid");
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(ROLE, "leaf")
            .env(ROOT, &root);
        let _ = bounded_command_output(
            &mut command,
            &root,
            "测试父进程取消",
            "测试命令",
            subprocess::CommandBudget {
                timeout: Duration::from_secs(30),
                stdout_bytes: 64 * 1024,
                stderr_bytes: 64 * 1024,
                disk: None,
                cancellation: None,
            },
        );
        return;
    }

    let root = temp("subprocess-parent-death");
    fs::create_dir_all(&root).unwrap();
    let mut controller = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, "controller")
        .env(ROOT, &root)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !root.join("leaf.pid").exists() {
        if let Some(status) = controller.try_wait().unwrap() {
            panic!("父进程取消测试控制进程提前退出：{status}");
        }
        if std::time::Instant::now() >= deadline {
            controller.kill().ok();
            controller.wait().ok();
            panic!("父进程取消测试子进程未能启动");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let process_id = fs::read_to_string(root.join("leaf.pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    controller.kill().unwrap();
    controller.wait().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while test_process_is_running(process_id) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !test_process_is_running(process_id),
        "父进程退出后测试进程树仍在运行"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(any(unix, windows))]
#[test]
fn subprocess_output_is_bounded_while_running() {
    const CHILD: &str = "YANXU_SUBPROCESS_OUTPUT_TEST_CHILD";
    const TEST: &str = "package::tests::security_git::subprocess_output_is_bounded_while_running";
    if let Some(stream) = std::env::var_os(CHILD) {
        let bytes = [b'x'; 8 * 1024];
        if stream == "stdout" {
            let mut stdout = io::stdout().lock();
            while stdout.write_all(&bytes).is_ok() {}
        } else {
            let mut stderr = io::stderr().lock();
            while stderr.write_all(&bytes).is_ok() {}
        }
        return;
    }

    #[cfg(unix)]
    let (mut exact, exact_bytes, exact_timeout, exact_root) = {
        let bytes = 128 * 1024;
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(
                "dd if=/dev/zero bs=\"$1\" count=1 2>/dev/null; \
                 dd if=/dev/zero bs=\"$2\" count=1 1>&2 2>/dev/null",
            )
            .arg("bounded-stream-fixture")
            .arg(bytes.to_string())
            .arg(bytes.to_string());
        (command, bytes, Duration::from_secs(5), None::<PathBuf>)
    };
    #[cfg(windows)]
    let (mut exact, exact_bytes, exact_timeout, exact_root) = {
        let bytes = 4 * 1024;
        let root = temp("subprocess-output-exact");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("stdout.bin"), vec![b'x'; bytes]).unwrap();
        fs::write(root.join("stderr.bin"), vec![b'y'; bytes]).unwrap();
        let mut command = Command::new("cmd");
        command
            .args(["/D", "/Q", "/C"])
            .arg("type stdout.bin & type stderr.bin 1>&2")
            .current_dir(&root);
        (command, bytes, Duration::from_secs(15), Some(root))
    };
    let exact = bounded_command_output(
        &mut exact,
        Path::new("bounded-output"),
        "测试输出预算精确边界",
        "测试命令",
        subprocess::CommandBudget {
            timeout: exact_timeout,
            stdout_bytes: exact_bytes,
            stderr_bytes: exact_bytes,
            disk: None,
            cancellation: None,
        },
    );
    if let Some(root) = exact_root {
        fs::remove_dir_all(root).unwrap();
    }
    let exact = exact.unwrap();
    assert!(exact.status.success());
    assert_eq!(exact.stdout.len(), exact_bytes);

    for (stream, expected) in [("stdout", "标准输出"), ("stderr", "标准错误")] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, stream);
        let started = std::time::Instant::now();
        let error = bounded_command_output(
            &mut command,
            Path::new("bounded-output"),
            "测试输出预算",
            "测试命令",
            subprocess::CommandBudget {
                timeout: Duration::from_secs(5),
                stdout_bytes: 1_024,
                stderr_bytes: 1_024,
                disk: None,
                cancellation: None,
            },
        )
        .unwrap_err();
        assert!(
            error.message.contains("PACKAGE_SUBPROCESS_OUTPUT_LIMIT"),
            "{error}"
        );
        assert!(error.message.contains(expected), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}

#[cfg(any(unix, windows))]
#[test]
fn subprocess_cancellation_stops_and_reaps_the_process() {
    const CHILD: &str = "YANXU_SUBPROCESS_CANCEL_TEST_CHILD";
    const ROOT: &str = "YANXU_SUBPROCESS_CANCEL_TEST_ROOT";
    const TEST: &str =
        "package::tests::security_git::subprocess_cancellation_stops_and_reaps_the_process";
    if std::env::var_os(CHILD).is_some() {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        publish_test_process_id(&root, "child.pid");
        std::thread::sleep(Duration::from_secs(30));
        return;
    }

    let root = temp("subprocess-cancellation");
    fs::create_dir_all(&root).unwrap();
    let already_cancelled = std::sync::atomic::AtomicBool::new(true);
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env(ROOT, &root);
    let error = bounded_command_output(
        &mut command,
        Path::new("pre-cancelled-command"),
        "测试调用前取消",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::from_secs(5),
            stdout_bytes: 1_024,
            stderr_bytes: 1_024,
            disk: None,
            cancellation: Some(&already_cancelled),
        },
    )
    .unwrap_err();
    assert!(
        error.message.contains("PACKAGE_SUBPROCESS_CANCELLED"),
        "{error}"
    );
    assert!(!root.join("child.pid").exists());

    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env(ROOT, &root);
    let error = bounded_command_output(
        &mut command,
        Path::new("expired-command"),
        "测试调用前超时",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::ZERO,
            stdout_bytes: 1_024,
            stderr_bytes: 1_024,
            disk: None,
            cancellation: None,
        },
    )
    .unwrap_err();
    assert!(
        error.message.contains("PACKAGE_SUBPROCESS_TIMEOUT"),
        "{error}"
    );
    assert!(!root.join("child.pid").exists());

    let cancellation = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let trigger = cancellation.clone();
    let trigger_root = root.clone();
    let trigger = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !trigger_root.join("child.pid").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        trigger.store(true, Ordering::Release);
    });
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env(ROOT, &root);
    let started = std::time::Instant::now();
    let error = bounded_command_output(
        &mut command,
        Path::new("cancelled-command"),
        "测试取消",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::from_secs(5),
            stdout_bytes: 1_024,
            stderr_bytes: 1_024,
            disk: None,
            cancellation: Some(cancellation.as_ref()),
        },
    )
    .unwrap_err();
    trigger.join().unwrap();
    assert!(
        error.message.contains("PACKAGE_SUBPROCESS_CANCELLED"),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    let process_id = fs::read_to_string(root.join("child.pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(
        !test_process_is_running(process_id),
        "取消后的测试进程仍在运行"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(any(unix, windows))]
#[test]
fn subprocess_disk_budget_aborts_and_temporary_directory_is_removed() {
    const CHILD: &str = "YANXU_SUBPROCESS_DISK_TEST_CHILD";
    const ROOT: &str = "YANXU_SUBPROCESS_DISK_TEST_ROOT";
    const TEST: &str = "package::tests::security_git::subprocess_disk_budget_aborts_and_temporary_directory_is_removed";
    if let Some(mode) = std::env::var_os(CHILD) {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        if mode == "boundary" {
            fs::File::create(root.join("boundary"))
                .unwrap()
                .set_len(32 * 1024)
                .unwrap();
            return;
        }
        let bytes = [b'd'; 8 * 1024];
        for index in 0_u64.. {
            if fs::write(root.join(format!("block-{index}")), bytes).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        return;
    }

    let root = temp("subprocess-disk-budget");
    fs::create_dir_all(&root).unwrap();
    let temporary = RegistryTemporaryDirectory::create(&root, "disk-budget").unwrap();
    let temporary_path = temporary.path().to_path_buf();
    let mut boundary = Command::new(std::env::current_exe().unwrap());
    boundary
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "boundary")
        .env(ROOT, &temporary_path);
    let output = bounded_command_output(
        &mut boundary,
        &temporary_path,
        "测试磁盘预算精确边界",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::from_secs(5),
            stdout_bytes: 64 * 1024,
            stderr_bytes: 64 * 1024,
            disk: Some(subprocess::DiskBudget {
                root: &temporary_path,
                max_bytes: 32 * 1024,
                max_entries: 32,
                max_depth: 1,
            }),
            cancellation: None,
        },
    )
    .unwrap();
    assert!(output.status.success());
    assert_eq!(
        fs::metadata(temporary_path.join("boundary")).unwrap().len(),
        32 * 1024
    );

    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "overflow")
        .env(ROOT, &temporary_path);
    let error = bounded_command_output(
        &mut command,
        &temporary_path,
        "测试磁盘预算",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::from_secs(5),
            stdout_bytes: 1_024,
            stderr_bytes: 1_024,
            disk: Some(subprocess::DiskBudget {
                root: &temporary_path,
                max_bytes: 32 * 1024,
                max_entries: 32,
                max_depth: 1,
            }),
            cancellation: None,
        },
    )
    .unwrap_err();
    assert!(
        error.message.contains("PACKAGE_SUBPROCESS_DISK_LIMIT"),
        "{error}"
    );
    assert!(error.message.contains("字节上限"), "{error}");
    drop(temporary);
    assert!(!temporary_path.exists());
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn subprocess_disk_monitor_rejects_root_replacement() {
    const CHILD: &str = "YANXU_SUBPROCESS_DISK_REPLACE_CHILD";
    const ROOT: &str = "YANXU_SUBPROCESS_DISK_REPLACE_ROOT";
    const MOVED: &str = "YANXU_SUBPROCESS_DISK_REPLACE_MOVED";
    const TEST: &str =
        "package::tests::security_git::subprocess_disk_monitor_rejects_root_replacement";
    if std::env::var_os(CHILD).is_some() {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        let moved = PathBuf::from(std::env::var_os(MOVED).unwrap());
        fs::rename(&root, &moved).unwrap();
        fs::create_dir(&root).unwrap();
        fs::File::create(moved.join("content"))
            .unwrap()
            .set_len(64 * 1024)
            .unwrap();
        std::thread::sleep(Duration::from_secs(30));
        return;
    }

    let outer = temp("subprocess-disk-root-replacement");
    let root = outer.join("monitored");
    let moved = outer.join("moved");
    fs::create_dir_all(&root).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env(ROOT, &root)
        .env(MOVED, &moved);
    let error = bounded_command_output(
        &mut command,
        &root,
        "测试磁盘根身份",
        "测试命令",
        subprocess::CommandBudget {
            timeout: Duration::from_secs(5),
            stdout_bytes: 64 * 1024,
            stderr_bytes: 64 * 1024,
            disk: Some(subprocess::DiskBudget {
                root: &root,
                max_bytes: 1024 * 1024,
                max_entries: 32,
                max_depth: 1,
            }),
            cancellation: None,
        },
    )
    .unwrap_err();
    assert!(
        error.message.contains("PACKAGE_SUBPROCESS_DISK_LIMIT"),
        "{error}"
    );
    assert!(error.message.contains("特殊文件"), "{error}");
    fs::remove_dir_all(outer).ok();
}

#[test]
fn persisted_git_object_store_enforces_total_byte_budget() {
    let root = temp("git-store-byte-budget");
    fs::create_dir_all(root.join("objects/pack")).unwrap();
    let oversized = fs::File::create(root.join("objects/pack/oversized.pack")).unwrap();
    oversized.set_len(GIT_STORE_MAX_BYTES + 1).unwrap();
    let error = validate_git_store_tree(&root).unwrap_err();
    assert!(
        error.message.contains(&GIT_STORE_MAX_BYTES.to_string()),
        "{error}"
    );
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn persisted_git_object_store_counts_allocated_blocks() {
    use std::os::unix::fs::MetadataExt as _;

    let root = temp("git-store-allocated-byte-budget");
    let pack = root.join("objects/pack");
    fs::create_dir_all(&pack).unwrap();
    fs::File::create(pack.join("sparse.pack"))
        .unwrap()
        .set_len(GIT_STORE_MAX_BYTES - 1)
        .unwrap();
    let allocated_path = pack.join("allocated.pack");
    let mut allocated = fs::File::create(&allocated_path).unwrap();
    allocated.write_all(b"x").unwrap();
    allocated.sync_all().unwrap();
    let metadata = allocated.metadata().unwrap();
    assert!(metadata.blocks().saturating_mul(512) > metadata.len());

    let error = validate_git_store_tree(&root).unwrap_err();
    assert!(
        error.message.contains(&GIT_STORE_MAX_BYTES.to_string()),
        "{error}"
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn git_operations_use_separate_hard_deadlines() {
    assert!(GIT_INSPECT_TIMEOUT < GIT_INITIALIZE_TIMEOUT);
    assert!(GIT_INITIALIZE_TIMEOUT < GIT_ARCHIVE_TIMEOUT);
    assert!(GIT_ARCHIVE_TIMEOUT < GIT_FETCH_TIMEOUT);
}

#[test]
fn git_commit_probe_distinguishes_absence_from_repository_failure() {
    let root = temp("git-commit-probe");
    fs::create_dir_all(&root).unwrap();
    run_git_fixture(&root, &["init", "--bare", "--quiet", "valid.git"]);
    let missing = "0000000000000000000000000000000000000000";
    assert!(!git_commit_exists(&root.join("valid.git"), missing).unwrap());

    let broken = root.join("broken.git");
    fs::create_dir(&broken).unwrap();
    let error = git_commit_exists(&broken, missing).unwrap_err();
    assert!(error.message.contains("检查 Git 精确提交失败"), "{error}");
    assert!(error.message.contains("退出码"), "{error}");
    fs::remove_dir_all(root).ok();
}

#[cfg(windows)]
#[test]
fn git_command_paths_remove_windows_verbatim_prefixes() {
    assert_eq!(
        git_command_path(Path::new(r"\\?\C:\缓存\objects.git")),
        PathBuf::from(r"C:\缓存\objects.git")
    );
    assert_eq!(
        git_command_path(Path::new(r"\\?\UNC\server\share\objects.git")),
        PathBuf::from(r"\\server\share\objects.git")
    );
    assert_eq!(
        git_command_path(Path::new(r"C:\缓存\objects.git")),
        PathBuf::from(r"C:\缓存\objects.git")
    );
}

#[test]
fn credential_bearing_sources_fail_before_network_cache_or_manifest_writes() {
    let marker = format!(
        "never-print-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let git_url = format!("https://user:{marker}@127.0.0.1:1/package.git");
    let git_cache = cache_root().join("git").join(short_hash(&git_url));
    fs::remove_dir_all(&git_cache).ok();
    let git_error = resolve_git(&git_url, "HEAD", false).unwrap_err();
    let git_diagnostic = git_error.to_string();
    assert!(!git_diagnostic.contains(&marker), "{git_diagnostic}");
    assert!(!git_cache.exists(), "unsafe Git source created cache state");

    let registry = format!("https://127.0.0.1:1/index?api_key={marker}");
    let registry_cache = cache_root().join("registry").join(short_hash(&registry));
    fs::remove_dir_all(&registry_cache).ok();
    let registry_error =
        resolve_registry("fixture", &VersionReq::STAR, &registry, None, None, false).unwrap_err();
    let registry_diagnostic = registry_error.to_string();
    assert!(
        !registry_diagnostic.contains(&marker),
        "{registry_diagnostic}"
    );
    assert!(
        !registry_cache.exists(),
        "unsafe registry source created cache state"
    );

    let root = temp("source-edit-fail-closed");
    let manifest_path = root.join(MANIFEST_NAME);
    write(
        &manifest_path,
        "[包]\n格式=2\n名称='fixture-app'\n版本='1.0.0'\n入口='main.yx'\n",
    );
    write(&root.join("main.yx"), "言 1；\n");
    let before = fs::read(&manifest_path).unwrap();
    let dependency = Dependency::Git {
        url: git_url,
        revision: "HEAD".into(),
        requirement: None,
    };
    let edit_error =
        edit_dependency(&manifest_path, "fixture", None, Some(&dependency), false).unwrap_err();
    let edit_diagnostic = edit_error.to_string();
    assert!(!edit_diagnostic.contains(&marker), "{edit_diagnostic}");
    assert_eq!(fs::read(&manifest_path).unwrap(), before);
    fs::remove_dir_all(root).ok();
}

#[test]
fn unsafe_manifest_and_lock_sources_fail_closed_without_echoing_values() {
    let root = temp("unsafe-persisted-source");
    let marker = "persisted-value-must-not-appear";
    let unsafe_url = format!("https://user:{marker}@example.invalid/package.git");
    let manifest_path = root.join(MANIFEST_NAME);
    write(
        &manifest_path,
        &format!(
            "[包]\n格式=2\n名称='fixture-app'\n版本='1.0.0'\n入口='main.yx'\n[依赖]\nfixture={{git={unsafe_url:?},修订='HEAD'}}\n"
        ),
    );
    write(&root.join("main.yx"), "言 1；\n");
    let manifest_error = load(&manifest_path).unwrap_err().to_string();
    assert!(!manifest_error.contains(marker), "{manifest_error}");
    assert!(!manifest_error.contains(&unsafe_url), "{manifest_error}");

    let unsafe_lock = lock_with_source(format!("git:{unsafe_url}"));
    let old_lock_path = root.join("old.lock");
    write(
        &old_lock_path,
        &toml::to_string_pretty(&unsafe_lock).unwrap(),
    );
    let read_error = read_lock(&old_lock_path).unwrap_err().to_string();
    assert!(!read_error.contains(marker), "{read_error}");
    assert!(!read_error.contains(&unsafe_url), "{read_error}");

    let new_lock_path = root.join("new.lock");
    let write_error = write_lock(&new_lock_path, &unsafe_lock)
        .unwrap_err()
        .to_string();
    assert!(!write_error.contains(marker), "{write_error}");
    assert!(!new_lock_path.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn registry_index_rejects_unsafe_artifact_and_advisory_urls_without_echoing_values() {
    let root = temp("unsafe-registry-index-source");
    let checksum = "a".repeat(64);
    let marker = "registry-value-must-not-appear";
    let artifact_url = format!("https://user:{marker}@example.invalid/package.tar.gz");
    let artifact_index = root.join("artifact.json");
    write(
        &artifact_index,
        &serde_json::to_string(&serde_json::json!({
            "versions": [{
                "version": "1.0.0",
                "url": artifact_url,
                "checksum": checksum,
            }]
        }))
        .unwrap(),
    );
    let artifact_error = read_registry_index(&artifact_index)
        .unwrap_err()
        .to_string();
    assert!(!artifact_error.contains(marker), "{artifact_error}");

    let advisory_url = format!("https://security.example.invalid/advisory?token={marker}");
    let advisory_index = root.join("advisory.json");
    write(
        &advisory_index,
        &serde_json::to_string(&serde_json::json!({
            "versions": [{
                "version": "1.0.0",
                "url": "https://example.invalid/package.tar.gz",
                "checksum": checksum,
                "vulnerabilities": [{
                    "id": "YXSA-2026-0001",
                    "severity": "high",
                    "summary": "fixture advisory",
                    "url": advisory_url,
                }]
            }]
        }))
        .unwrap(),
    );
    let advisory_error = read_registry_index(&advisory_index)
        .unwrap_err()
        .to_string();
    assert!(!advisory_error.contains(marker), "{advisory_error}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn concurrent_git_revisions_publish_distinct_immutable_generations() {
    let root = temp("git-concurrent-generations");
    let repository = root.join("repository");
    write(
        &repository.join(MANIFEST_NAME),
        "[包]\n名='并发Git包'\n版='1.0.0'\n入口='主.yx'\n",
    );
    write(&repository.join("主.yx"), "公 定 答：数 为 1；\n");
    run_git_fixture(&repository, &["init", "--quiet"]);
    run_git_fixture(
        &repository,
        &["config", "user.email", "yanxu@example.invalid"],
    );
    run_git_fixture(&repository, &["config", "user.name", "Yanxu Tests"]);
    run_git_fixture(&repository, &["add", "."]);
    run_git_fixture(&repository, &["commit", "--quiet", "-m", "first"]);
    let first_revision = git_fixture_head(&repository);
    write(&repository.join("主.yx"), "公 定 答：数 为 2；\n");
    run_git_fixture(&repository, &["add", "."]);
    run_git_fixture(&repository, &["commit", "--quiet", "-m", "second"]);
    let second_revision = git_fixture_head(&repository);
    let url = repository.to_string_lossy().into_owned();

    let threads = (0..8)
        .map(|index| {
            let url = url.clone();
            let revision = if index % 2 == 0 {
                first_revision.clone()
            } else {
                second_revision.clone()
            };
            std::thread::spawn(move || {
                let (root, exact) = resolve_git(&url, &revision, false).unwrap();
                (revision, exact, root)
            })
        })
        .collect::<Vec<_>>();
    let resolved = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    let first_roots = resolved
        .iter()
        .filter(|(requested, _, _)| requested == &first_revision)
        .map(|(_, exact, root)| {
            assert_eq!(exact, &first_revision);
            assert_eq!(
                fs::read_to_string(root.join("主.yx")).unwrap(),
                "公 定 答：数 为 1；\n"
            );
            assert!(!root.join(".git").exists());
            root
        })
        .collect::<Vec<_>>();
    let second_roots = resolved
        .iter()
        .filter(|(requested, _, _)| requested == &second_revision)
        .map(|(_, exact, root)| {
            assert_eq!(exact, &second_revision);
            assert_eq!(
                fs::read_to_string(root.join("主.yx")).unwrap(),
                "公 定 答：数 为 2；\n"
            );
            root
        })
        .collect::<Vec<_>>();
    assert!(first_roots.windows(2).all(|roots| roots[0] == roots[1]));
    assert!(second_roots.windows(2).all(|roots| roots[0] == roots[1]));
    assert_ne!(first_roots[0], second_roots[0]);
    remove_git_fixture_cache(&url);
    fs::remove_dir_all(root).ok();
}

#[test]
fn exact_file_git_revision_remains_available_offline_without_source() {
    let root = temp("git-offline-generation");
    let repository = root.join("repository");
    write(
        &repository.join(MANIFEST_NAME),
        "[包]\n名='离线Git包'\n版='1.0.0'\n入口='主.yx'\n",
    );
    write(&repository.join("主.yx"), "公 定 答：数 为 7；\n");
    run_git_fixture(&repository, &["init", "--quiet"]);
    run_git_fixture(
        &repository,
        &["config", "user.email", "yanxu@example.invalid"],
    );
    run_git_fixture(&repository, &["config", "user.name", "Yanxu Tests"]);
    run_git_fixture(&repository, &["add", "."]);
    run_git_fixture(&repository, &["commit", "--quiet", "-m", "offline"]);
    let url = url::Url::from_directory_path(&repository)
        .unwrap()
        .to_string();
    let (online_root, exact) = resolve_git(&url, "HEAD", false).unwrap();
    fs::remove_dir_all(&repository).unwrap();
    let (offline_root, offline_exact) = resolve_git(&url, &exact, true).unwrap();
    assert_eq!(offline_exact, exact);
    assert_eq!(offline_root, online_root);
    assert_eq!(
        fs::read_to_string(offline_root.join("主.yx")).unwrap(),
        "公 定 答：数 为 7；\n"
    );
    remove_git_fixture_cache(&url);
    fs::remove_dir_all(root).ok();
}

#[test]
fn git_generation_preserves_bounded_long_archive_paths() {
    let root = temp("git-long-archive-path");
    let repository = root.join("repository");
    write(
        &repository.join(MANIFEST_NAME),
        "[包]\n名='长路径Git包'\n版='1.0.0'\n入口='主.yx'\n",
    );
    write(&repository.join("主.yx"), "公 定 答：数 为 12；\n");
    write(
        &repository.join("pax_global_header"),
        "Git 全局扩展头同名资源\n",
    );
    let long_relative = PathBuf::from("甲".repeat(70))
        .join("乙".repeat(70))
        .join("深.yx");
    assert!(long_relative.as_os_str().as_encoded_bytes().len() < ARCHIVE_MAX_PATH_BYTES);
    write(&repository.join(&long_relative), "公 定 深值：数 为 13；\n");
    run_git_fixture(&repository, &["init", "--quiet"]);
    run_git_fixture(
        &repository,
        &["config", "user.email", "yanxu@example.invalid"],
    );
    run_git_fixture(&repository, &["config", "user.name", "Yanxu Tests"]);
    run_git_fixture(&repository, &["add", "."]);
    run_git_fixture(&repository, &["commit", "--quiet", "-m", "long-path"]);
    let revision = git_fixture_head(&repository);
    let url = repository.to_string_lossy().into_owned();

    let (generation, exact) = resolve_git(&url, &revision, false).unwrap();
    assert_eq!(exact, revision);
    assert_eq!(
        fs::read_to_string(generation.join(long_relative)).unwrap(),
        "公 定 深值：数 为 13；\n"
    );
    assert_eq!(
        fs::read_to_string(generation.join("pax_global_header")).unwrap(),
        "Git 全局扩展头同名资源\n"
    );

    remove_git_fixture_cache(&url);
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn damaged_git_generation_is_preserved_while_repair_is_published() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = temp("git-generation-repair");
    let repository = root.join("repository");
    write(
        &repository.join(MANIFEST_NAME),
        "[包]\n名='修复Git包'\n版='1.0.0'\n入口='主.yx'\n",
    );
    write(&repository.join("主.yx"), "公 定 答：数 为 8；\n");
    run_git_fixture(&repository, &["init", "--quiet"]);
    run_git_fixture(
        &repository,
        &["config", "user.email", "yanxu@example.invalid"],
    );
    run_git_fixture(&repository, &["config", "user.name", "Yanxu Tests"]);
    run_git_fixture(&repository, &["add", "."]);
    run_git_fixture(&repository, &["commit", "--quiet", "-m", "repair"]);
    let exact = git_fixture_head(&repository);
    let url = repository.to_string_lossy();
    let (first_root, _) = resolve_git(&url, &exact, false).unwrap();
    let first_entry = first_root.join("主.yx");
    fs::set_permissions(&first_entry, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&first_entry, "公 定 答：数 为 9；\n").unwrap();

    let (repair_root, _) = resolve_git(&url, &exact, false).unwrap();
    assert_ne!(repair_root, first_root);
    assert_eq!(
        fs::read_to_string(&first_entry).unwrap(),
        "公 定 答：数 为 9；\n"
    );
    assert_eq!(
        fs::read_to_string(repair_root.join("主.yx")).unwrap(),
        "公 定 答：数 为 8；\n"
    );
    remove_git_fixture_cache(&url);
    fs::remove_dir_all(root).ok();
}

#[test]
fn invalid_git_store_config_is_preserved_while_repair_store_is_published() {
    let root = temp("git-store-config-repair");
    let repository = root.join("repository");
    write(
        &repository.join(MANIFEST_NAME),
        "[包]\n名='配置修复包'\n版='1.0.0'\n入口='主.yx'\n",
    );
    write(&repository.join("主.yx"), "公 定 答：数 为 11；\n");
    run_git_fixture(&repository, &["init", "--quiet"]);
    run_git_fixture(
        &repository,
        &["config", "user.email", "yanxu@example.invalid"],
    );
    run_git_fixture(&repository, &["config", "user.name", "Yanxu Tests"]);
    run_git_fixture(&repository, &["add", "."]);
    run_git_fixture(&repository, &["commit", "--quiet", "-m", "fixture"]);
    let revision = git_fixture_head(&repository);
    let url = repository.to_string_lossy().into_owned();

    let (_, exact) = resolve_git(&url, &revision, false).unwrap();
    assert_eq!(exact, revision);
    let cache = git_cache_layout_root().unwrap();
    let identity = format!("{:x}", Sha256::digest(url.as_bytes()));
    let url_root = cache.join(identity);
    let store = url_root.join("objects.git");
    let replacement = store.join("refs/replace").join(&revision);
    fs::create_dir_all(replacement.parent().unwrap()).unwrap();
    fs::write(&replacement, format!("{revision}\n")).unwrap();
    let reference_error = validate_git_object_store(&store).unwrap_err();
    assert!(reference_error.message.contains("持久引用"));
    fs::remove_dir_all(store.join("refs/replace")).unwrap();

    let config_path = url_root.join("objects.git/config");
    let mut invalid_config = fs::read_to_string(&config_path).unwrap();
    invalid_config.push_str("\n[core]\n\thooksPath = ../../outside-hooks\n");
    fs::write(&config_path, &invalid_config).unwrap();

    let (repaired_root, repaired_exact) = resolve_git(&url, &revision, false).unwrap();
    assert_eq!(repaired_exact, revision);
    assert_eq!(
        fs::read_to_string(repaired_root.join("主.yx")).unwrap(),
        "公 定 答：数 为 11；\n"
    );
    assert_eq!(fs::read_to_string(&config_path).unwrap(), invalid_config);
    let repairs = fs::read_dir(&url_root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                name.starts_with("objects-repair-") && name.ends_with(".git")
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(repairs.len(), 1);
    validate_git_object_store(&repairs[0]).unwrap();

    remove_git_fixture_cache(&url);
    fs::remove_dir_all(root).ok();
}

#[cfg(unix)]
#[test]
fn git_cache_rejects_linked_lock_store_and_generation_paths() {
    use std::os::unix::fs::symlink;

    let root = temp("git-cache-links");
    let cache = root.join("cache");
    let outside = root.join("outside");
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, cache.join(".locks")).unwrap();
    let identity = "a".repeat(64);
    let lock_error = match acquire_git_cache_lock(&cache, &identity) {
        Ok(_) => panic!("linked Git cache lock was accepted"),
        Err(error) => error,
    };
    assert!(lock_error.message.contains("链接"));
    assert!(!outside.join(&identity).join(".yanxu/package.lock").exists());
    fs::remove_file(cache.join(".locks")).unwrap();

    let url_root = create_checked_cache_directory(&cache, &identity, "Git 测试缓存").unwrap();
    symlink(&outside, url_root.join("objects.git")).unwrap();
    let store_error = find_git_object_store(&url_root).unwrap_err();
    assert!(store_error.message.contains("链接"));
    fs::remove_file(url_root.join("objects.git")).unwrap();

    let trees =
        create_checked_cache_directory(&url_root, GIT_GENERATION_LAYOUT, "Git 测试树").unwrap();
    let exact = "b".repeat(40);
    symlink(&outside, trees.join(&exact)).unwrap();
    let generation_error = create_git_commit_generation_root(&url_root, &exact).unwrap_err();
    assert!(generation_error.message.contains("链接"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn git_source_is_pinned_to_an_exact_revision_and_reused_offline() {
    let root = temp("git");
    write(
        &root.join(MANIFEST_NAME),
        "[包]\n名='Git包'\n版='1.0.0'\n入口='主.yx'\n",
    );
    write(&root.join("主.yx"), "公 定 答：数 为 1；\n");
    for arguments in [
        vec!["init", "--quiet"],
        vec!["config", "user.email", "yanxu@example.invalid"],
        vec!["config", "user.name", "Yanxu Tests"],
        vec!["add", "."],
        vec!["commit", "--quiet", "-m", "initial"],
    ] {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let url = root.to_string_lossy();
    let (cache, first_revision) = resolve_git(&url, "HEAD", false).unwrap();
    assert_eq!(first_revision.len(), 40);
    let resolved = lock_local(
        "Git包",
        &cache,
        &format!("git:{url}"),
        Some(first_revision.clone()),
        None,
    )
    .unwrap();
    assert_eq!(resolved.root, fs::canonicalize(&cache).unwrap());
    assert_eq!(resolved.entry, resolved.root.join("主.yx"));
    for arguments in [vec!["branch", "channel"], vec!["tag", "v1"]] {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let (_, branch_first) = resolve_git(&url, "channel", false).unwrap();
    let (_, tag_revision) = resolve_git(&url, "v1", false).unwrap();
    assert_eq!(branch_first, first_revision);
    assert_eq!(tag_revision, first_revision);

    write(&root.join("主.yx"), "公 定 答：数 为 2；\n");
    for arguments in [vec!["add", "."], vec!["commit", "--quiet", "-m", "second"]] {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
    }

    let (_, second_revision) = resolve_git(&url, "HEAD", false).unwrap();
    assert_ne!(first_revision, second_revision);
    let status = Command::new("git")
        .args(["branch", "--force", "channel", "HEAD"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(status.success());
    let (_, branch_second) = resolve_git(&url, "channel", false).unwrap();
    let (_, stable_tag_revision) = resolve_git(&url, "v1", false).unwrap();
    assert_eq!(branch_second, second_revision);
    assert_eq!(stable_tag_revision, first_revision);
    let (_, offline_revision) = resolve_git(&url, &second_revision, true).unwrap();
    assert_eq!(second_revision, offline_revision);
    remove_git_fixture_cache(&url);
    fs::remove_dir_all(root).ok();
}
