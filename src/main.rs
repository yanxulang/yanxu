mod cli_info;
mod cli_package;

use cli_package::{
    EngineMode, application_run_command, compile_command, configured_engine, package_info,
    package_lock, package_protocol_command, package_run, run_archive, run_file_vm,
};

use std::cell::RefCell;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;
use yanxu::ast::StmtKind;
use yanxu::interpreter::{DebugHook, DebugSnapshot, Interpreter};
use yanxu::vm::Vm;
use yanxu::{parse, parse_named, repl, run_file_with};

fn main() -> ExitCode {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if let Ok(executable) = env::current_exe() {
        if let Err(error) = yanxu::gui_bundle::verify_executable_bundle(&executable) {
            return fail(format!("Bundle 校验有误：{error}"));
        }
        match yanxu::application::read_embedded(&executable) {
            Ok(Some(archive)) => return run_archive(&archive, &args),
            Ok(None) => {}
            Err(error) => return fail(error.to_string()),
        }
    }
    if let Err(message) = extract_global_flags(&mut args) {
        return fail(message);
    }
    if args
        .first()
        .is_some_and(|command| command == "编" || command == "compile")
    {
        return compile_command(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "行" || command == "run")
    {
        return application_run_command(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "包" || command == "package")
        && args
            .get(1)
            .is_some_and(|action| action == "协议" || action == "protocol")
    {
        return package_protocol_command(&args[2..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "试" || command == "test")
    {
        return test_command(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "兼容" || command == "compat")
    {
        return compatibility_command(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "迁" || command == "migrate")
    {
        return migration_command(&args[1..]);
    }
    match args.as_slice() {
        [] => interactive_repl(),
        [flag] if flag == "-h" || flag == "--help" || flag == "助" => success(help),
        [flag] if flag == "-V" || flag == "--version" || flag == "版" => {
            success(cli_info::version)
        }
        [command, flag]
            if (command == "version" || command == "版本" || command == "版")
                && flag == "--json" =>
        {
            cli_info::version_json()
        }
        [command] if command == "标准库" || command == "stdlib" => {
            cli_info::standard_library(false)
        }
        [command, flag] if (command == "标准库" || command == "stdlib") && flag == "--json" => {
            cli_info::standard_library(true)
        }
        [command, flag] if (command == "原生" || command == "native") && flag == "--json" => {
            cli_info::native_abi()
        }
        [command] if command == "查" || command == "check" => check_target(".", false),
        [command, flag] if (command == "查" || command == "check") && flag == "--json" => {
            check_target(".", true)
        }
        [command, path] if command == "查" || command == "check" => check_target(path, false),
        [command, path, flag] if (command == "查" || command == "check") && flag == "--json" => {
            check_target(path, true)
        }
        [command, flag, path] if (command == "查" || command == "check") && flag == "--json" => {
            check_target(path, true)
        }
        [command] if command == "包" || command == "package" => package_info("."),
        [command, action]
            if (command == "包" || command == "package")
                && (action == "运行" || action == "run") =>
        {
            package_run(".", &[])
        }
        [command, action, delimiter, program_arguments @ ..]
            if (command == "包" || command == "package")
                && (action == "运行" || action == "run")
                && delimiter == "--" =>
        {
            package_run(".", program_arguments)
        }
        [command, action, path]
            if (command == "包" || command == "package")
                && (action == "运行" || action == "run") =>
        {
            package_run(path, &[])
        }
        [command, action, path, delimiter, program_arguments @ ..]
            if (command == "包" || command == "package")
                && (action == "运行" || action == "run")
                && delimiter == "--" =>
        {
            package_run(path, program_arguments)
        }
        [command, action] if (command == "包" || command == "package") && action == "锁" => {
            package_lock(".", false, false)
        }
        [command, action, flag]
            if (command == "包" || command == "package")
                && action == "锁"
                && (flag == "--离线" || flag == "--offline") =>
        {
            package_lock(".", false, true)
        }
        [command, action, flag, path]
            if (command == "包" || command == "package")
                && action == "锁"
                && (flag == "--离线" || flag == "--offline") =>
        {
            package_lock(path, false, true)
        }
        [command, action, path] if (command == "包" || command == "package") && action == "锁" => {
            package_lock(path, false, false)
        }
        [command, action] if (command == "包" || command == "package") && action == "更新" => {
            package_lock(".", true, false)
        }
        [command, action, path]
            if (command == "包" || command == "package") && action == "更新" =>
        {
            package_lock(path, true, false)
        }
        [command, path] if command == "包" || command == "package" => package_info(path),
        [command, path] if command == "字节" || command == "vm" => run_vm(path, false, &[]),
        [command, path, delimiter, program_arguments @ ..]
            if (command == "字节" || command == "vm") && delimiter == "--" =>
        {
            run_vm(path, false, program_arguments)
        }
        [command, flag, path]
            if (command == "字节" || command == "vm")
                && (flag == "--反汇编" || flag == "--disassemble") =>
        {
            run_vm(path, true, &[])
        }
        [command, rest @ ..] if command == "格" || command == "fmt" => format_command(rest),
        [command] if command == "语言服务" || command == "lsp" => match yanxu::lsp::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(format!("语言服务有误：{error}")),
        },
        [command] if command == "调试服务" || command == "dap" => {
            match yanxu::debugger::serve() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(format!("调试服务有误：{error}")),
            }
        }
        [command] if command == "基准" || command == "bench" => benchmark(10),
        [command, iterations] if command == "基准" || command == "bench" => {
            match iterations.parse::<usize>() {
                Ok(iterations) => benchmark(iterations),
                Err(_) => fail("基准轮数须为正整数"),
            }
        }
        [command, path] if command == "调" || command == "debug" => debug_file(path),
        [command, flag, path] if (command == "文" || command == "doc") && flag == "--json" => {
            document_json(path, None)
        }
        [command, flag, path, output]
            if (command == "文" || command == "doc") && flag == "--json" =>
        {
            document_json(path, Some(output))
        }
        [command, path] if command == "文" || command == "doc" => document_file(path, None),
        [command, path, output] if command == "文" || command == "doc" => {
            document_file(path, Some(output))
        }
        [path] => run_file(path, &[]),
        [path, delimiter, program_arguments @ ..] if delimiter == "--" => {
            run_file(path, program_arguments)
        }
        _ => fail("用法有误。可用 `yanxu --help` 查看说明。"),
    }
}

fn success(action: fn()) -> ExitCode {
    action();
    ExitCode::SUCCESS
}

/// 从命令参数中剥离全局旗标 `--max-steps` 与 `--engine`/`--引擎`（`--` 之后的程序参数不受影响）。
fn extract_global_flags(args: &mut Vec<String>) -> Result<(), String> {
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--" {
            break;
        }
        if let Some(raw) = args[index].strip_prefix("--max-steps=") {
            let max_steps = cli_package::parse_max_steps(raw)?;
            args.remove(index);
            cli_package::set_max_steps_override(max_steps);
            continue;
        }
        if args[index] == "--max-steps" {
            let Some(raw) = args.get(index + 1) else {
                return Err("--max-steps 需要一个正整数参数".into());
            };
            let max_steps = cli_package::parse_max_steps(raw)?;
            args.drain(index..index + 2);
            cli_package::set_max_steps_override(max_steps);
            continue;
        }
        if let Some(raw) = args[index]
            .strip_prefix("--engine=")
            .or_else(|| args[index].strip_prefix("--引擎="))
        {
            let engine = cli_package::parse_engine_mode(raw)?;
            args.remove(index);
            cli_package::set_engine_override(engine);
            continue;
        }
        if args[index] == "--engine" || args[index] == "--引擎" {
            let Some(raw) = args.get(index + 1) else {
                return Err("--engine 需要参数（vm 或 interpreter）".into());
            };
            let engine = cli_package::parse_engine_mode(raw)?;
            args.drain(index..index + 2);
            cli_package::set_engine_override(engine);
            continue;
        }
        index += 1;
    }
    Ok(())
}

fn fail(message: impl AsRef<str>) -> ExitCode {
    eprintln!("{}", message.as_ref());
    ExitCode::from(1)
}

fn run_file(path: &str, arguments: &[String]) -> ExitCode {
    let engine = match configured_engine() {
        Ok(engine) => engine,
        Err(message) => return fail(message),
    };
    let budget = match cli_package::configured_budget() {
        Ok(budget) => budget,
        Err(message) => return fail(message),
    };
    match engine {
        EngineMode::Vm => {
            let mut vm = Vm::new();
            if let Some(budget) = budget {
                vm.set_budget(budget);
            }
            vm.set_arguments(arguments.to_vec());
            match run_file_vm(&mut vm, path) {
                Ok(code) => code,
                Err(error) => fail(error),
            }
        }
        EngineMode::Interpreter => {
            let mut interpreter = Interpreter::new();
            if let Some(budget) = budget {
                interpreter.set_budget(budget);
            }
            interpreter.set_arguments(arguments.to_vec());
            match run_file_with(&mut interpreter, path) {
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

fn check_target(path: &str, as_json: bool) -> ExitCode {
    let report = match yanxu::diagnostic::check_path(path) {
        Ok(report) => report,
        Err(error) => return fail(error),
    };
    if as_json {
        match serde_json::to_string_pretty(&report.to_json_value()) {
            Ok(text) => println!("{text}"),
            Err(error) => return fail(format!("序列化诊断报告失败：{error}")),
        }
        return if report.summary.passed {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }
    for diagnostic in &report.diagnostics {
        eprintln!("{}", diagnostic.render_human());
    }
    if report.summary.passed {
        if Path::new(path).is_dir() {
            println!(
                "项目检查通过：{path}（共 {} 个文件，0 错误，{} 警告）",
                report.files_checked, report.summary.warnings
            );
        } else {
            println!("类型检查通过：{path}");
        }
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn run_vm(path: &str, disassemble: bool, arguments: &[String]) -> ExitCode {
    let (canonical, _, statements) = match source_file(path) {
        Ok(result) => result,
        Err(error) => return fail(error),
    };
    let chunk = match yanxu::bytecode::compile(&statements) {
        Ok(chunk) => chunk,
        Err(error) => return fail(error.to_string()),
    };
    if disassemble {
        println!("{}", chunk.disassemble());
    }
    let mut vm = yanxu::vm::Vm::new();
    match cli_package::configured_budget() {
        Ok(Some(budget)) => vm.set_budget(budget),
        Ok(None) => {}
        Err(message) => return fail(message),
    }
    vm.set_arguments(arguments.to_vec());
    match vm.execute_in_directory(&chunk, canonical.parent().unwrap_or_else(|| Path::new("."))) {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormatMode {
    Print,
    Write,
    Check,
}

fn format_command(arguments: &[String]) -> ExitCode {
    let mut mode = FormatMode::Print;
    let mut targets = Vec::new();
    for flag in arguments {
        if flag == "--写" || flag == "--write" {
            if mode == FormatMode::Check {
                return fail("--写/--write 与 --检查/--check 不能同时使用");
            }
            mode = FormatMode::Write;
        } else if flag == "--检查" || flag == "--check" {
            if mode == FormatMode::Write {
                return fail("--写/--write 与 --检查/--check 不能同时使用");
            }
            mode = FormatMode::Check;
        } else if flag.starts_with('-') {
            return fail(format!("未知格式化旗标“{flag}”"));
        } else {
            targets.push(flag.to_owned());
        }
    }
    if targets.is_empty() {
        return fail("请指定要格式化的文卷或目录");
    }

    let mut files = Vec::new();
    let mut saw_directory = false;
    for target in &targets {
        let path = Path::new(target);
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {
                saw_directory = true;
                if let Err(error) = collect_format_sources(path, &mut files) {
                    return fail(error);
                }
            }
            _ => files.push(path.to_path_buf()),
        }
    }
    if files.is_empty() {
        return fail("指定目录中未找到 .yx 文卷");
    }
    let multi_target = saw_directory || files.len() > 1;
    if mode == FormatMode::Print && multi_target {
        return fail("格式化多个文卷或目录时请指定 --写/--write 或 --检查/--check");
    }

    let mut unformatted = 0usize;
    let mut written = 0usize;
    for file in &files {
        let (canonical, source) = match module_source_file(file) {
            Ok(result) => result,
            Err(error) => return fail(error),
        };
        let formatted =
            match yanxu::formatter::format_source_named(&source, canonical.display().to_string()) {
                Ok(formatted) => formatted,
                Err(error) => return fail(error.to_string()),
            };
        match mode {
            FormatMode::Print => {
                print!("{formatted}");
                return ExitCode::SUCCESS;
            }
            FormatMode::Write => {
                if !multi_target || formatted != source {
                    if let Err(error) = fs::write(&canonical, &formatted) {
                        return fail(format!("不能写入“{}”：{error}", canonical.display()));
                    }
                    println!("已格式化：{}", canonical.display());
                    written += 1;
                }
            }
            FormatMode::Check => {
                if formatted != source {
                    eprintln!("格式未规范：{}", canonical.display());
                    unformatted += 1;
                }
            }
        }
    }

    match mode {
        FormatMode::Print => ExitCode::SUCCESS,
        FormatMode::Write => {
            if multi_target && written == 0 {
                println!("格式均已规范（共检查 {} 个文卷）", files.len());
            }
            ExitCode::SUCCESS
        }
        FormatMode::Check => {
            if unformatted > 0 {
                fail(format!("共 {unformatted} 个文卷格式未规范"))
            } else {
                println!("格式检查通过（共 {} 个文卷）", files.len());
                ExitCode::SUCCESS
            }
        }
    }
}

fn collect_format_sources(directory: &Path, output: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("不能遍历目录“{}”：{error}", directory.display()))?;
    let mut children = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("不能读取目录项“{}”：{error}", directory.display()))?;
        children.push(entry.path());
    }
    children.sort();
    for path in children {
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if metadata.is_dir() {
            if name.starts_with('.')
                || matches!(
                    name,
                    "target" | "node_modules" | "vendor" | "dist" | "build" | "out" | "fixtures"
                )
            {
                continue;
            }
            collect_format_sources(&path, output)?;
        } else if metadata.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("yx")
        {
            output.push(path);
        }
    }
    Ok(())
}

fn test_command(arguments: &[String]) -> ExitCode {
    let mut path = "spec";
    let mut options = yanxu::testing::TestOptions::default();
    let mut json = false;
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--筛" | "--filter" => {
                index += 1;
                let Some(filter) = arguments.get(index) else {
                    return fail("--筛/--filter 后须有文字");
                };
                options.filter = Some(filter.clone());
            }
            "--并发" | "--jobs" => {
                index += 1;
                let Some(jobs) = arguments
                    .get(index)
                    .and_then(|value| value.parse::<usize>().ok())
                else {
                    return fail("--并发/--jobs 后须为正整数");
                };
                options.jobs = jobs;
            }
            "--超时" | "--timeout" => {
                index += 1;
                let Some(milliseconds) = arguments
                    .get(index)
                    .and_then(|value| value.parse::<u64>().ok())
                else {
                    return fail("--超时/--timeout 后须为毫秒数");
                };
                options.timeout = Duration::from_millis(milliseconds);
            }
            "--json" => json = true,
            argument if argument.starts_with('-') => {
                return fail(format!("不识测试选项“{argument}”"));
            }
            argument if path == "spec" => path = argument,
            argument => return fail(format!("多余测试路径“{argument}”")),
        }
        index += 1;
    }
    test_path(path, &options, json)
}

fn compatibility_command(arguments: &[String]) -> ExitCode {
    let mut path = "compat";
    let mut json = false;
    for argument in arguments {
        match argument.as_str() {
            "--json" => json = true,
            argument if argument.starts_with('-') => {
                return fail(format!("不识兼容选项“{argument}”"));
            }
            argument if path == "compat" => path = argument,
            argument => return fail(format!("多余兼容路径“{argument}”")),
        }
    }
    match yanxu::compatibility::run(path) {
        Ok(report) => {
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(report) => println!("{report}"),
                    Err(error) => return fail(format!("不能生成兼容 JSON：{error}")),
                }
            } else {
                println!("{}", report.human());
            }
            if report.is_success() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(error) => fail(error),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MigrationMode {
    Check,
    Diff,
    Write,
}

fn migration_command(arguments: &[String]) -> ExitCode {
    let mut path = None;
    let mut mode = MigrationMode::Diff;
    for argument in arguments {
        match argument.as_str() {
            "--检查" | "--check" => mode = MigrationMode::Check,
            "--差异" | "--diff" => mode = MigrationMode::Diff,
            "--写" | "--write" => mode = MigrationMode::Write,
            argument if argument.starts_with('-') => {
                return fail(format!("不识迁移选项“{argument}”"));
            }
            argument if path.is_none() => path = Some(argument),
            argument => return fail(format!("多余迁移路径“{argument}”")),
        }
    }
    let Some(path) = path else {
        return fail("迁移须给出 .yx 文卷路径");
    };
    let (canonical, source) = match module_source_file(Path::new(path)) {
        Ok(source) => source,
        Err(error) => return fail(error),
    };
    let (migrated, findings) = yanxu::migration::migrate(&source);
    if findings.is_empty() {
        println!("无需迁移：{path}");
        return ExitCode::SUCCESS;
    }
    for finding in &findings {
        println!("{}", finding.render(path));
    }
    match mode {
        MigrationMode::Check => ExitCode::from(1),
        MigrationMode::Diff => {
            println!("--- {path}\n+++ {path}（迁移后）");
            for (before, after) in source.lines().zip(migrated.lines()) {
                if before != after {
                    println!("-{before}\n+{after}");
                }
            }
            ExitCode::SUCCESS
        }
        MigrationMode::Write => match fs::write(&canonical, migrated) {
            Ok(()) => {
                println!("已迁移：{path}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("不能写入“{path}”：{error}")),
        },
    }
}

fn test_path(path: &str, options: &yanxu::testing::TestOptions, json: bool) -> ExitCode {
    match yanxu::testing::run_with_options(path, options) {
        Ok(results) if results.is_empty() => fail(format!("未在“{path}”找到 .yx 测试")),
        Ok(results) => {
            let failed = results.iter().filter(|result| !result.passed).count();
            if json {
                println!("{}", yanxu::testing::machine_report(&results));
            } else {
                for result in &results {
                    println!(
                        "{} {}（{} ms）— {}",
                        result.status.label(),
                        result.path.display(),
                        result.duration_ms,
                        result.detail
                    );
                }
                println!(
                    "共 {} 卷，{} 成，{} 败",
                    results.len(),
                    results.len() - failed,
                    failed
                );
            }
            if failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(error) => fail(error),
    }
}

struct VmTraceHook {
    events: Rc<RefCell<Vec<String>>>,
}

impl DebugHook for VmTraceHook {
    fn before_statement(&mut self, snapshot: &DebugSnapshot) -> Result<(), String> {
        let frame = snapshot
            .frames
            .first()
            .map(|frame| frame.name.as_str())
            .unwrap_or("<顶层>");
        self.events
            .borrow_mut()
            .push(format!("{frame} @ {}", snapshot.span));
        Ok(())
    }
}

fn debug_file(path: &str) -> ExitCode {
    let engine = match configured_engine() {
        Ok(engine) => engine,
        Err(message) => return fail(message),
    };
    let budget = match cli_package::configured_budget() {
        Ok(budget) => budget,
        Err(message) => return fail(message),
    };
    match engine {
        EngineMode::Vm => {
            let mut vm = Vm::new();
            if let Some(budget) = budget {
                vm.set_budget(budget);
            }
            let events = Rc::new(RefCell::new(Vec::new()));
            vm.set_debug_hook(Box::new(VmTraceHook {
                events: events.clone(),
            }));
            let result = run_file_vm(&mut vm, path);
            vm.clear_debug_hook();
            eprintln!("—— 执行踪迹 ——");
            for event in events.borrow().iter() {
                eprintln!("{event}");
            }
            match result {
                Ok(_) => ExitCode::SUCCESS,
                Err(error) => fail(error),
            }
        }
        EngineMode::Interpreter => {
            let mut interpreter = Interpreter::debug();
            if let Some(budget) = budget {
                interpreter.set_budget(budget);
            }
            let result = run_file_with(&mut interpreter, path);
            eprintln!("—— 执行踪迹 ——");
            for event in interpreter.trace() {
                eprintln!("{event}");
            }
            match result {
                Ok(_) => ExitCode::SUCCESS,
                Err(error) => fail(error.to_string()),
            }
        }
    }
}

fn benchmark(iterations: usize) -> ExitCode {
    match yanxu::benchmark::compare(iterations) {
        Ok(report) => {
            println!("轮数：{}", report.iterations);
            println!("解析：{:.3} ms", report.parse_time.as_secs_f64() * 1_000.0);
            println!(
                "编译：{:.3} ms",
                report.compile_time.as_secs_f64() * 1_000.0
            );
            println!(
                "树解释器：{:.3} ms",
                report.interpreter_time.as_secs_f64() * 1_000.0
            );
            println!(
                "字节码 VM：{:.3} ms",
                report.vm_time.as_secs_f64() * 1_000.0
            );
            println!("VM 相对倍数：{:.2}x", report.vm_speed_ratio());
            println!("校验输出：{:?}", report.output);
            ExitCode::SUCCESS
        }
        Err(error) => fail(format!("基准有误：{error}")),
    }
}

fn document_file(path: &str, output: Option<&str>) -> ExitCode {
    let input = Path::new(path);
    let directory = match document_directory(input) {
        Ok(directory) => directory,
        Err(error) => return fail(error),
    };
    let markdown = if let Some(directory) = directory {
        match yanxu::docgen::markdown_directory(directory) {
            Ok(markdown) => markdown,
            Err(error) => return fail(error),
        }
    } else {
        let (canonical, _, statements) = match source_file(path) {
            Ok(result) => result,
            Err(error) => return fail(error),
        };
        let name = canonical
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("无名模块");
        match yanxu::docgen::markdown_in_directory(
            name,
            &statements,
            canonical.parent().unwrap_or_else(|| Path::new(".")),
        ) {
            Ok(markdown) => markdown,
            Err(error) => return fail(error),
        }
    };
    if let Some(output) = output {
        match fs::write(output, markdown) {
            Ok(()) => {
                println!("已生成：{output}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("不能写入“{output}”：{error}")),
        }
    } else {
        print!("{markdown}");
        ExitCode::SUCCESS
    }
}

fn document_json(path: &str, output: Option<&str>) -> ExitCode {
    let input = Path::new(path);
    let directory = match document_directory(input) {
        Ok(directory) => directory,
        Err(error) => return fail(error),
    };
    if directory.is_some() {
        return fail("yanxu 文 --json 当前要求单个模块文卷");
    }
    let (canonical, _, statements) = match source_file(path) {
        Ok(result) => result,
        Err(error) => return fail(error),
    };
    let name = canonical
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("无名模块");
    let manifest = match yanxu::docgen::api_manifest_in_directory(
        name,
        &statements,
        canonical.parent().unwrap_or_else(|| Path::new(".")),
    ) {
        Ok(manifest) => manifest,
        Err(error) => return fail(error),
    };
    let document = match serde_json::to_string_pretty(&manifest) {
        Ok(document) => document + "\n",
        Err(error) => return fail(format!("不能生成 API JSON：{error}")),
    };
    if let Some(output) = output {
        match fs::write(output, document) {
            Ok(()) => {
                println!("已生成：{output}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("不能写入“{output}”：{error}")),
        }
    } else {
        print!("{document}");
        ExitCode::SUCCESS
    }
}

fn document_directory(input: &Path) -> Result<Option<PathBuf>, String> {
    match fs::symlink_metadata(input) {
        Ok(metadata) => return Ok(metadata.is_dir().then(|| input.to_path_buf())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("不能检查文档入口“{}”：{error}", input.display()));
        }
    }

    let absolute = if input.is_absolute() {
        input.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|error| format!("不能定位当前目录：{error}"))?
            .join(input)
    };
    let mut roots = yanxu::package::TrustedPackageRoots::default();
    let Some(_) = roots
        .insert_discovered(&absolute)
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let Some((resolved, is_directory)) = roots
        .resolve_existing_path(
            &absolute,
            yanxu::package::PackagePathPurpose::ManifestReference,
        )
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    Ok(is_directory.then_some(resolved))
}

fn source_file(path: &str) -> Result<(PathBuf, String, Vec<yanxu::ast::Stmt>), String> {
    let (canonical, source) = module_source_file(Path::new(path))?;
    let statements =
        parse_named(&source, canonical.display().to_string()).map_err(|error| error.to_string())?;
    Ok((canonical, source, statements))
}

fn module_source_file(requested: &Path) -> Result<(PathBuf, String), String> {
    let requested_absolute = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        std::env::current_dir()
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
    Ok((canonical, source))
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

enum ReplSession {
    Vm(Box<Vm>),
    Interpreter(Box<Interpreter>),
}

impl ReplSession {
    fn new(engine: EngineMode, budget: Option<yanxu::budget::ExecutionBudget>) -> Self {
        match engine {
            EngineMode::Vm => {
                let mut vm = Vm::new();
                if let Some(budget) = budget {
                    vm.set_budget(budget);
                }
                Self::Vm(Box::new(vm))
            }
            EngineMode::Interpreter => {
                let mut interpreter = Interpreter::new();
                if let Some(budget) = budget {
                    interpreter.set_budget(budget);
                }
                Self::Interpreter(Box::new(interpreter))
            }
        }
    }

    fn reset(&mut self, budget: Option<yanxu::budget::ExecutionBudget>) {
        let engine = match self {
            Self::Vm(_) => EngineMode::Vm,
            Self::Interpreter(_) => EngineMode::Interpreter,
        };
        *self = Self::new(engine, budget);
    }

    fn execute(&mut self, statements: &[yanxu::ast::Stmt]) -> Result<String, String> {
        match self {
            Self::Vm(vm) => {
                let chunk =
                    yanxu::bytecode::compile(statements).map_err(|error| error.to_string())?;
                vm.execute(&chunk)
                    .map(|value| value.to_string())
                    .map_err(|error| error.to_string())
            }
            Self::Interpreter(interpreter) => interpreter
                .execute(statements)
                .map(|value| value.to_string())
                .map_err(|error| error.to_string()),
        }
    }

    fn load_file(&mut self, path: &str) -> Result<(), String> {
        match self {
            Self::Vm(vm) => run_file_vm(vm, path).map(|_| ()),
            Self::Interpreter(interpreter) => run_file_with(interpreter, path)
                .map(|_| ())
                .map_err(|error| error.to_string()),
        }
    }
}

fn interactive_repl() -> ExitCode {
    let engine = match configured_engine() {
        Ok(engine) => engine,
        Err(message) => return fail(message),
    };
    let budget = match cli_package::configured_budget() {
        Ok(budget) => budget,
        Err(message) => return fail(message),
    };
    println!(
        "言序 {} —— 可输入多行文句；输入 :助 查看命令",
        env!("CARGO_PKG_VERSION")
    );
    let mut session = ReplSession::new(engine, budget);
    let mut history = repl::load_history();
    let mut editor = match repl::line_editor(&history) {
        Ok(editor) => editor,
        Err(error) => return fail(format!("不能启动终端行编辑：{error}")),
    };

    loop {
        match editor.readline("言序〉") {
            Ok(source) if source.trim_start().starts_with(':') => {
                if handle_command(source.trim(), &mut session, budget, &history) {
                    let _ = editor.save_history(&repl::history_path());
                    return ExitCode::SUCCESS;
                }
            }
            Ok(source) => {
                if source.trim().is_empty() {
                    continue;
                }
                execute_repl_entry(&mut session, &source);
                if let Some(helper) = editor.helper_mut() {
                    helper.observe(&source);
                }
                let _ = editor.add_history_entry(source.as_str());
                history.push(source.trim().into());
                let _ = editor.save_history(&repl::history_path());
            }
            Err(rustyline::error::ReadlineError::Interrupted) => {
                println!("^C");
            }
            Err(rustyline::error::ReadlineError::Eof) => {
                let _ = editor.save_history(&repl::history_path());
                println!();
                return ExitCode::SUCCESS;
            }
            Err(error) => return fail(format!("读取有误：{error}")),
        }
    }
}

fn execute_repl_entry(session: &mut ReplSession, source: &str) {
    match parse(source) {
        Ok(statements) => {
            let show_result = statements
                .last()
                .is_some_and(|statement| matches!(statement.kind, StmtKind::Expression(_)));
            match session.execute(&statements) {
                Ok(value) if show_result => println!("⇒ {value}"),
                Ok(_) => {}
                Err(error) => eprintln!("{error}"),
            }
        }
        Err(error) => eprintln!("{error}"),
    }
}

/// 返回 `true` 表示退出 REPL。
fn handle_command(
    command: &str,
    session: &mut ReplSession,
    budget: Option<yanxu::budget::ExecutionBudget>,
    history: &[String],
) -> bool {
    match command {
        ":退" | ":quit" | ":q" => true,
        ":助" | ":help" | ":h" => {
            println!(
                ":助              显示此说明\n:退              离开\n:清              清空上下文\n:载 <文卷.yx>    在当前上下文运行\n:史              显示最近历史\n:补 <前缀>       列出补全候选"
            );
            false
        }
        ":清" | ":clear" => {
            session.reset(budget);
            println!("上下文已清。");
            false
        }
        ":史" | ":history" => {
            for (index, entry) in history.iter().rev().take(20).rev().enumerate() {
                println!("{:>3}  {}", index + 1, entry.replace('\n', " "));
            }
            false
        }
        command if command.starts_with(":补 ") || command.starts_with(":complete ") => {
            let prefix = command
                .split_once(' ')
                .map(|(_, value)| value)
                .unwrap_or("");
            println!("{}", repl::completions(prefix, history).join("  "));
            false
        }
        command if command.starts_with(":载 ") || command.starts_with(":load ") => {
            let path = command
                .split_once(' ')
                .map(|(_, path)| path.trim())
                .unwrap_or("");
            if path.is_empty() {
                eprintln!("须给出文卷路径。");
            } else if let Err(error) = session.load_file(path) {
                eprintln!("{error}");
            }
            false
        }
        _ => {
            eprintln!("不识命令“{command}”；输入 :助 查看说明。");
            false
        }
    }
}

fn help() {
    println!(
        r#"言序——文言风格的编程语言

用法：
  yanxu [文卷.yx] [-- 参数...]  以字节码 VM 执行（不限制宿主能力）
  yanxu 查 <文卷>        静态类型检查、弃用提示与默认 Lint
  yanxu 查 [目录] [--json]  项目级或单文件静态检查并输出结构化诊断 JSON
  yanxu 字节 <文卷> [-- 参数...]  显式以字节码 VM 执行（可配 --反汇编）
  yanxu 编 <文卷或包目录> [-o 输出] [--release] [--standalone|--bundle]
                         编译完整 YXB、独立程序或桌面应用 Bundle（支持 --target 与 --runtime 跨平台构建）
  yanxu 行 <应用.yxb、文卷或包目录> [-- 参数...]
                         以字节码 VM 运行预编译应用
  yanxu 格 [--写] <文卷>  格式化
  yanxu 格 [--写|--检查] <文卷或目录...>  格式化或检查多个文卷与目录
  yanxu 试 [目录] [--筛 词] [--并发 N] [--超时 ms] [--json]
                         以字节码 VM 运行 .yx 规格测试
  yanxu 兼容 [目录] [--json]  对照树解释器与 VM 的版本语料
  yanxu 迁 [--检查|--差异|--写] <文卷>  检查或应用弃用迁移
  yanxu 版本 --json       显示版本、构建、格式、ABI 与权限能力
  yanxu 标准库 [--json]   显示版本化标准库 API 清单
  yanxu 原生 --json       显示原生扩展 ABI v1/v2 能力
  yanxu 包 [路径]          显示包清单
  yanxu 包 运行 [路径] [-- 参数...]  按清单权限以字节码 VM 运行包入口
  yanxu 包 锁 [--离线] [路径]  生成或验证锁文件
  yanxu 包 协议 '<JSON>'   言包使用的版本化工程协议
  yanxu 文 [--json] <文卷> [输出]  生成公开 API 文档或机器清单
  yanxu 调 <文卷>          以字节码 VM 执行并输出踪迹
  yanxu 调试服务          启动 DAP 调试适配器（默认字节码 VM）
  yanxu 基准 [轮数]       比较树解释器与 VM
  yanxu 语言服务          启动 LSP stdio 服务

全局旗标：
  --max-steps <N>（或环境变量 YANXU_MAX_STEPS）设置单次执行/单个事件回调的步数预算，默认 1000000。
  --engine <vm|interpreter>（或环境变量 YANXU_ENGINE）选择执行引擎，默认 vm；可临时回退到 legacy 树解释器。
程序参数通过 `--` 与言序命令分隔，并由 `标准:环境.参数（）` 读取。
不带参数时进入带历史与补全的多行 REPL（默认字节码 VM）。"#
    );
    println!("\n包项目的创建、依赖增删与安装请使用独立官方工具 yanbao。");
}
