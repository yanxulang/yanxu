//! 包工程、YXB 与 standalone 相关命令。

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use yanxu::budget::ExecutionBudget;
use yanxu::interpreter::Interpreter;
use yanxu::vm::Vm;
use yanxu::{parse_named, run_file_with};

fn fail(message: impl AsRef<str>) -> ExitCode {
    eprintln!("{}", message.as_ref());
    ExitCode::from(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngineMode {
    Vm,
    Interpreter,
}

static MAX_STEPS_OVERRIDE: OnceLock<u64> = OnceLock::new();
static ENGINE_OVERRIDE: OnceLock<EngineMode> = OnceLock::new();

pub(crate) fn set_max_steps_override(max_steps: u64) {
    let _ = MAX_STEPS_OVERRIDE.set(max_steps);
}

pub(crate) fn set_engine_override(engine: EngineMode) {
    let _ = ENGINE_OVERRIDE.set(engine);
}

pub(crate) fn parse_engine_mode(raw: &str) -> Result<EngineMode, String> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "vm" | "bytecode" | "虚拟机" | "字节码" => Ok(EngineMode::Vm),
        "interpreter" | "tree" | "解释器" | "树解释器" => Ok(EngineMode::Interpreter),
        _ => Err(format!(
            "不支持的执行引擎“{trimmed}”；请使用 vm（默认）或 interpreter"
        )),
    }
}

/// 命令行 --engine 优先，其次 YANXU_ENGINE 环境变量；未设置时默认使用字节码 VM。
pub(crate) fn configured_engine() -> Result<EngineMode, String> {
    if let Some(engine) = ENGINE_OVERRIDE.get() {
        return Ok(*engine);
    }
    match env::var("YANXU_ENGINE") {
        Ok(raw) if !raw.trim().is_empty() => parse_engine_mode(&raw),
        _ => Ok(EngineMode::Vm),
    }
}

pub(crate) fn parse_max_steps(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "unlimited" | "无限"
    ) {
        return Ok(u64::MAX);
    }
    match trimmed.parse::<u64>() {
        Ok(max_steps) if max_steps > 0 => Ok(max_steps),
        _ => Err(format!("max_steps 须为正整数、0 或“无限”，得到“{trimmed}”")),
    }
}

fn budget_for_max_steps(max_steps: u64) -> ExecutionBudget {
    let default = ExecutionBudget::default();
    ExecutionBudget::new(
        max_steps,
        default.max_call_depth,
        default.max_collection_elements,
    )
}

/// 命令行 --max-steps 优先，其次 YANXU_MAX_STEPS 环境变量；都未设置时返回 None。
pub(crate) fn configured_budget() -> Result<Option<ExecutionBudget>, String> {
    let max_steps = match MAX_STEPS_OVERRIDE.get() {
        Some(max_steps) => Some(*max_steps),
        None => match env::var("YANXU_MAX_STEPS") {
            Ok(raw) if !raw.trim().is_empty() => Some(parse_max_steps(&raw)?),
            _ => None,
        },
    };
    Ok(max_steps.map(budget_for_max_steps))
}

fn module_manifest_error(error: yanxu::package::ManifestError) -> String {
    if error.code() == "PACKAGE000" {
        error.to_string()
    } else {
        format!(
            "[{}] {}：{}",
            error.code(),
            error.path.display(),
            error.diagnostic_message()
        )
    }
}

pub(crate) fn run_file_vm(vm: &mut Vm, path: impl AsRef<Path>) -> Result<ExitCode, String> {
    let requested = path.as_ref();
    let requested_absolute = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|error| format!("不能定位当前目录：{error}"))?
            .join(requested)
    };
    let current_base = requested_absolute
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let mut roots = yanxu::package::TrustedPackageRoots::default();
    let (resolved, _) = roots
        .resolve_import_file(current_base, &requested_absolute, false)
        .map_err(module_manifest_error)?;
    let canonical = resolved.path().to_path_buf();
    let resolved = resolved.open().map_err(module_manifest_error)?;
    let source = yanxu::package::read_resolved_module_source_snapshot(resolved)
        .map_err(|error| format!("不能读取“{}”：{error}", canonical.display()))?;
    let statements =
        parse_named(&source, canonical.display().to_string()).map_err(|error| error.to_string())?;
    let chunk = yanxu::bytecode::compile(&statements).map_err(|error| error.to_string())?;
    let directory = canonical.parent().unwrap_or_else(|| Path::new("."));
    match vm.execute_in_directory(&chunk, directory) {
        Ok(_) => Ok(ExitCode::SUCCESS),
        Err(error) => {
            if let Some(code) = error.process_exit_code() {
                Ok(ExitCode::from((code & 0xff) as u8))
            } else {
                Err(error.to_string())
            }
        }
    }
}

pub(crate) fn package_info(path: &str) -> ExitCode {
    match yanxu::package::discover(path) {
        Ok(Some(manifest)) => {
            println!("包：{} {}", manifest.name, manifest.version);
            println!("清单格式：{}", manifest.format_version);
            println!("根：{}", manifest.root.display());
            println!("入口：{}", manifest.entry.display());
            if let Some(max_steps) = manifest.build.max_steps() {
                if max_steps == u64::MAX {
                    println!("构建最大步数：无限");
                } else {
                    println!("构建最大步数：{max_steps}");
                }
            }
            for (name, dependency) in &manifest.dependencies {
                println!("依赖：{name} = {dependency}");
            }
            if manifest.permissions.all_files_allowed() && !manifest.permissions.is_unrestricted() {
                println!("权限：文件 *（任意路径）");
            }
            for root in manifest.permissions.file_roots() {
                println!("权限：文件 {}", root.display());
            }
            for host in manifest.permissions.network_hosts() {
                println!("权限：网络 {host}");
            }
            println!(
                "权限：本地网络 {}",
                if manifest.permissions.local_network_allowed() {
                    "允许"
                } else {
                    "拒绝"
                }
            );
            for host in manifest.permissions.tcp_listen_hosts() {
                println!("权限：TCP监听 {host}");
            }
            for host in manifest.permissions.udp_bind_hosts() {
                println!("权限：UDP绑定 {host}");
            }
            for name in manifest.permissions.environment_variables() {
                println!("权限：环境 {name}");
            }
            println!(
                "权限：进程 {}",
                if manifest.permissions.process_allowed() {
                    "允许"
                } else {
                    "拒绝"
                }
            );
            ExitCode::SUCCESS
        }
        Ok(None) => fail(format!("未找到 {}", yanxu::package::MANIFEST_NAME)),
        Err(error) => fail(error.to_string()),
    }
}

pub(crate) fn package_run(path: &str, arguments: &[String]) -> ExitCode {
    let engine = match configured_engine() {
        Ok(engine) => engine,
        Err(message) => return fail(message),
    };
    let manifest = match yanxu::package::discover(path) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => return fail(format!("未找到 {}", yanxu::package::MANIFEST_NAME)),
        Err(error) => return fail(error.to_string()),
    };
    if let Err(error) = yanxu::package::ensure_lock(&manifest, false) {
        return fail(error.to_string());
    }
    let entry = match yanxu::package::resolve_existing_package_path(
        &manifest.root,
        &manifest.entry,
        yanxu::package::PackagePathPurpose::ModuleSource,
    ) {
        Ok(entry) => entry,
        Err(error) => return fail(error.to_string()),
    };
    let manifest_max_steps = manifest.build.max_steps();
    let effective_budget = match configured_budget() {
        Ok(Some(budget)) => Some(budget),
        Ok(None) => manifest_max_steps.map(budget_for_max_steps),
        Err(message) => return fail(message),
    };
    match engine {
        EngineMode::Vm => {
            let mut vm = Vm::with_permissions(manifest.permissions);
            if let Some(budget) = effective_budget {
                vm.set_budget(budget);
            }
            vm.set_arguments(arguments.to_vec());
            match run_file_vm(&mut vm, entry) {
                Ok(code) => code,
                Err(error) => fail(error),
            }
        }
        EngineMode::Interpreter => {
            let mut interpreter = Interpreter::with_permissions(manifest.permissions);
            if let Some(budget) = effective_budget {
                interpreter.set_budget(budget);
            }
            interpreter.set_arguments(arguments.to_vec());
            match run_file_with(&mut interpreter, entry) {
                Ok(_) => ExitCode::SUCCESS,
                Err(error) => {
                    if let Some(code) = error.process_exit_code() {
                        ExitCode::from((code & 0xff) as u8)
                    } else {
                        fail(error.to_string())
                    }
                }
            }
        }
    }
}

pub(crate) fn package_protocol_command(arguments: &[String]) -> ExitCode {
    let Some(first) = arguments.first() else {
        return fail("用法：yanxu package protocol '<JSON请求>' 或 yanxu package protocol --stdin");
    };
    if arguments.len() != 1 {
        return fail("工程协议只接收一个 JSON 请求参数或 --stdin");
    }
    let raw_request = if first == "--stdin" || first == "--标准输入" {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        let limit = yanxu::stdlib::PROCESS_MAX_OUTPUT_BYTES as u64 + 1;
        if let Err(error) = std::io::stdin().lock().take(limit).read_to_end(&mut bytes) {
            return fail(format!("读取工程协议标准输入失败：{error}"));
        }
        if bytes.len() > yanxu::stdlib::PROCESS_MAX_OUTPUT_BYTES {
            return fail(format!(
                "工程协议标准输入不得超过 {} 字节",
                yanxu::stdlib::PROCESS_MAX_OUTPUT_BYTES
            ));
        }
        match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return fail("工程协议标准输入不是有效 UTF-8 文字"),
        }
    } else {
        first.clone()
    };
    let request: serde_json::Value = match serde_json::from_str(&raw_request) {
        Ok(request) => request,
        Err(error) => return fail(format!("工程协议 JSON 无效：{error}")),
    };
    let response = yanxu::engineering::response(&request);
    match serde_json::to_string(&response) {
        Ok(document) => println!("{document}"),
        Err(error) => return fail(format!("不能生成工程协议响应：{error}")),
    }
    if response["ok"].as_bool() == Some(true) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn default_standalone_runtime() -> Result<PathBuf, yanxu::application::ApplicationError> {
    let current = env::current_exe().map_err(|error| yanxu::application::ApplicationError {
        message: format!("不能定位言序运行时：{error}"),
    })?;
    if let Some(parent) = current.parent() {
        let candidate = parent.join(format!("yanxu-runtime{}", env::consts::EXE_SUFFIX));
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Ok(current)
}

fn target_exe_suffix(target: &str) -> &'static str {
    if target.contains("windows") {
        ".exe"
    } else {
        ""
    }
}

fn user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn resolve_standalone_runtime(
    explicit: Option<PathBuf>,
    target: &str,
    validate_target: bool,
) -> Result<PathBuf, yanxu::application::ApplicationError> {
    if let Some(path) = explicit {
        if validate_target {
            yanxu::application::validate_runtime_binary(&path, target)?;
        }
        return Ok(path);
    }
    if target == yanxu::package::current_target() {
        return default_standalone_runtime();
    }
    let runtime_name = format!("yanxu-runtime{}", target_exe_suffix(target));
    let mut searched = Vec::new();
    if let Some(dir) = env::var_os("YANXU_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        let base = PathBuf::from(dir);
        searched.push(base.join(target).join(&runtime_name));
        searched.push(base.join(format!(
            "yanxu-runtime-{target}{}",
            target_exe_suffix(target)
        )));
    }
    if let Ok(current) = env::current_exe()
        && let Some(parent) = current.parent()
    {
        searched.push(parent.join("runtimes").join(target).join(&runtime_name));
    }
    if let Some(home) = user_home_dir() {
        searched.push(
            home.join(".yanxu")
                .join("runtimes")
                .join(env!("CARGO_PKG_VERSION"))
                .join(target)
                .join(&runtime_name),
        );
        searched.push(
            home.join(".yanxu")
                .join("runtimes")
                .join(target)
                .join(&runtime_name),
        );
    }
    for candidate in &searched {
        if candidate.is_file() {
            if validate_target {
                yanxu::application::validate_runtime_binary(candidate, target)?;
            }
            return Ok(candidate.clone());
        }
    }
    let hints = searched
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("、");
    Err(yanxu::application::ApplicationError {
        message: format!(
            "跨平台构建目标 {target} 缺少对应的 {runtime_name} 运行时；请通过 --runtime <路径> 指定，或放置于 YANXU_RUNTIME_DIR / 缓存目录（已查找：{hints}）"
        ),
    })
}

pub(crate) fn compile_command(arguments: &[String]) -> ExitCode {
    let Some(input) = arguments.first() else {
        return fail(
            "用法：yanxu compile <文卷或包目录> [-o 输出] [--release] [--standalone|--bundle] [--target 目标三元组] [--runtime 路径]",
        );
    };
    let mut output = None;
    let mut profile = "debug";
    let mut standalone = false;
    let mut bundle = false;
    let mut runtime = None;
    let mut target: Option<String> = None;
    let mut index = 1;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "-o" | "--output" | "--输出" => {
                index += 1;
                let Some(path) = arguments.get(index) else {
                    return fail("-o 后须给出输出路径");
                };
                output = Some(PathBuf::from(path));
            }
            "--release" | "--发布" => profile = "release",
            "--standalone" | "--独立" => standalone = true,
            "--bundle" | "--应用包" => bundle = true,
            "--target" | "--目标" => {
                index += 1;
                let Some(value) = arguments.get(index) else {
                    return fail("--target 后须给出目标三元组");
                };
                target = Some(value.clone());
            }
            "--runtime" | "--运行时" => {
                index += 1;
                let Some(path) = arguments.get(index) else {
                    return fail("--runtime 后须给出目标平台言序运行时路径");
                };
                runtime = Some(PathBuf::from(path));
            }
            option => {
                if let Some(value) = option
                    .strip_prefix("--target=")
                    .or_else(|| option.strip_prefix("--目标="))
                {
                    target = Some(value.to_owned());
                } else {
                    return fail(format!("不识构建选项“{option}”"));
                }
            }
        }
        index += 1;
    }
    if standalone && bundle {
        return fail("--standalone 与 --bundle 不能同时使用");
    }
    if runtime.is_some() && !bundle && !standalone {
        return fail("--runtime 只可与 --standalone 或 --bundle 一同使用");
    }
    let archive =
        match yanxu::application::compile_application_for_target(input, profile, target.as_deref())
        {
            Ok(archive) => archive,
            Err(error) => return fail(error.to_string()),
        };
    let output = match output {
        Some(output) => output,
        None if bundle => match yanxu::gui_bundle::default_output(&archive) {
            Ok(output) => output,
            Err(error) => return fail(error.to_string()),
        },
        None => default_application_output(input, standalone, &archive.target),
    };
    if bundle
        && output.exists()
        && yanxu::gui_bundle::verify_bundle(&output)
            .is_ok_and(|manifest| manifest.yxb_checksum == archive.content_checksum)
    {
        println!("构建缓存命中：{}", output.display());
        return ExitCode::SUCCESS;
    }
    if !standalone
        && !bundle
        && yanxu::application::read_archive(&output)
            .is_ok_and(|existing| existing.content_checksum == archive.content_checksum)
    {
        println!("构建缓存命中：{}", output.display());
        return ExitCode::SUCCESS;
    }
    if bundle {
        let runtime = match resolve_standalone_runtime(runtime, &archive.target, false) {
            Ok(runtime) => runtime,
            Err(error) => return fail(format!("不能定位言序运行时：{error}")),
        };
        return match yanxu::gui_bundle::build_bundle(runtime, &archive, &output) {
            Ok(report) => {
                println!("已生成应用 Bundle：{}", report.output.display());
                println!("Bundle 清单：{}", report.manifest.display());
                println!("清单 SHA-256：{}", report.manifest_sha256);
                ExitCode::SUCCESS
            }
            Err(error) => fail(error.to_string()),
        };
    }
    let result = if standalone {
        let runtime_path = resolve_standalone_runtime(runtime, &archive.target, true);
        runtime_path
            .and_then(|runtime| yanxu::application::write_standalone(runtime, &archive, &output))
    } else {
        yanxu::application::write_archive(&archive, &output)
    };
    match result {
        Ok(()) => {
            println!(
                "已生成{}：{}",
                if standalone {
                    "独立应用"
                } else {
                    " YXB 应用"
                },
                output.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(error.to_string()),
    }
}

fn default_application_output(input: &str, standalone: bool, target: &str) -> PathBuf {
    let path = Path::new(input);
    let name = if path.is_dir() {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("应用")
    } else {
        path.file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("应用")
    };
    if standalone {
        let suffix = target_exe_suffix(target);
        PathBuf::from(format!("{name}{suffix}"))
    } else {
        PathBuf::from(format!("{name}.yxb"))
    }
}

pub(crate) fn application_run_command(arguments: &[String]) -> ExitCode {
    let Some(path) = arguments.first() else {
        return fail("用法：yanxu run <应用.yxb、文卷或包目录> [-- 参数...]");
    };
    let program_arguments = match arguments.get(1) {
        None => &[][..],
        Some(delimiter) if delimiter == "--" => &arguments[2..],
        Some(option) => return fail(format!("不识运行选项“{option}”")),
    };
    let archive = if Path::new(path)
        .extension()
        .is_some_and(|extension| extension == "yxb")
    {
        match yanxu::application::read_archive(path) {
            Ok(archive) => archive,
            Err(error) => return fail(error.to_string()),
        }
    } else {
        match yanxu::application::compile_application(path, "debug") {
            Ok(archive) => archive,
            Err(error) => return fail(error.to_string()),
        }
    };
    run_archive(&archive, program_arguments)
}

pub(crate) fn run_archive(
    archive: &yanxu::application::ApplicationArchive,
    arguments: &[String],
) -> ExitCode {
    let mut vm = yanxu::vm::Vm::new();
    match configured_budget() {
        Ok(Some(budget)) => vm.set_budget(budget),
        Ok(None) => {
            if let Some(max_steps) = archive.max_steps() {
                vm.set_budget(budget_for_max_steps(max_steps));
            }
        }
        Err(message) => return fail(message),
    }
    vm.set_arguments(arguments.to_vec());
    match vm.execute_application(archive) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            if let Some(code) = error.process_exit_code() {
                ExitCode::from((code & 0xff) as u8)
            } else {
                fail(error.to_string())
            }
        }
    }
}

pub(crate) fn package_lock(path: &str, update: bool, offline: bool) -> ExitCode {
    let manifest = match yanxu::package::discover(path) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => return fail(format!("未找到 {}", yanxu::package::MANIFEST_NAME)),
        Err(error) => return fail(error.to_string()),
    };
    let result = if update {
        yanxu::package::update_lock(&manifest, offline)
    } else {
        yanxu::package::ensure_lock(&manifest, offline)
    };
    match result {
        Ok(dependencies) => {
            println!(
                "已{} {}（{} 项依赖）",
                if update { "更新" } else { "验证" },
                manifest.root.join(yanxu::package::LOCK_NAME).display(),
                dependencies.len()
            );
            ExitCode::SUCCESS
        }
        Err(error) => fail(error.to_string()),
    }
}
