//! 稳定诊断编号体系、结构化诊断报告与项目级静态检查。

use crate::lexer::LexError;
use crate::package::{ManifestError, PermissionError};
use crate::parser::ParseError;
use crate::resolver::SemanticError;
use crate::source::Span;
use crate::type_checker::TypeError;
use serde::Serialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub const DIAGNOSTIC_REPORT_SCHEMA: &str = "https://yanxu.dev/schemas/diagnostic-report-v1.json";
pub const DIAGNOSTIC_REPORT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiagnosticCategory {
    Lex,
    Parse,
    Name,
    Type,
    Runtime,
    Permission,
    Package,
    Deprecation,
    Lint,
}

impl DiagnosticCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lex => "词法",
            Self::Parse => "语法",
            Self::Name => "名称",
            Self::Type => "类型",
            Self::Runtime => "运行",
            Self::Permission => "权限",
            Self::Package => "包",
            Self::Deprecation => "弃用",
            Self::Lint => "提示",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
}

impl DiagnosticSeverity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "错误",
            Self::Warning => "警告",
            Self::Note => "提示",
        }
    }

    pub fn lsp_severity(self) -> u8 {
        match self {
            Self::Error => 1,
            Self::Warning => 2,
            Self::Note => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagnosticCodeInfo {
    pub code: &'static str,
    pub category: DiagnosticCategory,
    pub default_severity: DiagnosticSeverity,
    pub summary: &'static str,
}

pub const DIAGNOSTIC_REGISTRY: &[DiagnosticCodeInfo] = &[
    DiagnosticCodeInfo {
        code: "YXE101",
        category: DiagnosticCategory::Lex,
        default_severity: DiagnosticSeverity::Error,
        summary: "字符串字面量未闭合",
    },
    DiagnosticCodeInfo {
        code: "YXE102",
        category: DiagnosticCategory::Lex,
        default_severity: DiagnosticSeverity::Error,
        summary: "非法字符、数字或转义字面量",
    },
    DiagnosticCodeInfo {
        code: "YXE103",
        category: DiagnosticCategory::Lex,
        default_severity: DiagnosticSeverity::Error,
        summary: "词法输入超出体积或编码限制",
    },
    DiagnosticCodeInfo {
        code: "YXE201",
        category: DiagnosticCategory::Parse,
        default_severity: DiagnosticSeverity::Error,
        summary: "语法结构嵌套深度超过上限",
    },
    DiagnosticCodeInfo {
        code: "YXE202",
        category: DiagnosticCategory::Parse,
        default_severity: DiagnosticSeverity::Error,
        summary: "语法记号不匹配或缺少分界符",
    },
    DiagnosticCodeInfo {
        code: "YXE203",
        category: DiagnosticCategory::Parse,
        default_severity: DiagnosticSeverity::Error,
        summary: "修饰符或声明位置非法",
    },
    DiagnosticCodeInfo {
        code: "YXE301",
        category: DiagnosticCategory::Name,
        default_severity: DiagnosticSeverity::Error,
        summary: "同一作用域重复声明标识符",
    },
    DiagnosticCodeInfo {
        code: "YXE302",
        category: DiagnosticCategory::Name,
        default_severity: DiagnosticSeverity::Error,
        summary: "关键字或控制流上下文非法",
    },
    DiagnosticCodeInfo {
        code: "YXE303",
        category: DiagnosticCategory::Name,
        default_severity: DiagnosticSeverity::Error,
        summary: "模块重导出冲突或其他静态名称错误",
    },
    DiagnosticCodeInfo {
        code: "YXE401",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "未定义标识符、类型或模块别名",
    },
    DiagnosticCodeInfo {
        code: "YXE402",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "类型不匹配或不支持的运算",
    },
    DiagnosticCodeInfo {
        code: "YXE403",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "改写定值或只读成员",
    },
    DiagnosticCodeInfo {
        code: "YXE404",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "调用参数个数不匹配或目标不可调用",
    },
    DiagnosticCodeInfo {
        code: "YXE405",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "成员访问、可见性、协议或继承覆写违反约束",
    },
    DiagnosticCodeInfo {
        code: "YXE406",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "公开接口泄漏私有类型或模块循环相引",
    },
    DiagnosticCodeInfo {
        code: "YXE407",
        category: DiagnosticCategory::Type,
        default_severity: DiagnosticSeverity::Error,
        summary: "不可遍历、非法异步等待或其他静态类型错误",
    },
    DiagnosticCodeInfo {
        code: "YXE501",
        category: DiagnosticCategory::Runtime,
        default_severity: DiagnosticSeverity::Error,
        summary: "执行步数、调用深度、集合容量或时间预算超限",
    },
    DiagnosticCodeInfo {
        code: "YXE502",
        category: DiagnosticCategory::Runtime,
        default_severity: DiagnosticSeverity::Error,
        summary: "除零或算术运行错误",
    },
    DiagnosticCodeInfo {
        code: "YXE503",
        category: DiagnosticCategory::Runtime,
        default_severity: DiagnosticSeverity::Error,
        summary: "下标越界、空集合弹出或键不存在",
    },
    DiagnosticCodeInfo {
        code: "YXE504",
        category: DiagnosticCategory::Runtime,
        default_severity: DiagnosticSeverity::Error,
        summary: "运行时类型不匹配或目标不可调用",
    },
    DiagnosticCodeInfo {
        code: "YXE505",
        category: DiagnosticCategory::Runtime,
        default_severity: DiagnosticSeverity::Error,
        summary: "未捕获异常或其他运行时错误",
    },
    DiagnosticCodeInfo {
        code: "YXE601",
        category: DiagnosticCategory::Permission,
        default_severity: DiagnosticSeverity::Error,
        summary: "缺少文件、网络、环境、进程、桌面或原生扩展权限",
    },
    DiagnosticCodeInfo {
        code: "YXE701",
        category: DiagnosticCategory::Package,
        default_severity: DiagnosticSeverity::Error,
        summary: "包清单、锁文件、路径策略或依赖解析错误",
    },
    DiagnosticCodeInfo {
        code: "YXD001",
        category: DiagnosticCategory::Deprecation,
        default_severity: DiagnosticSeverity::Warning,
        summary: "使用已弃用的标准模块别名或旧语法",
    },
    DiagnosticCodeInfo {
        code: "YXW001",
        category: DiagnosticCategory::Lint,
        default_severity: DiagnosticSeverity::Warning,
        summary: "局部变量声明后未使用",
    },
    DiagnosticCodeInfo {
        code: "YXW002",
        category: DiagnosticCategory::Lint,
        default_severity: DiagnosticSeverity::Warning,
        summary: "可变变量未被改写，建议改为定值",
    },
    DiagnosticCodeInfo {
        code: "YXW003",
        category: DiagnosticCategory::Lint,
        default_severity: DiagnosticSeverity::Warning,
        summary: "控制流终止语句之后的不可达语句",
    },
    DiagnosticCodeInfo {
        code: "YXW004",
        category: DiagnosticCategory::Lint,
        default_severity: DiagnosticSeverity::Warning,
        summary: "同一文件重复导入相同模块路径",
    },
    DiagnosticCodeInfo {
        code: "YXW005",
        category: DiagnosticCategory::Lint,
        default_severity: DiagnosticSeverity::Warning,
        summary: "条件分支使用了恒真或恒假字面量条件",
    },
];

pub fn lookup_code(code: &str) -> Option<&'static DiagnosticCodeInfo> {
    DIAGNOSTIC_REGISTRY.iter().find(|info| info.code == code)
}

pub fn classify_lex_error(error: &LexError) -> (&'static str, DiagnosticCategory) {
    if let Some(package_code) = extract_package_code(&error.message) {
        return (package_code, DiagnosticCategory::Package);
    }
    if error.message.contains("未闭合") || error.message.contains("未结束") {
        ("YXE101", DiagnosticCategory::Lex)
    } else if error.message.contains("超过") || error.message.contains("大小") {
        ("YXE103", DiagnosticCategory::Lex)
    } else {
        ("YXE102", DiagnosticCategory::Lex)
    }
}

pub fn classify_parse_error(error: &ParseError) -> (&'static str, DiagnosticCategory) {
    if error.message.contains("深度") {
        ("YXE201", DiagnosticCategory::Parse)
    } else if error.message.contains("只可用于模块顶层")
        || error.message.contains("只能修饰")
        || error.message.contains("不可重复")
    {
        ("YXE203", DiagnosticCategory::Parse)
    } else {
        ("YXE202", DiagnosticCategory::Parse)
    }
}

pub fn classify_semantic_error(error: &SemanticError) -> (&'static str, DiagnosticCategory) {
    if error.message.contains("重复声明") {
        ("YXE301", DiagnosticCategory::Name)
    } else if error.message.contains("只可用于") || error.message.contains("不可使用") {
        ("YXE302", DiagnosticCategory::Name)
    } else {
        ("YXE303", DiagnosticCategory::Name)
    }
}

pub fn classify_type_error(error: &TypeError) -> (&'static str, DiagnosticCategory) {
    let existing = error.code();
    if existing != "TYPE000" {
        return (existing, DiagnosticCategory::Package);
    }
    let message = error.diagnostic_message();
    if message.contains("包清单") || message.contains("锁文件") || message.contains("包解析")
    {
        ("YXE701", DiagnosticCategory::Package)
    } else if message.contains("泄漏不可访问的私有类型") || message.contains("循环相引")
    {
        ("YXE406", DiagnosticCategory::Type)
    } else if message.contains("未曾定义")
        || message.contains("不存在")
        || message.contains("未定义")
    {
        ("YXE401", DiagnosticCategory::Type)
    } else if message.contains("不可改写") || message.contains("定值") {
        ("YXE403", DiagnosticCategory::Type)
    } else if message.contains("调用须给") || message.contains("不可调用") {
        ("YXE404", DiagnosticCategory::Type)
    } else if message.contains("成员")
        || message.contains("未公开")
        || message.contains("不可裸写")
        || message.contains("不可用作")
        || message.contains("协议")
        || message.contains("覆写")
        || message.contains("父类")
        || message.contains("不是类或协")
        || message.contains("不是类、枚或协")
        || message.contains("不是模块")
    {
        ("YXE405", DiagnosticCategory::Type)
    } else if message.contains("应为")
        || message.contains("不可为")
        || message.contains("不可以")
        || message.contains("须为")
    {
        ("YXE402", DiagnosticCategory::Type)
    } else {
        ("YXE407", DiagnosticCategory::Type)
    }
}

pub fn classify_runtime_error(message: &str, code: &str) -> (&'static str, DiagnosticCategory) {
    if let Some(package_code) = extract_package_code(message) {
        return (package_code, DiagnosticCategory::Package);
    }
    if code.starts_with("PACKAGE_") {
        return (
            known_package_code(code).unwrap_or("YXE701"),
            DiagnosticCategory::Package,
        );
    }
    if message.contains("权限") || message.contains("拒绝访问") || message.contains("未授权")
    {
        ("YXE601", DiagnosticCategory::Permission)
    } else if message.contains("预算") || message.contains("EXECUTION_TIMEOUT") {
        ("YXE501", DiagnosticCategory::Runtime)
    } else if message.contains("除以零") || message.contains("除零") {
        ("YXE502", DiagnosticCategory::Runtime)
    } else if message.contains("超出范围")
        || message.contains("空列弹出")
        || message.contains("无键")
    {
        ("YXE503", DiagnosticCategory::Runtime)
    } else if message.contains("不适用于")
        || message.contains("不可调用")
        || message.contains("须收")
    {
        ("YXE504", DiagnosticCategory::Runtime)
    } else {
        ("YXE505", DiagnosticCategory::Runtime)
    }
}

pub fn classify_permission_error(_error: &PermissionError) -> (&'static str, DiagnosticCategory) {
    ("YXE601", DiagnosticCategory::Permission)
}

pub fn classify_manifest_error(error: &ManifestError) -> (&'static str, DiagnosticCategory) {
    let existing = error.code();
    if existing != "PACKAGE000" {
        (existing, DiagnosticCategory::Package)
    } else {
        ("YXE701", DiagnosticCategory::Package)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub code: String,
    pub category: DiagnosticCategory,
    pub severity: DiagnosticSeverity,
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
}

pub fn help_url_for(code: &str) -> String {
    format!("https://docs.yanxu.dev/diagnostics/{code}")
}

impl Diagnostic {
    pub fn render_human(&self) -> String {
        let mut rendered = format!(
            "{}[{}] {}:{}:{}：{}",
            self.severity.label(),
            self.code,
            self.file,
            self.line,
            self.column,
            self.message
        );
        if let Some(hint) = &self.hint {
            rendered.push('；');
            rendered.push_str(hint);
        }
        rendered
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticSummary {
    pub errors: usize,
    pub warnings: usize,
    pub notes: usize,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiagnosticReport {
    pub schema: &'static str,
    pub schema_version: u32,
    pub target: String,
    pub files_checked: usize,
    pub summary: DiagnosticSummary,
    pub diagnostics: Vec<Diagnostic>,
}

impl DiagnosticReport {
    pub fn to_json_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| {
            json!({
                "schema": DIAGNOSTIC_REPORT_SCHEMA,
                "schema_version": DIAGNOSTIC_REPORT_SCHEMA_VERSION,
                "target": self.target,
                "files_checked": self.files_checked,
                "summary": {
                    "errors": self.summary.errors,
                    "warnings": self.summary.warnings,
                    "notes": self.summary.notes,
                    "passed": self.summary.passed
                },
                "diagnostics": []
            })
        })
    }
}

pub fn check_path(path: impl AsRef<Path>) -> Result<DiagnosticReport, String> {
    let target_path = path.as_ref();
    let target_display = target_path.display().to_string();
    let files = if fs::metadata(target_path).is_ok_and(|metadata| metadata.is_dir()) {
        discover_project_sources(target_path)?
    } else {
        vec![target_path.to_path_buf()]
    };
    let mut diagnostics = Vec::new();
    for file in &files {
        check_single_file(file, &mut diagnostics);
    }
    diagnostics.sort_by(|left, right| {
        (
            &left.file,
            left.line,
            left.column,
            left.severity,
            &left.code,
            &left.message,
        )
            .cmp(&(
                &right.file,
                right.line,
                right.column,
                right.severity,
                &right.code,
                &right.message,
            ))
    });
    let errors = diagnostics
        .iter()
        .filter(|item| item.severity == DiagnosticSeverity::Error)
        .count();
    let warnings = diagnostics
        .iter()
        .filter(|item| item.severity == DiagnosticSeverity::Warning)
        .count();
    let notes = diagnostics
        .iter()
        .filter(|item| item.severity == DiagnosticSeverity::Note)
        .count();
    Ok(DiagnosticReport {
        schema: DIAGNOSTIC_REPORT_SCHEMA,
        schema_version: DIAGNOSTIC_REPORT_SCHEMA_VERSION,
        target: target_display,
        files_checked: files.len(),
        summary: DiagnosticSummary {
            errors,
            warnings,
            notes,
            passed: errors == 0,
        },
        diagnostics,
    })
}

fn check_single_file(path: &Path, output: &mut Vec<Diagnostic>) {
    let display = path.display().to_string();
    let (canonical, source) = match crate::read_module_source_file(path) {
        Ok(loaded) => loaded,
        Err(error) => {
            let (code, category) = extract_package_code(&error)
                .map_or(("YXE701", DiagnosticCategory::Package), |code| {
                    (code, DiagnosticCategory::Package)
                });
            output.push(Diagnostic {
                code: code.into(),
                category,
                severity: DiagnosticSeverity::Error,
                file: display,
                line: 1,
                column: 1,
                end_line: 1,
                end_column: 1,
                message: strip_code_prefix(&error).to_owned(),
                hint: None,
                help_url: Some(help_url_for(code)),
            });
            return;
        }
    };
    for finding in crate::migration::analyze(&source) {
        output.push(Diagnostic {
            code: finding.deprecation.id.into(),
            category: DiagnosticCategory::Deprecation,
            severity: match finding.deprecation.level {
                crate::migration::DiagnosticLevel::Note => DiagnosticSeverity::Note,
                crate::migration::DiagnosticLevel::Warning => DiagnosticSeverity::Warning,
                crate::migration::DiagnosticLevel::Error => DiagnosticSeverity::Error,
            },
            file: display.clone(),
            line: finding.line,
            column: finding.column,
            end_line: finding.line,
            end_column: finding.column + finding.deprecation.old.chars().count(),
            message: finding.deprecation.message.into(),
            hint: Some(format!(
                "请改为“{}”（预计 {} 移除）",
                finding.deprecation.replacement, finding.deprecation.removal
            )),
            help_url: Some(help_url_for(finding.deprecation.id)),
        });
    }
    let tokens = match crate::lexer::scan_named(&source, &display) {
        Ok(tokens) => tokens,
        Err(error) => {
            let (code, category) = classify_lex_error(&error);
            output.push(from_span(
                code,
                category,
                DiagnosticSeverity::Error,
                &display,
                &error.span,
                strip_code_prefix(&error.message).to_owned(),
                None,
            ));
            return;
        }
    };
    let statements = match crate::parser::parse(tokens) {
        Ok(statements) => statements,
        Err(error) => {
            let (code, category) = classify_parse_error(&error);
            output.push(from_span(
                code,
                category,
                DiagnosticSeverity::Error,
                &display,
                &error.span,
                error.message,
                None,
            ));
            return;
        }
    };
    if let Err(error) = crate::resolver::resolve(&statements) {
        let (code, category) = classify_semantic_error(&error);
        output.push(from_span(
            code,
            category,
            DiagnosticSeverity::Error,
            &display,
            &error.span,
            error.message,
            None,
        ));
        return;
    }
    let directory = canonical.parent().unwrap_or_else(|| Path::new("."));
    if let Err(errors) = crate::type_checker::check_in_directory(&statements, directory) {
        for error in errors {
            let (code, category) = classify_type_error(&error);
            output.push(from_span(
                code,
                category,
                DiagnosticSeverity::Error,
                &display,
                &error.span,
                error.diagnostic_message().to_owned(),
                None,
            ));
        }
    }
    for warning in crate::lint::analyze(&statements) {
        output.push(from_span(
            warning.code,
            DiagnosticCategory::Lint,
            DiagnosticSeverity::Warning,
            &display,
            &warning.span,
            warning.message,
            Some(warning.hint),
        ));
    }
}

fn from_span(
    code: &str,
    category: DiagnosticCategory,
    severity: DiagnosticSeverity,
    fallback_file: &str,
    span: &Span,
    message: String,
    hint: Option<String>,
) -> Diagnostic {
    let file = if span.source.name.is_empty() || span.source.name == "<文句>" {
        fallback_file.to_owned()
    } else {
        span.source.name.clone()
    };
    Diagnostic {
        code: code.into(),
        category,
        severity,
        file,
        line: span.line.max(1),
        column: span.column.max(1),
        end_line: span.end_line.max(span.line).max(1),
        end_column: span.end_column.max(span.column).max(1),
        message,
        hint,
        help_url: Some(help_url_for(code)),
    }
}

fn discover_project_sources(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    collect_sources_recursive(root, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_sources_recursive(directory: &Path, output: &mut Vec<PathBuf>) -> Result<(), String> {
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
            if should_skip_directory(name) || path.join("言序.toml").is_file() {
                continue;
            }
            collect_sources_recursive(&path, output)?;
        } else if metadata.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("yx")
        {
            output.push(path);
        }
    }
    Ok(())
}

fn should_skip_directory(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "node_modules" | "vendor" | "dist" | "build" | "out" | "fixtures"
        )
}

fn strip_code_prefix(message: &str) -> &str {
    message
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] ").map(|(_, body)| body))
        .unwrap_or(message)
}

fn extract_package_code(message: &str) -> Option<&'static str> {
    let encoded = message.strip_prefix('[')?.split_once("] ")?.0;
    known_package_code(encoded)
}

fn known_package_code(code: &str) -> Option<&'static str> {
    match code {
        crate::package::PACKAGE_MODULE_RESERVED_PATH_CODE => {
            Some(crate::package::PACKAGE_MODULE_RESERVED_PATH_CODE)
        }
        crate::package::PACKAGE_PATH_NON_PORTABLE_CODE => {
            Some(crate::package::PACKAGE_PATH_NON_PORTABLE_CODE)
        }
        crate::package::PACKAGE_PATH_INVALID_CODE => {
            Some(crate::package::PACKAGE_PATH_INVALID_CODE)
        }
        crate::package::PACKAGE_ROOT_INVALID_CODE => {
            Some(crate::package::PACKAGE_ROOT_INVALID_CODE)
        }
        crate::package::PACKAGE_MODULE_OUTSIDE_ROOT_CODE => {
            Some(crate::package::PACKAGE_MODULE_OUTSIDE_ROOT_CODE)
        }
        crate::package::PACKAGE_MODULE_SOURCE_LIMIT_CODE => {
            Some(crate::package::PACKAGE_MODULE_SOURCE_LIMIT_CODE)
        }
        crate::package::PACKAGE_PATH_RESERVED_CODE => {
            Some(crate::package::PACKAGE_PATH_RESERVED_CODE)
        }
        crate::package::PACKAGE_PATH_COLLISION_CODE => {
            Some(crate::package::PACKAGE_PATH_COLLISION_CODE)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn registry_codes_are_unique_and_cover_every_category() {
        let mut codes = BTreeSet::new();
        let mut categories = BTreeSet::new();
        for info in DIAGNOSTIC_REGISTRY {
            assert!(codes.insert(info.code), "重复诊断编号：{}", info.code);
            categories.insert(info.category);
            assert_eq!(lookup_code(info.code), Some(info));
        }
        for required in [
            DiagnosticCategory::Lex,
            DiagnosticCategory::Parse,
            DiagnosticCategory::Name,
            DiagnosticCategory::Type,
            DiagnosticCategory::Runtime,
            DiagnosticCategory::Permission,
            DiagnosticCategory::Package,
            DiagnosticCategory::Deprecation,
            DiagnosticCategory::Lint,
        ] {
            assert!(categories.contains(&required), "缺少诊断分类：{required:?}");
        }
    }

    #[test]
    fn classifies_lex_parse_name_type_and_runtime_errors_stably() {
        let lex_err = crate::lexer::scan("定 文 为「未闭合").unwrap_err();
        assert_eq!(
            classify_lex_error(&lex_err),
            ("YXE101", DiagnosticCategory::Lex)
        );

        let parse_err = crate::parser::parse(crate::lexer::scan("定 缺值；").unwrap()).unwrap_err();
        assert_eq!(
            classify_parse_error(&parse_err),
            ("YXE202", DiagnosticCategory::Parse)
        );

        let sem_err = crate::resolver::resolve(
            &crate::parser::parse(crate::lexer::scan("定 甲 为 1；定 甲 为 2；").unwrap()).unwrap(),
        )
        .unwrap_err();
        assert_eq!(
            classify_semantic_error(&sem_err),
            ("YXE301", DiagnosticCategory::Name)
        );

        let type_errs =
            crate::type_checker::check(&crate::parse("定 甲：数 为「文」；").unwrap()).unwrap_err();
        assert_eq!(
            classify_type_error(&type_errs[0]),
            ("YXE402", DiagnosticCategory::Type)
        );

        assert_eq!(
            classify_runtime_error("拒绝访问文件：缺少文件权限", "RUN000"),
            ("YXE601", DiagnosticCategory::Permission)
        );
        assert_eq!(
            classify_runtime_error("执行步数超过预算 100", "RUN000"),
            ("YXE501", DiagnosticCategory::Runtime)
        );
    }

    #[test]
    fn checks_project_directory_and_emits_schema_compliant_json() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("yanxu-project-check-{unique}"));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(
            root.join("src/good.yx"),
            "法 演示（值：数）：数 则\n    令 不变 为 值 加 1；\n    归 不变；\n终\n",
        )
        .unwrap();
        fs::write(root.join("src/bad.yx"), "定 错：数 为「文」；\n").unwrap();
        fs::write(root.join("target/ignored.yx"), "定 坏语法；\n").unwrap();

        let report = check_path(&root).unwrap();
        assert_eq!(report.schema, DIAGNOSTIC_REPORT_SCHEMA);
        assert_eq!(report.schema_version, DIAGNOSTIC_REPORT_SCHEMA_VERSION);
        assert_eq!(report.files_checked, 2);
        assert!(!report.summary.passed);
        assert_eq!(report.summary.errors, 1);
        assert_eq!(report.summary.warnings, 1);
        assert!(report.diagnostics.iter().any(|d| d.code == "YXE402"));
        assert!(report.diagnostics.iter().any(|d| d.code == "YXW002"));

        let value = report.to_json_value();
        assert_eq!(value["schema"], DIAGNOSTIC_REPORT_SCHEMA);
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["files_checked"], 2);
        assert_eq!(value["summary"]["passed"], false);

        // Non-breaking default lint: warnings alone still pass.
        fs::remove_file(root.join("src/bad.yx")).unwrap();
        let warn_only = check_path(&root).unwrap();
        assert!(warn_only.summary.passed);
        assert_eq!(warn_only.summary.errors, 0);
        assert_eq!(warn_only.summary.warnings, 1);

        fs::remove_dir_all(root).unwrap();
    }
}
