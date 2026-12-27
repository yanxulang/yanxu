use super::archive::{extract_archive_safely, extract_archive_with_limits};
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

mod pack_snapshot;
mod registry_vendor;
mod resolution;
mod security_git;
mod unit_coverage;

pub(super) fn temp(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    #[cfg(not(target_os = "wasi"))]
    let base = std::env::temp_dir();
    #[cfg(target_os = "wasi")]
    let base = PathBuf::from("/tmp");
    base.join(format!("yanxu-{name}-{unique}"))
}

pub(super) fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub(super) fn vendor_fixture_graph(root: &Path, marker: &str) -> ResolutionGraph {
    let dependency_root = root.join(format!("dependency-{marker}"));
    write(
        &dependency_root.join(MANIFEST_NAME),
        "[包]\n格式=2\n名称='fixture'\n版本='1.0.0'\n入口='主.yx'\n",
    );
    write(
        &dependency_root.join("主.yx"),
        &format!("公 定 标记 为「{marker}」；\n"),
    );
    let checksum = tree_checksum(&dependency_root).unwrap();
    let id = "fixture@1.0.0".to_owned();
    let locked = LockedPackage {
        id: id.clone(),
        name: "fixture".into(),
        version: "1.0.0".into(),
        source: "registry:https://packages.example.invalid/v1".into(),
        revision: None,
        checksum,
        entry: "主.yx".into(),
        dependencies: BTreeMap::new(),
        exports: BTreeMap::new(),
        target: current_target(),
        native: None,
        minimum_yanxu: None,
    };
    ResolutionGraph {
        root_dependencies: BTreeMap::from([("fixture".into(), id.clone())]),
        root_dev_dependencies: BTreeMap::new(),
        packages: BTreeMap::from([(
            id,
            ResolvedDependency {
                locked,
                entry: dependency_root.join("主.yx"),
                root: dependency_root,
            },
        )]),
        target: current_target(),
    }
}

pub(super) fn vendor_tree_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(base: &Path, directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            assert!(!metadata.file_type().is_symlink());
            if metadata.is_dir() {
                visit(base, &path, files);
            } else {
                assert!(metadata.is_file());
                files.insert(
                    path.strip_prefix(base).unwrap().to_path_buf(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(root, root, &mut files);
    files
}

pub(super) fn vendor_transaction_artifacts(parent: &Path, destination_name: &str) -> Vec<PathBuf> {
    let staging_prefix = format!(".{destination_name}.staging-");
    let backup_prefix = format!(".{destination_name}.backup-");
    let mut artifacts = fs::read_dir(parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with(&staging_prefix) || name.starts_with(&backup_prefix)
        })
        .collect::<Vec<_>>();
    artifacts.sort();
    artifacts
}

pub(super) fn run_git_fixture(root: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?}");
}

pub(super) fn git_fixture_head(root: &Path) -> String {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub(super) fn make_git_fixture_cache_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        permissions.set_mode(if metadata.is_dir() { 0o700 } else { 0o600 });
    }
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions).ok();
    if metadata.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            make_git_fixture_cache_writable(&entry.path());
        }
    }
}

pub(super) fn remove_git_fixture_cache(url: &str) {
    let Ok(cache) = git_cache_layout_root() else {
        return;
    };
    let identity = git_cache_identity(url);
    let source = cache.join(&identity);
    make_git_fixture_cache_writable(&source);
    fs::remove_dir_all(source).ok();
    fs::remove_dir_all(cache.join(".locks").join(identity)).ok();
}

pub(super) fn read_dependency_entry(
    dependency: &ResolvedDependency,
    capabilities: &ResolutionCapabilities,
) -> String {
    let mut roots = TrustedPackageRoots::new();
    capabilities.extend(&mut roots).unwrap();
    let resolved = roots
        .resolve_existing_module_file(&dependency.entry)
        .unwrap()
        .expect("dependency entry belongs to the resolved generation");
    read_resolved_module_source_snapshot(resolved).unwrap()
}

pub(super) fn lock_with_source(source: impl Into<String>) -> LockFile {
    LockFile {
        lock_version: 1,
        manifest_checksum: "0".repeat(64),
        target: current_target(),
        generator: package_core_version(),
        root_dependencies: BTreeMap::from([("fixture".into(), "fixture@1.0.0".into())]),
        root_dev_dependencies: BTreeMap::new(),
        packages: vec![LockedPackage {
            id: "fixture@1.0.0".into(),
            name: "fixture".into(),
            version: "1.0.0".into(),
            source: source.into(),
            revision: Some("0".repeat(40)),
            checksum: "0".repeat(64),
            entry: "main.yx".into(),
            dependencies: BTreeMap::new(),
            exports: BTreeMap::new(),
            target: current_target(),
            native: None,
            minimum_yanxu: None,
        }],
    }
}

pub(super) fn write_native_package(root: &Path, name: &str) {
    let bytes = b"native permission fixture";
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("backend.bin"), bytes).unwrap();
    fs::write(root.join("主.yx"), "公 定 ABI：数 为 2；\n").unwrap();
    let checksum = format!("{:x}", Sha256::digest(bytes));
    let target = current_target();
    let architecture = std::env::consts::ARCH;
    let os = if target == format!("{architecture}-pc-windows-msvc") {
        "windows"
    } else if target == format!("{architecture}-apple-darwin") {
        "macos"
    } else if target == format!("{architecture}-unknown-linux-gnu") {
        "linux"
    } else {
        target
            .strip_prefix(&format!("{architecture}-"))
            .expect("current target starts with the architecture")
    };
    write(
        &root.join(MANIFEST_NAME),
        &format!(
            "[包]\n格式=2\n名称={name:?}\n版本='1.0.0'\n入口='主.yx'\n[导出]\n默认='主.yx'\n[原生]\nABI=2\n[原生.{os}.{architecture}]\n文件='backend.bin'\n校验和='{checksum}'\n大小={}\n",
            bytes.len()
        ),
    );
    assert_eq!(
        load(root.join(MANIFEST_NAME))
            .unwrap()
            .native
            .unwrap()
            .artifacts
            .keys()
            .next()
            .unwrap(),
        &target
    );
}
pub(super) fn write_archive(path: &Path, files: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    for (name, contents) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive.append_data(&mut header, name, *contents).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap();
}

pub(super) fn staged_registry_fixture(
    key: &RegistryPackageKey<'_>,
    declared_name: &str,
    declared_version: &str,
    entry: &str,
    include_entry: bool,
) -> Result<StagedRegistryPackage, ManifestError> {
    staged_registry_fixture_with_expected(
        key,
        declared_name,
        declared_version,
        entry,
        include_entry,
        None,
    )
}

pub(super) fn staged_registry_fixture_with_expected(
    key: &RegistryPackageKey<'_>,
    declared_name: &str,
    declared_version: &str,
    entry: &str,
    include_entry: bool,
    expected_tree_checksum: Option<&str>,
) -> Result<StagedRegistryPackage, ManifestError> {
    let temporary = RegistryTemporaryDirectory::create_within(
        key.registry_cache,
        &key.registry_cache.join(".staging"),
        "fixture-package",
    )?;
    let archive = temporary.path().join("package.tar.gz");
    let manifest = format!(
        "[包]\n格式=2\n名称='{declared_name}'\n版本='{declared_version}'\n入口='{entry}'\n"
    );
    if include_entry {
        write_archive(
            &archive,
            &[
                ("package/言序.toml", manifest.as_bytes()),
                ("package/主.yx", "公 定 值 为 1；\n".as_bytes()),
            ],
        );
    } else {
        write_archive(&archive, &[("package/言序.toml", manifest.as_bytes())]);
    }
    let artifact_checksum = file_checksum(&archive)?;
    prepare_staged_registry_package(
        key,
        temporary,
        &archive,
        &artifact_checksum,
        expected_tree_checksum,
    )
}

pub(super) fn write_special_archive(path: &Path, entry_type: tar::EntryType) {
    let file = fs::File::create(path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_size(0);
    header.set_mode(0o644);
    if matches!(entry_type, tar::EntryType::Symlink | tar::EntryType::Link) {
        header.set_link_name("target").unwrap();
    }
    header.set_cksum();
    archive
        .append_data(&mut header, "package/special", io::empty())
        .unwrap();
    archive.into_inner().unwrap().finish().unwrap();
}

#[cfg(any(unix, windows))]
pub(super) fn test_process_is_running(process_id: u32) -> bool {
    #[cfg(unix)]
    {
        let process_id = libc::pid_t::try_from(process_id).unwrap();
        let result = unsafe { libc::kill(process_id, 0) };
        result == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};

        let process = unsafe { OpenProcess(0x0010_0000, 0, process_id) };
        if process.is_null() {
            return false;
        }
        let status = unsafe { WaitForSingleObject(process, 0) };
        unsafe {
            CloseHandle(process);
        }
        status == WAIT_TIMEOUT
    }
}

#[cfg(any(unix, windows))]
pub(super) fn publish_test_process_id(root: &Path, name: &str) {
    let process_id = std::process::id();
    let pending = root.join(format!(".{name}.{process_id}.pending"));
    fs::write(&pending, process_id.to_string()).unwrap();
    fs::rename(pending, root.join(name)).unwrap();
}
