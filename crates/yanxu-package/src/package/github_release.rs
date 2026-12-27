use super::*;
use std::io::Write;
use std::process::Stdio;
use url::Url;

const GITHUB_LS_REMOTE_MAX_BYTES: usize = 64 * 1024;
const GITHUB_SIDECAR_MAX_BYTES: u64 = 4 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GitHubRepoRef {
    pub(super) owner: String,
    pub(super) repo: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReleaseFetchOutcome {
    Found(Vec<u8>),
    NotFound,
}

pub(super) fn parse_github_https_repo(url: &str) -> Option<GitHubRepoRef> {
    let parsed = Url::parse(url).ok()?;
    if !parsed.scheme().eq_ignore_ascii_case("https") {
        return None;
    }
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    if parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() != 2 {
        return None;
    }
    let owner = segments[0];
    let raw_repo = segments[1];
    let repo = raw_repo.strip_suffix(".git").unwrap_or(raw_repo);
    if !valid_github_segment(owner) || !valid_github_segment(repo) {
        return None;
    }
    Some(GitHubRepoRef {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
    })
}

fn valid_github_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 100
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn parse_semver_tag(revision: &str) -> Option<Version> {
    let stripped = revision.strip_prefix('v')?;
    if stripped.is_empty() {
        return None;
    }
    Version::parse(stripped).ok()
}

pub(super) fn parse_ls_remote_tag_commit(stdout: &str, tag: &str) -> Option<String> {
    let direct_ref = format!("refs/tags/{tag}");
    let peeled_ref = format!("refs/tags/{tag}^{{}}");
    let mut direct_sha = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some((sha, reference)) = trimmed.split_once('\t') else {
            continue;
        };
        let normalized = sha.trim().to_ascii_lowercase();
        if !exact_git_commit(&normalized) {
            continue;
        }
        if reference == peeled_ref {
            return Some(normalized);
        }
        if reference == direct_ref {
            direct_sha = Some(normalized);
        }
    }
    direct_sha
}

pub(super) fn parse_sha256_sidecar(text: &str) -> Option<String> {
    let token = text.split_whitespace().next()?;
    let normalized = token.to_ascii_lowercase();
    if valid_sha256(&normalized) {
        Some(normalized)
    } else {
        None
    }
}

pub(super) fn find_cached_git_generation(
    url_root: &Path,
    exact: &str,
    locked_checksum: Option<&str>,
) -> Result<Option<PathBuf>, ManifestError> {
    let Some(expected) = locked_checksum else {
        return Ok(None);
    };
    if !exact_git_commit(exact) {
        return Ok(None);
    }
    let commit_root = url_root.join(GIT_GENERATION_LAYOUT).join(exact);
    if !commit_root.is_dir() {
        return Ok(None);
    }
    let canonical_url_root = fs::canonicalize(url_root).map_err(|error| {
        manifest_error(url_root, None, format!("不能定位 Git 缓存根目录：{error}"))
    })?;
    let canonical_commit_root = fs::canonicalize(&commit_root).map_err(|error| {
        manifest_error(
            &commit_root,
            None,
            format!("不能定位 Git 提交缓存目录：{error}"),
        )
    })?;
    if !canonical_commit_root.starts_with(&canonical_url_root) {
        return Err(manifest_error(
            &commit_root,
            None,
            "Git 提交缓存目录越出来源缓存边界",
        ));
    }
    existing_git_generation(&canonical_commit_root, expected)
}

pub(super) fn try_resolve_github_release_yxp(
    package_name: &str,
    url: &str,
    revision: &str,
    url_root: &Path,
    locked_checksum: Option<&str>,
) -> Result<Option<(PathBuf, String)>, ManifestError> {
    if package_name.is_empty() {
        return Ok(None);
    }
    let token = read_github_env_token();
    try_resolve_github_release_yxp_with_hooks(
        package_name,
        url,
        revision,
        url_root,
        locked_checksum,
        |repo_url, tag| resolve_remote_tag_commit(repo_url, tag, url_root),
        |asset_url, work_dir, max_bytes| {
            download_github_release_bytes(asset_url, work_dir, max_bytes, token.as_deref())
        },
    )
}

pub(super) fn try_resolve_github_release_yxp_with_hooks<FResolve, FFetch>(
    package_name: &str,
    url: &str,
    revision: &str,
    url_root: &Path,
    locked_checksum: Option<&str>,
    resolve_tag_commit: FResolve,
    mut fetch_bytes: FFetch,
) -> Result<Option<(PathBuf, String)>, ManifestError>
where
    FResolve: FnOnce(&str, &str) -> Option<String>,
    FFetch: FnMut(&str, &Path, u64) -> ReleaseFetchOutcome,
{
    let Some(gh) = parse_github_https_repo(url) else {
        return Ok(None);
    };
    let Some(version) = parse_semver_tag(revision) else {
        return Ok(None);
    };
    let Some(exact) = resolve_tag_commit(url, revision) else {
        return Ok(None);
    };
    if !exact_git_commit(&exact) {
        return Ok(None);
    }
    if let Some(cached) = find_cached_git_generation(url_root, &exact, locked_checksum)? {
        return Ok(Some((cached, exact)));
    }

    let asset_name = format!("{package_name}-{version}.yxp");
    let archive_url = format!(
        "https://github.com/{}/{}/releases/download/{revision}/{asset_name}",
        gh.owner, gh.repo
    );
    let sidecar_url = format!("{archive_url}.sha256");

    let temporary =
        RegistryTemporaryDirectory::create_within(url_root, url_root, "github-release-yxp")?;
    let archive_bytes =
        match fetch_bytes(&archive_url, temporary.path(), ARCHIVE_MAX_COMPRESSED_BYTES) {
            ReleaseFetchOutcome::Found(bytes) => bytes,
            ReleaseFetchOutcome::NotFound => return Ok(None),
        };
    if archive_bytes.len() as u64 > ARCHIVE_MAX_COMPRESSED_BYTES {
        return Err(manifest_error(
            temporary.path(),
            None,
            format!(
                "GitHub Release 制品超过压缩体积上限（{} 字节）",
                ARCHIVE_MAX_COMPRESSED_BYTES
            ),
        ));
    }
    let actual_sha256 = format!("{:x}", Sha256::digest(&archive_bytes));
    if let ReleaseFetchOutcome::Found(sidecar_bytes) =
        fetch_bytes(&sidecar_url, temporary.path(), GITHUB_SIDECAR_MAX_BYTES)
    {
        let sidecar_text = std::str::from_utf8(&sidecar_bytes).map_err(|_| {
            manifest_error(
                temporary.path(),
                None,
                format!("GitHub Release 校验文件 {asset_name}.sha256 不是有效 UTF-8"),
            )
        })?;
        let expected_sha256 = parse_sha256_sidecar(sidecar_text).ok_or_else(|| {
            manifest_error(
                temporary.path(),
                None,
                format!("GitHub Release 校验文件 {asset_name}.sha256 格式无效"),
            )
        })?;
        if !actual_sha256.eq_ignore_ascii_case(&expected_sha256) {
            return Err(manifest_error(
                temporary.path(),
                None,
                format!(
                    "GitHub Release 制品 {asset_name} SHA-256 校验失败：预期 {expected_sha256}，实际 {actual_sha256}"
                ),
            ));
        }
    }

    let archive_marker = temporary.path().join(&asset_name);
    let unpacked = temporary.path().join("unpacked");
    fs::create_dir(&unpacked).map_err(|error| {
        manifest_error(
            &unpacked,
            None,
            format!("不能创建 GitHub Release 制品展开目录：{error}"),
        )
    })?;
    extract_archive_bytes_safely(&archive_bytes, &archive_marker, &unpacked)?;
    let root = find_manifest_root(&unpacked)?;
    let extracted_manifest = load(root.join(MANIFEST_NAME))?;
    validate_package_root(&extracted_manifest)?;
    if extracted_manifest.name != package_name {
        return Err(manifest_error(
            &extracted_manifest.path,
            None,
            format!(
                "GitHub Release 制品包名不匹配：预期“{package_name}”，实际“{}”",
                extracted_manifest.name
            ),
        ));
    }
    if extracted_manifest.version != version {
        return Err(manifest_error(
            &extracted_manifest.path,
            None,
            format!(
                "GitHub Release 制品版本不匹配：标签 {revision} 预期 {version}，清单声明 {}",
                extracted_manifest.version
            ),
        ));
    }
    let snapshot = capture_package_tree(
        &root,
        PackagePathPurpose::TreeChecksum,
        PackageTreeCaptureLimits::dependency(),
        None,
    )?;
    let generation = publish_git_generation(url_root, &exact, &snapshot)?;
    Ok(Some((generation, exact)))
}

fn resolve_remote_tag_commit(url: &str, tag: &str, path: &Path) -> Option<String> {
    let direct_ref = format!("refs/tags/{tag}");
    let peeled_ref = format!("refs/tags/{tag}^{{}}");
    let mut command = hardened_git_command();
    command
        .arg("ls-remote")
        .arg("--tags")
        .arg("--")
        .arg(url)
        .arg(&direct_ref)
        .arg(&peeled_ref);
    let bytes = git_command_output(
        &mut command,
        path,
        "查询远端 Git 标签提交",
        GITHUB_LS_REMOTE_MAX_BYTES,
    )
    .ok()?;
    let stdout = std::str::from_utf8(&bytes).ok()?;
    parse_ls_remote_tag_commit(stdout, tag)
}

fn read_github_env_token() -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() && !trimmed.contains(['\r', '\n', '\0']) {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn download_github_release_bytes(
    url: &str,
    work_dir: &Path,
    max_bytes: u64,
    token: Option<&str>,
) -> ReleaseFetchOutcome {
    if validate_artifact_source_security(url).is_err() || !secure_https_source(url) {
        return ReleaseFetchOutcome::NotFound;
    }
    let sequence = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = work_dir.join(format!(".github-release-{}-{sequence}", std::process::id()));
    let mut command = Command::new("curl");
    command
        .arg("--proto")
        .arg("=https")
        .arg("--proto-redir")
        .arg("=https")
        .arg("--tlsv1.2")
        .arg("--fail")
        .arg("--silent")
        .arg("--location")
        .arg("--max-time")
        .arg("30")
        .arg("--max-filesize")
        .arg(max_bytes.to_string())
        .arg("--output")
        .arg(&temporary);
    if token.is_some() {
        command.arg("--config").arg("-");
        command.stdin(Stdio::piped());
    } else {
        command.arg(url);
    }
    command.stdout(Stdio::null()).stderr(Stdio::null());

    let outcome = (|| -> Option<Vec<u8>> {
        let mut child = command.spawn().ok()?;
        if let Some(secret) = token {
            let mut stdin = child.stdin.take()?;
            let escaped_token = secret.replace('\\', "\\\\").replace('"', "\\\"");
            let escaped_url = url.replace('\\', "\\\\").replace('"', "\\\"");
            let config = format!(
                "header = \"Authorization: Bearer {escaped_token}\"\nurl = \"{escaped_url}\"\n"
            );
            stdin.write_all(config.as_bytes()).ok()?;
            drop(stdin);
        }
        let status = child.wait().ok()?;
        if !status.success() {
            return None;
        }
        read_stable_metadata_file_snapshot(&temporary, max_bytes, "GitHub Release 制品").ok()
    })();
    fs::remove_file(&temporary).ok();
    match outcome {
        Some(bytes) => ReleaseFetchOutcome::Found(bytes),
        None => ReleaseFetchOutcome::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_test_yxp_bytes(name: &str, version: &str) -> Vec<u8> {
        let temp = tempfile_dir("yxp-build");
        let pkg = temp.join("pkg");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(
            pkg.join(MANIFEST_NAME),
            format!(
                "[包]\n格式 = 2\n名称 = \"{name}\"\n版本 = \"{version}\"\n言序 = \">=1.5.0\"\n入口 = \"src/主.yx\"\n说明 = \"测试包\"\n许可 = \"MIT\"\n\n[权限]\n文件 = []\n网络 = []\nTCP监听 = []\nUDP绑定 = []\n环境 = []\n进程 = false\n原生扩展 = false\n\n[导出]\n默认 = \"src/主.yx\"\n"
            ),
        )
        .unwrap();
        fs::write(pkg.join("src/主.yx"), "公 定 值：数 为 42；\n").unwrap();
        let out_file = temp.join(format!("{name}-{version}.yxp"));
        let manifest = load(pkg.join(MANIFEST_NAME)).unwrap();
        let artifact = pack_package(&manifest, &out_file).unwrap();
        let bytes = fs::read(&artifact.path).unwrap();
        fs::remove_dir_all(&temp).ok();
        bytes
    }

    fn tempfile_dir(label: &str) -> PathBuf {
        let seq = TEMPORARY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "yanxu-gh-release-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_github_https_repo_and_rejects_unsafe_urls() {
        assert_eq!(
            parse_github_https_repo("https://github.com/yanxulang/yanxu-http.git"),
            Some(GitHubRepoRef {
                owner: "yanxulang".into(),
                repo: "yanxu-http".into(),
            })
        );
        assert_eq!(
            parse_github_https_repo("https://github.com/alice/yanxu-redis"),
            Some(GitHubRepoRef {
                owner: "alice".into(),
                repo: "yanxu-redis".into(),
            })
        );
        assert_eq!(
            parse_github_https_repo("http://github.com/alice/yanxu-redis"),
            None
        );
        assert_eq!(
            parse_github_https_repo("https://user:pass@github.com/alice/yanxu-redis.git"),
            None
        );
        assert_eq!(
            parse_github_https_repo("https://gitlab.com/alice/yanxu-redis.git"),
            None
        );
        assert_eq!(
            parse_github_https_repo("https://github.com/alice/yanxu-redis/extra"),
            None
        );
    }

    #[test]
    fn parses_semver_tags_and_ls_remote_peeled_commits() {
        assert_eq!(parse_semver_tag("v1.2.3"), Some(Version::new(1, 2, 3)));
        assert_eq!(parse_semver_tag("1.2.3"), None);
        assert_eq!(parse_semver_tag("main"), None);

        let tag_obj = "1111111111111111111111111111111111111111";
        let commit_obj = "2222222222222222222222222222222222222222";
        let stdout = format!("{tag_obj}\trefs/tags/v1.2.3\n{commit_obj}\trefs/tags/v1.2.3^{{}}\n");
        assert_eq!(
            parse_ls_remote_tag_commit(&stdout, "v1.2.3"),
            Some(commit_obj.to_owned())
        );
        let lightweight = format!("{commit_obj}\trefs/tags/v1.2.3\n");
        assert_eq!(
            parse_ls_remote_tag_commit(&lightweight, "v1.2.3"),
            Some(commit_obj.to_owned())
        );
    }

    #[test]
    fn github_release_yxp_fast_path_verifies_sidecar_and_publishes_reusable_generation() {
        let yxp = build_test_yxp_bytes("yanxu-demo", "1.2.0");
        let digest = format!("{:x}", Sha256::digest(&yxp));
        let sidecar = format!("{digest}  yanxu-demo-1.2.0.yxp\n").into_bytes();
        let exact = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let url_root = tempfile_dir("fast-hit");

        let resolved = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else if asset_url.ends_with(".yxp.sha256") {
                    ReleaseFetchOutcome::Found(sidecar.clone())
                } else {
                    ReleaseFetchOutcome::NotFound
                }
            },
        )
        .unwrap()
        .expect("expected fast-path resolution");

        assert_eq!(resolved.1, exact);
        let manifest = load(resolved.0.join(MANIFEST_NAME)).unwrap();
        assert_eq!(manifest.name, "yanxu-demo");
        assert_eq!(manifest.version, Version::new(1, 2, 0));

        let locked_checksum = tree_checksum(&resolved.0).unwrap();
        let cached = find_cached_git_generation(&url_root, &exact, Some(&locked_checksum))
            .unwrap()
            .expect("expected offline cache hit without git store");
        assert_eq!(cached, resolved.0);
        fs::remove_dir_all(&url_root).ok();
    }

    #[test]
    fn github_release_yxp_rejects_tampered_sha256_and_manifest_mismatch() {
        let yxp = build_test_yxp_bytes("yanxu-demo", "1.2.0");
        let exact = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned();
        let url_root = tempfile_dir("tampered");

        let err = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else {
                    ReleaseFetchOutcome::Found(
                        b"0000000000000000000000000000000000000000000000000000000000000000  yanxu-demo-1.2.0.yxp\n"
                            .to_vec(),
                    )
                }
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("SHA-256 校验失败"));

        let mismatch_err = try_resolve_github_release_yxp_with_hooks(
            "yanxu-other",
            "https://github.com/alice/yanxu-other.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else {
                    ReleaseFetchOutcome::NotFound
                }
            },
        )
        .unwrap_err();
        assert!(mismatch_err.to_string().contains("包名不匹配"));

        let fallback = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact),
            |_, _, _| ReleaseFetchOutcome::NotFound,
        )
        .unwrap();
        assert!(fallback.is_none());
        fs::remove_dir_all(&url_root).ok();
    }

    #[test]
    fn github_release_edge_cases_sidecars_versions_and_guardrails() {
        // Extra URL edge cases
        assert_eq!(parse_github_https_repo("not a url"), None);
        assert_eq!(
            parse_github_https_repo("https://github.com:8443/alice/yanxu-demo"),
            None
        );
        assert_eq!(
            parse_github_https_repo("https://github.com/alice/yanxu-demo?token=1"),
            None
        );
        assert_eq!(
            parse_github_https_repo("https://github.com/alice/yanxu-demo#frag"),
            None
        );
        assert_eq!(parse_github_https_repo("https://github.com/only-one"), None);
        assert_eq!(parse_github_https_repo("https://github.com/../repo"), None);
        assert_eq!(parse_github_https_repo("https://github.com/alice/."), None);
        assert_eq!(
            parse_github_https_repo("https://github.com/alice/bad$repo"),
            None
        );
        assert_eq!(parse_semver_tag("v"), None);
        assert_eq!(parse_semver_tag("vnot-semver"), None);

        // parse_ls_remote_tag_commit malformed and invalid SHA lines
        let invalid_stdout = "no-tab-here\nnot-a-sha\trefs/tags/v1.0.0\n3333333333333333333333333333333333333333\trefs/tags/v2.0.0\n";
        assert_eq!(parse_ls_remote_tag_commit(invalid_stdout, "v1.0.0"), None);

        // parse_sha256_sidecar valid & invalid
        let upper_sha = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
        assert_eq!(
            parse_sha256_sidecar(&format!("  {upper_sha}  pkg-1.0.0.yxp\n")),
            Some(upper_sha.to_ascii_lowercase())
        );
        assert_eq!(parse_sha256_sidecar(""), None);
        assert_eq!(parse_sha256_sidecar("short-hash pkg.yxp"), None);

        // find_cached_git_generation miss paths
        let url_root = tempfile_dir("edges");
        assert_eq!(
            find_cached_git_generation(&url_root, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", None)
                .unwrap(),
            None
        );
        assert_eq!(
            find_cached_git_generation(&url_root, "not-exact-sha", Some("deadbeef")).unwrap(),
            None
        );
        assert_eq!(
            find_cached_git_generation(
                &url_root,
                "cccccccccccccccccccccccccccccccccccccccc",
                Some("deadbeef")
            )
            .unwrap(),
            None
        );

        // try_resolve_github_release_yxp empty name returns None immediately
        assert_eq!(
            try_resolve_github_release_yxp(
                "",
                "https://github.com/alice/yanxu-demo.git",
                "v1.2.0",
                &url_root,
                None
            )
            .unwrap(),
            None
        );

        // Early None returns in try_resolve_github_release_yxp_with_hooks
        assert_eq!(
            try_resolve_github_release_yxp_with_hooks(
                "yanxu-demo",
                "https://gitlab.com/alice/yanxu-demo.git",
                "v1.2.0",
                &url_root,
                None,
                |_, _| unreachable!(),
                |_, _, _| unreachable!(),
            )
            .unwrap(),
            None
        );
        assert_eq!(
            try_resolve_github_release_yxp_with_hooks(
                "yanxu-demo",
                "https://github.com/alice/yanxu-demo.git",
                "main",
                &url_root,
                None,
                |_, _| unreachable!(),
                |_, _, _| unreachable!(),
            )
            .unwrap(),
            None
        );
        assert_eq!(
            try_resolve_github_release_yxp_with_hooks(
                "yanxu-demo",
                "https://github.com/alice/yanxu-demo.git",
                "v1.2.0",
                &url_root,
                None,
                |_, _| None,
                |_, _, _| unreachable!(),
            )
            .unwrap(),
            None
        );
        assert_eq!(
            try_resolve_github_release_yxp_with_hooks(
                "yanxu-demo",
                "https://github.com/alice/yanxu-demo.git",
                "v1.2.0",
                &url_root,
                None,
                |_, _| Some("not-a-40-hex-commit".into()),
                |_, _, _| unreachable!(),
            )
            .unwrap(),
            None
        );

        let yxp = build_test_yxp_bytes("yanxu-demo", "1.2.0");
        let exact = "dddddddddddddddddddddddddddddddddddddddd".to_owned();

        // Non-UTF8 sidecar rejected
        let utf8_err = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else {
                    ReleaseFetchOutcome::Found(vec![0xff, 0xfe, 0xfd])
                }
            },
        )
        .unwrap_err();
        assert!(utf8_err.to_string().contains("不是有效 UTF-8"));

        // Malformed sidecar rejected
        let fmt_err = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else {
                    ReleaseFetchOutcome::Found(b"not-a-valid-sha256".to_vec())
                }
            },
        )
        .unwrap_err();
        assert!(fmt_err.to_string().contains("格式无效"));

        // Version mismatch between tag and manifest inside .yxp rejected
        let ver_err = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.3.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else {
                    ReleaseFetchOutcome::NotFound
                }
            },
        )
        .unwrap_err();
        assert!(ver_err.to_string().contains("版本不匹配"));

        // Cached hit short-circuits download inside try_resolve_github_release_yxp_with_hooks
        let first = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            None,
            |_, _| Some(exact.clone()),
            |asset_url, _, _| {
                if asset_url.ends_with(".yxp") {
                    ReleaseFetchOutcome::Found(yxp.clone())
                } else {
                    ReleaseFetchOutcome::NotFound
                }
            },
        )
        .unwrap()
        .unwrap();
        let checksum = tree_checksum(&first.0).unwrap();
        let cached = try_resolve_github_release_yxp_with_hooks(
            "yanxu-demo",
            "https://github.com/alice/yanxu-demo.git",
            "v1.2.0",
            &url_root,
            Some(&checksum),
            |_, _| Some(exact),
            |_, _, _| panic!("cached generation should bypass network fetch"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(cached.0, first.0);

        // download_github_release_bytes rejects insecure HTTP / credentialed URLs before spawning curl
        assert_eq!(
            download_github_release_bytes(
                "http://github.com/alice/yanxu-demo/releases/download/v1.0.0/a.yxp",
                &url_root,
                1024,
                None,
            ),
            ReleaseFetchOutcome::NotFound
        );
        assert_eq!(
            download_github_release_bytes(
                "https://user:pass@github.com/alice/yanxu-demo/releases/download/v1.0.0/a.yxp",
                &url_root,
                1024,
                Some("tok"),
            ),
            ReleaseFetchOutcome::NotFound
        );
        let _ = read_github_env_token();

        fs::remove_dir_all(&url_root).ok();
    }
}
