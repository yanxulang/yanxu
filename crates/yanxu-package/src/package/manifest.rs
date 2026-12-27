//! `言序.toml` 清单模板、编辑、解析与规范化。

use super::*;

/// 生成格式 2 的最小项目清单。创建目录与源码模板仍由上层工程工具负责。
pub fn manifest_template(name: &str) -> Result<String, String> {
    validate_package_name(name)?;
    Ok(format!(
        "[包]\n格式 = 2\n名称 = {name:?}\n版本 = \"0.1.0\"\n言序 = \">=1.1.7\"\n入口 = \"src/主.yx\"\n\n[依赖]\n\n[权限]\n文件 = []\n网络 = []\n本地网络 = false\nTCP监听 = []\nUDP绑定 = []\n环境 = []\n进程 = false\n原生扩展 = false\n图形界面 = false\n剪贴板 = false\n文件对话框 = false\n系统通知 = false\n托盘 = false\n打开外部地址 = false\n全局快捷键 = false\n\n[导出]\n默认 = \"src/主.yx\"\n\n[构建]\n目标 = \"字节码\"\n"
    ))
}

/// Generate the official graphical application template consumed by yanbao.
/// Registry resolution is the release default; a path may be supplied by
/// workspace tooling and tests without changing package semantics.
pub fn gui_manifest_template(name: &str, gui_path: Option<&Path>) -> Result<String, String> {
    validate_package_name(name)?;
    let identifier = format!("dev.yanxu.app-{}", &short_hash(name)[..12]);
    let dependency = gui_path.map_or_else(
        || "言窗 = { 包 = \"yanxu-gui\", 版 = \"^1.0\" }".to_string(),
        |path| {
            format!(
                "言窗 = {{ 包 = \"yanxu-gui\", 路径 = {:?}, 版 = \"^1.0\" }}",
                path.to_string_lossy()
            )
        },
    );
    Ok(format!(
        "[包]\n格式 = 2\n名称 = {name:?}\n版本 = \"0.1.0\"\n言序 = \">=1.1.15\"\n入口 = \"src/主.yx\"\n\n[依赖]\n{dependency}\n\n[应用]\n类型 = \"图形\"\n名称 = {name:?}\n标识 = {identifier:?}\n版本 = \"0.1.0\"\n\n[应用.窗口]\n宽 = 800\n高 = 600\n最小宽 = 480\n最小高 = 320\n可缩放 = true\n高分屏 = true\n\n[权限]\n文件 = []\n网络 = []\n本地网络 = false\nTCP监听 = []\nUDP绑定 = []\n环境 = []\n进程 = false\n原生扩展 = true\n图形界面 = true\n剪贴板 = false\n文件对话框 = false\n系统通知 = false\n托盘 = false\n打开外部地址 = false\n全局快捷键 = false\n\n[导出]\n默认 = \"src/主.yx\"\n\n[构建]\n目标 = \"字节码\"\n"
    ))
}

/// 使用包核心的唯一清单语义增删依赖。写入后会立即重新加载验证；失败时恢复原文。
pub fn edit_dependency(
    manifest_path: impl AsRef<Path>,
    alias: &str,
    package_name: Option<&str>,
    dependency: Option<&Dependency>,
    development: bool,
) -> Result<Manifest, ManifestError> {
    validate_package_name(alias)
        .map_err(|message| manifest_error(manifest_path.as_ref(), None, message))?;
    let manifest_path = manifest_path.as_ref();
    if let Some(dependency) = dependency {
        validate_dependency_source_security(dependency)
            .map_err(|message| manifest_error(manifest_path, None, message))?;
    }
    let root = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let _project_lock = acquire_project_lock(root)?;
    let original = String::from_utf8(read_stable_metadata_file_snapshot(
        manifest_path,
        MANIFEST_MAX_BYTES,
        "包清单",
    )?)
    .map_err(|error| manifest_error(manifest_path, None, format!("包清单不是 UTF-8：{error}")))?;
    parse(&original, manifest_path.to_path_buf(), root.to_path_buf())?;
    let normalized = normalize_manifest_toml(&original);
    let mut document: toml::Value = toml::from_str(&normalized)
        .map_err(|error| sanitized_manifest_toml_error(manifest_path, &normalized, &error))?;
    let root = document
        .as_table_mut()
        .ok_or_else(|| manifest_error(manifest_path, None, "清单根必须为 TOML 表"))?;
    let aliases = if development {
        ["开发依赖", "dev-dependencies"]
    } else {
        ["依赖", "dependencies"]
    };
    let table_key = aliases
        .iter()
        .find(|key| root.contains_key(**key))
        .copied()
        .unwrap_or(aliases[0]);
    if !root.contains_key(table_key) {
        root.insert(table_key.into(), toml::Value::Table(toml::map::Map::new()));
    }
    let table = root
        .get_mut(table_key)
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| manifest_error(manifest_path, None, format!("【{table_key}】须为表")))?;
    match dependency {
        Some(dependency) => {
            let actual = package_name.unwrap_or(alias);
            validate_package_name(actual)
                .map_err(|message| manifest_error(manifest_path, None, message))?;
            table.insert(
                alias.into(),
                dependency_manifest_value(alias, actual, dependency),
            );
        }
        None => {
            if table.remove(alias).is_none() {
                return Err(manifest_error(
                    manifest_path,
                    None,
                    format!("未声明依赖别名“{alias}”"),
                ));
            }
        }
    }
    let updated = toml::to_string_pretty(&document)
        .map_err(|error| manifest_error(manifest_path, None, format!("不能生成清单：{error}")))?;
    atomic_write(manifest_path, updated.as_bytes(), "清单")?;
    match load(manifest_path) {
        Ok(manifest) => {
            graph_cache()
                .lock()
                .expect("graph cache poisoned")
                .remove(&graph_cache_key(&manifest.root));
            Ok(manifest)
        }
        Err(error) => {
            let _ = atomic_write(manifest_path, original.as_bytes(), "清单回滚");
            Err(error)
        }
    }
}

/// 通过包核心原子写入或移除应用配置，写入后使用同一清单解析器复核。
pub fn edit_application(
    manifest_path: impl AsRef<Path>,
    application: Option<&ApplicationConfigEdit>,
) -> Result<Manifest, ManifestError> {
    let manifest_path = manifest_path.as_ref();
    let root = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let _project_lock = acquire_project_lock(root)?;
    let original = String::from_utf8(read_stable_metadata_file_snapshot(
        manifest_path,
        MANIFEST_MAX_BYTES,
        "包清单",
    )?)
    .map_err(|error| manifest_error(manifest_path, None, format!("包清单不是 UTF-8：{error}")))?;
    parse(&original, manifest_path.to_path_buf(), root.to_path_buf())?;
    let normalized = normalize_manifest_toml(&original);
    let mut document: toml::Value = toml::from_str(&normalized)
        .map_err(|error| sanitized_manifest_toml_error(manifest_path, &normalized, &error))?;
    let document = document
        .as_table_mut()
        .ok_or_else(|| manifest_error(manifest_path, None, "清单根必须为 TOML 表"))?;
    document.remove("应用");
    document.remove("application");
    if let Some(application) = application {
        let mut table = toml::map::Map::new();
        table.insert(
            "类型".into(),
            toml::Value::String(application.kind.as_str().into()),
        );
        table.insert("名称".into(), toml::Value::String(application.name.clone()));
        table.insert(
            "标识".into(),
            toml::Value::String(application.identifier.clone()),
        );
        table.insert(
            "版本".into(),
            toml::Value::String(application.version.clone()),
        );
        if let Some(icon) = &application.icon {
            table.insert(
                "图标".into(),
                toml::Value::String(icon.to_string_lossy().into_owned()),
            );
        }
        if let Some(company) = &application.company {
            table.insert("公司".into(), toml::Value::String(company.clone()));
        }
        if let Some(version) = &application.minimum_system_version {
            table.insert("最低系统版本".into(), toml::Value::String(version.clone()));
        }
        let window = &application.window;
        let mut window_table = toml::map::Map::new();
        for (name, value) in [
            ("宽", window.width),
            ("高", window.height),
            ("最小宽", window.minimum_width),
            ("最小高", window.minimum_height),
        ] {
            window_table.insert(name.into(), toml::Value::Integer(i64::from(value)));
        }
        if let Some(value) = window.maximum_width {
            window_table.insert("最大宽".into(), toml::Value::Integer(i64::from(value)));
        }
        if let Some(value) = window.maximum_height {
            window_table.insert("最大高".into(), toml::Value::Integer(i64::from(value)));
        }
        window_table.insert("可缩放".into(), toml::Value::Boolean(window.resizable));
        window_table.insert("高分屏".into(), toml::Value::Boolean(window.high_dpi));
        table.insert("窗口".into(), toml::Value::Table(window_table));
        document.insert("应用".into(), toml::Value::Table(table));
    }
    let updated = toml::to_string_pretty(&document)
        .map_err(|error| manifest_error(manifest_path, None, format!("不能生成清单：{error}")))?;
    atomic_write(manifest_path, updated.as_bytes(), "清单")?;
    match load(manifest_path) {
        Ok(manifest) => {
            graph_cache()
                .lock()
                .expect("graph cache poisoned")
                .remove(&graph_cache_key(&manifest.root));
            Ok(manifest)
        }
        Err(error) => {
            let _ = atomic_write(manifest_path, original.as_bytes(), "清单回滚");
            Err(error)
        }
    }
}

pub(super) fn dependency_manifest_value(
    alias: &str,
    package_name: &str,
    dependency: &Dependency,
) -> toml::Value {
    let mut table = toml::map::Map::new();
    if alias != package_name {
        table.insert("包".into(), toml::Value::String(package_name.into()));
    }
    match dependency {
        Dependency::Path { path, requirement } => {
            table.insert(
                "路径".into(),
                toml::Value::String(path.to_string_lossy().into_owned()),
            );
            if let Some(requirement) = requirement {
                table.insert("版".into(), toml::Value::String(requirement.to_string()));
            }
        }
        Dependency::Git {
            url,
            revision,
            requirement,
        } => {
            table.insert("git".into(), toml::Value::String(url.clone()));
            table.insert("修订".into(), toml::Value::String(revision.clone()));
            if let Some(requirement) = requirement {
                table.insert("版".into(), toml::Value::String(requirement.to_string()));
            }
        }
        Dependency::Registry {
            requirement,
            registry,
        } => {
            table.insert("版".into(), toml::Value::String(requirement.to_string()));
            if registry != DEFAULT_REGISTRY {
                table.insert("源".into(), toml::Value::String(registry.clone()));
            }
        }
    }
    toml::Value::Table(table)
}

pub(super) fn direct_dependencies(
    graph: &ResolutionGraph,
    edges: &BTreeMap<String, String>,
    path: &Path,
) -> Result<BTreeMap<String, ResolvedDependency>, ManifestError> {
    edges
        .iter()
        .map(|(alias, id)| {
            graph
                .packages
                .get(id)
                .cloned()
                .map(|dependency| (alias.clone(), dependency))
                .ok_or_else(|| {
                    manifest_error(path, None, format!("依赖边“{alias}”指向不存在的“{id}”"))
                })
        })
        .collect()
}
pub(super) fn parse(text: &str, path: PathBuf, root: PathBuf) -> Result<Manifest, ManifestError> {
    let normalized = normalize_manifest_toml(text);
    let document: toml::Value = toml::from_str(&normalized)
        .map_err(|error| sanitized_manifest_toml_error(&path, &normalized, &error))?;
    let package = table_alias(&document, &["包", "package"])
        .ok_or_else(|| manifest_error(&path, None, "缺少【包】表"))?;
    let format_version = integer_alias(package, &["格式", "format"]).unwrap_or(1);
    if !SUPPORTED_MANIFEST_FORMATS.contains(&(format_version as u32)) {
        return Err(manifest_error(
            &path,
            None,
            format!("不支持包清单格式版本 {format_version}，本运行时支持版本 1、2"),
        ));
    }
    let name = string_alias(package, &["名", "名称", "name"])
        .ok_or_else(|| manifest_error(&path, None, "【包】缺少字符串“名”"))?;
    validate_package_name(name).map_err(|message| manifest_error(&path, None, message))?;
    let raw_version = string_alias(package, &["版", "版本", "version"])
        .ok_or_else(|| manifest_error(&path, None, "【包】缺少字符串“版”"))?;
    let version = Version::parse(raw_version)
        .map_err(|error| manifest_error(&path, None, format!("包版本须为语义化版本：{error}")))?;
    let entry = manifest_relative_path(
        string_alias(package, &["入口", "entry"])
            .ok_or_else(|| manifest_error(&path, None, "【包】缺少字符串“入口”"))?,
        &path,
        "入口",
    )?;
    validate_entry(&entry).map_err(|message| manifest_error(&path, None, message))?;
    let description = string_alias(package, &["说明", "description"]).map(str::to_owned);
    let license = string_alias(package, &["许可", "license"]).map(str::to_owned);
    let authors = array_alias(package, &["作者", "authors"])
        .unwrap_or_default()
        .into_iter()
        .map(str::to_owned)
        .collect();

    let minimum_yanxu = string_alias(package, &["言序", "yanxu"])
        .map(VersionReq::parse)
        .transpose()
        .map_err(|error| manifest_error(&path, None, format!("最低言序版本要求无效：{error}")))?;

    let mut dependencies = BTreeMap::new();
    let mut dependency_packages = BTreeMap::new();
    if let Some(table) = table_alias(&document, &["依赖", "dependencies"]) {
        for (dependency_name, value) in table {
            validate_package_name(dependency_name)
                .map_err(|message| manifest_error(&path, None, message))?;
            dependencies.insert(
                dependency_name.clone(),
                parse_dependency(value, &path, dependency_name)?,
            );
            dependency_packages.insert(
                dependency_name.clone(),
                dependency_package_name(value, dependency_name, &path)?,
            );
        }
    }
    let mut dev_dependencies = BTreeMap::new();
    let mut dev_dependency_packages = BTreeMap::new();
    if let Some(table) = table_alias(&document, &["开发依赖", "dev-dependencies"]) {
        for (dependency_name, value) in table {
            validate_package_name(dependency_name)
                .map_err(|message| manifest_error(&path, None, message))?;
            dev_dependencies.insert(
                dependency_name.clone(),
                parse_dependency(value, &path, dependency_name)?,
            );
            dev_dependency_packages.insert(
                dependency_name.clone(),
                dependency_package_name(value, dependency_name, &path)?,
            );
        }
    }

    let mut exports = BTreeMap::new();
    if let Some(table) = table_alias(&document, &["导出", "exports"]) {
        for (name, value) in table {
            let export = value.as_str().ok_or_else(|| {
                manifest_error(&path, None, format!("导出“{name}”须为相对 .yx 文卷"))
            })?;
            let export = manifest_relative_path(export, &path, &format!("导出“{name}”"))?;
            validate_entry(&export).map_err(|message| manifest_error(&path, None, message))?;
            exports.insert(name.clone(), export);
        }
    }
    exports
        .entry("默认".into())
        .or_insert_with(|| entry.clone());

    let resources = table_alias(&document, &["资源", "resources"])
        .and_then(|table| array_alias(table, &["目录", "directories"]))
        .unwrap_or_default()
        .into_iter()
        .map(|resource| {
            let resource = manifest_relative_path(resource, &path, "资源")?;
            validate_relative_path(&resource, "资源")?;
            Ok(resource)
        })
        .collect::<Result<Vec<_>, ManifestError>>()?;

    let build_table = table_alias(&document, &["构建", "build"]);
    let max_steps = match build_table
        .and_then(|table| table.get("最大步数").or_else(|| table.get("max_steps")))
    {
        None => None,
        Some(toml::Value::Integer(0)) => Some(u64::MAX),
        Some(toml::Value::Integer(value)) if *value > 0 => Some(*value as u64),
        Some(toml::Value::String(text))
            if matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "unlimited" | "无限"
            ) =>
        {
            Some(u64::MAX)
        }
        Some(_) => {
            return Err(manifest_error(
                &path,
                None,
                "构建配置“最大步数”须为非负整数（0 表示无上限）或“无限”",
            ));
        }
    };
    let build = BuildConfig {
        target: build_table
            .and_then(|table| string_alias(table, &["目标", "target"]))
            .unwrap_or("字节码")
            .to_owned(),
        max_steps,
    };
    if !matches!(build.target.as_str(), "字节码" | "bytecode") {
        return Err(manifest_error(
            &path,
            None,
            format!(
                "言序 {} 仅支持“字节码”构建目标，不支持“{}”",
                env!("CARGO_PKG_VERSION"),
                build.target
            ),
        ));
    }

    let workspace_members = table_alias(&document, &["工作区", "workspace"])
        .and_then(|table| array_alias(table, &["成员", "members"]))
        .unwrap_or_default()
        .into_iter()
        .map(|member| {
            let member = manifest_relative_path(member, &path, "工作区成员")?;
            validate_relative_path(&member, "工作区成员")?;
            Ok(member)
        })
        .collect::<Result<Vec<_>, ManifestError>>()?;

    let native = parse_native_package(&document, &path)?;
    let application = parse_application_config(&document, &path, &root)?;
    let mut permissions = crate::permissions::PermissionSet::sandboxed();
    if let Some(table) = table_alias(&document, &["权限", "permissions"]) {
        for permission_path in array_alias(table, &["文件", "file"]).unwrap_or_default() {
            if matches!(permission_path.trim(), "*" | "任意") {
                permissions = permissions.allow_all_files();
            } else {
                let permission_path = manifest_relative_path(permission_path, &path, "权限文件")?;
                permissions = permissions.allow_file(root.join(permission_path));
            }
        }
        for host in array_alias(table, &["网络", "network"]).unwrap_or_default() {
            permissions = permissions.allow_network(host);
        }
        if bool_alias(table, &["本地网络", "local_network"]).unwrap_or(false) {
            permissions = permissions.allow_local_network();
        }
        for host in array_alias(table, &["TCP监听", "tcp_listen"]).unwrap_or_default() {
            permissions = permissions.allow_tcp_listen(host);
        }
        for host in array_alias(table, &["UDP绑定", "udp_bind"]).unwrap_or_default() {
            permissions = permissions.allow_udp_bind(host);
        }
        for variable in array_alias(table, &["环境", "environment"]).unwrap_or_default() {
            permissions = permissions.allow_environment(variable);
        }
        if bool_alias(table, &["进程", "process"]).unwrap_or(false) {
            permissions = permissions.allow_process();
        }
        if bool_alias(table, &["原生扩展", "native_extensions"]).unwrap_or(false) {
            permissions = permissions.allow_native_extensions();
        }
        if bool_alias(table, &["图形界面", "gui", "graphical_interface"]).unwrap_or(false) {
            permissions = permissions.allow_graphical_interface();
        }
        if bool_alias(table, &["剪贴板", "clipboard"]).unwrap_or(false) {
            permissions = permissions.allow_clipboard();
        }
        if bool_alias(table, &["文件对话框", "file_dialog"]).unwrap_or(false) {
            permissions = permissions.allow_file_dialog();
        }
        if bool_alias(table, &["系统通知", "system_notifications"]).unwrap_or(false) {
            permissions = permissions.allow_system_notifications();
        }
        if bool_alias(table, &["托盘", "tray"]).unwrap_or(false) {
            permissions = permissions.allow_tray();
        }
        if bool_alias(table, &["打开外部地址", "open_external_url"]).unwrap_or(false) {
            permissions = permissions.allow_open_external_url();
        }
        if bool_alias(table, &["全局快捷键", "global_shortcuts"]).unwrap_or(false) {
            permissions = permissions.allow_global_shortcuts();
        }
    }
    if application
        .as_ref()
        .is_some_and(|application| application.kind == ApplicationKind::Graphical)
        && !permissions.graphical_interface_allowed()
    {
        return Err(manifest_error(
            &path,
            None,
            "图形应用必须在【权限】中声明“图形界面 = true”",
        ));
    }
    Ok(Manifest {
        format_version: format_version as u32,
        name: name.into(),
        version,
        entry,
        description,
        license,
        authors,
        minimum_yanxu,
        dependencies,
        dependency_packages,
        dev_dependencies,
        dev_dependency_packages,
        exports,
        resources,
        build,
        application,
        workspace_members,
        native,
        permissions,
        root,
        path,
    })
}

pub(super) fn sanitized_manifest_toml_error(
    path: &Path,
    normalized: &str,
    error: &toml::de::Error,
) -> ManifestError {
    let line = error
        .span()
        .and_then(|span| normalized.as_bytes().get(..span.start))
        .map(|prefix| prefix.iter().filter(|byte| **byte == b'\n').count() + 1);
    manifest_error(path, line, MANIFEST_TOML_SYNTAX_ERROR)
}

/// 将言序允许的中文裸键补成标准 TOML 引号键。
///
/// TOML 裸键仅接受 ASCII，而言序清单允许惯用的`[包]`、`名 =`。这里仅
/// 为键补引号，字符串值、注释与行数保持不变。已经使用单引号或双引号的
/// 标准 TOML 键也保持不变，包管理器和编辑器可直接复用此兼容规则。
pub fn normalize_manifest_toml(text: &str) -> String {
    text.lines()
        .map(|line| {
            let indentation = &line[..line.len() - line.trim_start().len()];
            let trimmed = line.trim_start();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.starts_with("[[") {
                let section = &trimmed[1..trimmed.len() - 1];
                if !section.starts_with(['\'', '"']) && !section.is_ascii() {
                    let section = section
                        .split('.')
                        .map(|component| {
                            if component.is_ascii() {
                                component.to_owned()
                            } else {
                                format!("\"{component}\"")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(".");
                    return format!("{indentation}[{section}]");
                }
            }
            let mut normalized = line.to_owned();
            if let Some(equal) = trimmed.find('=') {
                let key = trimmed[..equal].trim();
                if !key.starts_with(['\'', '"']) && !key.is_ascii() {
                    let absolute = indentation.len();
                    normalized.replace_range(
                        absolute..absolute + trimmed[..equal].trim_end().len(),
                        &format!("\"{key}\""),
                    );
                }
            }
            normalized = normalize_inline_source_keys(&normalized);
            normalized
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn normalize_inline_source_keys(line: &str) -> String {
    let mut normalized = line.to_owned();
    for key in ["包", "路径", "版", "修订", "源"] {
        for separator in ['{', ','] {
            for spacing in ["", " "] {
                for equals in ["=", " ="] {
                    let bare = format!("{separator}{spacing}{key}{equals}");
                    let quoted = format!("{separator}{spacing}\"{key}\"{equals}");
                    normalized = normalized.replace(&bare, &quoted);
                }
            }
        }
    }
    normalized
}

pub(super) fn parse_dependency(
    value: &toml::Value,
    manifest_path: &Path,
    name: &str,
) -> Result<Dependency, ManifestError> {
    if let Some(path) = value.as_str() {
        validate_local_source_path_text(path)
            .map_err(|message| manifest_error(manifest_path, None, message))?;
        let dependency = Dependency::Path {
            path: manifest_dependency_path(path, manifest_path, &format!("依赖“{name}”路径"))?,
            requirement: None,
        };
        validate_dependency_source_security(&dependency)
            .map_err(|message| manifest_error(manifest_path, None, message))?;
        return Ok(dependency);
    }
    let table = value.as_table().ok_or_else(|| {
        manifest_error(
            manifest_path,
            None,
            format!("依赖“{name}”须为路径字符串或来源表"),
        )
    })?;
    let requirement = string_alias(table, &["版", "version"])
        .map(VersionReq::parse)
        .transpose()
        .map_err(|error| {
            manifest_error(
                manifest_path,
                None,
                format!("依赖“{name}”版本要求无效：{error}"),
            )
        })?;
    if let Some(path) = string_alias(table, &["路径", "path"]) {
        validate_local_source_path_text(path)
            .map_err(|message| manifest_error(manifest_path, None, message))?;
        let dependency = Dependency::Path {
            path: manifest_dependency_path(path, manifest_path, &format!("依赖“{name}”路径"))?,
            requirement,
        };
        validate_dependency_source_security(&dependency)
            .map_err(|message| manifest_error(manifest_path, None, message))?;
        return Ok(dependency);
    }
    if let Some(url) = string_alias(table, &["git", "Git"]) {
        let dependency = Dependency::Git {
            url: url.into(),
            revision: string_alias(table, &["修订", "rev", "revision"])
                .unwrap_or("HEAD")
                .into(),
            requirement,
        };
        validate_dependency_source_security(&dependency)
            .map_err(|message| manifest_error(manifest_path, None, message))?;
        return Ok(dependency);
    }
    let requirement = requirement.ok_or_else(|| {
        manifest_error(manifest_path, None, format!("索引依赖“{name}”必须给出“版”"))
    })?;
    let dependency = Dependency::Registry {
        requirement,
        registry: string_alias(table, &["源", "registry"])
            .unwrap_or(DEFAULT_REGISTRY)
            .into(),
    };
    validate_dependency_source_security(&dependency)
        .map_err(|message| manifest_error(manifest_path, None, message))?;
    Ok(dependency)
}

pub(super) fn dependency_package_name(
    value: &toml::Value,
    alias: &str,
    manifest_path: &Path,
) -> Result<String, ManifestError> {
    let package = value
        .as_table()
        .and_then(|table| string_alias(table, &["包", "package"]))
        .unwrap_or(alias);
    validate_package_name(package)
        .map_err(|message| manifest_error(manifest_path, None, message))?;
    Ok(package.to_owned())
}

pub(super) fn parse_native_package(
    document: &toml::Value,
    manifest_path: &Path,
) -> Result<Option<NativePackage>, ManifestError> {
    let Some(table) = table_alias(document, &["原生", "native"]) else {
        return Ok(None);
    };
    let abi_version = integer_alias(table, &["ABI", "abi"]).unwrap_or(2);
    if abi_version != 2 {
        return Err(manifest_error(
            manifest_path,
            None,
            format!(
                "不支持原生扩展 ABI {abi_version}，言序 {} 仅支持 ABI 2（ABI v1 已移除）",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    let mut artifacts = BTreeMap::new();
    for (os, architectures) in table {
        if matches!(os.as_str(), "ABI" | "abi") {
            continue;
        }
        let Some(architectures) = architectures.as_table() else {
            continue;
        };
        for (architecture, artifact) in architectures {
            let Some(artifact) = artifact.as_table() else {
                continue;
            };
            let target = native_target(os, architecture);
            let path = string_alias(artifact, &["文件", "file", "path"]).ok_or_else(|| {
                manifest_error(
                    manifest_path,
                    None,
                    format!("原生制品 {os}.{architecture} 缺少文件路径"),
                )
            })?;
            let checksum = string_alias(artifact, &["校验和", "checksum"]).ok_or_else(|| {
                manifest_error(
                    manifest_path,
                    None,
                    format!("原生制品 {os}.{architecture} 缺少 SHA-256 校验和"),
                )
            })?;
            let relative = manifest_relative_path(
                path,
                manifest_path,
                &format!("原生制品 {os}.{architecture}"),
            )?;
            validate_relative_path(&relative, "原生制品")?;
            if checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(manifest_error(
                    manifest_path,
                    None,
                    format!("原生制品 {os}.{architecture} 的校验和须为 64 位十六进制 SHA-256"),
                ));
            }
            let package_root = manifest_path.parent().unwrap_or_else(|| Path::new("."));
            let full_path = resolve_existing_package_path(
                package_root,
                &relative,
                PackagePathPurpose::ManifestReference,
            )
            .map_err(|error| package_path_manifest_error(manifest_path, error))?;
            let metadata = fs::symlink_metadata(&full_path).map_err(|error| {
                manifest_error(&full_path, None, format!("不能检查原生制品：{error}"))
            })?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(manifest_error(
                    &full_path,
                    None,
                    "原生制品必须是普通文件，不得为符号链接或特殊文件",
                ));
            }
            if metadata.len() > NATIVE_ARTIFACT_MAX_BYTES {
                return Err(manifest_error(
                    &full_path,
                    None,
                    format!("原生制品不得超过 {NATIVE_ARTIFACT_MAX_BYTES} 字节"),
                ));
            }
            let declared_size = integer_alias(artifact, &["大小", "size"])
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(metadata.len());
            if declared_size != metadata.len() {
                return Err(manifest_error(
                    &full_path,
                    None,
                    format!(
                        "原生制品声明大小 {declared_size} 与实际 {} 不符",
                        metadata.len()
                    ),
                ));
            }
            artifacts.insert(
                target.clone(),
                NativeArtifact {
                    abi: abi_version as u32,
                    target,
                    path: path.to_owned(),
                    checksum: checksum.to_ascii_lowercase(),
                    size: metadata.len(),
                },
            );
        }
    }
    if artifacts.is_empty() {
        return Err(manifest_error(
            manifest_path,
            None,
            "【原生】声明 ABI 后至少须提供一个平台制品",
        ));
    }
    if artifacts.len() > NATIVE_ARTIFACT_MAX_COUNT {
        return Err(manifest_error(
            manifest_path,
            None,
            format!("原生制品不得超过 {NATIVE_ARTIFACT_MAX_COUNT} 个"),
        ));
    }
    let total_size = artifacts
        .values()
        .try_fold(0_u64, |total, artifact| total.checked_add(artifact.size));
    if total_size.is_none_or(|total| total > NATIVE_ARTIFACT_MAX_TOTAL_BYTES) {
        return Err(manifest_error(
            manifest_path,
            None,
            format!("原生制品总大小不得超过 {NATIVE_ARTIFACT_MAX_TOTAL_BYTES} 字节"),
        ));
    }
    Ok(Some(NativePackage {
        abi_version: abi_version as u32,
        artifacts,
    }))
}

pub(super) fn parse_application_config(
    document: &toml::Value,
    manifest_path: &Path,
    root: &Path,
) -> Result<Option<ApplicationConfig>, ManifestError> {
    let Some(table) = table_alias(document, &["应用", "application"]) else {
        return Ok(None);
    };
    let kind = match string_alias(table, &["类型", "type", "kind"])
        .ok_or_else(|| manifest_error(manifest_path, None, "【应用】缺少字符串“类型”"))?
    {
        "图形" | "gui" | "graphical" => ApplicationKind::Graphical,
        "命令行" | "cli" | "console" => ApplicationKind::CommandLine,
        other => {
            return Err(manifest_error(
                manifest_path,
                None,
                format!("应用类型只可为“图形”或“命令行”，不可为“{other}”"),
            ));
        }
    };
    let name = string_alias(table, &["名称", "名", "name"])
        .filter(|name| !name.trim().is_empty() && name.chars().count() <= 128)
        .ok_or_else(|| manifest_error(manifest_path, None, "应用名称须为 1–128 个字符"))?
        .to_owned();
    let identifier = string_alias(table, &["标识", "identifier", "bundle_identifier"])
        .ok_or_else(|| manifest_error(manifest_path, None, "【应用】缺少字符串“标识”"))?;
    validate_application_identifier(identifier)
        .map_err(|message| manifest_error(manifest_path, None, message))?;
    let version = string_alias(table, &["版本", "版", "version"])
        .ok_or_else(|| manifest_error(manifest_path, None, "【应用】缺少字符串“版本”"))?;
    let version = Version::parse(version).map_err(|error| {
        manifest_error(
            manifest_path,
            None,
            format!("应用版本须为语义化版本：{error}"),
        )
    })?;
    let icon = string_alias(table, &["图标", "icon"])
        .map(|raw| {
            let icon = manifest_relative_path(raw, manifest_path, "应用图标")?;
            validate_relative_path(&icon, "应用图标")?;
            let full_path =
                resolve_existing_package_path(root, &icon, PackagePathPurpose::ManifestReference)
                    .map_err(|error| package_path_manifest_error(manifest_path, error))?;
            let metadata = fs::symlink_metadata(&full_path).map_err(|error| {
                manifest_error(&full_path, None, format!("不能检查应用图标：{error}"))
            })?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(manifest_error(
                    &full_path,
                    None,
                    "应用图标必须是包内普通文件，不得为符号链接或特殊文件",
                ));
            }
            Ok(icon)
        })
        .transpose()?;
    let company = string_alias(table, &["公司", "company"])
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned);
    let minimum_system_version = string_alias(table, &["最低系统版本", "minimum_system_version"])
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned);
    let window = table
        .iter()
        .find_map(|(name, value)| {
            matches!(name.as_str(), "窗口" | "window")
                .then(|| value.as_table())
                .flatten()
        })
        .map(|window| parse_window_config(window, manifest_path))
        .transpose()?
        .unwrap_or_default();
    Ok(Some(ApplicationConfig {
        kind,
        name,
        identifier: identifier.to_owned(),
        version,
        icon,
        company,
        minimum_system_version,
        window,
    }))
}

pub(super) fn parse_window_config(
    table: &toml::map::Map<String, toml::Value>,
    manifest_path: &Path,
) -> Result<WindowConfig, ManifestError> {
    let defaults = WindowConfig::default();
    let width = window_dimension(table, &["宽", "width"], defaults.width, manifest_path)?;
    let height = window_dimension(table, &["高", "height"], defaults.height, manifest_path)?;
    let minimum_width = window_dimension(
        table,
        &["最小宽", "minimum_width", "min_width"],
        defaults.minimum_width,
        manifest_path,
    )?;
    let minimum_height = window_dimension(
        table,
        &["最小高", "minimum_height", "min_height"],
        defaults.minimum_height,
        manifest_path,
    )?;
    let maximum_width = optional_window_dimension(
        table,
        &["最大宽", "maximum_width", "max_width"],
        manifest_path,
    )?;
    let maximum_height = optional_window_dimension(
        table,
        &["最大高", "maximum_height", "max_height"],
        manifest_path,
    )?;
    if minimum_width > width || minimum_height > height {
        return Err(manifest_error(
            manifest_path,
            None,
            "窗口最小尺寸不得大于默认尺寸",
        ));
    }
    if maximum_width.is_some_and(|maximum| maximum < width)
        || maximum_height.is_some_and(|maximum| maximum < height)
    {
        return Err(manifest_error(
            manifest_path,
            None,
            "窗口最大尺寸不得小于默认尺寸",
        ));
    }
    Ok(WindowConfig {
        width,
        height,
        minimum_width,
        minimum_height,
        maximum_width,
        maximum_height,
        resizable: bool_alias(table, &["可缩放", "resizable"]).unwrap_or(true),
        high_dpi: bool_alias(table, &["高分屏", "high_dpi"]).unwrap_or(true),
    })
}

pub(super) fn window_dimension(
    table: &toml::map::Map<String, toml::Value>,
    names: &[&str],
    default: u32,
    manifest_path: &Path,
) -> Result<u32, ManifestError> {
    optional_window_dimension(table, names, manifest_path).map(|value| value.unwrap_or(default))
}

pub(super) fn optional_window_dimension(
    table: &toml::map::Map<String, toml::Value>,
    names: &[&str],
    manifest_path: &Path,
) -> Result<Option<u32>, ManifestError> {
    let Some((name, value)) = names
        .iter()
        .find_map(|name| table.get(*name).map(|value| (*name, value)))
    else {
        return Ok(None);
    };
    let value = value
        .as_integer()
        .and_then(|value| u32::try_from(value).ok());
    match value {
        Some(value @ 1..=16_384) => Ok(Some(value)),
        _ => Err(manifest_error(
            manifest_path,
            None,
            format!("窗口尺寸“{name}”须为 1–16384 的整数"),
        )),
    }
}

pub(super) fn validate_application_identifier(identifier: &str) -> Result<(), String> {
    if identifier.len() > 255 || !identifier.is_ascii() {
        return Err("应用标识须为不超过 255 字节的 ASCII 反向域名".into());
    }
    let labels = identifier.split('.').collect::<Vec<_>>();
    if labels.len() < 2
        || labels.iter().any(|label| {
            label.is_empty()
                || label.len() > 63
                || !label
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric())
                || !label
                    .bytes()
                    .last()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric())
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(
            "应用标识须为反向域名（例如 dev.yanxu.myapp），标签仅含字母、数字和连字符".into(),
        );
    }
    Ok(())
}

pub(super) fn native_target(os: &str, architecture: &str) -> String {
    let normalized_architecture = architecture.to_ascii_lowercase();
    let architecture = match normalized_architecture.as_str() {
        "x64" | "amd64" | "x86_64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => other,
    };
    match os.to_ascii_lowercase().as_str() {
        "windows" | "窗口" => format!("{architecture}-pc-windows-msvc"),
        "linux" => format!("{architecture}-unknown-linux-gnu"),
        "macos" | "darwin" => format!("{architecture}-apple-darwin"),
        other => format!("{architecture}-{other}"),
    }
}

pub(super) fn manifest_relative_path(
    raw: &str,
    manifest_path: &Path,
    kind: &str,
) -> Result<PathBuf, ManifestError> {
    if raw.contains('\\') {
        return Err(package_path_manifest_error(
            manifest_path,
            PackagePathError {
                code: PACKAGE_PATH_NON_PORTABLE_CODE,
                message: format!("{kind}路径“{raw}”包含反斜杠目录分隔符。"),
                path: PathBuf::from(raw),
                component: None,
                suggestion: "请在包清单路径中统一使用正斜杠。".into(),
            },
        ));
    }
    Ok(PathBuf::from(raw))
}

pub(super) fn manifest_dependency_path(
    raw: &str,
    manifest_path: &Path,
    kind: &str,
) -> Result<PathBuf, ManifestError> {
    #[cfg(windows)]
    {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            return Ok(path);
        }
    }
    manifest_relative_path(raw, manifest_path, kind)
}

pub(super) fn validate_relative_path(path: &Path, kind: &str) -> Result<(), ManifestError> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(manifest_error(
            path,
            None,
            format!("{kind}路径须为包内非空相对路径"),
        ));
    }
    Ok(())
}
pub fn validate_package_name(name: &str) -> Result<(), String> {
    let normalized = name.nfc().collect::<String>();
    if normalized != name {
        return Err(format!(
            "[{PACKAGE_PATH_NON_PORTABLE_CODE}] 包名“{name}”必须使用 Unicode NFC 规范拼写；请改用“{normalized}”。"
        ));
    }
    if name.is_empty()
        || name.starts_with(['.', '-'])
        || name
            .chars()
            .any(|character| !(character.is_alphanumeric() || matches!(character, '_' | '-' | '.')))
    {
        Err(format!("包名“{name}”不规范；仅可用文字、数字、_、-、."))
    } else {
        crate::path_policy::validate_portable_component(Path::new(name), name)
            .map_err(|error| error.to_string())?;
        let _ = portable_package_path(Path::new(name)).map_err(|error| error.to_string())?;
        Ok(())
    }
}

pub fn validate_entry(entry: &Path) -> Result<(), String> {
    if entry.is_absolute()
        || entry
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::RootDir))
        || entry.extension().and_then(|extension| extension.to_str()) != Some("yx")
    {
        Err(format!("入口“{}”须为包内相对 .yx 文卷", entry.display()))
    } else {
        Ok(())
    }
}
pub(super) fn table_alias<'a>(
    value: &'a toml::Value,
    names: &[&str],
) -> Option<&'a toml::map::Map<String, toml::Value>> {
    names.iter().find_map(|name| value.get(*name)?.as_table())
}

pub(super) fn string_alias<'a>(
    table: &'a toml::map::Map<String, toml::Value>,
    names: &[&str],
) -> Option<&'a str> {
    names.iter().find_map(|name| table.get(*name)?.as_str())
}

pub(super) fn array_alias<'a>(
    table: &'a toml::map::Map<String, toml::Value>,
    names: &[&str],
) -> Option<Vec<&'a str>> {
    names.iter().find_map(|name| {
        table.get(*name)?.as_array().map(|items| {
            items
                .iter()
                .filter_map(toml::Value::as_str)
                .collect::<Vec<_>>()
        })
    })
}

pub(super) fn bool_alias(
    table: &toml::map::Map<String, toml::Value>,
    names: &[&str],
) -> Option<bool> {
    names.iter().find_map(|name| table.get(*name)?.as_bool())
}

pub(super) fn integer_alias(
    table: &toml::map::Map<String, toml::Value>,
    names: &[&str],
) -> Option<i64> {
    names
        .iter()
        .find_map(|name| table.get(*name).and_then(toml::Value::as_integer))
}
