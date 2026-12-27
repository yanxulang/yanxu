//! 精简独立应用运行时（供 `yanxu compile --standalone` 打包独立可执行文件使用）。
//!
//! 仅包含嵌入式 YXB 读取、Bundle 校验与字节码虚拟机执行，不链接 LSP、DAP、REPL、
//! 编译器、类型检查器、格式化器与文档生成器。

use std::env;
use std::process::ExitCode;
use yanxu::budget::ExecutionBudget;

fn fail(message: impl AsRef<str>) -> ExitCode {
    eprintln!("{}", message.as_ref());
    ExitCode::from(1)
}

fn parse_max_steps(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "0" | "unlimited" | "无限"
    ) {
        return Ok(u64::MAX);
    }
    match trimmed.parse::<u64>() {
        Ok(max_steps) if max_steps > 0 => Ok(max_steps),
        _ => Err(format!(
            "YANXU_MAX_STEPS 须为正整数、0 或“无限”，得到“{trimmed}”"
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let executable = match env::current_exe() {
        Ok(path) => path,
        Err(error) => return fail(format!("不能定位当前可执行文件：{error}")),
    };
    if let Err(error) = yanxu::gui_bundle::verify_executable_bundle(&executable) {
        return fail(format!("Bundle 校验有误：{error}"));
    }
    let archive = match yanxu::application::read_embedded(&executable) {
        Ok(Some(archive)) => archive,
        Ok(None) => {
            return fail(
                "yanxu-runtime 仅用于运行 `yanxu compile --standalone` 打包的独立可执行应用。",
            );
        }
        Err(error) => return fail(error.to_string()),
    };

    let mut vm = yanxu::vm::Vm::new();
    let max_steps = match env::var("YANXU_MAX_STEPS") {
        Ok(raw) if !raw.trim().is_empty() => match parse_max_steps(&raw) {
            Ok(limit) => Some(limit),
            Err(message) => return fail(message),
        },
        _ => archive.max_steps(),
    };
    if let Some(max_steps) = max_steps {
        let default = ExecutionBudget::default();
        vm.set_budget(ExecutionBudget::new(
            max_steps,
            default.max_call_depth,
            default.max_collection_elements,
        ));
    }
    vm.set_arguments(args);
    match vm.execute_application(&archive) {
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
