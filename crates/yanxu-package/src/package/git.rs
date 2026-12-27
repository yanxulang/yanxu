//! Git 依赖缓存对象库、不可变提交快照与外部命令预算控制。

use super::*;

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn resolve_git(
    url: &str,
    revision: &str,
    offline: bool,
) -> Result<(PathBuf, String), ManifestError> {
    resolve_git_for_package("", url, revision, None, offline)
}

pub(super) fn resolve_git_for_package(
    package_name: &str,
    url: &str,
    revision: &str,
    locked_checksum: Option<&str>,
    offline: bool,
) -> Result<(PathBuf, String), ManifestError> {
    validate_source_url_security(url)
        .map_err(|message| manifest_error("Git 来源", None, message))?;
    if !secure_git_source(url) {
        return Err(manifest_error(
            "Git 来源",
            None,
            "远程 Git 依赖须使用 HTTPS 或 SSH",
        ));
    }
    validate_git_revision_security(revision)
        .map_err(|message| manifest_error("Git 来源", None, message))?;
    let exact_requested = exact_git_commit(revision);
    if offline && !exact_requested {
        return Err(manifest_error(
            "Git 来源",
            None,
            "离线模式只接受锁文件中的 40 位精确 Git 提交；请先联网完成依赖锁定",
        ));
    }

    let cache = git_cache_layout_root()?;
    let identity = git_cache_identity(url);
    let _lock = acquire_git_cache_lock(&cache, &identity)?;
    let url_root = create_checked_cache_directory(&cache, &identity, "Git 来源缓存")?;
    if exact_requested
        && let Some(cached) =
            github_release::find_cached_git_generation(&url_root, revision, locked_checksum)?
    {
        return Ok((cached, revision.to_ascii_lowercase()));
    }
    if !offline
        && !exact_requested
        && let Some((generation, exact)) = github_release::try_resolve_github_release_yxp(
            package_name,
            url,
            revision,
            &url_root,
            locked_checksum,
        )?
    {
        return Ok((generation, exact));
    }
    let (existing_store, invalid_store) = find_git_object_store(&url_root)?;
    let (store, exact) = match existing_store {
        Some(store) => {
            let exact = if exact_requested && git_commit_exists(&store, revision)? {
                git_exact_revision(&store, revision)?
            } else if offline {
                let url = safe_git_source_value_for_display(url);
                let revision = safe_git_revision_for_display(revision);
                return Err(manifest_error(
                    &url_root,
                    None,
                    format!("离线模式下未缓存 Git 依赖 {url}@{revision}"),
                ));
            } else {
                fetch_git_revision(&store, url, revision)?
            };
            validate_git_object_store(&store)?;
            (store, exact)
        }
        None if offline => {
            if let Some(error) = invalid_store {
                return Err(error);
            }
            let url = safe_git_source_value_for_display(url);
            let revision = safe_git_revision_for_display(revision);
            return Err(manifest_error(
                &url_root,
                None,
                format!("离线模式下未缓存 Git 依赖 {url}@{revision}"),
            ));
        }
        None => create_git_object_store(&url_root, url, revision)?,
    };
    if !exact_git_commit(&exact) {
        return Err(manifest_error(
            &store,
            None,
            "Git 没有返回 40 位精确提交，拒绝建立依赖 generation",
        ));
    }
    let snapshot = capture_git_commit_snapshot(&store, &url_root, &exact)?;
    let generation = publish_git_generation(&url_root, &exact, &snapshot)?;
    Ok((generation, exact))
}

pub(super) fn git_cache_identity(url: &str) -> String {
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

pub(super) fn exact_git_commit(revision: &str) -> bool {
    revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn create_checked_cache_directory(
    parent: &Path,
    component: &str,
    kind: &str,
) -> Result<PathBuf, ManifestError> {
    let relative = Path::new(component);
    if relative.components().count() != 1
        || !matches!(relative.components().next(), Some(Component::Normal(_)))
    {
        return Err(manifest_error(
            parent,
            None,
            format!("{kind}组件不是单一普通路径名"),
        ));
    }
    let path = parent.join(component);
    let created = match fs::create_dir(&path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => {
            return Err(manifest_error(
                &path,
                None,
                format!("不能创建{kind}：{error}"),
            ));
        }
    };
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| manifest_error(&path, None, format!("不能检查{kind}：{error}")))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            &path,
            None,
            format!("{kind}不得为链接、重解析点或特殊文件"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let mut permissions = metadata.permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&path, permissions)
            .map_err(|error| manifest_error(&path, None, format!("不能收紧{kind}权限：{error}")))?;
    }
    if created {
        sync_registry_directory_parent(&path)?;
    }
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|error| manifest_error(parent, None, format!("不能定位{kind}父目录：{error}")))?;
    let canonical = fs::canonicalize(&path)
        .map_err(|error| manifest_error(&path, None, format!("不能定位{kind}：{error}")))?;
    if !canonical.starts_with(canonical_parent) {
        return Err(manifest_error(&path, None, format!("{kind}越出缓存边界")));
    }
    Ok(canonical)
}

pub(super) fn git_cache_layout_root() -> Result<PathBuf, ManifestError> {
    let root = cache_root();
    fs::create_dir_all(&root)
        .map_err(|error| manifest_error(&root, None, format!("不能创建 Git 缓存根：{error}")))?;
    let metadata = fs::symlink_metadata(&root)
        .map_err(|error| manifest_error(&root, None, format!("不能检查 Git 缓存根：{error}")))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            &root,
            None,
            "Git 缓存根不得为链接、重解析点或特殊文件",
        ));
    }
    let root = fs::canonicalize(&root)
        .map_err(|error| manifest_error(&root, None, format!("不能定位 Git 缓存根：{error}")))?;
    let git = create_checked_cache_directory(&root, "git", "Git 缓存目录")?;
    create_checked_cache_directory(&git, GIT_CACHE_LAYOUT, "Git 缓存布局目录")
}

pub(super) fn reject_invalid_existing_cache_directory(
    path: &Path,
    kind: &str,
) -> Result<(), ManifestError> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.file_type().is_symlink()
                || !metadata.is_dir()
                || standard_metadata_is_reparse(&metadata) =>
        {
            Err(manifest_error(
                path,
                None,
                format!("{kind}不得为链接、重解析点或特殊文件"),
            ))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(manifest_error(
            path,
            None,
            format!("不能检查{kind}：{error}"),
        )),
    }
}

pub(super) fn acquire_git_cache_lock(
    cache: &Path,
    identity: &str,
) -> Result<crate::storage::ProjectLock, ManifestError> {
    let locks = cache.join(".locks");
    let lock_root = locks.join(identity);
    reject_invalid_existing_cache_directory(&locks, "Git 缓存锁目录")?;
    reject_invalid_existing_cache_directory(&lock_root, "Git 缓存锁组件")?;
    reject_invalid_existing_cache_directory(&lock_root.join(".yanxu"), "Git 缓存锁状态")?;
    let lock = crate::storage::ProjectLock::acquire_under(cache, &[".locks", identity]).map_err(
        |error| {
            manifest_error(
                &lock_root,
                None,
                format!("不能取得 Git 来源缓存锁：{error}"),
            )
        },
    )?;
    for directory in [&locks, &lock_root, &lock_root.join(".yanxu")] {
        let metadata = fs::symlink_metadata(directory).map_err(|error| {
            manifest_error(directory, None, format!("不能复验 Git 缓存锁组件：{error}"))
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                directory,
                None,
                "Git 缓存锁组件不得为链接、重解析点或特殊文件",
            ));
        }
    }
    let lock_file = lock_root.join(".yanxu/package.lock");
    let metadata = fs::symlink_metadata(&lock_file).map_err(|error| {
        manifest_error(
            &lock_file,
            None,
            format!("不能复验 Git 缓存锁文件：{error}"),
        )
    })?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            &lock_file,
            None,
            "Git 缓存锁文件不得为链接、重解析点或特殊文件",
        ));
    }
    let canonical = fs::canonicalize(&lock_root).map_err(|error| {
        manifest_error(&lock_root, None, format!("不能定位 Git 缓存锁：{error}"))
    })?;
    if !canonical.starts_with(cache) {
        return Err(manifest_error(&lock_root, None, "Git 缓存锁越出缓存边界"));
    }
    Ok(lock)
}

pub(super) fn hardened_git_command() -> Command {
    let mut command = Command::new("git");
    command
        .arg("-c")
        .arg("core.longpaths=true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "file:https:ssh:git+ssh")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_NAMESPACE");
    command
}

#[cfg(windows)]
pub(super) fn git_command_path(path: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};

    const VERBATIM_PREFIX: &[u16] = &[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const VERBATIM_UNC_PREFIX: &[u16] = &[
        b'\\' as u16,
        b'\\' as u16,
        b'?' as u16,
        b'\\' as u16,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        b'\\' as u16,
    ];

    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if let Some(remainder) = encoded.strip_prefix(VERBATIM_UNC_PREFIX) {
        let mut compatible = vec![b'\\' as u16, b'\\' as u16];
        compatible.extend_from_slice(remainder);
        return PathBuf::from(OsString::from_wide(&compatible));
    }
    if let Some(remainder) = encoded.strip_prefix(VERBATIM_PREFIX) {
        return PathBuf::from(OsString::from_wide(remainder));
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
pub(super) fn git_command_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

pub(super) fn git_store_command(store: &Path) -> Command {
    let mut command = hardened_git_command();
    command
        .arg("-c")
        .arg("core.attributesFile=")
        .arg("--no-optional-locks")
        .arg("--git-dir")
        .arg(git_command_path(store));
    command
}

pub(super) fn git_command_output(
    command: &mut Command,
    path: &Path,
    action: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ManifestError> {
    let output = bounded_command_output(
        command,
        path,
        action,
        "Git",
        subprocess::CommandBudget {
            timeout: GIT_INSPECT_TIMEOUT,
            stdout_bytes: max_bytes,
            stderr_bytes: GIT_COMMAND_STDERR_MAX_BYTES,
            disk: Some(subprocess::DiskBudget {
                root: path,
                max_bytes: GIT_STORE_MAX_BYTES,
                max_entries: GIT_STORE_MAX_ENTRIES,
                max_depth: GIT_STORE_MAX_DEPTH,
            }),
            cancellation: None,
        },
    )?;
    if !output.status.success() {
        return Err(if let Some(code) = output.status.code() {
            manifest_error(path, None, format!("{action}失败（退出码 {code}）"))
        } else {
            manifest_error(path, None, format!("{action}失败（进程异常终止）"))
        });
    }
    Ok(output.stdout)
}

pub(super) fn git_exact_revision(store: &Path, revision: &str) -> Result<String, ManifestError> {
    let output = git_command_output(
        git_store_command(store)
            .arg("rev-parse")
            .arg("--verify")
            .arg(format!("{revision}^{{commit}}")),
        store,
        "读取 Git 精确提交",
        128,
    )?;
    let exact = std::str::from_utf8(&output)
        .map_err(|_| manifest_error(store, None, "Git 精确提交输出不是 UTF-8"))?
        .trim()
        .to_ascii_lowercase();
    if !exact_git_commit(&exact) {
        return Err(manifest_error(
            store,
            None,
            "Git 精确提交不是 40 位十六进制",
        ));
    }
    Ok(exact)
}

pub(super) fn git_commit_exists(store: &Path, revision: &str) -> Result<bool, ManifestError> {
    let output = bounded_command_output(
        git_store_command(store)
            .arg("rev-parse")
            .arg("--verify")
            .arg("--quiet")
            .arg(format!("{revision}^{{commit}}")),
        store,
        "检查 Git 精确提交",
        "Git",
        subprocess::CommandBudget {
            timeout: GIT_INSPECT_TIMEOUT,
            stdout_bytes: 128,
            stderr_bytes: GIT_COMMAND_STDERR_MAX_BYTES,
            disk: Some(subprocess::DiskBudget {
                root: store,
                max_bytes: GIT_STORE_MAX_BYTES,
                max_entries: GIT_STORE_MAX_ENTRIES,
                max_depth: GIT_STORE_MAX_DEPTH,
            }),
            cancellation: None,
        },
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            command_status_result(output, store, "检查 Git 精确提交")?;
            unreachable!("成功和缺失状态已在前面处理")
        }
    }
}

pub(super) fn fetch_git_revision(
    store: &Path,
    url: &str,
    revision: &str,
) -> Result<String, ManifestError> {
    run_git_command(
        git_store_command(store)
            .arg("fetch")
            .arg("--quiet")
            .arg("--force")
            .arg("--no-tags")
            .arg("--")
            .arg(url)
            .arg(revision),
        store,
        "获取 Git 修订",
        GIT_FETCH_TIMEOUT,
        Some(subprocess::DiskBudget {
            root: store,
            max_bytes: GIT_STORE_MAX_BYTES,
            max_entries: GIT_STORE_MAX_ENTRIES,
            max_depth: GIT_STORE_MAX_DEPTH,
        }),
    )?;
    git_exact_revision(store, "FETCH_HEAD")
}

pub(super) fn validate_git_store_config(store: &Path) -> Result<(), ManifestError> {
    let path = store.join("config");
    let file = open_regular_file_for_snapshot(&path).map_err(|error| {
        manifest_error(&path, None, format!("不能打开 Git 对象库配置：{error}"))
    })?;
    let bytes = read_opened_regular_file_snapshot(
        file,
        &path,
        GIT_CONFIG_MAX_BYTES,
        "Git 对象库配置",
        None,
    )?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| manifest_error(&path, None, "Git 对象库配置不是 UTF-8"))?;
    let mut section = None;
    let mut repository_format = false;
    let mut bare = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if name != "core" {
                return Err(manifest_error(
                    &path,
                    None,
                    "Git 对象库配置含非 core 节，拒绝可能改变命令行为的本地配置",
                ));
            }
            section = Some(name);
            continue;
        }
        if section.as_deref() != Some("core") || line.ends_with('\\') {
            return Err(manifest_error(&path, None, "Git 对象库配置结构无效"));
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| manifest_error(&path, None, "Git 对象库配置项缺少等号"))?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().to_ascii_lowercase();
        match key.as_str() {
            "repositoryformatversion" if value == "0" => repository_format = true,
            "bare" if value == "true" => bare = true,
            "filemode" | "ignorecase" | "precomposeunicode" | "logallrefupdates" | "symlinks"
                if matches!(value.as_str(), "true" | "false") => {}
            _ => {
                return Err(manifest_error(
                    &path,
                    None,
                    format!("Git 对象库配置项 core.{key} 不在安全允许列表中"),
                ));
            }
        }
    }
    if !repository_format || !bare {
        return Err(manifest_error(
            &path,
            None,
            "Git 对象库必须明确使用格式 0 且 bare=true",
        ));
    }
    Ok(())
}

pub(super) fn validate_git_store_tree(store: &Path) -> Result<(), ManifestError> {
    let metadata = fs::symlink_metadata(store).map_err(|error| {
        manifest_error(store, None, format!("不能检查 Git bare 对象库：{error}"))
    })?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || standard_metadata_is_reparse(&metadata)
    {
        return Err(manifest_error(
            store,
            None,
            "Git bare 对象库不得为链接、重解析点或特殊文件",
        ));
    }
    let mut pending = vec![(store.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    let mut bytes = 0_u64;
    while let Some((directory, depth)) = pending.pop() {
        if depth > GIT_STORE_MAX_DEPTH {
            return Err(manifest_error(
                &directory,
                None,
                format!("Git 对象库目录深度超过 {GIT_STORE_MAX_DEPTH}"),
            ));
        }
        for entry in fs::read_dir(&directory).map_err(|error| {
            manifest_error(&directory, None, format!("不能遍历 Git 对象库：{error}"))
        })? {
            let entry = entry.map_err(|error| {
                manifest_error(
                    &directory,
                    None,
                    format!("不能读取 Git 对象库目录项：{error}"),
                )
            })?;
            entries = entries.saturating_add(1);
            if entries > GIT_STORE_MAX_ENTRIES {
                return Err(manifest_error(
                    store,
                    None,
                    format!("Git 对象库条目超过 {GIT_STORE_MAX_ENTRIES}"),
                ));
            }
            let path = entry.path();
            let relative = path
                .strip_prefix(store)
                .expect("Git object store walk remains inside root");
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                manifest_error(&path, None, format!("不能检查 Git 对象库目录项：{error}"))
            })?;
            if metadata.file_type().is_symlink() || standard_metadata_is_reparse(&metadata) {
                return Err(manifest_error(
                    &path,
                    None,
                    "Git 对象库不得包含链接或重解析点",
                ));
            }
            if matches!(
                relative,
                path if path == Path::new("objects/info/alternates")
                    || path == Path::new("objects/info/http-alternates")
                    || path == Path::new("info/attributes")
                    || path == Path::new("packed-refs")
            ) || relative.starts_with("hooks") && metadata.is_file()
                || relative.starts_with("refs") && metadata.is_file()
            {
                return Err(manifest_error(
                    &path,
                    None,
                    "Git 对象库不得包含外部对象替代、仓库级属性、持久引用或可执行 hook",
                ));
            }
            if metadata.is_dir() {
                pending.push((path, depth.saturating_add(1)));
            } else if metadata.is_file() {
                bytes = bytes
                    .checked_add(measured_standard_file_bytes(&metadata))
                    .filter(|bytes| *bytes <= GIT_STORE_MAX_BYTES)
                    .ok_or_else(|| {
                        manifest_error(
                            store,
                            None,
                            format!("Git 对象库内容超过 {GIT_STORE_MAX_BYTES} 字节"),
                        )
                    })?;
            } else {
                return Err(manifest_error(
                    &path,
                    None,
                    "Git 对象库只能包含普通目录和文件",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn measured_standard_file_bytes(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;

    metadata.len().max(metadata.blocks().saturating_mul(512))
}

#[cfg(not(unix))]
pub(super) fn measured_standard_file_bytes(metadata: &fs::Metadata) -> u64 {
    metadata.len()
}

pub(super) fn validate_git_object_store(store: &Path) -> Result<(), ManifestError> {
    validate_git_store_tree(store)?;
    validate_git_store_config(store)?;
    let head = store.join("HEAD");
    let file = open_regular_file_for_snapshot(&head).map_err(|error| {
        manifest_error(&head, None, format!("不能打开 Git 对象库 HEAD：{error}"))
    })?;
    let head_bytes =
        read_opened_regular_file_snapshot(file, &head, 4_096, "Git 对象库 HEAD", None)?;
    let head_text = std::str::from_utf8(&head_bytes)
        .map_err(|_| manifest_error(&head, None, "Git 对象库 HEAD 不是 UTF-8"))?
        .trim();
    if !head_text.starts_with("ref: refs/heads/") && !exact_git_commit(head_text) {
        return Err(manifest_error(&head, None, "Git 对象库 HEAD 引用无效"));
    }
    let bare = git_command_output(
        git_store_command(store)
            .arg("rev-parse")
            .arg("--is-bare-repository"),
        store,
        "验证 Git bare 对象库",
        32,
    )?;
    if bare != b"true\n" && bare != b"true\r\n" {
        return Err(manifest_error(store, None, "Git 缓存不是 bare 对象库"));
    }
    let format = git_command_output(
        git_store_command(store)
            .arg("rev-parse")
            .arg("--show-object-format"),
        store,
        "验证 Git 对象格式",
        32,
    )?;
    if format != b"sha1\n" && format != b"sha1\r\n" {
        return Err(manifest_error(
            store,
            None,
            "Git 依赖锁当前只支持产生 40 位提交的 SHA-1 对象格式",
        ));
    }
    Ok(())
}

pub(super) fn find_git_object_store(
    url_root: &Path,
) -> Result<(Option<PathBuf>, Option<ManifestError>), ManifestError> {
    let mut candidates = fs::read_dir(url_root)
        .map_err(|error| {
            manifest_error(url_root, None, format!("不能枚举 Git bare 对象库：{error}"))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            manifest_error(
                url_root,
                None,
                format!("不能读取 Git bare 对象库目录项：{error}"),
            )
        })?;
    candidates.retain(|candidate| {
        let name = candidate.file_name();
        let name = name.to_string_lossy();
        name == "objects.git" || name.starts_with("objects-repair-") && name.ends_with(".git")
    });
    candidates.sort_by_key(|candidate| {
        let name = candidate.file_name();
        let primary = name == "objects.git";
        (!primary, name)
    });
    let mut invalid = None;
    for candidate in candidates {
        let path = candidate.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            manifest_error(
                &path,
                None,
                format!("不能检查 Git bare 对象库候选：{error}"),
            )
        })?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || standard_metadata_is_reparse(&metadata)
        {
            return Err(manifest_error(
                &path,
                None,
                "Git bare 对象库候选不得为链接、重解析点或特殊文件",
            ));
        }
        match validate_git_object_store(&path) {
            Ok(()) => {
                let canonical = fs::canonicalize(&path).map_err(|error| {
                    manifest_error(&path, None, format!("不能定位 Git bare 对象库：{error}"))
                })?;
                if !canonical.starts_with(url_root) {
                    return Err(manifest_error(
                        &path,
                        None,
                        "Git bare 对象库越出来源缓存边界",
                    ));
                }
                return Ok((Some(canonical), invalid));
            }
            Err(error) => {
                invalid.get_or_insert(error);
            }
        }
    }
    Ok((None, invalid))
}

pub(super) fn git_object_store_destination(url_root: &Path) -> Result<PathBuf, ManifestError> {
    let primary = url_root.join("objects.git");
    match fs::symlink_metadata(&primary) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(primary),
        Ok(_) => {}
        Err(error) => {
            return Err(manifest_error(
                &primary,
                None,
                format!("不能检查 Git bare 对象库发布位置：{error}"),
            ));
        }
    }
    for _ in 0..1_024 {
        let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let repair = url_root.join(format!(
            "objects-repair-{}-{sequence}.git",
            std::process::id()
        ));
        match fs::symlink_metadata(&repair) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(repair),
            Ok(_) => continue,
            Err(error) => {
                return Err(manifest_error(
                    &repair,
                    None,
                    format!("不能检查 Git bare 对象库修复位置：{error}"),
                ));
            }
        }
    }
    Err(manifest_error(
        url_root,
        None,
        "不能分配唯一 Git bare 对象库发布位置",
    ))
}

pub(super) fn create_git_object_store(
    url_root: &Path,
    url: &str,
    revision: &str,
) -> Result<(PathBuf, String), ManifestError> {
    let temporary = RegistryTemporaryDirectory::create_within(url_root, url_root, "git-objects")?;
    run_git_command(
        hardened_git_command()
            .arg("init")
            .arg("--bare")
            .arg("--quiet")
            .arg("--template=")
            .arg(git_command_path(temporary.path())),
        temporary.path(),
        "初始化 Git bare 对象库",
        GIT_INITIALIZE_TIMEOUT,
        Some(subprocess::DiskBudget {
            root: temporary.path(),
            max_bytes: GIT_INITIALIZE_MAX_BYTES,
            max_entries: 4_096,
            max_depth: 32,
        }),
    )?;
    let exact = fetch_git_revision(temporary.path(), url, revision)?;
    validate_git_object_store(temporary.path())?;
    let destination = git_object_store_destination(url_root)?;
    temporary.publish(&destination)?;
    sync_registry_directory_parent(&destination)?;
    let canonical = fs::canonicalize(&destination).map_err(|error| {
        manifest_error(
            &destination,
            None,
            format!("不能定位已发布 Git bare 对象库：{error}"),
        )
    })?;
    validate_git_object_store(&canonical)?;
    Ok((canonical, exact))
}

pub(super) fn capture_git_commit_snapshot(
    store: &Path,
    url_root: &Path,
    exact: &str,
) -> Result<PackageTreeSnapshot, ManifestError> {
    let temporary =
        RegistryTemporaryDirectory::create_within(url_root, url_root, "git-materialize")?;
    let archive_path = temporary.path().join("tree.tar");
    run_git_command(
        git_store_command(store)
            .arg("archive")
            .arg("--format=tar")
            .arg("--output")
            .arg(git_command_path(&archive_path))
            .arg(exact),
        store,
        "导出精确 Git 提交",
        GIT_ARCHIVE_TIMEOUT,
        Some(subprocess::DiskBudget {
            root: temporary.path(),
            max_bytes: PACKAGE_TREE_MAX_BYTES,
            max_entries: 16,
            max_depth: 1,
        }),
    )?;
    let archive = open_regular_file_for_snapshot(&archive_path).map_err(|error| {
        manifest_error(
            &archive_path,
            None,
            format!("不能打开 Git 提交归档：{error}"),
        )
    })?;
    let bytes = read_opened_regular_file_snapshot(
        archive,
        &archive_path,
        PACKAGE_TREE_MAX_BYTES,
        "Git 提交归档",
        None,
    )?;
    let unpacked = temporary.path().join("package-source");
    fs::create_dir(&unpacked).map_err(|error| {
        manifest_error(
            &unpacked,
            None,
            format!("不能创建 Git 提交展开目录：{error}"),
        )
    })?;
    extract_tar_bytes_with_limits(
        &bytes,
        &archive_path,
        &unpacked,
        ArchiveLimits {
            compressed_bytes: PACKAGE_TREE_MAX_BYTES,
            file_bytes: PACKAGE_TREE_MAX_FILE_BYTES,
            expanded_bytes: PACKAGE_TREE_MAX_BYTES,
            entries: PACKAGE_TREE_MAX_ENTRIES,
            path_bytes: ARCHIVE_MAX_PATH_BYTES,
            metadata_headers: true,
        },
    )?;
    capture_package_tree(
        &unpacked,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )
}

pub(super) fn create_git_commit_generation_root(
    url_root: &Path,
    exact: &str,
) -> Result<PathBuf, ManifestError> {
    if !exact_git_commit(exact) {
        return Err(manifest_error(
            url_root,
            None,
            "Git generation 只接受 40 位精确提交",
        ));
    }
    let generations =
        create_checked_cache_directory(url_root, GIT_GENERATION_LAYOUT, "Git generation 布局")?;
    create_checked_cache_directory(&generations, exact, "Git 精确提交 generation")
}

pub(super) fn existing_git_generation(
    commit_root: &Path,
    checksum: &str,
) -> Result<Option<PathBuf>, ManifestError> {
    let mut candidates = fs::read_dir(commit_root)
        .map_err(|error| {
            manifest_error(
                commit_root,
                None,
                format!("不能枚举 Git generation：{error}"),
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            manifest_error(
                commit_root,
                None,
                format!("不能读取 Git generation 目录项：{error}"),
            )
        })?;
    candidates.sort_by_key(fs::DirEntry::file_name);
    for candidate in candidates {
        let path = candidate.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            manifest_error(
                &path,
                None,
                format!("不能检查 Git generation 候选：{error}"),
            )
        })?;
        if metadata.file_type().is_symlink() || standard_metadata_is_reparse(&metadata) {
            return Err(manifest_error(
                &path,
                None,
                "Git generation 不得为链接或重解析点",
            ));
        }
        if candidate.file_name().to_string_lossy().starts_with('.') {
            if !metadata.is_dir() {
                return Err(manifest_error(
                    &path,
                    None,
                    "Git generation 临时项必须是普通目录",
                ));
            }
            continue;
        }
        if !metadata.is_dir() {
            return Err(manifest_error(
                &path,
                None,
                "Git generation 候选必须是普通目录",
            ));
        }
        let root = path.join("package");
        if matches!(resolution_generation_checksum(&root), Ok(actual) if actual == checksum) {
            set_resolution_generation_read_only(&path)?;
            let canonical = fs::canonicalize(&root).map_err(|error| {
                manifest_error(&root, None, format!("不能定位 Git generation：{error}"))
            })?;
            if !canonical.starts_with(commit_root) {
                return Err(manifest_error(
                    &root,
                    None,
                    "Git generation 越出精确提交缓存边界",
                ));
            }
            return Ok(Some(canonical));
        }
    }
    Ok(None)
}

pub(super) fn publish_git_generation(
    url_root: &Path,
    exact: &str,
    snapshot: &PackageTreeSnapshot,
) -> Result<PathBuf, ManifestError> {
    let checksum = portable_tree_snapshot_checksum(snapshot)?;
    let commit_root = create_git_commit_generation_root(url_root, exact)?;
    if let Some(root) = existing_git_generation(&commit_root, &checksum)? {
        return Ok(root);
    }
    let temporary =
        RegistryTemporaryDirectory::create_within(url_root, &commit_root, "git-generation")?;
    write_resolution_snapshot(snapshot, &temporary.path().join("package"))?;
    let destination = resolution_generation_destination(&commit_root)?;
    temporary.publish(&destination)?;
    sync_registry_directory_parent(&destination)?;
    set_resolution_generation_read_only(&destination)?;
    let root = destination.join("package");
    let actual = resolution_generation_checksum(&root)?;
    if actual != checksum {
        return Err(manifest_error(
            &root,
            None,
            format!("Git generation 发布后摘要改变：预期 {checksum}，实际 {actual}"),
        ));
    }
    let canonical = fs::canonicalize(&root).map_err(|error| {
        manifest_error(
            &root,
            None,
            format!("不能定位已发布 Git generation：{error}"),
        )
    })?;
    if !canonical.starts_with(commit_root) {
        return Err(manifest_error(
            &root,
            None,
            "已发布 Git generation 越出精确提交缓存边界",
        ));
    }
    Ok(canonical)
}
pub(super) fn bounded_command_output(
    command: &mut Command,
    path: &Path,
    action: &str,
    program_kind: &str,
    budget: subprocess::CommandBudget<'_>,
) -> Result<subprocess::CommandOutput, ManifestError> {
    subprocess::run(command, budget)
        .map_err(|failure| bounded_command_error(path, action, program_kind, failure))
}

pub(super) fn bounded_command_error(
    path: &Path,
    action: &str,
    program_kind: &str,
    failure: subprocess::CommandFailure,
) -> ManifestError {
    use subprocess::{CommandFailure, OutputStream};

    let stream_name = |stream| match stream {
        OutputStream::Stdout => "标准输出",
        OutputStream::Stderr => "标准错误",
    };
    let message = match failure {
        CommandFailure::Spawn => format!("{action}失败：不能启动{program_kind}"),
        CommandFailure::Containment => format!(
            "[PACKAGE_SUBPROCESS_CONTAINMENT] {action}失败：不能建立可完整回收的{program_kind}进程树"
        ),
        CommandFailure::Wait => format!("{action}失败：不能等候{program_kind}进程"),
        CommandFailure::ReaderSpawn(stream) => format!(
            "{action}失败：不能启动{program_kind}{}有界读取线程",
            stream_name(stream)
        ),
        CommandFailure::Read(stream) => format!(
            "{action}失败：不能有界读取{program_kind}{}",
            stream_name(stream)
        ),
        CommandFailure::ReaderPanicked(stream) => format!(
            "{action}失败：读取{program_kind}{}的线程异常",
            stream_name(stream)
        ),
        CommandFailure::Timeout(timeout) => format!(
            "[PACKAGE_SUBPROCESS_TIMEOUT] {action}超过 {} 毫秒，已终止并回收{program_kind}进程树",
            timeout.as_millis()
        ),
        CommandFailure::Cancelled => format!(
            "[PACKAGE_SUBPROCESS_CANCELLED] {action}已取消，已终止并回收{program_kind}进程树"
        ),
        CommandFailure::OutputLimit { stream, max_bytes } => format!(
            "[PACKAGE_SUBPROCESS_OUTPUT_LIMIT] {action}的{program_kind}{}超过 {max_bytes} 字节上限，已终止并回收进程树",
            stream_name(stream)
        ),
        CommandFailure::DiskBytes(max_bytes) => format!(
            "[PACKAGE_SUBPROCESS_DISK_LIMIT] {action}的临时磁盘内容超过 {max_bytes} 字节上限，已终止并回收{program_kind}进程树"
        ),
        CommandFailure::DiskEntries(max_entries) => format!(
            "[PACKAGE_SUBPROCESS_DISK_LIMIT] {action}的临时磁盘内容超过 {max_entries} 项上限，已终止并回收{program_kind}进程树"
        ),
        CommandFailure::DiskDepth(max_depth) => format!(
            "[PACKAGE_SUBPROCESS_DISK_LIMIT] {action}的临时磁盘目录超过 {max_depth} 层上限，已终止并回收{program_kind}进程树"
        ),
        CommandFailure::DiskSpecial => format!(
            "[PACKAGE_SUBPROCESS_DISK_LIMIT] {action}的临时磁盘内容出现链接、重解析点或特殊文件，已终止并回收{program_kind}进程树"
        ),
        CommandFailure::DiskRead => format!(
            "[PACKAGE_SUBPROCESS_DISK_LIMIT] {action}的临时磁盘内容无法安全计量，已终止并回收{program_kind}进程树"
        ),
        #[cfg(target_os = "wasi")]
        CommandFailure::Unsupported => {
            format!("{action}失败：当前目标不支持启动{program_kind}")
        }
    };
    manifest_error(path, None, message)
}

pub(super) fn command_status_result(
    output: subprocess::CommandOutput,
    path: &Path,
    action: &str,
) -> Result<(), ManifestError> {
    if output.status.success() {
        Ok(())
    } else if let Some(code) = output.status.code() {
        Err(manifest_error(
            path,
            None,
            format!("{action}失败（退出码 {code}）"),
        ))
    } else {
        Err(manifest_error(
            path,
            None,
            format!("{action}失败（进程异常终止）"),
        ))
    }
}

pub(super) fn run_git_command(
    command: &mut Command,
    path: &Path,
    action: &str,
    timeout: Duration,
    disk: Option<subprocess::DiskBudget<'_>>,
) -> Result<(), ManifestError> {
    let output = bounded_command_output(
        command,
        path,
        action,
        "Git",
        subprocess::CommandBudget {
            timeout,
            stdout_bytes: 0,
            stderr_bytes: GIT_COMMAND_STDERR_MAX_BYTES,
            disk,
            cancellation: None,
        },
    )?;
    command_status_result(output, path, action)
}

pub(super) fn run_command(
    command: &mut Command,
    path: &Path,
    action: &str,
) -> Result<(), ManifestError> {
    let output = command
        .output()
        .map_err(|_| manifest_error(path, None, format!("{action}失败：不能启动外部命令")))?;
    if output.status.success() {
        Ok(())
    } else if let Some(code) = output.status.code() {
        Err(manifest_error(
            path,
            None,
            format!("{action}失败（退出码 {code}）"),
        ))
    } else {
        Err(manifest_error(
            path,
            None,
            format!("{action}失败（进程异常终止）"),
        ))
    }
}
