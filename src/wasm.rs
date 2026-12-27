//! WASM/WASI 与浏览器嵌入友好的无宿主默认执行入口。
//!
//! 本模块既提供直接的 Rust 沙箱调用（[`run_utf8`]、[`run_utf8_with_limits`]、
//! [`check_utf8`]、[`format_utf8`]、[`run_json`]），也在 `target_family = "wasm"`
//! 目标下导出线性内存 JSON 桥接符号（`yanxu_wasm_alloc`、`yanxu_wasm_dealloc`、
//! `yanxu_wasm_eval_json`），方便浏览器与 WASI 宿主在零外部绑定库的情况下加载言序。

use crate::budget::ExecutionBudget;
use crate::embed::{Backend, Engine, EngineConfig, EngineError, EngineErrorKind, Execution};
use serde::{Deserialize, Serialize};

/// 浏览器/WASM 沙箱静态检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmCheckReport {
    pub ok: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// 在沙箱字节码 VM 中执行 UTF-8 言序源码。
///
/// 此入口不授予文件、网络、环境或进程能力，适合由 WASM 宿主再封装。
pub fn run_utf8(source: &str) -> Result<Execution, EngineError> {
    Engine::new(EngineConfig::sandboxed(Backend::Bytecode)).run(source)
}

/// 以自定义步数与调用/集合预算在沙箱字节码 VM 中执行 UTF-8 言序源码。
pub fn run_utf8_with_limits(
    source: &str,
    max_steps: u64,
    max_collection_elements: usize,
) -> Result<Execution, EngineError> {
    let mut config = EngineConfig::sandboxed(Backend::Bytecode);
    let mut budget = ExecutionBudget::default();
    if max_steps > 0 {
        budget.max_steps = max_steps;
    }
    if max_collection_elements > 0 {
        budget.max_collection_elements = max_collection_elements;
    }
    config.budget = budget;
    Engine::new(config).run(source)
}

/// 在无宿主沙箱中执行词法、语法与类型检查。
pub fn check_utf8(source: &str) -> WasmCheckReport {
    let warnings: Vec<String> = crate::migration::analyze(source)
        .into_iter()
        .map(|finding| finding.render("<wasm>"))
        .collect();
    let tokens = match crate::lexer::scan_named(source, "<wasm>") {
        Ok(tokens) => tokens,
        Err(error) => {
            return WasmCheckReport {
                ok: false,
                errors: vec![error.to_string()],
                warnings,
            };
        }
    };
    let (statements, parse_errors) = crate::parser::parse_recovering(tokens);
    if !parse_errors.is_empty() {
        return WasmCheckReport {
            ok: false,
            errors: parse_errors.into_iter().map(|e| e.to_string()).collect(),
            warnings,
        };
    }
    match crate::type_checker::check(&statements) {
        Ok(()) => WasmCheckReport {
            ok: true,
            errors: Vec::new(),
            warnings,
        },
        Err(errors) => WasmCheckReport {
            ok: false,
            errors: errors.into_iter().map(|e| e.to_string()).collect(),
            warnings,
        },
    }
}

/// 在无宿主沙箱中格式化言序源码。
pub fn format_utf8(source: &str) -> Result<String, EngineError> {
    let statements = crate::parse(source).map_err(|error| EngineError {
        kind: EngineErrorKind::Frontend,
        message: error.to_string(),
    })?;
    Ok(crate::formatter::format(&statements))
}

#[derive(Debug, Deserialize)]
struct WasmJsonRequest {
    action: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    max_steps: u64,
    #[serde(default)]
    max_collection_elements: usize,
}

#[derive(Debug, Serialize)]
struct WasmJsonResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    formatted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    errors: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warnings: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn error_kind_label(kind: EngineErrorKind) -> String {
    match kind {
        EngineErrorKind::Io => "io",
        EngineErrorKind::Frontend => "frontend",
        EngineErrorKind::Type => "type",
        EngineErrorKind::Compile => "compile",
        EngineErrorKind::Runtime => "runtime",
    }
    .to_owned()
}

/// 面向浏览器与多语言 WASM 宿主的统一 JSON 请求/响应入口。
///
/// 支持 `action`：`"run"`、`"check"`、`"format"`、`"version"`。
pub fn run_json(request_json: &str) -> String {
    let request: WasmJsonRequest = match serde_json::from_str(request_json) {
        Ok(request) => request,
        Err(error) => {
            return serde_json::to_string(&WasmJsonResponse {
                ok: false,
                version: None,
                output: None,
                formatted: None,
                errors: None,
                warnings: None,
                error_kind: Some("request".into()),
                error: Some(format!("无效 JSON 请求：{error}")),
            })
            .unwrap_or_else(|_| "{\"ok\":false}".into());
        }
    };
    let response = match request.action.as_str() {
        "version" => WasmJsonResponse {
            ok: true,
            version: Some(env!("CARGO_PKG_VERSION")),
            output: None,
            formatted: None,
            errors: None,
            warnings: None,
            error_kind: None,
            error: None,
        },
        "run" => match run_utf8_with_limits(
            &request.source,
            request.max_steps,
            request.max_collection_elements,
        ) {
            Ok(execution) => WasmJsonResponse {
                ok: true,
                version: None,
                output: Some(execution.output),
                formatted: None,
                errors: None,
                warnings: None,
                error_kind: None,
                error: None,
            },
            Err(error) => WasmJsonResponse {
                ok: false,
                version: None,
                output: None,
                formatted: None,
                errors: None,
                warnings: None,
                error_kind: Some(error_kind_label(error.kind)),
                error: Some(error.message),
            },
        },
        "check" => {
            let report = check_utf8(&request.source);
            WasmJsonResponse {
                ok: report.ok,
                version: None,
                output: None,
                formatted: None,
                errors: Some(report.errors),
                warnings: Some(report.warnings),
                error_kind: None,
                error: None,
            }
        }
        "format" => match format_utf8(&request.source) {
            Ok(formatted) => WasmJsonResponse {
                ok: true,
                version: None,
                output: None,
                formatted: Some(formatted),
                errors: None,
                warnings: None,
                error_kind: None,
                error: None,
            },
            Err(error) => WasmJsonResponse {
                ok: false,
                version: None,
                output: None,
                formatted: None,
                errors: None,
                warnings: None,
                error_kind: Some(error_kind_label(error.kind)),
                error: Some(error.message),
            },
        },
        other => WasmJsonResponse {
            ok: false,
            version: None,
            output: None,
            formatted: None,
            errors: None,
            warnings: None,
            error_kind: Some("request".into()),
            error: Some(format!("不支持的 WASM 动作“{other}”")),
        },
    };
    serde_json::to_string(&response).unwrap_or_else(|_| "{\"ok\":false}".into())
}

/// 在 WASM 线性内存中分配指定字节长度的缓冲区供宿主写入 UTF-8 JSON 请求。
#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub extern "C" fn yanxu_wasm_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// 释放由 [`yanxu_wasm_alloc`] 或 [`yanxu_wasm_eval_json`] 返回的线性内存缓冲区。
///
/// # Safety
///
/// `ptr` 必须是由 [`yanxu_wasm_alloc`] 分配且尚未释放的有效指针，且 `len` 须与分配长度一致。
#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yanxu_wasm_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len) });
    }
}

/// 从 WASM 线性内存读取 UTF-8 JSON 请求，执行后返回 `(out_ptr << 32) | out_len`。
///
/// # Safety
///
/// 若 `ptr` 非空且 `len > 0`，调用方须保证 `[ptr, ptr + len)` 为可读的有效线性内存区域。
#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yanxu_wasm_eval_json(ptr: *const u8, len: usize) -> u64 {
    let input = if ptr.is_null() || len == 0 {
        ""
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        std::str::from_utf8(bytes).unwrap_or("")
    };
    let response = run_json(input).into_bytes();
    let out_len = response.len() as u64;
    let out_ptr = yanxu_wasm_alloc(response.len());
    if !out_ptr.is_null() && !response.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(response.as_ptr(), out_ptr, response.len()) };
    }
    ((out_ptr as usize as u64) << 32) | (out_len & 0xffff_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandboxed_wasm_entry_runs_pure_programs() {
        let execution = run_utf8("言「善哉」；").unwrap();
        assert_eq!(execution.output, ["善哉"]);
    }

    #[test]
    fn sandboxed_wasm_entry_reports_unavailable_host_capabilities() {
        let error = run_utf8("引「标准:环境」为 环境；言 环境.读取（「HOME」）；").unwrap_err();
        assert!(error.message.contains("未获环境权限"));
    }

    #[test]
    fn wasm_json_bridge_supports_run_check_format_and_version() {
        let version: serde_json::Value =
            serde_json::from_str(&run_json(r#"{"action":"version"}"#)).unwrap();
        assert_eq!(version["ok"], true);
        assert!(version["version"].as_str().is_some());

        let ran: serde_json::Value = serde_json::from_str(&run_json(
            r#"{"action":"run","source":"定 甲：数 为 6 乘 7；言 甲；","max_steps":10000}"#,
        ))
        .unwrap();
        assert_eq!(ran["ok"], true);
        assert_eq!(ran["output"][0], "42");

        let checked: serde_json::Value = serde_json::from_str(&run_json(
            r#"{"action":"check","source":"定 甲：数 为 「错」；"}"#,
        ))
        .unwrap();
        assert_eq!(checked["ok"], false);
        assert!(!checked["errors"].as_array().unwrap().is_empty());

        let formatted: serde_json::Value =
            serde_json::from_str(&run_json(r#"{"action":"format","source":"言 1 加 2；"}"#))
                .unwrap();
        assert_eq!(formatted["ok"], true);
        assert!(formatted["formatted"].as_str().unwrap().contains("言"));
    }
}
