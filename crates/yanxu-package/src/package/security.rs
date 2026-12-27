//! 依赖来源安全校验与日志脱敏显示。

use super::*;

pub(super) const SOURCE_SECURITY_ERROR: &str = "依赖来源不得包含内嵌凭据、不安全用户信息、片段或敏感查询参数；请改用凭据管理器、SSH 密钥管理器或外部认证配置";
pub(super) const GIT_REVISION_ERROR: &str = "Git 修订名称不合法";
pub(super) const SOURCE_VALUE_MAX_BYTES: usize = 16 * 1024;
pub(super) const SOURCE_QUERY_MAX_BYTES: usize = 4 * 1024;
pub(super) const SOURCE_QUERY_MAX_FIELDS: usize = 128;
pub(super) const SOURCE_PERCENT_DECODE_ROUNDS: usize = 3;
pub(super) const SSH_USERNAME_MAX_BYTES: usize = 128;
pub(super) const SSH_HOST_MAX_BYTES: usize = 255;
pub(super) const GIT_REVISION_MAX_BYTES: usize = 1_024;
pub(super) const HIDDEN_SOURCE_VALUE: &str = "<已隐藏的不安全来源>";

pub(super) fn source_text_is_bounded(source: &str) -> bool {
    !source.is_empty()
        && source.len() <= SOURCE_VALUE_MAX_BYTES
        && !source.chars().any(char::is_control)
}

pub(super) fn sensitive_query_key(key: &str) -> bool {
    let compact = key
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "signature",
        "apikey",
        "accesskey",
        "privatekey",
        "authorization",
        "oauth",
        "bearer",
        "sessionkey",
        "sessionid",
    ]
    .iter()
    .any(|marker| compact.contains(marker))
        || key
            .split(|character: char| !character.is_ascii_alphanumeric())
            .filter(|segment| !segment.is_empty())
            .any(|segment| {
                matches!(
                    segment.to_ascii_lowercase().as_str(),
                    "auth" | "authorization" | "oauth" | "key" | "sig" | "code"
                )
            })
}

pub(super) fn inspect_query_layer(query: &str) -> Result<(), &'static str> {
    if query.len() > SOURCE_QUERY_MAX_BYTES
        || query.contains('#')
        || query.chars().any(char::is_control)
    {
        return Err(SOURCE_SECURITY_ERROR);
    }
    let mut fields = 0usize;
    for field in query.split(['&', ';', '?']) {
        fields = fields.checked_add(1).ok_or(SOURCE_SECURITY_ERROR)?;
        if fields > SOURCE_QUERY_MAX_FIELDS {
            return Err(SOURCE_SECURITY_ERROR);
        }
        let key = field.split_once('=').map_or(field, |(key, _)| key);
        if !key.is_ascii() {
            return Err(SOURCE_SECURITY_ERROR);
        }
        let normalized = key.nfkc().collect::<String>();
        if !normalized.is_ascii() || sensitive_query_key(&normalized) {
            return Err(SOURCE_SECURITY_ERROR);
        }
    }
    Ok(())
}

pub(super) fn percent_decode_source_layer(value: &str) -> Result<String, &'static str> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = bytes
            .get(index + 1)
            .copied()
            .and_then(hex)
            .ok_or(SOURCE_SECURITY_ERROR)?;
        let low = bytes
            .get(index + 2)
            .copied()
            .and_then(hex)
            .ok_or(SOURCE_SECURITY_ERROR)?;
        decoded.push((high << 4) | low);
        index += 3;
    }
    String::from_utf8(decoded).map_err(|_| SOURCE_SECURITY_ERROR)
}

pub(super) fn percent_decode_source_shape_layer(value: &str) -> String {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| {
                Some((
                    bytes.get(index + 1).copied().and_then(hex)?,
                    bytes.get(index + 2).copied().and_then(hex)?,
                ))
            })
            .flatten()
            .map(|(high, low)| (high << 4) | low)
            .filter(u8::is_ascii);
        if let Some(byte) = escaped {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).expect("ASCII percent decoding preserves UTF-8")
}

pub(super) fn validate_source_query_security(source: &str) -> Result<(), &'static str> {
    let Some((_, query)) = source.split_once('?') else {
        return Ok(());
    };
    if query.len() > SOURCE_QUERY_MAX_BYTES {
        return Err(SOURCE_SECURITY_ERROR);
    }
    let mut layer = query.to_owned();
    for depth in 0..=SOURCE_PERCENT_DECODE_ROUNDS {
        inspect_query_layer(&layer)?;
        let decoded = percent_decode_source_layer(&layer)?;
        if decoded == layer {
            return Ok(());
        }
        if depth == SOURCE_PERCENT_DECODE_ROUNDS {
            return Err(SOURCE_SECURITY_ERROR);
        }
        layer = decoded;
    }
    Err(SOURCE_SECURITY_ERROR)
}

pub(super) fn validate_source_text(source: &str) -> Result<(), &'static str> {
    if !source_text_is_bounded(source) {
        return Err(SOURCE_SECURITY_ERROR);
    }
    validate_source_query_security(source)
}

pub(super) fn valid_ssh_username(username: &str) -> bool {
    !username.is_empty()
        && username.len() <= SSH_USERNAME_MAX_BYTES
        && username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub(super) fn validate_url_source(source: &str) -> Result<url::Url, &'static str> {
    validate_source_text(source)?;
    let parsed = url::Url::parse(source).map_err(|_| SOURCE_SECURITY_ERROR)?;
    if parsed.fragment().is_some() {
        return Err(SOURCE_SECURITY_ERROR);
    }
    let authority = source
        .split_once("://")
        .map(|(_, remainder)| remainder.split(['/', '?', '#']).next().unwrap_or_default())
        .ok_or(SOURCE_SECURITY_ERROR)?;
    let at_count = authority.bytes().filter(|byte| *byte == b'@').count();
    let has_user_information =
        at_count != 0 || !parsed.username().is_empty() || parsed.password().is_some();
    if has_user_information {
        let ssh_scheme = matches!(parsed.scheme(), "ssh" | "git+ssh");
        if !ssh_scheme
            || at_count != 1
            || parsed.password().is_some()
            || !valid_ssh_username(parsed.username())
        {
            return Err(SOURCE_SECURITY_ERROR);
        }
    }
    Ok(parsed)
}

pub(super) fn parse_scp_like_git_source(
    source: &str,
) -> Result<Option<(&str, &str, &str)>, &'static str> {
    if !source.contains('@') {
        return Ok(None);
    }
    if source.bytes().filter(|byte| *byte == b'@').count() != 1 {
        return Err(SOURCE_SECURITY_ERROR);
    }
    let (username, remainder) = source.split_once('@').ok_or(SOURCE_SECURITY_ERROR)?;
    let Some((host, path)) = remainder.split_once(':') else {
        if username.contains(':') {
            return Err(SOURCE_SECURITY_ERROR);
        }
        return Ok(None);
    };
    if !valid_ssh_username(username)
        || host.is_empty()
        || host.len() > SSH_HOST_MAX_BYTES
        || path.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        || path.contains('#')
    {
        return Err(SOURCE_SECURITY_ERROR);
    }
    Ok(Some((username, host, path)))
}

pub(super) fn looks_like_uri_scheme(source: &str) -> bool {
    let Some((scheme, _)) = source.split_once(':') else {
        return false;
    };
    if scheme.len() == 1 && scheme.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// 在来源进入网络命令、锁文件或诊断前拒绝内嵌认证信息。
#[doc(hidden)]
pub fn validate_source_url_security(source: &str) -> Result<(), &'static str> {
    validate_source_text(source)?;
    if source.contains("://") {
        validate_url_source(source)?;
    } else if parse_scp_like_git_source(source)?.is_some() {
        validate_source_query_security(source)?;
    }
    Ok(())
}

/// 校验本地来源路径文本，保留普通文件名中的 `#`。
#[doc(hidden)]
pub fn validate_local_source_path_text(source: &str) -> Result<(), &'static str> {
    validate_source_text(source)?;
    let mut layer = source.to_owned();
    for depth in 0..=SOURCE_PERCENT_DECODE_ROUNDS {
        validate_source_query_security(&layer)?;
        if layer.contains("://")
            || looks_like_uri_scheme(&layer)
            || parse_scp_like_git_source(&layer)?.is_some()
        {
            return Err(SOURCE_SECURITY_ERROR);
        }
        let decoded = percent_decode_source_shape_layer(&layer);
        if decoded == layer {
            return Ok(());
        }
        if depth == SOURCE_PERCENT_DECODE_ROUNDS {
            return Err(SOURCE_SECURITY_ERROR);
        }
        layer = decoded;
    }
    Err(SOURCE_SECURITY_ERROR)
}

/// 校验 Git 来源的传输类型、认证形状和查询字段。
#[doc(hidden)]
pub fn validate_git_source_security(source: &str) -> Result<(), &'static str> {
    validate_source_text(source)?;
    if source.contains("://") {
        let parsed = validate_url_source(source)?;
        if !matches!(parsed.scheme(), "file" | "https" | "ssh" | "git+ssh")
            || (parsed.scheme() != "file" && parsed.host_str().is_none())
        {
            return Err(SOURCE_SECURITY_ERROR);
        }
        return Ok(());
    }
    if source.contains('@') {
        return parse_scp_like_git_source(source)
            .and_then(|source| source.map(|_| ()).ok_or(SOURCE_SECURITY_ERROR));
    }
    validate_local_source_path_text(source)
}

/// 校验索引来源；远程索引只允许 HTTPS，本地路径与 file URL 仍可用。
#[doc(hidden)]
pub fn validate_registry_source_security(source: &str) -> Result<(), &'static str> {
    validate_source_text(source)?;
    if source.contains("://") {
        let parsed = validate_url_source(source)?;
        if (parsed.scheme() == "https" && parsed.host_str().is_some()) || parsed.scheme() == "file"
        {
            return Ok(());
        }
        return Err(SOURCE_SECURITY_ERROR);
    }
    validate_local_source_path_text(source)
}

/// 校验索引制品地址；网络制品只允许 HTTPS。
#[doc(hidden)]
pub fn validate_artifact_source_security(source: &str) -> Result<(), &'static str> {
    validate_registry_source_security(source)
}

/// 校验漏洞参考地址；远程参考必须使用 HTTPS。
#[doc(hidden)]
pub fn validate_advisory_source_security(source: &str) -> Result<(), &'static str> {
    let parsed = validate_url_source(source)?;
    if parsed.scheme() == "https" && parsed.host_str().is_some() {
        Ok(())
    } else {
        Err(SOURCE_SECURITY_ERROR)
    }
}

pub(super) fn validate_git_revision_security(revision: &str) -> Result<(), &'static str> {
    if revision.is_empty()
        || revision.len() > GIT_REVISION_MAX_BYTES
        || revision.starts_with('-')
        || revision.starts_with('+')
        || revision.contains('#')
        || revision.contains(':')
        || revision.contains('*')
        || revision.chars().any(char::is_control)
    {
        return Err(GIT_REVISION_ERROR);
    }
    validate_local_source_path_text(revision).map_err(|_| GIT_REVISION_ERROR)
}

/// 判断远程来源是否为不携带内嵌认证信息的 HTTPS URL。
#[doc(hidden)]
pub fn secure_https_source(source: &str) -> bool {
    validate_url_source(source)
        .is_ok_and(|parsed| parsed.scheme() == "https" && parsed.host_str().is_some())
}

/// 校验一个公开依赖声明是否可以安全持久化和显示。
#[doc(hidden)]
pub fn validate_dependency_source_security(dependency: &Dependency) -> Result<(), &'static str> {
    match dependency {
        Dependency::Path { path, .. } => path
            .to_str()
            .ok_or(SOURCE_SECURITY_ERROR)
            .and_then(validate_local_source_path_text),
        Dependency::Git { url, revision, .. } => validate_git_source_security(url)
            .and_then(|()| validate_git_revision_security(revision)),
        Dependency::Registry { registry, .. } => validate_registry_source_security(registry),
    }
}

pub(super) fn validate_locked_dependency_source(source: &str) -> Result<(), &'static str> {
    let (kind, value) = source.split_once(':').ok_or(SOURCE_SECURITY_ERROR)?;
    if value.is_empty() {
        return Err(SOURCE_SECURITY_ERROR);
    }
    match kind {
        "path" => validate_local_source_path_text(value),
        "git" => validate_git_source_security(value),
        "registry" => validate_registry_source_security(value),
        _ => Err(SOURCE_SECURITY_ERROR),
    }
}

pub(super) fn validate_lock_source_security(
    path: &Path,
    lock: &LockFile,
) -> Result<(), ManifestError> {
    if lock.packages.iter().any(|package| {
        validate_locked_dependency_source(&package.source).is_err()
            || package
                .revision
                .as_deref()
                .is_some_and(|revision| validate_git_revision_security(revision).is_err())
    }) {
        return Err(manifest_error(path, None, SOURCE_SECURITY_ERROR));
    }
    Ok(())
}

/// 返回可用于诊断或结构化输出的来源值；不安全值永远不会部分回显。
#[doc(hidden)]
pub fn safe_source_value_for_display(source: &str) -> String {
    if validate_git_source_security(source).is_ok()
        || validate_registry_source_security(source).is_ok()
        || validate_advisory_source_security(source).is_ok()
        || validate_local_source_path_text(source).is_ok()
    {
        source.to_owned()
    } else {
        HIDDEN_SOURCE_VALUE.into()
    }
}

/// 返回经过本地路径策略校验的可显示文本。
#[doc(hidden)]
pub fn safe_local_source_path_for_display(path: &Path) -> String {
    path.to_str()
        .filter(|source| validate_local_source_path_text(source).is_ok())
        .map(str::to_owned)
        .unwrap_or_else(|| HIDDEN_SOURCE_VALUE.into())
}

/// 返回经过 Git 来源策略校验的可显示文本。
#[doc(hidden)]
pub fn safe_git_source_value_for_display(source: &str) -> String {
    if validate_git_source_security(source).is_ok() {
        source.to_owned()
    } else {
        HIDDEN_SOURCE_VALUE.into()
    }
}

/// 返回经过索引来源策略校验的可显示文本。
#[doc(hidden)]
pub fn safe_registry_source_value_for_display(source: &str) -> String {
    if validate_registry_source_security(source).is_ok() {
        source.to_owned()
    } else {
        HIDDEN_SOURCE_VALUE.into()
    }
}

/// 返回经过制品来源策略校验的可显示文本。
#[doc(hidden)]
pub fn safe_artifact_source_value_for_display(source: &str) -> String {
    if validate_artifact_source_security(source).is_ok() {
        source.to_owned()
    } else {
        HIDDEN_SOURCE_VALUE.into()
    }
}

/// 返回经过漏洞参考来源策略校验的可显示文本。
#[doc(hidden)]
pub fn safe_advisory_source_value_for_display(source: &str) -> String {
    if validate_advisory_source_security(source).is_ok() {
        source.to_owned()
    } else {
        HIDDEN_SOURCE_VALUE.into()
    }
}

/// 返回经过 Git 修订策略校验的可显示文本。
#[doc(hidden)]
pub fn safe_git_revision_for_display(revision: &str) -> String {
    if validate_git_revision_security(revision).is_ok() {
        revision.to_owned()
    } else {
        "<已隐藏的不安全修订>".into()
    }
}

/// 对锁文件中的带类型来源执行同样的全值脱敏。
#[doc(hidden)]
pub fn safe_dependency_source_for_display(source: &str) -> String {
    if validate_locked_dependency_source(source).is_ok() {
        source.to_owned()
    } else {
        match source.split_once(':').map(|(kind, _)| kind) {
            Some("path") => format!("path:{HIDDEN_SOURCE_VALUE}"),
            Some("git") => format!("git:{HIDDEN_SOURCE_VALUE}"),
            Some("registry") => format!("registry:{HIDDEN_SOURCE_VALUE}"),
            _ => HIDDEN_SOURCE_VALUE.into(),
        }
    }
}

pub(super) fn secure_git_source(url: &str) -> bool {
    if validate_git_source_security(url).is_err() || url.starts_with('-') {
        return false;
    }
    if url.contains("://") {
        return url::Url::parse(url).is_ok_and(|parsed| {
            matches!(parsed.scheme(), "file" | "https" | "ssh" | "git+ssh")
                && (parsed.scheme() == "file" || parsed.host_str().is_some())
        });
    }
    Path::new(url).exists() || parse_scp_like_git_source(url).is_ok_and(|source| source.is_some())
}
